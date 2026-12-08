// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenG3 contributors

//! Decoding of the goggles' streams with the OS's own decoders — Windows'
//! Media Foundation (`mfdec`), macOS's VideoToolbox (`vtdec`): on the graphics
//! hardware, else the processor.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Instant;

use eframe::egui::{self, Color32, ColorImage};

use crate::h264::Codec;
#[cfg(windows)]
use crate::mfdec::Mf;
use crate::nv12::Nv12;
#[cfg(target_os = "macos")]
use crate::vtdec::Mf;
use crate::stream::{Stats, LIVE};

/// One decoded picture.
pub struct Pic<'a>(pub Nv12<'a>);

impl Pic<'_> {
    pub fn size(&self) -> (usize, usize) {
        (self.0.w, self.0.h)
    }

    /// The picture as RGBA, for the screen.
    pub fn to_image(&self) -> ColorImage {
        let (w, h) = self.size();
        let mut img = ColorImage::filled([w, h], Color32::BLACK);
        crate::nv12::nv12_to_rgba(&self.0, img.as_raw_mut());
        img
    }

    /// One sample: plane 0 Y, 1 Cb, 2 Cr, at (x, y) in that plane. Past the
    /// visible picture (the coded border the stream crops off, which Windows'
    /// decoder fills with grey), the nearest visible one.
    pub fn sample(&self, plane: usize, x: usize, y: usize) -> u8 {
        let (w, h) = self.size();
        let p = &self.0;
        if plane == 0 {
            p.y[y.min(h - 1) * p.stride + x.min(w - 1)]
        } else {
            let (x, y) = (x.min((w - 1) / 2), y.min((h - 1) / 2));
            p.uv[y * p.stride + 2 * x + plane - 1]
        }
    }
}

pub struct Decoder {
    codec: Codec,
    mf: Option<Mf>,
    /// size of the grey start picture given to the H.264 decoder; for H.265,
    /// the size of the first SPS seen
    primed: Option<(usize, usize)>,
    /// why the decoder changed or stopped (taken by the caller)
    pub fallback: Option<String>,
}

impl Decoder {
    /// A decoder for `codec`: the OS's, on the graphics hardware when `gpu` and it
    /// can, else on the processor.
    pub fn new(codec: Codec, gpu: bool) -> Result<Self, String> {
        let mf = Mf::new(codec, gpu).or_else(|e| if gpu { Mf::new(codec, false) } else { Err(e) })?;
        Ok(Self { codec, mf: Some(mf), primed: None, fallback: None })
    }

    /// Decode one access unit: Some(tag) when a picture came out, with the tag
    /// given with its access unit (-1: unknown); `out` gets it when `want(tag)`
    /// says so (only then is it copied out of the decoder).
    pub fn decode(&mut self, unit: &[u8], tag: i64, want: impl FnOnce(i64) -> bool, out: impl FnOnce(Pic, i64)) -> Option<i64> {
        let m = self.mf.as_mut()?;
        match self.codec {
            // A stream joined in the middle has no full picture to start from:
            // start the decoder on a grey one (what the goggles' own decoder
            // does), else it holds pictures back for seconds and shows wrong
            // colours. (VideoToolbox starts on a grey picture of its own, in
            // the stream's SPS: see `vtdec`.)
            Codec::H264 => {
                if let Some(size) = crate::h264::sps_size(unit) {
                    if self.primed != Some(size) {
                        #[cfg(windows)]
                        if let Some(idr) = crate::h264::grey_idr(size.0, size.1) {
                            let _ = m.decode(&idr, -1);
                        }
                        self.primed = Some(size);
                    }
                }
            }
            Codec::H265 => {
                if self.primed.is_none() {
                    self.primed = crate::h264::sps_size(unit);
                }
            }
        }
        // nothing is decodable before the first SPS
        self.primed?;
        let failed = match m.decode(unit, tag) {
            Ok(Some(t)) => {
                if want(t) {
                    match m.picture() {
                        Ok(p) => out(Pic(p), t),
                        Err(e) => self.fallback = Some(e),
                    }
                }
                return Some(t);
            }
            Ok(None) => return None,
            Err(e) => e,
        };
        // the graphics card failed: the processor, from the next full picture
        let was_gpu = m.on_gpu();
        self.mf = if was_gpu { Mf::new(self.codec, false).ok() } else { None };
        self.primed = None;
        self.fallback = Some(if self.mf.is_some() {
            format!("graphics-card decoding failed ({failed}): decoding on the processor")
        } else {
            format!("decoding stopped: {failed}")
        });
        None
    }
}

