// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenG3 contributors

//! H.264 / H.265 decoding with Windows Media Foundation: Microsoft's own
//! decoders (H.265: the "HEVC Video Extensions"), on the graphics card when
//! asked (Direct3D 11) or on the processor. The graphics card's keeps up with
//! the drone's 60 img/s at 60 Mbit/s in flight; the processor's tops out
//! around 58 img/s on 1080p.
//!
//! Low-latency mode (MF_LOW_LATENCY): a picture comes out as soon as its
//! access unit went in, no reordering delay. Output: NV12, copied to memory
//! only when asked (`picture`): a picture nobody looks at costs nothing more.

use std::collections::VecDeque;
use std::mem::ManuallyDrop;

use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_SDK_VERSION,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};

use crate::h264::Codec;
pub use crate::nv12::{nv12_to_rgba, Nv12};

pub struct Mf {
    mft: IMFTransform,
    /// the graphics card the decoder works on (None: the processor); kept for
    /// as long as the decoder
    gpu: Option<(ID3D11Device, IMFDXGIDeviceManager)>,
    out_size: u32,
    provides_samples: bool,
    /// on the processor: the sample the decoder writes into next (two take
    /// turns with the newest picture's)
    spare: Option<IMFSample>,
    /// the newest picture that came out, and whether `pic` holds it
    newest: Option<IMFSample>,
    copied: bool,
    /// visible size
    w: usize,
    h: usize,
    /// rows of the Y plane in the decoder's buffers (aligned, e.g. 1088)
    rows: usize,
    stride: usize,
    pic: Vec<u8>,
    time: i64,
    /// tags of the access units in flight, by sample time
    tags: VecDeque<(i64, i64)>,
}

// Used from one thread at a time (the decode thread owns it).
unsafe impl Send for Mf {}

fn err(what: &str, e: windows::core::Error) -> String {
    format!("Media Foundation {what}: {e}")
}

/// A Direct3D 11 device for video decoding, and the manager the decoder takes
/// it from.
unsafe fn gpu_device() -> Result<(ID3D11Device, IMFDXGIDeviceManager), String> {
    let (mut dev, mut ctx): (Option<ID3D11Device>, Option<ID3D11DeviceContext>) = (None, None);
    D3D11CreateDevice(
        None,
        D3D_DRIVER_TYPE_HARDWARE,
        HMODULE::default(),
        D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
        Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
        D3D11_SDK_VERSION,
        Some(&mut dev),
        None,
        Some(&mut ctx),
    )
    .map_err(|e| err("graphics card", e))?;
    let dev = dev.ok_or("no graphics card")?;
    // the decoder uses the device from its own threads
    if let Some(mt) = ctx.and_then(|c| c.cast::<ID3D11Multithread>().ok()) {
        let _ = mt.SetMultithreadProtected(true);
    }
    let mut token = 0u32;
    let mut mgr = None;
    MFCreateDXGIDeviceManager(&mut token, &mut mgr).map_err(|e| err("graphics card", e))?;
    let mgr = mgr.ok_or("no Direct3D device manager")?;
    mgr.ResetDevice(&dev, token).map_err(|e| err("graphics card", e))?;
    Ok((dev, mgr))
}

/// Windows' H.265 decoder (from the HEVC Video Extensions, found the way
/// Windows' own apps find it).
unsafe fn h265_decoder() -> Result<IMFTransform, String> {
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_HEVC };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut n = 0u32;
    MFTEnumEx(
        MFT_CATEGORY_VIDEO_DECODER,
        MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER,
        Some(&input),
        None,
        &mut list,
        &mut n,
    )
    .map_err(|e| err("H.265 decoder", e))?;
    let found: Vec<Option<IMFActivate>> = (0..n as usize).map(|i| std::ptr::read(list.add(i))).collect();
    if !list.is_null() {
        CoTaskMemFree(Some(list as *const _));
    }
    found
        .iter()
        .flatten()
        .find_map(|a| a.ActivateObject::<IMFTransform>().ok())
        .ok_or_else(|| "no H.265 decoder on this PC (Microsoft's “HEVC Video Extensions”)".to_string())
}

