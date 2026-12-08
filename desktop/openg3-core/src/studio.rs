// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenG3 contributors

//! Studio output, for OBS / vMix...: the drone's own video, exactly as the
//! goggles receive it (no re-encoding: the drone's codec, H.264 or H.265,
//! quality and bitrate, over 60 Mbit/s once the drone is armed), and, as a
//! layer of its own, only the OSD items picked in the Studio menu. Runs only
//! while it is switched on.
//!
//! * video, tcp://127.0.0.1:9100 (OBS: Media Source, mpegts): the drone's
//!   stream is relayed as it is; a player that connects starts on the next full
//!   picture (a resync, or the drone (re)connecting). The optional decode
//!   feature adds instant lossless join for H.264 (a start picture synthesized
//!   from the decoded frame, `h264::start_picture`);
//! * OSD, http://127.0.0.1:9101 (OBS: Browser, 1920x1080, over the video):
//!   mod_theme copies the picked zones of the interface, with their
//!   transparency, whenever they change; the page gets each change as a
//!   server-sent event and shows it where the goggles do, in their colours or
//!   in one picked here, with the figures of the drone's video if picked
//!   (`STATS_NAME`).

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::adb::Adb;
use crate::capture::{Msg, OsdPatch, Relay};
use crate::h264::{codec_of, is_key, Codec};

/// One OSD item: its zone of the interface (x, y, w, h).
pub struct Item {
    pub name: &'static str,
    pub zone: [u16; 4],
}

/// DJI's OSD layout on the Goggles 3 (firmware 01.00.1600), bottom row first.
/// Zones are generous: a value can grow ("H 120m").
pub const ITEMS: &[Item] = &[
    Item { name: "Speed", zone: [462, 930, 150, 42] },
    Item { name: "Distance", zone: [428, 972, 180, 52] },
    Item { name: "Vertical speed", zone: [268, 930, 150, 42] },
    Item { name: "Height", zone: [232, 972, 180, 52] },
    Item { name: "Flight mode", zone: [118, 928, 104, 94] },
    Item { name: "Drone battery & flight time", zone: [1152, 966, 232, 56] },
    Item { name: "Radio signal", zone: [1384, 960, 80, 62] },
    Item { name: "Radio bitrate", zone: [1464, 956, 70, 66] },
    Item { name: "GPS", zone: [1534, 962, 72, 60] },
    Item { name: "Goggles battery", zone: [1620, 966, 168, 56] },
    Item { name: "Viewfinder", zone: [930, 510, 60, 60] },
    Item { name: "Messages", zone: [1296, 700, 504, 226] },
];

/// Studio video output: the drone's native stream, for OBS (`Media Source`,
/// mpegts).
pub const VIDEO_PORT: u16 = crate::ts::DEFAULT_PORT;
/// Studio OSD layer: a transparent HTML page over the video, for OBS
/// (`Browser Source`).
pub const OSD_PORT: u16 = 9101;

/// The drone's transmission figures (size, pictures per second, bitrate) — an
/// item of OpenG3's own, not a zone of the interface.
pub const STATS_NAME: &str = "Transmission stats";
/// Where the figures are shown, interface pixels (top left: the goggles draw
/// nothing there), and their size.
pub const STATS_AT: (f32, f32) = (48.0, 36.0);
pub const STATS_PX: f32 = 30.0;

/// `"RRGGBB"` -> `[r, g, b]`.
pub fn parse_rgb(hex: &str) -> Option<[u8; 3]> {
    let v = |i: usize| hex.get(i..i + 2).and_then(|h| u8::from_str_radix(h, 16).ok());
    Some([v(0)?, v(2)?, v(4)?])
}

/// What the user picks for the studio, persisted in the OpenG3 data dir as
/// `studio_osd.txt`: one item name per line, plus `color RRGGBB` for a recolour.
pub struct Settings {
    pub items: Vec<bool>,
    pub stats: bool,
    pub color: Option<[u8; 3]>,
}

/// What the running output applies: the picked zones (x, y, w, h), the figures
/// or not, and the colour.
#[derive(Clone, PartialEq, Debug)]
pub struct Look {
    pub zones: Vec<[u16; 4]>,
    pub stats: bool,
    pub color: Option<[u8; 3]>,
}

impl Settings {
    fn file() -> PathBuf {
        crate::data_dir().join("studio_osd.txt")
    }

    pub fn load() -> Self {
        Self::parse(&std::fs::read_to_string(Self::file()).unwrap_or_else(|_| "Speed".into()))
    }

    fn parse(t: &str) -> Self {
        Settings {
            items: ITEMS.iter().map(|i| t.lines().any(|l| l.trim() == i.name)).collect(),
            stats: t.lines().any(|l| l.trim() == STATS_NAME),
            color: t.lines().find_map(|l| l.trim().strip_prefix("color ")).and_then(parse_rgb),
        }
    }

    fn text(&self) -> String {
        let mut t: String = ITEMS
            .iter()
            .zip(&self.items)
            .filter(|(_, s)| **s)
            .map(|(i, _)| format!("{}\n", i.name))
            .collect();
        if self.stats {
            t.push_str(STATS_NAME);
            t.push('\n');
        }
        if let Some([r, g, b]) = self.color {
            t.push_str(&format!("color {r:02X}{g:02X}{b:02X}\n"));
        }
        t
    }

    pub fn save(&self) {
        if let Some(dir) = Self::file().parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(Self::file(), self.text());
    }

    pub fn look(&self) -> Look {
        Look {
            zones: ITEMS.iter().zip(&self.items).filter(|(_, s)| **s).map(|(i, _)| i.zone).collect(),
            stats: self.stats,
            color: self.color,
        }
    }
}

/// What the Studio menu shows.
#[derive(Clone, Default)]
pub struct Stats {
    /// pictures of the drone per second, and its bitrate (what OBS gets)
    pub fps: f32,
    pub mbps: f32,
    pub size: Option<(usize, usize)>,
    pub codec: Option<Codec>,
    /// players receiving the video, and players waiting for a start picture
    pub players: usize,
    pub waiting: usize,
    /// None: no picture yet; Some(false): started in the middle of the stream
    /// or frames lost (grey or smeared areas until a new start)
    pub clean: Option<bool>,
    /// how far the drone's video is behind the goggles when it reaches this
    /// PC, ms (None: not measured)
    pub latency_ms: Option<f32>,
    pub status: String,
}

