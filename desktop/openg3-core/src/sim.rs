// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenG3 contributors

//! PC mirroring — a PC window shown full screen in the goggles, up to 100 img/s
//! (the panel's top rate), with the latency of their own video. The goggles'
//! screen refreshes at the PC screen's rate, 60 or 100 Hz (see [`goggles_rate`]).
//!
//! The PC side, per OS, all on the graphics hardware: the window's pictures are
//! captured, fitted into 1920×1080 NV12 (black bars keep the window's shape)
//! and compressed to H.264 for low latency (no B-frames) —
//!   * Windows ([`win`]): Windows.Graphics.Capture, the card's video processor,
//!     its Media Foundation encoder (NVENC, AMF, Quick Sync; else Windows'
//!     software one);
//!   * macOS ([`mac`]): ScreenCaptureKit (which also fits the picture), and
//!     VideoToolbox's encoder on the Apple silicon media engine
//!     ([`crate::vtenc`]).
//!
//! What follows is the same on both: each access unit goes `[u32le size][data]` through `adb forward` and a
//! toybox nc bridge into the FIFO the goggles' `sim_receiver` reads
//! (goggles/mods/sim/receiver.c, launched by mod_control): it plays them through
//! the goggles' hardware decoder on the display plane under the interface, whose
//! wallpaper and OSD mod_theme hides meanwhile (menus stay over).

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::adb::Adb;

#[cfg(target_os = "macos")]
pub(crate) mod mac;
#[cfg(windows)]
pub(crate) mod win;
#[cfg(target_os = "macos")]
use mac as os;
#[cfg(windows)]
use win as os;

pub use os::{availability, list_windows};
pub(crate) use os::clock_100ns;

/// The FIFO sim_receiver reads (made by mod_control on the 's' command).
const SIM_PIPE: &str = "/data/local/tmp/openg3_sim_pipe";
/// The FIFO sim_receiver writes its latency feedback to (also made by
/// mod_control); the nc bridge sends it back up the same socket.
const SIM_FB: &str = "/data/local/tmp/openg3_sim_fb";
/// mod_control's command channel: it runs in the dji_services domain and
/// launches/stops sim_receiver for us ("s" start, "x" stop).
const VST_CMD: &str = "/tmp/openg3_vst_cmd";
/// The rate we send at, read by sim_receiver as it starts: it sets the
/// goggles' screen to it (60 or 100 Hz).
const SIM_RATE: &str = "/data/local/tmp/openg3_sim_rate";
/// TCP port of the tunnel (adb forward on the PC, nc on the goggles).
const SIM_PORT: u16 = 8099;
/// The picture the goggles show (their decoder is set for it).
pub(crate) const OUT_W: u32 = 1920;
pub(crate) const OUT_H: u32 = 1080;
/// H.264 rate, peak-constrained VBR: a still window costs next to nothing, a
/// busy 1080p game at 100 img/s gets up to the peak. Every byte crosses the
/// adb tunnel (measured above 80 Mbit/s), so the rate stays well under it, but
/// high enough that the goggles' picture keeps the PC's detail: at 12/20
/// Mbit/s a busy 1080p window at 100 img/s came out visibly softer than on
/// the PC's screen. (CBR would pad every picture to the full rate, even on a
/// still desktop.)
pub(crate) const MEAN_BITRATE: u32 = 30_000_000;
pub(crate) const PEAK_BITRATE: u32 = 50_000_000;
/// The goggles' rate for a PC screen refreshing `hz` times a second (0:
/// unknown): 60 or 100, the two their screen is set to. A window's pictures
/// come at most at its screen's rate; shown on a screen of another rate, they
/// would not each stay up the same time (60 img/s on 100 Hz: 2, 2, then 1
/// refresh), and whatever moves would double — it looks like ghosting.
fn goggles_rate(hz: u32) -> u32 {
    if hz == 0 || hz >= 90 { 100 } else { 60 }
}

/// A top-level window the user can pick.
#[derive(Clone)]
pub struct SimWindow {
    /// the window's id: its HWND on Windows, its CGWindowID on macOS
    pub hwnd: isize,
    pub title: String,
}

