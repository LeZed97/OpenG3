// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenG3 contributors

//! PC Mirroring on macOS: ScreenCaptureKit takes the window's pictures, fitted
//! into 1920×1080 NV12 on the GPU (black bars keep the window's shape,
//! [`crate::sck`]); VideoToolbox's H.264 encoder on the Apple silicon media
//! engine compresses them, real time, no B-frames ([`crate::vtenc`]) — or,
//! where it does not open, Apple's software encoder.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::{Headers, Link, SimStats, MEAN_BITRATE, OUT_H, OUT_W, PEAK_BITRATE};
use crate::sck::{Capture, NV12};
use crate::vtenc::{Encoder, Kind};

pub use crate::sck::{availability, list_windows};
pub(crate) use crate::sck::clock_100ns;

/// Pictures in the encoder at most: one being encoded, one waiting. A newer
/// picture waits for a free place instead of queueing behind them (latency).
const MAX_INFLIGHT: usize = 2;

/// The refresh rate of the screen showing window `id` (0: unknown).
pub(super) fn screen_hz(id: isize) -> u32 {
    crate::sck::screen_hz(id as u32)
}

/// The worker: capture, encode and send until `running` drops or the stream
/// breaks. `ready` gets the encoder's name once all is set up.
pub(super) unsafe fn stream(
    id: isize,
    fps: u32,
    mut link: Link,
    running: &AtomicBool,
    stats: &Mutex<SimStats>,
    probe: &crate::latency::DisplayProbe,
    ready: &mpsc::Sender<Result<String, String>>,
) -> Result<(), String> {
    let mut cap = Capture::new(id as u32, (OUT_W, OUT_H), NV12, fps)?;
    // the window's first picture (the encoder always has one to take)
    let t0 = Instant::now();
    let mut last = loop {
        if let Some((pic, _shot)) = cap.newest() {
            break pic;
        }
        if let Some(e) = cap.stopped() {
            return Err(format!("window capture: {e}"));
        }
        if t0.elapsed() > Duration::from_secs(3) {
            return Err("the window gives no picture (minimized, or on another desktop?)".into());
        }
        thread::sleep(Duration::from_millis(10));
    };
    // the first encoder that opens (the media engine's first)
    let mut failures = Vec::new();
    let mut enc = None;
    for kind in Kind::ALL {
        match Encoder::open(kind, OUT_W, OUT_H, fps, MEAN_BITRATE, PEAK_BITRATE) {
            Ok(e) => {
                enc = Some(e);
                break;
            }
            Err(e) => failures.push(format!("{}: {e}", kind.name())),
        }
    }
    let Some(mut enc) = enc else {
        return Err(failures.join(" ; "));
    };
    stats.lock().unwrap().skipped = failures.join(" ; ");
    let _ = ready.send(Ok(enc.kind().name().to_string()));

    // Pacing, for the least latency (as on Windows): the encoder is never
    // waited on — an encoded picture leaves for the goggles the moment it is
    // out, and a new picture of the window goes in the moment it comes (at
    // most ~100 a second, the goggles' refresh rate) while the encoder has
    // room. While the window does not change, its last picture goes again now
    // and then, so the stream never stalls.
    let period = Duration::from_nanos(1_000_000_000 / fps as u64);
    let min_gap = period * 19 / 20;
    let keepalive = period * 2;
    let t0 = Instant::now();
    let (mut last_submit, mut last_fresh): (Option<Instant>, Option<Instant>) = (None, None);
    let mut headers = Headers(Vec::new());
    while running.load(Ordering::Relaxed) {
        if let Some(e) = cap.stopped() {
            return Err(format!("the window's capture stopped: {e}"));
        }
        // 1. what the encoder has for us right now
        while let Some(out) = enc.take() {
            let out = out?;
            link.send(&headers.complete(out.au), out.shot)?;
        }

        // 2. the window's newest picture as soon as there is one, else (still
        //    window) the last one again
        if enc.inflight() < MAX_INFLIGHT {
            let now = Instant::now();
            let fresh = if last_fresh.is_none_or(|t| now - t >= min_gap) { cap.newest() } else { None };
            let shot = match fresh {
                Some((pic, shot)) => {
                    last = pic;
                    last_fresh = Some(now);
                    Some(shot)
                }
                None if last_submit.is_none_or(|t| now - t >= keepalive) => Some(None),
                None => None,
            };
            if let Some(shot) = shot {
                // a latency measurement to the goggles' screen: its square
                let ago = shot.map_or(0, |t| ((clock_100ns() - t).max(0) / 10) as u64);
                if let Some(white) = probe.mark(ago) {
                    last.mark_nv12(white)?;
                }
                enc.encode(&last, (now - t0).as_nanos() as i64 / 100, shot)?;
                last_submit = Some(now);
            }
        }

        // the pings and the figures
        link.tick();
        // 3. look again in half a millisecond
        thread::sleep(Duration::from_micros(500));
    }
    Ok(())
}