/// Per-second figures of the drone's stream.
struct Rate {
    since: Instant,
    frames: u32,
    bytes: u64,
    fps: f32,
    mbps: f32,
}

/// The OSD layer: the latest pixels of each picked zone, with a version that
/// changes with them (the page is sent a zone again when it does), and the
/// figures of the drone's video with when they were measured.
struct Layer {
    look: Look,
    zones: Vec<(OsdPatch, u32)>,
    version: u32,
    stats: Option<(String, Instant)>,
}

impl Layer {
    /// The figures to show: none when not picked, or after 2.5 s without the
    /// drone's video.
    fn stats_line(&self) -> &str {
        match &self.stats {
            Some((t, at)) if self.look.stats && at.elapsed() < Duration::from_millis(2500) => t,
            _ => "",
        }
    }
}

/// The layer and the signal its pages wait on.
type Shared = (Mutex<Layer>, Condvar);

/// The running output (dropping it stops it and frees both ports).
pub struct Output {
    video: Arc<Mutex<crate::ts::Server>>,
    /// to the joiner thread that starts new players: each frame and its number
    joiner: mpsc::SyncSender<(u64, Arc<Vec<u8>>)>,
    layer: Arc<Shared>,
    closed: Arc<AtomicBool>,
    rate: Mutex<Rate>,
    clean: Mutex<Option<bool>>,
    size: Mutex<Option<(usize, usize)>>,
    /// the drone's codec, from its parameter sets
    codec: Mutex<Option<Codec>>,
    /// H.265: the pictures renumbered for standard decoders (h264::PocRenumber)
    renumber: Mutex<crate::h264::PocRenumber>,
    /// how far the drone's video is behind the goggles when it reaches this
    /// PC, as measured by whoever feeds the output (None: not measured)
    latency_ms: Mutex<Option<f32>>,
    status: Mutex<String>,
    /// frames of the drone's stream received
    pub frames: AtomicU32,
    /// what keeps OpenG3 from decoding the drone's video (no OBS window, no
    /// start picture), None while it decodes
    #[cfg(all(feature = "mirror", any(windows, target_os = "macos")))]
    decoding: Arc<Mutex<Option<String>>>,
    /// the window OBS captures
    #[cfg(all(feature = "mirror", any(windows, target_os = "macos")))]
    window: Window,
}

/// The window OBS captures ("Window Capture"): the drone's video decoded here
/// (with no player delay: OBS's own decoder holds about 21 frames back, 0.7 s
/// at 30 img/s) and the picked OSD items.
#[cfg(all(feature = "mirror", any(windows, target_os = "macos")))]
#[derive(Clone, Default)]
struct Window {
    on: Arc<AtomicBool>,
    /// newest picture, until the window takes it
    screen: Arc<Mutex<Option<eframe::egui::ColorImage>>>,
    /// the window's context, repainted when a picture is ready
    ctx: Arc<Mutex<Option<eframe::egui::Context>>>,
    /// pictures handed to the window (capture log)
    shown: Arc<AtomicU32>,
}