#[derive(Default, Clone)]
pub struct SimStats {
    pub fps: f32,
    /// the stream's rate, Mbit/s
    pub mbps: f32,
    /// PC-side latency, averaged over the last second: from the moment the OS
    /// composed the window's picture to its last byte handed to the tunnel
    /// (None while the window does not change)
    pub latency_ms: Option<f32>,
    /// End-to-end latency to the goggles, averaged over the last second: from
    /// the OS composing the picture to the goggles handing it to their hardware
    /// decoder — the PC-side latency plus the adb tunnel and the goggles' FIFO
    /// read, measured by the receiver's feedback. `None` until the feedback is
    /// flowing. The hardware's own decode and display (about one or two
    /// pictures) come after and are not in this figure.
    pub e2e_ms: Option<f32>,
    pub frames: u64,
    pub active: bool,
    pub error: Option<String>,
    /// the encoder in use
    pub encoder: String,
    /// the goggles' screen rate, Hz (PC Mirroring sets it; 0: left as it is)
    pub goggles_hz: u32,
    /// encoders tried first that would not open, and why
    pub skipped: String,
}

/// The NAL units' types of an Annex B access unit.
pub(crate) fn nal_types(au: &[u8]) -> Vec<(u8, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 3 < au.len() {
        if au[i] == 0 && au[i + 1] == 0 && au[i + 2] == 1 {
            out.push((au[i + 3] & 0x1f, if i > 0 && au[i - 1] == 0 { i - 1 } else { i }));
            i += 3;
        } else {
            i += 1;
        }
    }
    out
}

/// Every IDR with its SPS/PPS: the goggles start (and recover) only from
/// there; encoders do not all repeat them.
pub(crate) struct Headers(pub(crate) Vec<u8>);

impl Headers {
    pub(crate) fn complete(&mut self, au: Vec<u8>) -> Vec<u8> {
        let nals = nal_types(&au);
        let has = |t: u8| nals.iter().any(|n| n.0 == t);
        if has(7) && has(8) {
            // keep this SPS..PPS run for the next IDRs
            let start = nals.iter().find(|n| n.0 == 7).map(|n| n.1).unwrap_or(0);
            let end = nals.iter().find(|n| n.1 > start && n.0 != 7 && n.0 != 8).map(|n| n.1).unwrap_or(au.len());
            self.0 = au[start..end].to_vec();
            return au;
        }
        if has(5) && !self.0.is_empty() {
            let mut v = self.0.clone();
            v.extend_from_slice(&au);
            return v;
        }
        au
    }
}

// ── the streamer ───────────────────────────────────────────────────────────

pub struct Streamer {
    running: Arc<AtomicBool>,
    stats: Arc<Mutex<SimStats>>,
    handle: Option<JoinHandle<()>>,
    /// a clone of the stream's socket, to unblock the worker on stop
    sock: std::net::TcpStream,
    adb: Arc<Adb>,
}