/// The LiveView's decoder (the goggles' H.264), on the graphics card: units
/// `(bytes, goggles timestamp or 0)` in, the newest picture with its timestamp
/// published in `stamp`.
/// The latency probe's square seen white in this picture of the goggles'
/// screen (its middle, a few samples)?
fn corner_white(p: &Pic, probe: &crate::latency::DisplayProbe) -> bool {
    let (x0, y0, x1, y1) = probe.spot(p.size().0);
    let (mut sum, mut n) = (0u32, 0u32);
    for y in (y0..y1).step_by(4) {
        for x in (x0..x1).step_by(4) {
            sum += p.sample(0, x, y) as u32;
            n += 1;
        }
    }
    sum / n.max(1) > 128
}

/// `probe`: a PC Mirroring latency measurement to watch for in the goggles'
/// screen, with the goggles' clock offset (goggles − PC, µs) that puts their
/// pictures' times on the PC's clock.
pub fn decode_loop(
    rx: mpsc::Receiver<(Vec<u8>, u64)>,
    latest: Arc<Mutex<Option<ColorImage>>>,
    stamp: Arc<AtomicU64>,
    stats: Arc<Mutex<Stats>>,
    ctx: egui::Context,
    probe: Arc<Mutex<Option<Arc<crate::latency::DisplayProbe>>>>,
    clock_off: Arc<Mutex<Option<i64>>>,
) {
    let mut dec = match Decoder::new(Codec::H264, true) {
        Ok(d) => d,
        Err(e) => {
            stats.lock().unwrap().status = e;
            return;
        }
    };
    let mut t0 = Instant::now();
    let (mut decoded, mut bytes, mut units) = (0u32, 0u64, 0u32);
    for (unit, ts) in rx {
        bytes += unit.len() as u64;
        units += 1;
        // a measurement to the goggles' screen running: every picture is looked
        // at (its corner), each with its time on the PC's clock
        let measure = probe
            .lock()
            .unwrap()
            .clone()
            .filter(|p| p.state().0)
            .zip(*clock_off.lock().unwrap())
            .filter(|_| ts != 0);
        // Converted only when the window has taken the previous picture: every
        // unit is decoded, not every one shown.
        let shown = dec.decode(
            &unit,
            0,
            |_| measure.is_some() || latest.lock().unwrap().is_none(),
            |p, _| {
                if let Some((pr, off)) = &measure {
                    pr.seen(crate::capture::pc_us() as i64 - (ts as i64 - off), corner_white(&p, pr));
                }
                if latest.lock().unwrap().is_none() {
                    let img = p.to_image();
                    let mut l = latest.lock().unwrap();
                    stamp.store(ts, Ordering::Relaxed);
                    *l = Some(img);
                    drop(l);
                    ctx.request_repaint();
                }
            },
        );
        if shown.is_some() {
            decoded += 1;
        }
        if let Some(e) = dec.fallback.take() {
            stats.lock().unwrap().hint = Some(e);
        }
        let dt = t0.elapsed().as_secs_f32();
        if dt >= 1.0 {
            let mut s = stats.lock().unwrap();
            s.fps = decoded as f32 / dt;
            s.mbps = bytes as f32 * 8.0 / dt / 1e6;
            s.ups = units as f32 / dt;
            if decoded > 0 {
                s.status = LIVE.into();
            }
            drop(s);
            ctx.request_repaint();
            t0 = Instant::now();
            decoded = 0;
            bytes = 0;
            units = 0;
        }
    }
}
