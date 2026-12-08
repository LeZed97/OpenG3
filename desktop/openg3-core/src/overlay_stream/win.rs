// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenG3 contributors

//! The overlay's window pictures on Windows: Windows.Graphics.Capture, scaled
//! to the overlay's size by the card's video processor, read back to memory.

use windows::Graphics::Capture::Direct3D11CaptureFrame;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

use super::{FPS_CAP, SEND_H, SEND_W};
use crate::sim::win::{device_on, err, Capture, Fit};

/// A captured picture: the frame (the pool reuses its texture once it is
/// dropped), its texture and content size.
pub(super) type Picture = (Direct3D11CaptureFrame, ID3D11Texture2D, u32, u32);

/// The window's pictures, and what scales them and reads them back.
pub(super) struct Source {
    ctx: ID3D11DeviceContext,
    cap: Capture,
    fit: Fit,
    /// a CPU-readable texture of the picture sent (SEND_W×SEND_H BGRA)
    rb: ID3D11Texture2D,
}

impl Source {
    pub(super) fn open(hwnd: isize) -> Result<Self, String> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let (dev, ctx) = device_on(0)?;
            let cap = Capture::new(&dev, hwnd)?;
            let fit = Fit::new(&dev, &ctx, (SEND_W, SEND_H), DXGI_FORMAT_B8G8R8A8_UNORM, 1)?;
            let desc = D3D11_TEXTURE2D_DESC {
                Width: SEND_W,
                Height: SEND_H,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut t = None;
            dev.CreateTexture2D(&desc, None, Some(&mut t)).map_err(|e| err("readback texture", e))?;
            Ok(Self { ctx, cap, fit, rb: t.ok_or("readback texture")? })
        }
    }

    /// The newest picture since the last call, and when Windows composed it
    /// (see [`crate::sim::clock_100ns`]).
    pub(super) fn newest(&mut self) -> Result<Option<(Picture, Option<i64>)>, String> {
        Ok(unsafe { self.cap.newest() }.map(|(frame, tex, w, h, shot)| ((frame, tex, w, h), shot)))
    }

    /// `pic` scaled to SEND_W×SEND_H on the card, into `out` (BGRA, packed).
    pub(super) fn read(&mut self, pic: &Picture, out: &mut [u8]) -> Result<(), String> {
        let (_, tex, w, h) = pic;
        unsafe {
            let small = self.fit.convert(tex, *w, *h, FPS_CAP)?;
            self.ctx.CopyResource(&self.rb, &small);
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(&self.rb, 0, D3D11_MAP_READ, 0, Some(&mut map)).map_err(|e| err("readback", e))?;
            let row = SEND_W as usize * 4;
            for (y, dst) in out.chunks_exact_mut(row).enumerate() {
                std::ptr::copy_nonoverlapping((map.pData as *const u8).add(y * map.RowPitch as usize), dst.as_mut_ptr(), row);
            }
            self.ctx.Unmap(&self.rb, 0);
        }
        Ok(())
    }
}