impl Output {
    pub fn start(look: Look) -> Result<Self, String> {
        let video = Arc::new(Mutex::new(crate::ts::Server::start(VIDEO_PORT)?));
        // two seconds of the drone's frames at 60 img/s
        let (joiner, rx) = mpsc::sync_channel(120);
        #[cfg(all(feature = "mirror", any(windows, target_os = "macos")))]
        let (window, decoding) = (Window::default(), Arc::new(Mutex::new(None)));
        {
            let video = video.clone();
            #[cfg(all(feature = "mirror", any(windows, target_os = "macos")))]
            {
                let (window, decoding) = (window.clone(), decoding.clone());
                std::thread::spawn(move || join_players(rx, video, window, decoding));
            }
            #[cfg(not(all(feature = "mirror", any(windows, target_os = "macos"))))]
            std::thread::spawn(move || join_players(rx, video));
        }
        let layer = Arc::new((Mutex::new(Layer { look, zones: Vec::new(), version: 0, stats: None }), Condvar::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let l = TcpListener::bind(("127.0.0.1", OSD_PORT)).map_err(|e| format!("OSD layer 127.0.0.1:{OSD_PORT}: {e}"))?;
        l.set_nonblocking(true).map_err(|e| e.to_string())?;
        {
            let (layer, closed) = (layer.clone(), closed.clone());
            std::thread::spawn(move || {
                while !closed.load(Ordering::Relaxed) {
                    match l.accept() {
                        Ok((c, _)) => {
                            let (layer, closed) = (layer.clone(), closed.clone());
                            std::thread::spawn(move || serve(c, &layer, &closed));
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(50)),
                    }
                }
            });
        }
        Ok(Self {
            video,
            joiner,
            layer,
            closed,
            rate: Mutex::new(Rate { since: Instant::now(), frames: 0, bytes: 0, fps: 0.0, mbps: 0.0 }),
            clean: Mutex::new(None),
            size: Mutex::new(None),
            codec: Mutex::new(None),
            renumber: Mutex::new(Default::default()),
            latency_ms: Mutex::new(None),
            status: Mutex::new("waiting for the drone's video…".into()),
            frames: AtomicU32::new(0),
            #[cfg(all(feature = "mirror", any(windows, target_os = "macos")))]
            decoding,
            #[cfg(all(feature = "mirror", any(windows, target_os = "macos")))]
            window,
        })
    }

    /// The OBS window is open (pictures wanted, `ctx` repainted when one is
    /// ready) or closed (`None`).
    #[cfg(all(feature = "mirror", any(windows, target_os = "macos")))]
    pub fn set_window(&self, ctx: Option<&eframe::egui::Context>) {
        self.window.on.store(ctx.is_some(), Ordering::Relaxed);
        *self.window.ctx.lock().unwrap() = ctx.cloned();
        if ctx.is_none() {
            *self.window.screen.lock().unwrap() = None;
        }
    }

    /// The newest picture of the drone's for the OBS window.
    #[cfg(all(feature = "mirror", any(windows, target_os = "macos")))]
    pub fn take_screen(&self) -> Option<eframe::egui::ColorImage> {
        self.window.screen.lock().unwrap().take()
    }

    /// The OSD zones the OBS window lacks, given the ones it has (see `news`),
    /// the colour to paint them in, and the figures to show ("" for none).
    #[cfg(all(feature = "mirror", any(windows, target_os = "macos")))]
    // the OSD zones to (re)draw, the zones gone, the colour, and the stats line
    #[allow(clippy::type_complexity)]
    pub fn osd_news(&self, sent: &mut Vec<(u16, u16, u32)>) -> (Vec<OsdPatch>, Vec<(u16, u16)>, Option<[u8; 3]>, String) {
        let l = self.layer.0.lock().unwrap();
        let (new, gone) = news(&l, sent);
        (new, gone, l.look.color, l.stats_line().to_string())
    }

    /// The stream's parameter sets: its codec (the players follow it) and
    /// picture size.
    pub fn params(&self, data: &[u8]) {
        if let Some(c) = codec_of(data) {
            let changed = self.codec.lock().unwrap().replace(c) != Some(c);
            if changed {
                self.video.lock().unwrap().set_codec(c);
            }
        }
        if let Some(s) = crate::h264::sps_size(data) {
            *self.size.lock().unwrap() = Some(s);
        }
        self.renumber.lock().unwrap().learn(data);
    }

    /// One frame of the drone's stream, passed on as is — H.265 with its
    /// pictures renumbered, so that standard decoders (OBS's, the OBS window's)
    /// find the reference each one names (see `h264::PocRenumber`); `gap`:
    /// frames may be missing before it (a new relay connection, frames dropped
    /// by the capture).
    pub fn video(&self, data: Vec<u8>, t_us: u64, gap: bool) {
        self.frames.fetch_add(1, Ordering::Relaxed);
        self.params(&data);
        let codec = *self.codec.lock().unwrap();
        let data = match codec {
            Some(Codec::H265) => self.renumber.lock().unwrap().fix(&data).unwrap_or(data),
            _ => data,
        };
        let key = codec.is_some_and(|c| is_key(&data, c));
        {
            let mut c = self.clean.lock().unwrap();
            if key {
                *c = Some(true);
            } else if gap || c.is_none() {
                *c = Some(false);
            }
        }
        {
            let mut r = self.rate.lock().unwrap();
            r.frames += 1;
            r.bytes += data.len() as u64;
            let dt = r.since.elapsed().as_secs_f32();
            if dt >= 1.0 {
                r.fps = r.frames as f32 / dt;
                r.mbps = r.bytes as f32 * 8.0 / dt / 1e6;
                r.since = Instant::now();
                r.frames = 0;
                r.bytes = 0;
                *self.status.lock().unwrap() = "live".into();
                self.show_figures(r.fps, r.mbps);
            }
        }
        let data = Arc::new(data);
        let n = self.video.lock().unwrap().send(data.clone(), t_us * 9 / 100);
        // a joiner that falls behind loses frames: it sees the gap in the numbers
        let _ = self.joiner.try_send((n, data));
    }

    /// The drone's video latency to this PC (goggles' reception -> here), for
    /// the figures; updated about once a second by whoever measures it.
    pub fn set_latency(&self, ms: Option<f32>) {
        *self.latency_ms.lock().unwrap() = ms;
    }

    /// Running counters for the capture log: the drone's frames received, and
    /// the pictures handed to the OBS window (with why it does not decode, if so).
    pub fn diag(&self) -> String {
        let n = self.frames.load(Ordering::Relaxed);
        #[cfg(all(feature = "mirror", any(windows, target_os = "macos")))]
        let extra = {
            let why = self.decoding.lock().unwrap().clone().map(|e| format!(" ({e})")).unwrap_or_default();
            format!(" obs_pics={}{why}", self.window.shown.load(Ordering::Relaxed))
        };
        #[cfg(not(all(feature = "mirror", any(windows, target_os = "macos"))))]
        let extra = String::new();
        format!("studio_in={n}{extra}")
    }

    /// The figures of the drone's video for the studio, once a second, when
    /// picked.
    fn show_figures(&self, fps: f32, mbps: f32) {
        let (m, changed) = &*self.layer;
        let mut l = m.lock().unwrap();
        if !l.look.stats {
            return;
        }
        let size = self.size.lock().unwrap().map(|(w, h)| format!("{w}x{h} · ")).unwrap_or_default();
        let codec = self.codec.lock().unwrap().map(|c| format!("{} · ", c.name())).unwrap_or_default();
        let lat = self.latency_ms.lock().unwrap().map(|ms| format!(" · {ms:.0} ms")).unwrap_or_default();
        let line = format!("{codec}{size}{fps:.0} img/s · {mbps:.1} Mbit/s{lat}");
        let new = l.stats.as_ref().is_none_or(|(t, _)| *t != line);
        l.stats = Some((line, Instant::now()));
        if new {
            changed.notify_all();
        }
    }

    pub fn osd(&self, p: OsdPatch) {
        let (m, changed) = &*self.layer;
        let mut l = m.lock().unwrap();
        // not picked, or the same pixels (the goggles send every zone again
        // every 2 s), or covered on the goggles: the zone keeps its last
        // pixels until the item shows again
        if !l.look.zones.iter().any(|q| q[0] == p.x && q[1] == p.y) || l.zones.iter().any(|(q, _)| *q == p) || covered(&p) {
            return;
        }
        l.version = l.version.wrapping_add(1);
        let v = l.version;
        match l.zones.iter_mut().find(|(q, _)| q.x == p.x && q.y == p.y) {
            Some(z) => *z = (p, v),
            None => l.zones.push((p, v)),
        }
        changed.notify_all();
    }

    pub fn set_look(&self, look: Look) {
        let (m, changed) = &*self.layer;
        let mut l = m.lock().unwrap();
        l.zones.retain(|(p, _)| look.zones.iter().any(|q| q[0] == p.x && q[1] == p.y));
        // a new colour: every zone is sent again
        if look.color != l.look.color {
            l.version = l.version.wrapping_add(1);
            let v = l.version;
            for z in l.zones.iter_mut() {
                z.1 = v;
            }
        }
        l.look = look;
        changed.notify_all();
    }

    pub fn set_status(&self, msg: &str) {
        *self.status.lock().unwrap() = msg.into();
    }

    pub fn stats(&self) -> Stats {
        let (fps, mbps) = {
            let r = self.rate.lock().unwrap();
            // no frame for 2 s: the last figures are stale
            if r.since.elapsed() > Duration::from_secs(2) {
                (0.0, 0.0)
            } else {
                (r.fps, r.mbps)
            }
        };
        let latency_ms = if fps > 0.0 { *self.latency_ms.lock().unwrap() } else { None };
        let (players, waiting) = {
            let v = self.video.lock().unwrap();
            (v.playing(), v.waiting())
        };
        let status = self.status.lock().unwrap().clone();
        #[cfg(all(feature = "mirror", any(windows, target_os = "macos")))]
        let status = self.decoding.lock().unwrap().clone().unwrap_or(status);
        Stats {
            fps,
            mbps,
            size: *self.size.lock().unwrap(),
            codec: *self.codec.lock().unwrap(),
            players,
            waiting,
            clean: *self.clean.lock().unwrap(),
            latency_ms,
            status,
        }
    }
}

/// The stream's latest parameter sets, by kind (H.264: SPS, PPS; H.265: VPS,
/// SPS, PPS), each from its header byte on.
#[derive(Default)]
struct ParamSets([Vec<u8>; 3]);

impl ParamSets {
    fn keep(&mut self, au: &[u8], codec: Codec) {
        for nal in crate::h264::nals(au) {
            let k = match codec {
                Codec::H264 => match nal[0] & 0x1f {
                    7 => 1,
                    8 => 2,
                    _ => continue,
                },
                Codec::H265 => match nal[0] >> 1 {
                    32 => 0,
                    33 => 1,
                    34 => 2,
                    _ => continue,
                },
            };
            self.0[k] = nal.to_vec();
        }
    }

    /// All of them, Annex B.
    fn annex_b(&self) -> Vec<u8> {
        self.0.iter().filter(|n| !n.is_empty()).flat_map(|n| [&[0, 0, 0, 1][..], n].concat()).collect()
    }
}

/// Starts new players on a full picture of the drone's when one comes: the
/// stream's parameter sets plus that picture, as it is, numbered like the
/// frame; the player then warms up (`ts::Server::warm`) and joins the others.
/// Without a full picture a player waits (gradual-intra-refresh H.264 carries
/// none until a resync). The optional decode feature synthesizes a lossless
/// start picture so an H.264 player can join at any time. Ends with the output.
#[cfg(not(all(feature = "mirror", any(windows, target_os = "macos"))))]
fn join_players(rx: mpsc::Receiver<(u64, Arc<Vec<u8>>)>, video: Arc<Mutex<crate::ts::Server>>) {
    let mut codec: Option<Codec> = None;
    let mut ps = ParamSets::default();
    for (n, au) in rx {
        if let Some(c) = codec_of(&au).filter(|c| codec != Some(*c)) {
            codec = Some(c);
            ps = ParamSets::default();
        }
        // nothing to do before the stream's first parameter sets
        let Some(c) = codec else { continue };
        ps.keep(&au, c);
        let wanted = video.lock().unwrap().wants_start(n);
        // a full picture of the drone's: players start on it as it is
        let start = (is_key(&au, c) && wanted).then(|| (n, [ps.annex_b(), au.to_vec()].concat()));
        let mut v = video.lock().unwrap();
        if let Some((m, s)) = &start {
            v.join(s, *m);
        }
        v.warm(n, start.as_ref().filter(|(m, _)| *m == n).map(|(_, s)| s.as_slice()));
    }
}

/// Keeps the drone's picture decoded while the output runs (on the graphics
/// card, else the processor), so that a player connecting at any time starts at
/// once: on a full picture of the drone's when one comes, else (H.264) on the
/// current picture (`h264::start_picture`: lossless); it gets a few more during
/// its first seconds (`ts::Server::warm`), then the drone's frames as they are.
/// Also the OBS window. Ends with the output.
#[cfg(all(feature = "mirror", any(windows, target_os = "macos")))]
fn join_players(
    rx: mpsc::Receiver<(u64, Arc<Vec<u8>>)>,
    video: Arc<Mutex<crate::ts::Server>>,
    window: Window,
    decoding: Arc<Mutex<Option<String>>>,
) {
    use std::collections::VecDeque;
    // below the pilot's LiveView: it never takes the processor from it
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    #[cfg(target_os = "macos")]
    unsafe {
        extern "C" {
            fn pthread_set_qos_class_self_np(qos: u32, relative_priority: i32) -> i32;
        }
        // QOS_CLASS_UTILITY: below the LiveView's default class
        let _ = pthread_set_qos_class_self_np(0x11, 0);
    }
    let mut codec: Option<Codec> = None;
    let mut dec: Option<crate::video::Decoder> = None;
    let mut ps = ParamSets::default();
    // frames whose picture can start a player, by number: all of them since a
    // full picture, none once frames were lost
    let mut usable: VecDeque<(u64, Arc<Vec<u8>>)> = VecDeque::new();
    for (n, au) in rx {
        // a new codec: a new decoder, from its next full picture
        if let Some(c) = codec_of(&au).filter(|c| codec != Some(*c)) {
            (codec, dec, ps) = (Some(c), None, ParamSets::default());
            usable.clear();
            *decoding.lock().unwrap() = match crate::video::Decoder::new(c, true) {
                Ok(d) => {
                    dec = Some(d);
                    None
                }
                Err(e) => Some(format!("drone's {} video not decoded here ({e}): OBS still gets it", c.name())),
            };
        }
        // nothing to do before the stream's first parameter sets
        let Some(c) = codec else { continue };
        ps.keep(&au, c);
        let key = is_key(&au, c);
        if usable.back().is_some_and(|f| f.0 + 1 == n) || key {
            usable.push_back((n, au.clone()));
            if usable.len() > 64 {
                usable.pop_front();
            }
        } else {
            usable.clear();
        }
        let wanted = video.lock().unwrap().wants_start(n);
        // a full picture of the drone's: players start on it as it is
        let mut start = (key && wanted).then(|| (n, [ps.annex_b(), au.to_vec()].concat()));
        let make_start = start.is_none() && wanted && c == Codec::H264;
        if let Some(d) = dec.as_mut() {
            // the newest picture out of the decoder, whichever frame it is (a
            // decoder may hand pictures out a frame or more after their input:
            // insisting on this frame's own would leave the window black)
            let window_wants = |_tag: i64| window.on.load(Ordering::Relaxed) && window.screen.lock().unwrap().is_none();
            d.decode(
                &au,
                n as i64,
                |tag| window_wants(tag) || (make_start && usable.iter().any(|f| f.0 as i64 == tag)),
                |pic, tag| {
                    if let Some((m, f)) = usable.iter().find(|f| make_start && f.0 as i64 == tag) {
                        start = crate::h264::start_picture(&ps.0[1], &ps.0[2], f, |c, x, y| pic.sample(c, x, y))
                            .map(|s| (*m, s));
                    }
                    // the OBS window: converted only once it took the previous one
                    if window_wants(tag) {
                        *window.screen.lock().unwrap() = Some(pic.to_image());
                        window.shown.fetch_add(1, Ordering::Relaxed);
                        if let Some(ctx) = window.ctx.lock().unwrap().as_ref() {
                            ctx.request_repaint();
                        }
                    }
                },
            );
            if let Some(e) = d.fallback.take() {
                *decoding.lock().unwrap() = Some(format!("decoding the drone's video: {e}"));
            }
        }
        let mut v = video.lock().unwrap();
        if let Some((m, s)) = &start {
            v.join(s, *m);
        }
        v.warm(n, start.as_ref().filter(|(m, _)| *m == n).map(|(_, s)| s.as_slice()));
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Relaxed);
        self.layer.1.notify_all();
    }
}

/// Whether something covers a zone on the goggles' screen rather than its OSD
/// item alone: a menu, a dialog or the darkened screen behind them, the
/// wallpaper (no drone video). The zones are larger than their items, so their
/// corners are clear otherwise; copied as they are, they would show as dark
/// boxes over the video.
fn covered(p: &OsdPatch) -> bool {
    let (w, h) = (p.w as usize, p.h as usize);
    if w == 0 || h == 0 || p.px.len() < w * h * 4 {
        return false;
    }
    [0, w - 1, (h - 1) * w, h * w - 1].iter().all(|&i| p.px[i * 4 + 3] >= 32)
}

/// A zone for the OBS window: premultiplied RGBA (egui's); with `color`, every
/// pixel takes that colour at its own brightness, as on the OBS page.
#[cfg(all(feature = "mirror", any(windows, target_os = "macos")))]
pub fn zone_image(p: &OsdPatch, color: Option<[u8; 3]>) -> eframe::egui::ColorImage {
    let mut px = Vec::with_capacity(p.px.len());
    for q in p.px.chunks_exact(4) {
        let (b, g, r, a) = (q[0], q[1], q[2], q[3]);
        let rgb = match color {
            Some([cr, cg, cb]) => {
                let l = r.max(g).max(b) as u32;
                [(cr as u32 * l / 255) as u8, (cg as u32 * l / 255) as u8, (cb as u32 * l / 255) as u8]
            }
            None => [r, g, b],
        };
        px.extend_from_slice(&[rgb[0], rgb[1], rgb[2], a]);
    }
    eframe::egui::ColorImage::from_rgba_premultiplied([p.w as usize, p.h as usize], &px)
}

// ------------------------------------------------------------------- session

/// A running studio output: the OBS servers ([`Output`]) fed by the goggles'
/// `g3stream --capture` relay. Dropping it stops the relay and frees the ports.
///
/// The goggles must already be running the capture — `g3stream` deployed, the
/// media server restarted with the tap, the studio's native and zones flags set.
/// That provisioning is the installer's job; a `Session` drives the data flow
/// only, reconnecting the relay until it is dropped.
pub struct Session {
    output: Arc<Output>,
    stop: Arc<AtomicBool>,
    /// the live relay connection (capture::CaptureLink), shut to unblock its
    /// reader on stop
    sock: Arc<Mutex<Option<TcpStream>>>,
    /// the `g3stream --clock` process timing the drone's frames, ended on stop
    clock: Arc<Mutex<Option<Child>>>,
}

impl Session {
    pub fn start(adb: Arc<Adb>, look: Look) -> Result<Session, String> {
        let output = Arc::new(Output::start(look)?);
        let stop = Arc::new(AtomicBool::new(false));
        let sock = Arc::new(Mutex::new(None));
        let (clock, off) = (Arc::new(Mutex::new(None)), Arc::new(Mutex::new(None)));
        {
            let (adb, stop, clock, off) = (adb.clone(), stop.clone(), clock.clone(), off.clone());
            std::thread::spawn(move || keep_clock(&adb, &off, &stop, &clock));
        }
        {
            let (adb, output, stop) = (adb.clone(), output.clone(), stop.clone());
            std::thread::spawn(move || first_picture(&adb, &output, &stop));
        }
        {
            let (output, stop, sock) = (output.clone(), stop.clone(), sock.clone());
            std::thread::spawn(move || pump(adb, &output, &stop, &sock, &off));
        }
        Ok(Session { output, stop, sock, clock })
    }