impl Streamer {
    /// Have the goggles start sim_receiver, open the tunnel, and stream
    /// `hwnd` at the goggles' rate for its screen (60 or 100 img/s).
    pub fn start(adb: Arc<Adb>, hwnd: isize, probe: Arc<crate::latency::DisplayProbe>) -> Result<Self, String> {
        let fps = goggles_rate(os::screen_hz(hwnd));
        // the goggles must be permissive: the command channel lives in /tmp
        // (dji_services' tmpfs), the nc bridge binds a port and feeds a
        // cross-domain FIFO — all refused to the adb shell under enforcing.
        crate::provision::ensure_permissive(&adb, &|_| {})?;
        // 1. the goggles (mod_control, dji_services) launch sim_receiver on the
        //    FIFO; it sets their screen to our rate
        adb.shell(&format!("echo {fps} > {SIM_RATE}; echo s > {VST_CMD}"), 10)?;
        let mut ready = false;
        for _ in 0..30 {
            if adb.shell(&format!("[ -p {SIM_PIPE} ] && echo P"), 8).unwrap_or_default().contains('P') {
                ready = true;
                break;
            }
            thread::sleep(Duration::from_millis(400));
        }
        if !ready {
            let _ = adb.shell(&format!("echo x > {VST_CMD}"), 10);
            return Err("the goggles did not start the receiver — are the mods running?".into());
        }
        // 2. transport: a goggles-side nc bridge pours the socket into the
        //    FIFO (the shell's stdin truncates a long stream); adb forward
        //    tunnels the PC to it. A stale bridge is killed in its own command:
        //    `pkill -f 'nc -L -p P'` would match the launching shell too.
        adb.forward(SIM_PORT, SIM_PORT)?;
        let _ = adb.shell(&format!("pkill -f 'nc -L -p {SIM_PORT}' 2>/dev/null; true"), 8);
        // the bridge is two-way: the socket's incoming bytes go to the stream
        // FIFO, and the receiver's feedback FIFO goes back up the socket. The
        // VIDEO cat must be the FOREGROUND command so it keeps the socket as its
        // stdin: a backgrounded command gets its stdin from /dev/null (POSIX
        // async list), so `cat > PIPE &` would read nothing, close the pipe at
        // once, and the receiver would see 0 pictures. The feedback cat only
        // writes (stdout stays the socket when backgrounded), so it is the one
        // put in the background.
        adb.shell(
            &format!("trap '' HUP; setsid toybox nc -L -p {SIM_PORT} sh -c 'cat {SIM_FB} & cat > {SIM_PIPE}' </dev/null >/dev/null 2>&1 &"),
            10,
        )?;
        thread::sleep(Duration::from_millis(900));
        let fail = |adb: &Adb, e: String| {
            adb.forward_remove(SIM_PORT);
            let _ = adb.shell(&format!("echo x > {VST_CMD}"), 10);
            e
        };
        let sock = std::net::TcpStream::connect(("127.0.0.1", SIM_PORT))
            .map_err(|e| fail(&adb, format!("mirroring tunnel connection: {e}")))?;
        let _ = sock.set_nodelay(true);
        // goggles that stop reading (a receiver gone) end the stream instead of
        // holding its worker in a send for good — and whoever waits on it
        let _ = sock.set_write_timeout(Some(Duration::from_secs(3)));
        let sock_handle = sock.try_clone().map_err(|e| e.to_string())?;

        // the latency estimator, shared by the sender (tags pictures and pings)
        // and the feedback reader (times the echoes). It ends when the socket is
        // shut down on stop(), which unblocks its read.
        let rtt = Arc::new(Mutex::new(crate::latency::Rtt::new()));
        let fb_sock = sock.try_clone().map_err(|e| fail(&adb, e.to_string()))?;
        {
            let rtt = rtt.clone();
            thread::spawn(move || feedback_loop(fb_sock, &rtt));
        }

        // 3. capture + encoder, on a thread of their own (COM or
        //    ScreenCaptureKit, the graphics hardware)
        let running = Arc::new(AtomicBool::new(true));
        let stats = Arc::new(Mutex::new(SimStats { active: true, goggles_hz: fps, ..Default::default() }));
        let (tx, rx) = mpsc::channel::<Result<String, String>>();
        let handle = {
            let (running, stats) = (running.clone(), stats.clone());
            thread::spawn(move || {
                let link = Link::new(sock, stats.clone(), rtt);
                let r = unsafe { os::stream(hwnd, fps, link, &running, &stats, &probe, &tx) };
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
            Ok(Ok(name)) => stats.lock().unwrap().encoder = name,
            Ok(Err(e)) => {
                let _ = handle.join();
                return Err(fail(&adb, e));
            }
            Err(_) => {
                running.store(false, Ordering::Relaxed);
                let _ = sock_handle.shutdown(std::net::Shutdown::Both);
                return Err(fail(&adb, "the graphics card is not responding".into()));
            }
        }
        Ok(Self { running, stats, handle: Some(handle), sock: sock_handle, adb })
    }

    pub fn stats(&self) -> SimStats {
        self.stats.lock().unwrap().clone()
    }

    pub fn stop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        // unblock the worker if it waits on the socket (backpressure)
        let _ = self.sock.shutdown(std::net::Shutdown::Both);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        // sim_receiver ends on the closed stream; 'x' makes sure, and drops the FIFO
        let _ = self.adb.shell(&format!("echo x > {VST_CMD}"), 10);
        let _ = self.adb.shell(&format!("pkill -f 'nc -L -p {SIM_PORT}' 2>/dev/null; true"), 10);
        self.adb.forward_remove(SIM_PORT);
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

/// Reads the goggles' latency feedback (`[u8 kind][u32le seq]` records) off the
/// socket and feeds the estimator until the stream closes. Shared with the
/// overlay streamer, whose feedback records are the same shape.
pub(crate) fn feedback_loop(mut sock: std::net::TcpStream, rtt: &Mutex<crate::latency::Rtt>) {
    use std::io::Read;
    let mut rec = [0u8; crate::latency::FB_LEN];
    while sock.read_exact(&mut rec).is_ok() {
        let now_us = (clock_100ns() / 10) as u64;
        let seq = u32::from_le_bytes([rec[1], rec[2], rec[3], rec[4]]);
        let mut r = rtt.lock().unwrap();
        match rec[0] {
            crate::latency::FB_PONG => r.on_pong(seq, now_us),
            crate::latency::FB_DISPLAYED => r.on_display(seq, now_us),
            _ => {}
        }
    }
}

/// The stream's sending end, the same on every OS: access units and pings go
/// out (`[u32le size][u32le sequence][access unit]`, a ping being size 0), and
/// the figures of [`SimStats`] are kept.
pub(crate) struct Link {
    sock: std::net::TcpStream,
    stats: Arc<Mutex<SimStats>>,
    rtt: Arc<Mutex<crate::latency::Rtt>>,
    /// picture and ping sequence counters, and when the last ping went out
    seq: u32,
    ping_seq: u32,
    last_ping: Instant,
    /// pictures and bytes sent, the PC-side latencies summed since the last
    /// figures, and the counts at those figures
    sent: u64,
    bytes: u64,
    lat_sum: f64,
    lat_n: u32,
    sent0: u64,
    bytes0: u64,
    t_stat: Instant,
}

impl Link {
    pub(crate) fn new(sock: std::net::TcpStream, stats: Arc<Mutex<SimStats>>, rtt: Arc<Mutex<crate::latency::Rtt>>) -> Self {
        let now = Instant::now();
        Self { sock, stats, rtt, seq: 0, ping_seq: 0, last_ping: now, sent: 0, bytes: 0, lat_sum: 0.0, lat_n: 0, sent0: 0, bytes0: 0, t_stat: now }
    }

    /// One access unit to the goggles. `shot`: when the OS composed the
    /// picture it came from ([`clock_100ns`]), if known — the PC-side age now,
    /// and the start of the end-to-end measurement the goggles' feedback
    /// completes.
    pub(crate) fn send(&mut self, au: &[u8], shot: Option<i64>) -> Result<(), String> {
        if let Some(shot) = shot {
            let ms = (clock_100ns() - shot) as f64 / 10_000.0;
            if (0.0..2000.0).contains(&ms) {
                self.lat_sum += ms;
                self.lat_n += 1;
            }
        }
        self.seq = self.seq.wrapping_add(1);
        if let Some(shot) = shot {
            self.rtt.lock().unwrap().on_send(self.seq, (shot / 10) as u64);
        }
        let sock = &mut self.sock;
        sock.write_all(&(au.len() as u32).to_le_bytes())
            .and_then(|_| sock.write_all(&self.seq.to_le_bytes()))
            .and_then(|_| sock.write_all(au))
            .map_err(|_| "stream interrupted (receiver closed?)".to_string())?;
        self.sent += 1;
        self.bytes += 8 + au.len() as u64;
        Ok(())
    }

    /// Called on every turn of the worker: a control ping now and then (the
    /// receiver echoes it at once, which measures the trip the feedback itself
    /// takes back: half of it is taken off the end-to-end latency), and the
    /// figures once a second.
    pub(crate) fn tick(&mut self) {
        if self.last_ping.elapsed() >= Duration::from_millis(200) {
            self.ping_seq = self.ping_seq.wrapping_add(1);
            let now_us = (clock_100ns() / 10) as u64;
            let sock = &mut self.sock;
            if sock.write_all(&0u32.to_le_bytes()).and_then(|_| sock.write_all(&self.ping_seq.to_le_bytes())).is_ok() {
                self.rtt.lock().unwrap().on_ping(self.ping_seq, now_us);
            }
            self.last_ping = Instant::now();
        }
        if self.t_stat.elapsed() >= Duration::from_secs(1) {
            let dt = self.t_stat.elapsed().as_secs_f32();
            let e2e = self.rtt.lock().unwrap().ms((clock_100ns() / 10) as u64);
            let mut s = self.stats.lock().unwrap();
            s.fps = (self.sent - self.sent0) as f32 / dt;
            s.mbps = (self.bytes - self.bytes0) as f32 * 8.0 / dt / 1_000_000.0;
            s.latency_ms = (self.lat_n > 0).then(|| (self.lat_sum / self.lat_n as f64) as f32);
            s.e2e_ms = e2e;
            s.frames = self.sent;
            (self.sent0, self.bytes0, self.t_stat, self.lat_sum, self.lat_n) = (self.sent, self.bytes, Instant::now(), 0.0, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_goggles_refresh_at_the_pc_screens_rate() {
        assert_eq!(goggles_rate(60), 60);
        assert_eq!(goggles_rate(59), 60);
        assert_eq!(goggles_rate(75), 60);
        assert_eq!(goggles_rate(100), 100);
        assert_eq!(goggles_rate(144), 100);
        assert_eq!(goggles_rate(240), 100);
        // unknown: their top rate, as before
        assert_eq!(goggles_rate(0), 100);
    }
}
