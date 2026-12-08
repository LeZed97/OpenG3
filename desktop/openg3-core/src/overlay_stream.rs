// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenG3 contributors

//! The overlay's "PC mirroring" source — a PC window shown in the goggles'
//! overlay corner (not full screen, unlike [`crate::sim`]).
//!
//! The corner is small (480×270), so there is no encoder: we capture the window
//! and scale it to 480×270 on the graphics hardware (filtered, the window's
//! shape kept) — Windows.Graphics.Capture and the card's video processor on
//! Windows ([`win`]), ScreenCaptureKit on macOS ([`mac`]) — read that back
//! and send it as I420 (a full-size luma plane, chroma at half
//! size each way: 1.5 bytes a pixel instead of BGRA's 4, which held the corner
//! to about 20 pictures a second on the tunnel; at this size the halved chroma
//! does not show). Each picture goes `[u16le w | 0x8000][u16le h][u32le seq][I420]`
//! (the flag tells the overlay mod the format) through `adb forward` and a toybox
//! nc bridge into a FIFO the overlay mod reads (goggles/mods/theme/overlay.c,
//! `pc_thread`), which turns it back into the overlay buffers the camera path
//! draws. Both OSes only hand us a picture when the window actually changes, so
//! a still window costs nothing on the tunnel.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::adb::Adb;
use crate::latency::{DisplayProbe, MARK};
use crate::sim::{clock_100ns, feedback_loop, SimStats};

#[cfg(target_os = "macos")]
mod mac;
#[cfg(windows)]
mod win;
#[cfg(target_os = "macos")]
use mac::Source;
#[cfg(windows)]
use win::Source;

/// The FIFO the overlay mod reads (made by our nc bridge below; the mod opens it
/// read-only and blocks until the bridge opens the write end).
const OVL_PIPE: &str = "/data/local/tmp/openg3_overlay_pipe";
/// The FIFO the overlay mod writes its latency feedback to (also made below);
/// the nc bridge sends it back up the same socket.
const OVL_FB: &str = "/data/local/tmp/openg3_overlay_fb";
/// TCP port of the tunnel (adb forward on the PC, nc on the goggles). Distinct
/// from the full-screen simulator's (8099): the two never run together, but the
/// port stays free either way.
const OVL_PORT: u16 = 8098;
/// The picture sent: the overlay's own size, so the goggles never scale it up.
/// Raw I420, 480×270×1.5 = ~190 kB a picture, and only when the window changes.
const SEND_W: u32 = 480;
const SEND_H: u32 = 270;
/// The header's width flag for an I420 picture (the overlay mod's older BGRA
/// format has it clear; widths stay far below it).
const I420_FLAG: u16 = 0x8000;
/// At most this many pictures a second, on average: it bounds the tunnel on a
/// busy window (a still one sends nothing).
const FPS_CAP: u32 = 60;
/// Where the corner sits on the goggles' screen (the overlay mod's OVL_X,
/// OVL_Y, goggles/mods/theme/overlay.c), at its own size: a latency
/// measurement's square, in the picture's top left, shows there.
pub const SCREEN_AT: (u32, u32) = (40, 40);

pub struct Streamer {
    running: Arc<AtomicBool>,
    stats: Arc<Mutex<SimStats>>,
    handle: Option<JoinHandle<()>>,
    /// a clone of the stream's socket, to unblock the worker on stop
    sock: std::net::TcpStream,
    adb: Arc<Adb>,
}

