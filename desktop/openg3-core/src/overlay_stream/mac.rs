// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenG3 contributors

//! The overlay's window pictures on macOS: ScreenCaptureKit, scaled to the
//! overlay's size on the GPU (BGRA), read from memory.

use super::{FPS_CAP, SEND_H, SEND_W};
use crate::sck::{Capture, BGRA};
use crate::vtenc::PixelBuffer;

pub(super) type Picture = PixelBuffer;

/// The window's pictures, already at the overlay's size.
pub(super) struct Source {
    cap: Capture,
}

impl Source {
    pub(super) fn open(id: isize) -> Result<Self, String> {
        Ok(Self { cap: Capture::new(id as u32, (SEND_W, SEND_H), BGRA, FPS_CAP)? })
    }

    /// The newest picture since the last call, and when the screen showed it
    /// (see [`crate::sim::clock_100ns`]).
    pub(super) fn newest(&mut self) -> Result<Option<(Picture, Option<i64>)>, String> {
        if let Some(e) = self.cap.stopped() {
            return Err(format!("the window's capture stopped: {e}"));
        }
        Ok(self.cap.newest())
    }

    /// `pic` into `out` (SEND_W×SEND_H BGRA, packed).
    pub(super) fn read(&mut self, pic: &Picture, out: &mut [u8]) -> Result<(), String> {
        let row = SEND_W as usize * 4;
        if pic.size() != (SEND_W as usize, SEND_H as usize) {
            return Err(format!("window picture of {:?}, not {SEND_W}×{SEND_H}", pic.size()));
        }
        pic.with_planes(true, |p| {
            let (base, stride, rows) = p[0];
            for (y, dst) in out.chunks_exact_mut(row).take(rows).enumerate() {
                unsafe { std::ptr::copy_nonoverlapping(base.add(y * stride), dst.as_mut_ptr(), row) };
            }
        })
    }
}