    pub fn stats(&self) -> Stats {
        self.output.stats()
    }

    pub fn set_look(&self, look: Look) {
        self.output.set_look(look);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(s) = self.sock.lock().unwrap().take() {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
        crate::capture::kill(&self.clock);
    }
}

/// A clean start of the drone's video once it arrives (within 5 s), as the
/// main app's window does: players get a picture at once, not at the drone's
/// next full one — which, on the ground, only comes when it is armed or
/// reconnects. The goggles' video freezes about half a second: on the ground.
fn first_picture(adb: &Adb, output: &Output, stop: &AtomicBool) {
    let t = Instant::now();
    while output.frames.load(Ordering::Relaxed) == 0 && t.elapsed() < Duration::from_secs(5) {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if stop.load(Ordering::Relaxed) {
        return;
    }
    if output.frames.load(Ordering::Relaxed) == 0 {
        output.set_status("no video from the drone: switch it on. It will start clean as soon as the goggles receive it.");
        return;
    }
    output.set_status("start picture: goggles' video frozen half a second…");
    if let Err(e) = crate::capture::resync(adb) {
        output.set_status(&e);
    }
}

/// Keeps `off` at the goggles' clock minus the PC's (µs) until `stop`, a ping
/// a second: what times the drone's frames, for the latency of their video to
/// this PC. `proc`: the clock's process, ended to unblock a ping.
fn keep_clock(adb: &Adb, off: &Mutex<Option<i64>>, stop: &AtomicBool, proc: &Mutex<Option<Child>>) {
    let mut clock: Option<crate::capture::Clock> = None;
    while !stop.load(Ordering::Relaxed) {
        if clock.is_none() {
            clock = crate::capture::Clock::open(adb, proc);
        }
        if let Some(c) = clock.as_mut() {
            match c.ping() {
                Some(_) => *off.lock().unwrap() = c.offset(),
                // the session ended (goggles rebooted or unplugged): a new one
                None => {
                    *off.lock().unwrap() = None;
                    clock = None;
                    crate::capture::kill(proc);
                }
            }
        }
        // a ping a second, but stop at once
        for _ in 0..10 {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    crate::capture::kill(proc);
}

/// Feeds the `g3stream --capture` relay to `output` through the
/// capture::CaptureLink tunnel, reconnecting (≈1 s) until `stop`; a failed
/// connection (e.g. after a reboot) rebuilds the tunnel. `off`: the goggles'
/// clock minus the PC's, when known.
fn pump(adb: Arc<Adb>, output: &Output, stop: &AtomicBool, sock: &Mutex<Option<TcpStream>>, off: &Mutex<Option<i64>>) {
    let mut link: Option<crate::capture::CaptureLink> = None;
    // connections in a row the bridge ended at once
    let mut dropped = 0;
    while !stop.load(Ordering::Relaxed) {
        if link.is_none() {
            match crate::capture::CaptureLink::open(adb.clone()) {
                Ok(l) => link = Some(l),
                Err(e) => output.set_status(&e),
            }
        }
        if link.is_some() {
            match crate::capture::connect_relay() {
                Ok(mut s) => {
                    if let Ok(c) = s.try_clone() {
                        *sock.lock().unwrap() = Some(c);
                    }
                    let t = Instant::now();
                    let _ = read_relay(&mut Relay::new(&mut s), output, stop, off);
                    if let Some(s) = sock.lock().unwrap().take() {
                        let _ = s.shutdown(std::net::Shutdown::Both);
                    }
                    // the forward accepts a connection even with the bridge gone,
                    // which then ends at once: a few in a row, it is set up again
                    dropped = if t.elapsed() < Duration::from_secs(1) { dropped + 1 } else { 0 };
                    if dropped >= 3 {
                        (link, dropped) = (None, 0);
                    }
                }
                Err(e) => {
                    output.set_status(&e);
                    link = None;
                }
            }
        }
        // pause ~1 s before reconnecting, but wake at once on stop
        for _ in 0..10 {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    drop(link);
}

/// Routes one relay connection to the output: the drone's stream (slots 0-3) as
/// the video — the slot with the largest picture wins, which follows a
/// restarted pipeline — plus the OSD zones and the status. The share encoder's
/// slots (4-7, the LiveView mirror) are not handled here. With `off` (the
/// goggles' clock minus the PC's), the latency of the drone's video to here,
/// averaged over about a second.
fn read_relay(r: &mut Relay, output: &Output, stop: &AtomicBool, off: &Mutex<Option<i64>>) -> Result<(), String> {
    let mut params: [Vec<u8>; 4] = Default::default();
    let mut area = [0usize; 4];
    let mut native: Option<usize> = None;
    let mut gap = true;
    let mut dropped: [Option<u32>; 4] = [None; 4];
    let (mut lat_sum_us, mut lat_n, mut lat_since) = (0i64, 0u32, Instant::now());
    while !stop.load(Ordering::Relaxed) {
        match r.next_msg()? {
            Msg::Status { text, .. } => output.set_status(&text),
            Msg::Osd(p) => output.osd(p),
            Msg::Notice { .. } => {}
            Msg::Frame(f) if f.slot < 4 => {
                let slot = f.slot as usize;
                let size = crate::h264::sps_size(&f.data).map(|(w, h)| w * h);
                // cached parameter sets (SPS/PPS), sent first on a new reader
                if f.flags & 1 != 0 {
                    area[slot] = size.unwrap_or(area[slot]);
                    params[slot] = f.data;
                    if native == Some(slot) {
                        output.params(&params[slot]);
                    }
                    continue;
                }
                // a stream that (re)starts with a picture at least as large as
                // the current one takes over
                let take = match native {
                    None => true,
                    Some(m) => m != slot && (size.is_some_and(|a| a >= area[m]) || area[slot] > area[m]),
                };
                if let Some(a) = size {
                    area[slot] = a;
                }
                if take {
                    native = Some(slot);
                    gap = true;
                    if !params[slot].is_empty() {
                        output.params(&params[slot]);
                    }
                }
                if native != Some(slot) {
                    continue;
                }
                // when the tap saw it, on the PC's clock (known to a few
                // milliseconds: slightly negative is about nothing)
                if let Some(o) = *off.lock().unwrap() {
                    let l = crate::capture::pc_us() as i64 - (f.t_us as i64 - o);
                    if (-20_000..5_000_000).contains(&l) {
                        lat_sum_us += l.max(0);
                        lat_n += 1;
                    }
                }
                if lat_since.elapsed() >= Duration::from_secs(1) {
                    output.set_latency((lat_n > 0).then(|| lat_sum_us as f32 / lat_n as f32 / 1000.0));
                    (lat_sum_us, lat_n, lat_since) = (0, 0, Instant::now());
                }
                let lost = dropped[slot].is_some_and(|d| f.dropped > d);
                dropped[slot] = Some(f.dropped);
                output.video(f.data, f.t_us, gap || lost);
                gap = false;
            }
            Msg::Frame(_) => {} // slots 4-7: the LiveView mirror, not the studio's
        }
    }
    Ok(())
}

/// Owns the running studio output and the device-side studio flags, so an app
/// only has to render it ([`crate::ui::studio_output_ui`]) and hand it the picked
/// [`Look`]. Both desktop apps drive the studio through one of these.
pub struct Control {
    adb: Arc<Adb>,
    session: Option<Session>,
    /// last start/apply error, for the app to show
    pub error: Option<String>,
}

impl Control {
    pub fn new(adb: Arc<Adb>) -> Self {
        Self { adb, session: None, error: None }
    }

    pub fn running(&self) -> bool {
        self.session.is_some()
    }

    pub fn stats(&self) -> Option<Stats> {
        self.session.as_ref().map(|s| s.stats())
    }

    /// The running output, for the OBS window ([`crate::obs`]).
    #[cfg(all(feature = "mirror", any(windows, target_os = "macos")))]
    pub(crate) fn output(&self) -> Option<&Output> {
        self.session.as_ref().map(|s| &*s.output)
    }

    /// Start the output: tell the goggles which OSD zones to copy and to relay
    /// the drone's stream, then serve it. Keeps `error` on failure.
    pub fn start(&mut self, look: Look) {
        if let Err(e) = crate::capture::studio_files(&self.adb, Some(&look.zones)) {
            self.error = Some(e);
            return;
        }
        match Session::start(self.adb.clone(), look) {
            Ok(s) => {
                self.session = Some(s);
                self.error = None;
            }
            Err(e) => self.error = Some(e),
        }
    }

    /// Stop the output and clear the goggles' studio flags.
    pub fn stop(&mut self) {
        self.session = None; // drop first: frees :9100 and :9101
        let _ = crate::capture::studio_files(&self.adb, None);
        self.error = None;
    }

    /// Apply newly picked items while the output runs (a no-op when stopped):
    /// the PC-side filter at once, the device's zone list on a thread so the UI
    /// never waits on ADB.
    pub fn apply(&mut self, look: Look) {
        let Some(s) = &self.session else { return };
        s.set_look(look.clone());
        let adb = self.adb.clone();
        std::thread::spawn(move || {
            let _ = crate::capture::studio_files(&adb, Some(&look.zones));
        });
    }
}

// ---------------------------------------------------------------- OSD layer

/// The OBS page: 1920x1080, transparent, one image per zone where the goggles
/// draw it, replaced as the feed sends it again, and the figures of the drone's
/// video as text; emptied when the Studio stops, and filled again when it comes
/// back.
fn page() -> String {
    let ((x, y), px) = (STATS_AT, STATS_PX);
    format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><title>OpenG3 OSD</title>
<style>html,body{{margin:0;background:transparent;overflow:hidden}}img{{position:absolute}}
#s{{position:absolute;left:{x}px;top:{y}px;font:600 {px}px 'Segoe UI',Arial,sans-serif;white-space:nowrap;
text-shadow:0 0 3px #000,0 0 3px #000,2px 2px 2px #000}}</style>
</head><body><div id="s"></div><script>
const imgs={{}},s=document.getElementById('s'),es=new EventSource('/events');
es.onerror=()=>{{for(const k in imgs){{imgs[k].remove();delete imgs[k];}}s.textContent='';}};
es.onmessage=e=>{{
 const z=JSON.parse(e.data);
 if('stats' in z){{s.textContent=z.stats;s.style.color=z.color;return;}}
 const k=z.x+'_'+z.y;let i=imgs[k];
 if(!z.png){{if(i){{i.remove();delete imgs[k];}}return;}}
 if(!i){{i=imgs[k]=document.createElement('img');i.style.left=z.x+'px';i.style.top=z.y+'px';document.body.appendChild(i);}}
 i.src='data:image/png;base64,'+z.png;
}};
</script></body></html>"#
    )
}

/// What a page lacks, given the zones (x, y, version) it was sent: the zones new
/// or changed since, and the ones no longer picked. `sent` then lists the
/// layer's zones.
fn news(l: &Layer, sent: &mut Vec<(u16, u16, u32)>) -> (Vec<OsdPatch>, Vec<(u16, u16)>) {
    let gone = sent.iter().filter(|s| !l.zones.iter().any(|(p, _)| (p.x, p.y) == (s.0, s.1))).map(|s| (s.0, s.1)).collect();
    let new = l.zones.iter().filter(|(p, v)| !sent.contains(&(p.x, p.y, *v))).map(|(p, _)| p.clone()).collect();
    *sent = l.zones.iter().map(|(p, v)| (p.x, p.y, *v)).collect();
    (new, gone)
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            s.push(if i <= c.len() { T[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    s
}

/// A zone as PNG: the interface's premultiplied B, G, R, A made straight RGBA;
/// with `color`, every pixel takes that colour at its own brightness (white
/// text in that colour, its dark outline kept dark).
fn zone_png(p: &OsdPatch, color: Option<[u8; 3]>) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(p.px.len());
    for q in p.px.chunks_exact(4) {
        let (b, g, r, a) = (q[0] as u32, q[1] as u32, q[2] as u32, q[3] as u32);
        if a == 0 {
            rgba.extend_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        let un = |c: u32| (c * 255 / a).min(255) as u8;
        let (r, g, b) = (un(r), un(g), un(b));
        let (r, g, b) = match color {
            Some([cr, cg, cb]) => {
                let l = r.max(g).max(b) as u32;
                ((cr as u32 * l / 255) as u8, (cg as u32 * l / 255) as u8, (cb as u32 * l / 255) as u8)
            }
            None => (r, g, b),
        };
        rgba.extend_from_slice(&[r, g, b, a as u8]);
    }
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, p.w as u32, p.h as u32);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        if let Ok(mut w) = enc.write_header() {
            let _ = w.write_image_data(&rgba);
        }
    }
    out
}

/// One request of the OBS page: GET / (the page) or /events (its feed).
fn serve(mut c: TcpStream, layer: &Shared, closed: &AtomicBool) {
    // on Windows an accepted socket inherits the listener's non-blocking mode
    let _ = c.set_nonblocking(false);
    let _ = c.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = c.set_write_timeout(Some(Duration::from_secs(5)));
    // the whole request first: closing on unread bytes resets the connection
    let mut req = Vec::new();
    let mut buf = [0u8; 2048];
    while !req.windows(4).any(|w| w == b"\r\n\r\n") {
        match c.read(&mut buf) {
            Ok(n) if n > 0 && req.len() < 16384 => req.extend_from_slice(&buf[..n]),
            _ => return,
        }
    }
    let req = String::from_utf8_lossy(&req);
    match req.split_whitespace().nth(1).unwrap_or("") {
        "/events" => feed(c, layer, closed),
        "/" => {
            let page = page();
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                page.len()
            );
            let _ = c.write_all(head.as_bytes()).and_then(|_| c.write_all(page.as_bytes()));
        }
        _ => {
            let _ = c.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    }
}

/// The page's feed (server-sent events): each zone as soon as it changes,
/// {"x":..,"y":..,"png":"<base64>"}, {"x":..,"y":..} once it is no longer
/// picked, and the figures as they change, {"stats":"..","color":"#rrggbb"}
/// ("" hides them). Sleeps between changes; a comment every 10 s (every second
/// while the figures are shown: they go stale by themselves) finds a closed
/// page.
fn feed(mut c: TcpStream, layer: &Shared, closed: &AtomicBool) {
    let (m, changed) = layer;
    let mut out = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\n\r\nretry: 1000\n\n".to_string();
    let mut sent = Vec::new();
    let mut sent_stats = (String::new(), None);
    while c.write_all(out.as_bytes()).is_ok() {
        let mut l = m.lock().unwrap();
        let (new, gone, stats) = loop {
            if closed.load(Ordering::Relaxed) {
                return;
            }
            let (new, gone) = news(&l, &mut sent);
            let stats = Some((l.stats_line().to_string(), l.look.color)).filter(|st| *st != sent_stats);
            if !new.is_empty() || !gone.is_empty() || stats.is_some() {
                break (new, gone, stats);
            }
            let wait = Duration::from_secs(if l.look.stats { 1 } else { 10 });
            let (g, t) = changed.wait_timeout(l, wait).unwrap();
            l = g;
            if t.timed_out() {
                break (new, gone, None);
            }
        };
        let color = l.look.color;
        drop(l);
        out = gone.iter().map(|(x, y)| format!("data: {{\"x\":{x},\"y\":{y}}}\n\n")).collect();
        for p in &new {
            out += &format!("data: {{\"x\":{},\"y\":{},\"png\":\"{}\"}}\n\n", p.x, p.y, base64(&zone_png(p, color)));
        }
        if let Some(st) = stats {
            let [r, g, b] = st.1.unwrap_or([255, 255, 255]);
            out += &format!("data: {{\"stats\":\"{}\",\"color\":\"#{r:02x}{g:02x}{b:02x}\"}}\n\n", st.0);
            sent_stats = st;
        }
        if out.is_empty() {
            out = ":\n\n".into();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_a_zone_the_goggles_cover() {
        // the item alone (clear corners), then under a menu (opaque corners)
        let zone = |corner: u8| {
            let mut px = vec![0u8; 4 * 3 * 4];
            for i in [0, 3, 8, 11] {
                px[i * 4 + 3] = corner;
            }
            px[5 * 4..5 * 4 + 4].copy_from_slice(&[255; 4]);
            OsdPatch { x: 0, y: 0, w: 4, h: 3, px }
        };
        assert!(!covered(&zone(0)));
        assert!(covered(&zone(255)));
    }

    #[test]
    fn remembers_the_picked_items() {
        let set = Settings::parse("Speed\nGPS\nTransmission stats\ncolor FFD400\n");
        assert_eq!(
            set.look(),
            Look { zones: vec![ITEMS[0].zone, ITEMS[8].zone], stats: true, color: Some([255, 212, 0]) }
        );
        // round-trips through the saved text
        assert_eq!(Settings::parse(&set.text()).look(), set.look());

        let only = Settings::parse("Speed");
        assert_eq!((only.color, only.stats), (None, false));

        // every zone lies inside the 1920x1080 interface
        assert!(ITEMS
            .iter()
            .all(|i| i.zone[0] as u32 + i.zone[2] as u32 <= 1920 && i.zone[1] as u32 + i.zone[3] as u32 <= 1080));
    }

    #[test]
    fn parse_rgb_reads_hex() {
        assert_eq!(parse_rgb("FFD400"), Some([255, 212, 0]));
        assert_eq!(parse_rgb("00ff80"), Some([0, 255, 128]));
        assert_eq!(parse_rgb("xyz"), None);
    }

    #[test]
    fn spots_full_pictures() {
        // AUD, SPS, PPS, IDR slice
        let idr = [0, 0, 0, 1, 0x09, 0x10, 0, 0, 0, 1, 0x67, 0x64, 0, 0, 0, 1, 0x68, 0xee, 0, 0, 1, 0x65, 0x88];
        assert!(is_key(&idr, Codec::H264));
        // SEI then P slice (the drone's usual frame), then a stray 0x65 byte
        let p = [0, 0, 0, 1, 0x06, 0x05, 0x01, 0, 0, 0, 1, 0x61, 0x9a, 0, 0, 1, 0x65];
        assert!(!is_key(&p, Codec::H264));
        assert!(!is_key(&[], Codec::H264));
        // the parameter sets a player starting on a full picture gets first
        let mut ps = ParamSets::default();
        ps.keep(&idr, Codec::H264);
        assert_eq!(ps.annex_b(), vec![0, 0, 0, 1, 0x67, 0x64, 0, 0, 0, 1, 0x68, 0xee]);
    }

    #[test]
    fn zones_become_straight_rgba_in_their_colour() {
        // white, half-transparent grey, clear (premultiplied B, G, R, A)
        let p = OsdPatch { x: 1, y: 2, w: 3, h: 1, px: vec![255, 255, 255, 255, 64, 64, 64, 128, 0, 0, 0, 0] };
        let rgba = |png: Vec<u8>| {
            let dec = png::Decoder::new(std::io::Cursor::new(png));
            let mut r = dec.read_info().unwrap();
            let mut out = vec![0; r.output_buffer_size().unwrap()];
            r.next_frame(&mut out).unwrap();
            out
        };
        assert_eq!(rgba(zone_png(&p, None)), vec![255, 255, 255, 255, 127, 127, 127, 128, 0, 0, 0, 0]);
        // in yellow: white is yellow, the grey a darker yellow, alpha kept
        assert_eq!(rgba(zone_png(&p, Some([255, 212, 0]))), vec![255, 212, 0, 255, 127, 105, 0, 128, 0, 0, 0, 0]);
    }

    #[test]
    fn the_page_gets_only_what_changed() {
        let z = |x, px| OsdPatch { x, y: 20, w: 1, h: 1, px: vec![px; 4] };
        let look = Look { zones: vec![[10, 20, 1, 1], [30, 20, 1, 1]], stats: false, color: None };
        let mut l = Layer { look, zones: Vec::new(), version: 0, stats: Some(("30 img/s".into(), Instant::now())) };
        l.zones = vec![(z(10, 1), 1), (z(30, 2), 2)];
        let mut sent = Vec::new();
        // a new page: everything
        assert!(news(&l, &mut sent) == (vec![z(10, 1), z(30, 2)], vec![]));
        assert!(news(&l, &mut sent) == (vec![], vec![]));
        // one zone changed, the other unpicked
        l.zones = vec![(z(10, 9), 3)];
        assert!(news(&l, &mut sent) == (vec![z(10, 9)], vec![(30, 20)]));
        assert_eq!(sent, vec![(10, 20, 3)]);
        assert_eq!((base64(b"Man"), base64(b"Ma"), base64(b"M"), base64(b"")), ("TWFu".into(), "TWE=".into(), "TQ==".into(), String::new()));
        assert!(page().contains("EventSource('/events')") && page().contains("left:48px;top:36px"));
        // the figures only when picked, and while fresh
        assert_eq!(l.stats_line(), "");
        l.look.stats = true;
        assert_eq!(l.stats_line(), "30 img/s");
        l.stats = Some(("30 img/s".into(), Instant::now() - Duration::from_secs(3)));
        assert_eq!(l.stats_line(), "");
    }
}