impl Streamer {
    /// Open the tunnel and stream `hwnd` into the overlay corner. The overlay
    /// mod must already be in "pc" mode (so its reader thread is waiting); the
    /// caller sets that (`/data/openg3/sel/overlay` = `pc`) before starting.
    /// `probe`: a latency measurement to the goggles' screen, whose square the
    /// pictures carry while it runs.
    pub fn start(adb: Arc<Adb>, hwnd: isize, probe: Arc<DisplayProbe>) -> Result<Self, String> {
        // The nc bridge binds a port and feeds a cross-domain FIFO (the overlay
        // mod reads it from dji_glasses) — refused to the adb shell while
        // SELinux enforces, the state after every boot.
        crate::provision::ensure_permissive(&adb, &|_| {})?;
        adb.forward(OVL_PORT, OVL_PORT)?;
        // A stale bridge is killed in its own command: `pkill -f 'nc -L -p P'`
        // would match the launching shell too. We make the FIFO here (the mod
        // only opens it); `cat > FIFO` opens the write end once the PC connects.
        let _ = adb.shell(&format!("pkill -f 'nc -L -p {OVL_PORT}' 2>/dev/null; true"), 8);
        // two FIFOs and a two-way bridge: pictures in, the overlay's latency
        // feedback back up the same socket. The VIDEO cat must be the FOREGROUND
        // command so it keeps the socket as its stdin: a backgrounded command
        // gets stdin from /dev/null (POSIX async list), so `cat > PIPE &` would
        // read nothing and close the pipe at once. The feedback cat only writes
        // (its stdout stays the socket when backgrounded), so it goes in the
        // background.
        adb.shell(
            &format!(
                "mkfifo {OVL_PIPE} 2>/dev/null; mkfifo {OVL_FB} 2>/dev/null; trap '' HUP; \
                 setsid toybox nc -L -p {OVL_PORT} sh -c 'cat {OVL_FB} & cat > {OVL_PIPE}' </dev/null >/dev/null 2>&1 &"
            ),
            10,
        )?;
        thread::sleep(Duration::from_millis(900));
        let fail = |adb: &Adb, e: String| {
            adb.forward_remove(OVL_PORT);
            let _ = adb.shell(&format!("pkill -f 'nc -L -p {OVL_PORT}' 2>/dev/null; true"), 8);
            e
        };
        let sock = std::net::TcpStream::connect(("127.0.0.1", OVL_PORT))
            .map_err(|e| fail(&adb, format!("overlay tunnel connection: {e}")))?;
        let _ = sock.set_nodelay(true);
        // goggles that stop reading (a receiver gone) end the stream instead of
        // holding its worker in a send for good — and whoever waits on it
        let _ = sock.set_write_timeout(Some(Duration::from_secs(3)));
        let sock_handle = sock.try_clone().map_err(|e| e.to_string())?;

        // the latency estimator, shared by the sender and the feedback reader
        // (the overlay echoes a picture's sequence when it actually paints it,
        // so this is the true end-to-end PC→goggles latency). The reader ends
        // when stop() shuts the socket down.
        let rtt = Arc::new(Mutex::new(crate::latency::Rtt::new()));
        let fb_sock = sock.try_clone().map_err(|e| fail(&adb, e.to_string()))?;
        {
            let rtt = rtt.clone();
            thread::spawn(move || feedback_loop(fb_sock, &rtt));
        }

        let running = Arc::new(AtomicBool::new(true));
        let stats = Arc::new(Mutex::new(SimStats { active: true, encoder: format!("raw {SEND_W}×{SEND_H}"), ..Default::default() }));
        let (tx, rx) = mpsc::channel::<Result<(), String>>();
        let handle = {
            let (running, stats, rtt) = (running.clone(), stats.clone(), rtt.clone());
            thread::spawn(move || {
                let r = stream(hwnd, sock, &running, &stats, &rtt, &probe, &tx);
                let mut s = stats.lock().unwrap();
                if let Err(e) = r {
                    let _ = tx.send(Err(e.clone()));
                    if running.load(Ordering::Relaxed) {
                        s.error = Some(e);
                    }
                }
                s.active = false;
            })
        };
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                let _ = handle.join();
                return Err(fail(&adb, e));
            }
            Err(_) => {
                running.store(false, Ordering::Relaxed);
                let _ = sock_handle.shutdown(std::net::Shutdown::Both);
                return Err(fail(&adb, "the window gives no picture (minimized?)".into()));
            }
        }
        Ok(Self { running, stats, handle: Some(handle), sock: sock_handle, adb })
    }

    pub fn stats(&self) -> SimStats {
        self.stats.lock().unwrap().clone()
    }

    pub fn stop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        let _ = self.sock.shutdown(std::net::Shutdown::Both);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        // the FIFOs stay: the overlay mod reopens the picture FIFO as soon as a
        // stream ends, blocking until the next one opens it — a FIFO removed
        // under it left that wait on a file gone for good, and the overlay
        // never streamed again until the interface restarted
        let _ = self.adb.shell(&format!("pkill -f 'nc -L -p {OVL_PORT}' 2>/dev/null; true"), 10);
        self.adb.forward_remove(OVL_PORT);
        self.stats.lock().unwrap().active = false;
    }
}

