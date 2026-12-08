// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenG3 contributors

//! A decoded NV12 picture, shared by the per-OS decoders ([`crate::mfdec`] on
//! Windows, [`crate::vtdec`] on macOS), and its conversion to RGBA.

/// One decoded picture: a Y plane, then interleaved Cb/Cr at half size each
/// way, both with the same `stride` (bytes per row).
pub struct Nv12<'a> {
    pub w: usize,
    pub h: usize,
    pub stride: usize,
    pub y: &'a [u8],
    pub uv: &'a [u8],
}

/// NV12 BT.709 limited range (what the goggles send) to RGBA, split across a
/// few threads.
pub fn nv12_to_rgba(p: &Nv12, out: &mut [u8]) {
    let (w, h) = (p.w, p.h);
    assert!(out.len() >= w * h * 4);
    let bands = 4usize;
    let rows_per = (h.div_ceil(bands) + 1) & !1;
    std::thread::scope(|s| {
        for (bi, chunk) in out[..w * h * 4].chunks_mut(rows_per * w * 4).enumerate() {
            let y0 = bi * rows_per;
            s.spawn(move || {
                let rows = chunk.len() / (w * 4);
                for r in 0..rows {
                    let y = y0 + r;
                    let yrow = &p.y[y * p.stride..];
                    let uvrow = &p.uv[(y / 2) * p.stride..];
                    let o = &mut chunk[r * w * 4..(r + 1) * w * 4];
                    for x in 0..w {
                        let c = (yrow[x] as i32 - 16) * 1192;
                        let d = uvrow[x & !1] as i32 - 128;
                        let e = uvrow[(x & !1) + 1] as i32 - 128;
                        let px = &mut o[x * 4..x * 4 + 4];
                        px[0] = ((c + 1836 * e + 512) >> 10).clamp(0, 255) as u8;
                        px[1] = ((c - 218 * d - 546 * e + 512) >> 10).clamp(0, 255) as u8;
                        px[2] = ((c + 2163 * d + 512) >> 10).clamp(0, 255) as u8;
                        px[3] = 255;
                    }
                }
            });
        }
    });
}