impl Mf {
    /// Windows' decoder for `codec`, on the graphics card if `gpu` (an error
    /// when the card or the decoder cannot).
    pub fn new(codec: Codec, gpu: bool) -> Result<Self, String> {
        unsafe {
            // the thread may already be in COM: ignore that result
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).map_err(|e| err("startup", e))?;
            let mft: IMFTransform = match codec {
                Codec::H264 => CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| err("H.264 decoder", e))?,
                Codec::H265 => h265_decoder()?,
            };
            let attrs = mft.GetAttributes().ok();
            if let Some(a) = &attrs {
                let _ = a.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            let gpu = if gpu {
                let aware = attrs.as_ref().and_then(|a| a.GetUINT32(&MF_SA_D3D11_AWARE).ok()).unwrap_or(0) != 0;
                if !aware {
                    return Err("decoder without Direct3D 11".into());
                }
                let (dev, mgr) = gpu_device()?;
                mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr.as_raw() as usize)
                    .map_err(|e| err("graphics card", e))?;
                Some((dev, mgr))
            } else {
                None
            };
            let t = MFCreateMediaType().map_err(|e| err("type", e))?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| err("type", e))?;
            let sub = match codec {
                Codec::H264 => MFVideoFormat_H264,
                Codec::H265 => MFVideoFormat_HEVC,
            };
            t.SetGUID(&MF_MT_SUBTYPE, &sub).map_err(|e| err("type", e))?;
            // the H.265 decoder offers no output before it is given a size; the
            // stream's own comes with its first SPS (a stream change)
            if codec == Codec::H265 {
                t.SetUINT64(&MF_MT_FRAME_SIZE, (1920u64 << 32) | 1080).map_err(|e| err("type", e))?;
            }
            mft.SetInputType(0, &t, 0).map_err(|e| err("input", e))?;
            let mut me = Self {
                mft,
                gpu,
                out_size: 0,
                provides_samples: false,
                spare: None,
                newest: None,
                copied: false,
                w: 0,
                h: 0,
                rows: 0,
                stride: 0,
                pic: Vec::new(),
                time: 0,
                tags: VecDeque::new(),
            };
            me.set_output()?;
            me.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).map_err(|e| err("start", e))?;
            me.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0).map_err(|e| err("start", e))?;
            Ok(me)
        }
    }

    pub fn on_gpu(&self) -> bool {
        self.gpu.is_some()
    }

    /// Pick NV12 among the output types and read the picture geometry.
    fn set_output(&mut self) -> Result<(), String> {
        unsafe {
            let mut i = 0;
            let t = loop {
                let t = self.mft.GetOutputAvailableType(0, i).map_err(|e| err("output types", e))?;
                if t.GetGUID(&MF_MT_SUBTYPE).ok() == Some(MFVideoFormat_NV12) {
                    break t;
                }
                i += 1;
            };
            self.mft.SetOutputType(0, &t, 0).map_err(|e| err("output", e))?;
            if let Ok(fs) = t.GetUINT64(&MF_MT_FRAME_SIZE) {
                self.w = (fs >> 32) as usize;
                self.rows = (fs & 0xffff_ffff) as usize;
                self.h = self.rows;
            }
            self.stride = t.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|s| s as i32 as usize).unwrap_or(self.w);
            let mut area = MFVideoArea::default();
            let blob = std::slice::from_raw_parts_mut(
                &mut area as *mut MFVideoArea as *mut u8,
                std::mem::size_of::<MFVideoArea>(),
            );
            if t.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, blob, None).is_ok() && area.Area.cx > 0 && area.Area.cy > 0 {
                self.w = area.Area.cx as usize;
                self.h = area.Area.cy as usize;
            }
            let info = self.mft.GetOutputStreamInfo(0).map_err(|e| err("output info", e))?;
            self.out_size = info.cbSize;
            self.spare = None;
            self.provides_samples = info.dwFlags
                & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32)
                != 0;
            Ok(())
        }
    }

    /// Feed one access unit (Annex B) and its tag; the tag of the newest
    /// picture that came out, if any (-1: unknown). Its pixels: `picture`.
    pub fn decode(&mut self, data: &[u8], tag: i64) -> Result<Option<i64>, String> {
        unsafe {
            let buf = MFCreateMemoryBuffer(data.len() as u32).map_err(|e| err("buffer", e))?;
            let mut p = std::ptr::null_mut();
            buf.Lock(&mut p, None, None).map_err(|e| err("buffer", e))?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            let _ = buf.Unlock();
            buf.SetCurrentLength(data.len() as u32).map_err(|e| err("buffer", e))?;
            let s = MFCreateSample().map_err(|e| err("sample", e))?;
            s.AddBuffer(&buf).map_err(|e| err("sample", e))?;
            let _ = s.SetSampleTime(self.time);
            let _ = s.SetSampleDuration(166_667);
            self.tags.push_back((self.time, tag));
            if self.tags.len() > 256 {
                self.tags.pop_front();
            }
            self.time += 166_667;
            let mut got = false;
            if let Err(e) = self.mft.ProcessInput(0, &s, 0) {
                if e.code() != MF_E_NOTACCEPTING {
                    return Err(err("decoding", e));
                }
                got |= self.drain()?;
                self.mft.ProcessInput(0, &s, 0).map_err(|e| err("decoding", e))?;
            }
            got |= self.drain()?;
            if !got {
                return Ok(None);
            }
            let t = self.newest.as_ref().and_then(|s| s.GetSampleTime().ok()).unwrap_or(-1);
            Ok(Some(self.tags.iter().find(|x| x.0 == t).map_or(-1, |x| x.1)))
        }
    }

    /// The newest picture that came out (copied out of the decoder at the
    /// first call).
    pub fn picture(&mut self) -> Result<Nv12<'_>, String> {
        if !self.copied {
            let s = self.newest.clone().ok_or("no picture")?;
            unsafe { self.copy_out(&s)? };
            self.copied = true;
        }
        let ysize = self.stride * self.rows;
        if self.pic.len() < ysize + self.stride * (self.rows / 2) {
            return Err("incomplete picture".into());
        }
        Ok(Nv12 { w: self.w, h: self.h, stride: self.stride, y: &self.pic[..ysize], uv: &self.pic[ysize..] })
    }

    /// Take every picture the decoder has ready; keep the newest.
    fn drain(&mut self) -> Result<bool, String> {
        let mut got = false;
        unsafe {
            loop {
                // on the processor the decoder writes into our sample: the
                // spare one (never the newest picture's), emptied
                let sample = if self.provides_samples {
                    None
                } else {
                    let s = match self.spare.take() {
                        Some(s) => s,
                        None => {
                            let s = MFCreateSample().map_err(|e| err("output", e))?;
                            let b = MFCreateMemoryBuffer(self.out_size.max(1)).map_err(|e| err("output", e))?;
                            s.AddBuffer(&b).map_err(|e| err("output", e))?;
                            s
                        }
                    };
                    s.GetBufferByIndex(0).and_then(|b| b.SetCurrentLength(0)).map_err(|e| err("output", e))?;
                    Some(s)
                };
                let mut out = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: ManuallyDrop::new(sample),
                    dwStatus: 0,
                    pEvents: ManuallyDrop::new(None),
                }];
                let mut status = 0u32;
                let r = self.mft.ProcessOutput(0, &mut out, &mut status);
                let sample = ManuallyDrop::take(&mut out[0].pSample);
                drop(ManuallyDrop::take(&mut out[0].pEvents));
                match r {
                    Ok(()) => {
                        if let Some(s) = sample {
                            // the one before goes back to the decoder (on the
                            // card) or becomes the spare (ours)
                            let old = self.newest.replace(s);
                            if !self.provides_samples {
                                self.spare = old;
                            }
                            self.copied = false;
                            got = true;
                        }
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                        if !self.provides_samples {
                            self.spare = sample;
                        }
                        return Ok(got);
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        self.newest = None;
                        self.set_output()?
                    }
                    Err(e) => return Err(err("output", e)),
                }
            }
        }
    }

    unsafe fn copy_out(&mut self, s: &IMFSample) -> Result<(), String> {
        let buf = s.ConvertToContiguousBuffer().map_err(|e| err("picture", e))?;
        // a picture on the graphics card, or a 2-D buffer: its own pitch and
        // rows (the card's may have more rows than the stream's size)
        if let Ok(b2) = buf.cast::<IMF2DBuffer2>() {
            let (mut scan0, mut pitch, mut start, mut len) = (std::ptr::null_mut(), 0i32, std::ptr::null_mut(), 0u32);
            if b2.Lock2DSize(MF2DBuffer_LockFlags_Read, &mut scan0, &mut pitch, &mut start, &mut len).is_ok() {
                let ok = pitch > 0 && scan0 == start;
                if ok {
                    self.stride = pitch as usize;
                    self.rows = len as usize * 2 / 3 / self.stride;
                    let n = self.stride * self.rows * 3 / 2;
                    self.pic.resize(n, 0);
                    std::ptr::copy_nonoverlapping(scan0, self.pic.as_mut_ptr(), n);
                }
                let _ = b2.Unlock2D();
                if ok {
                    return Ok(());
                }
            }
        }
        let mut p = std::ptr::null_mut();
        let mut len = 0u32;
        buf.Lock(&mut p, None, Some(&mut len)).map_err(|e| err("picture", e))?;
        self.pic.resize(len as usize, 0);
        std::ptr::copy_nonoverlapping(p, self.pic.as_mut_ptr(), len as usize);
        let _ = buf.Unlock();
        if self.stride > 0 && self.stride * self.rows * 3 / 2 > len as usize {
            // buffer smaller than announced: rows from the length
            self.rows = len as usize * 2 / 3 / self.stride;
        }
        Ok(())
    }
}

impl Drop for Mf {
    fn drop(&mut self) {
        unsafe {
            // the decoder's samples first, then the decoder, then the card
            self.newest = None;
            self.spare = None;
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
            let _ = MFShutdown();
        }
    }
}