impl Drop for Streamer {
    fn drop(&mut self) {
        if self.handle.is_some() {
            self.stop();
        }
    }
}

/// Whether a picture arriving `now` may go, the stream paced to FPS_CAP on
/// average by `due` (when the next one is due, moved on by each that goes). A
/// picture up to a quarter period early still goes: a window changing at its
/// 60 Hz screen's pace comes about every 16.7 ms, give or take, and a strict
/// 16.7 ms gap turned away one in two (~35 img/s).
fn paced(now: Instant, due: &mut Instant) -> bool {
    let gap = Duration::from_nanos(1_000_000_000 / FPS_CAP as u64);
    if now + gap / 4 < *due {
        return false;
    }
    // no credit saved up while the window was still: no burst after it
    *due = (*due).max(now.checked_sub(gap / 2).unwrap_or(now)) + gap;
    true
}

/// `bgra` (SEND_W×SEND_H, tightly packed) as I420 into `out`: the Y plane, then
/// U and V at half size each way (each the average of a 2×2 block), full-range
/// BT.601 — what the overlay mod turns back into BGRA.
fn to_i420(bgra: &[u8], out: &mut [u8]) {
    let (w, h) = (SEND_W as usize, SEND_H as usize);
    let (y, chroma) = out.split_at_mut(w * h);
    let (u, v) = chroma.split_at_mut((w / 2) * (h / 2));
    for (i, p) in bgra.chunks_exact(4).enumerate() {
        let (b, g, r) = (p[0] as i32, p[1] as i32, p[2] as i32);
        y[i] = ((77 * r + 150 * g + 29 * b + 128) >> 8) as u8;
    }
    for cy in 0..h / 2 {
        for cx in 0..w / 2 {
            let (mut r, mut g, mut b) = (0i32, 0i32, 0i32);
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let p = ((cy * 2 + dy) * w + cx * 2 + dx) * 4;
                b += bgra[p] as i32;
                g += bgra[p + 1] as i32;
                r += bgra[p + 2] as i32;
            }
            let (r, g, b) = (r / 4, g / 4, b / 4);
            let k = cy * (w / 2) + cx;
            u[k] = (((-43 * r - 85 * g + 128 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
            v[k] = (((128 * r - 107 * g - 21 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
        }
    }
}

/// `[u16le w][u16le h][u32le sequence]`; w = 0 marks a ping (no pixels).
fn header(w: u16, h: u16, seq: u32) -> [u8; 8] {
    let mut b = [0u8; 8];
    b[..2].copy_from_slice(&w.to_le_bytes());
    b[2..4].copy_from_slice(&h.to_le_bytes());
    b[4..].copy_from_slice(&seq.to_le_bytes());
    b
}

/// One I420 picture to the overlay.
fn send_picture(sock: &mut std::net::TcpStream, seq: u32, yuv: &[u8]) -> Result<(), String> {
    sock.write_all(&header(SEND_W as u16 | I420_FLAG, SEND_H as u16, seq))
        .and_then(|_| sock.write_all(yuv))
        .map_err(|_| "stream interrupted (overlay closed?)".to_string())
}

/// The latency probe's square (white or black) into an I420 picture's top left.
fn mark_i420(yuv: &mut [u8], white: bool) {
    let (w, m) = (SEND_W as usize, MARK as usize);
    let (y, chroma) = yuv.split_at_mut(w * SEND_H as usize);
    for row in y.chunks_exact_mut(w).take(m) {
        row[..m].fill(if white { 255 } else { 0 });
    }
    // U then V, each w/2 wide: grey
    let (u, v) = chroma.split_at_mut(chroma.len() / 2);
    for plane in [u, v] {
        for row in plane.chunks_exact_mut(w / 2).take(m / 2) {
            row[..m / 2].fill(128);
        }
    }
}

/// The worker: capture, scale and send until `running` drops or the stream
/// breaks. `ready` reports once the first picture is captured (or why not).
fn stream(
    hwnd: isize,
    mut sock: std::net::TcpStream,
    running: &AtomicBool,
    stats: &Mutex<SimStats>,
    rtt: &Mutex<crate::latency::Rtt>,
    probe: &DisplayProbe,
    ready: &mpsc::Sender<Result<(), String>>,
) -> Result<(), String> {
    let mut src = Source::open(hwnd)?;

    // wait for the first picture (a minimized window never sends one)
    let t0 = Instant::now();
    loop {
        if src.newest()?.is_some() {
            break;
        }
        if !running.load(Ordering::Relaxed) {
            return Ok(());
        }
        if t0.elapsed() > Duration::from_secs(3) {
            return Err("the window gives no picture (minimized?)".into());
        }
        thread::sleep(Duration::from_millis(10));
    }
    let _ = ready.send(Ok(()));

    let min_gap = Duration::from_nanos(1_000_000_000 / FPS_CAP as u64);
    let mut out = vec![0u8; (SEND_W * SEND_H) as usize * 4];
    let mut yuv = vec![0u8; (SEND_W * SEND_H) as usize * 3 / 2];
    let (mut sent, mut bytes, mut lat_sum, mut lat_n) = (0u64, 0u64, 0f64, 0u32);
    let (mut sent0, mut bytes0, mut t_stat) = (0u64, 0u64, Instant::now());
    let (mut last_send, mut due) = (Instant::now() - min_gap, Instant::now());
    let (mut seq, mut ping_seq, mut last_ping) = (0u32, 0u32, Instant::now());
    // the probe's square in the last picture sent (None: no measurement)
    let mut marked: Option<bool> = None;

    while running.load(Ordering::Relaxed) {
        // a control ping now and then (whether or not the window changes): the
        // overlay echoes it at once, measuring the feedback's own return trip.
        if last_ping.elapsed() >= Duration::from_millis(200) {
            ping_seq = ping_seq.wrapping_add(1);
            let now_us = (clock_100ns() / 10) as u64;
            if sock.write_all(&header(0, 0, ping_seq)).is_ok() {
                rtt.lock().unwrap().on_ping(ping_seq, now_us);
            }
            last_ping = Instant::now();
        }
        // the newest picture since last look (older ones are dropped on purpose)
        let Some((pic, shot)) = src.newest()? else {
            // a still window during a measurement: the last picture again as
            // its square changes colour (composed now), and once more without
            // it when the measurement is over
            if sent > 0 && last_send.elapsed() >= min_gap {
                let mark = probe.mark(0);
                if mark != marked {
                    to_i420(&out, &mut yuv);
                    if let Some(white) = mark {
                        mark_i420(&mut yuv, white);
                    }
                    marked = mark;
                    seq = seq.wrapping_add(1);
                    send_picture(&mut sock, seq, &yuv)?;
                    last_send = Instant::now();
                    sent += 1;
                    bytes += (8 + yuv.len()) as u64;
                    continue;
                }
            }
            thread::sleep(Duration::from_millis(2));
            continue;
        };
        let now = Instant::now();
        if !paced(now, &mut due) {
            // too soon: drop this one, the next changed picture carries the state
            continue;
        }
        last_send = now;

        // scaled to the overlay's size on the graphics hardware, then read back
        src.read(&pic, &mut out)?;
        to_i420(&out, &mut yuv);
        // a latency measurement to the goggles' screen: its square
        let ago = shot.map_or(0, |t| ((clock_100ns() - t).max(0) / 10) as u64);
        marked = probe.mark(ago);
        if let Some(white) = marked {
            mark_i420(&mut yuv, white);
        }

        seq = seq.wrapping_add(1);
        if let Some(shot) = shot {
            rtt.lock().unwrap().on_send(seq, (shot / 10) as u64);
        }
        send_picture(&mut sock, seq, &yuv)?;
        sent += 1;
        bytes += (8 + yuv.len()) as u64;
        if let Some(shot) = shot {
            let ms = (clock_100ns() - shot) as f64 / 10_000.0;
            if (0.0..2000.0).contains(&ms) {
                lat_sum += ms;
                lat_n += 1;
            }
        }

        if t_stat.elapsed() >= Duration::from_secs(1) {
            let dt = t_stat.elapsed().as_secs_f32();
            let e2e = rtt.lock().unwrap().ms((clock_100ns() / 10) as u64);
            let mut s = stats.lock().unwrap();
            s.fps = (sent - sent0) as f32 / dt;
            s.mbps = (bytes - bytes0) as f32 * 8.0 / dt / 1_000_000.0;
            s.latency_ms = (lat_n > 0).then(|| (lat_sum / lat_n as f64) as f32);
            s.e2e_ms = e2e;
            s.frames = sent;
            (sent0, bytes0, t_stat, lat_sum, lat_n) = (sent, bytes, Instant::now(), 0.0, 0);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_go_as_i420_the_overlay_turns_back_into_their_colours() {
        let (w, h) = (SEND_W as usize, SEND_H as usize);
        // left half white, right half pure red (BGRA)
        let mut bgra = vec![0u8; w * h * 4];
        for (i, p) in bgra.chunks_exact_mut(4).enumerate() {
            p.copy_from_slice(if i % w < w / 2 { &[255, 255, 255, 255] } else { &[0, 0, 255, 255] });
        }
        let mut yuv = vec![0u8; w * h * 3 / 2];
        to_i420(&bgra, &mut yuv);
        let (u0, v0) = (w * h, w * h + (w / 2) * (h / 2));
        // white: full luma, neutral chroma
        assert_eq!((yuv[0], yuv[u0], yuv[v0]), (255, 128, 128));
        // red: low luma, chroma towards red
        let (y, u, v) = (yuv[w - 1] as i32, yuv[u0 + w / 2 - 1] as i32, yuv[v0 + w / 2 - 1] as i32);
        assert_eq!(y, 77);
        // back to RGB the way the overlay mod does (overlay.c, pc_upscale_i420)
        let (uu, vv) = (u - 128, v - 128);
        let (r, g, b) = (y + ((359 * vv) >> 8), y - ((88 * uu + 183 * vv) >> 8), y + ((454 * uu) >> 8));
        assert!(r >= 250 && g <= 5 && b <= 5, "red came back as {r},{g},{b}");
    }

    #[test]
    fn a_window_at_60_hz_is_not_held_to_half_its_rate() {
        let t0 = Instant::now();
        let mut due = t0;
        // pictures every 16.7 ms, give or take 2 ms: every one goes
        let jitter = [0i64, 2, -2, 1, -1, 2, -2, 0, 1, -2];
        let sent = (0..600i64)
            .filter(|&i| {
                let at = i * 16_667 + jitter[i as usize % jitter.len()] * 1000;
                paced(t0 + Duration::from_micros(at.max(0) as u64), &mut due)
            })
            .count();
        assert_eq!(sent, 600);
        // pictures every 7 ms (a 144 Hz screen): held to about FPS_CAP
        let mut due = t0;
        let sent = (0..1430u64).filter(|&i| paced(t0 + Duration::from_micros(i * 7_000), &mut due)).count();
        let secs = 1430.0 * 7.0 / 1000.0;
        let rate = sent as f64 / secs;
        assert!((50.0..=FPS_CAP as f64 + 1.0).contains(&rate), "{rate} img/s");
    }

    #[test]
    fn the_probe_square_sits_in_the_top_left_and_nowhere_else() {
        let (w, h, m) = (SEND_W as usize, SEND_H as usize, MARK as usize);
        let mut yuv = vec![7u8; w * h * 3 / 2];
        mark_i420(&mut yuv, true);
        let (u0, v0) = (w * h, w * h + (w / 2) * (h / 2));
        assert_eq!((yuv[0], yuv[(m - 1) * w + m - 1]), (255, 255));
        assert_eq!((yuv[m], yuv[m * w]), (7, 7));
        assert_eq!((yuv[u0], yuv[v0 + (m / 2 - 1) * (w / 2) + m / 2 - 1]), (128, 128));
        assert_eq!((yuv[u0 + m / 2], yuv[v0 + (m / 2) * (w / 2)]), (7, 7));
        mark_i420(&mut yuv, false);
        assert_eq!(yuv[0], 0);
    }
}
