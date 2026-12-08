// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenG3 contributors

//! H.264 / H.265 decoding with Apple's VideoToolbox: the media engine of the
//! Apple silicon chip (or the processor when asked), the macOS counterpart of
//! [`crate::mfdec`], with the same interface for [`crate::video`].
//!
//! VideoToolbox takes the parameter sets out of band (a format description)
//! and the slices length-prefixed (AVCC), so the Annex B access units are
//! taken apart here: the SPS/PPS (and the H.265 VPS) are kept, and the session
//! is made again only when they change in a way it cannot follow.
//!
//! Decoding is synchronous and in decode order (no temporal processing), so a
//! picture comes out as soon as its access unit went in, with that unit's tag.
//!
//! A stream joined in the middle has no full picture to start from. Windows
//! starts its decoder on a grey IDR with an SPS of its own; VideoToolbox would
//! need a new session for that SPS and lose the reference. So the H.264 start
//! is a grey picture in the stream's own SPS ([`crate::h264::start_picture`])
//! that stands in for the first access unit, which the stream's next frames
//! then predict from, the way the goggles' own decoder does.

use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::Mutex;

use crate::h264::{self, Codec};
pub use crate::nv12::{nv12_to_rgba, Nv12};

// ── Apple's C APIs (CoreFoundation, CoreMedia, CoreVideo, VideoToolbox) ──────

type OSStatus = i32;
type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CMFormatDescriptionRef = *const c_void;
type CMBlockBufferRef = *mut c_void;
type CMSampleBufferRef = *mut c_void;
type CVPixelBufferRef = *mut c_void;
type VTDecompressionSessionRef = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

impl CMTime {
    const INVALID: CMTime = CMTime { value: 0, timescale: 0, flags: 0, epoch: 0 };
    fn new(value: i64, timescale: i32) -> Self {
        // kCMTimeFlags_Valid
        CMTime { value, timescale, flags: 1, epoch: 0 }
    }
}

#[repr(C)]
struct CMSampleTimingInfo {
    duration: CMTime,
    presentation: CMTime,
    decode: CMTime,
}

type OutputCallback = extern "C" fn(
    refcon: *mut c_void,
    frame_refcon: *mut c_void,
    status: OSStatus,
    info: u32,
    image: CVPixelBufferRef,
    pts: CMTime,
    duration: CMTime,
);

#[repr(C)]
struct OutputCallbackRecord {
    callback: OutputCallback,
    refcon: *mut c_void,
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    // only their addresses are taken
    static kCFTypeDictionaryKeyCallBacks: u8;
    static kCFTypeDictionaryValueCallBacks: u8;
    static kCFBooleanTrue: CFTypeRef;
    static kCFBooleanFalse: CFTypeRef;
    fn CFDictionaryCreate(
        alloc: *const c_void,
        keys: *const CFTypeRef,
        values: *const CFTypeRef,
        n: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFDictionaryRef;
    fn CFNumberCreate(alloc: *const c_void, ty: isize, value: *const c_void) -> CFTypeRef;
    fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    fn CFRelease(cf: CFTypeRef);
}

#[link(name = "CoreMedia", kind = "framework")]
extern "C" {
    fn CMVideoFormatDescriptionCreateFromH264ParameterSets(
        alloc: *const c_void,
        count: usize,
        sets: *const *const u8,
        sizes: *const usize,
        nal_header_len: i32,
        out: *mut CMFormatDescriptionRef,
    ) -> OSStatus;
    fn CMVideoFormatDescriptionCreateFromHEVCParameterSets(
        alloc: *const c_void,
        count: usize,
        sets: *const *const u8,
        sizes: *const usize,
        nal_header_len: i32,
        extensions: CFDictionaryRef,
        out: *mut CMFormatDescriptionRef,
    ) -> OSStatus;
    fn CMBlockBufferCreateWithMemoryBlock(
        alloc: *const c_void,
        memory: *mut c_void,
        len: usize,
        block_alloc: *const c_void,
        custom: *const c_void,
        offset: usize,
        data_len: usize,
        flags: u32,
        out: *mut CMBlockBufferRef,
    ) -> OSStatus;
    fn CMBlockBufferReplaceDataBytes(src: *const c_void, dest: CMBlockBufferRef, offset: usize, len: usize) -> OSStatus;
    fn CMSampleBufferCreateReady(
        alloc: *const c_void,
        data: CMBlockBufferRef,
        format: CMFormatDescriptionRef,
        samples: isize,
        timings: isize,
        timing: *const CMSampleTimingInfo,
        sizes_n: isize,
        sizes: *const usize,
        out: *mut CMSampleBufferRef,
    ) -> OSStatus;
}

#[link(name = "CoreVideo", kind = "framework")]
extern "C" {
    static kCVPixelBufferPixelFormatTypeKey: CFStringRef;
    fn CVPixelBufferLockBaseAddress(pb: CVPixelBufferRef, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(pb: CVPixelBufferRef, flags: u64) -> i32;
    fn CVPixelBufferGetWidth(pb: CVPixelBufferRef) -> usize;
    fn CVPixelBufferGetHeight(pb: CVPixelBufferRef) -> usize;
    fn CVPixelBufferGetPixelFormatType(pb: CVPixelBufferRef) -> u32;
    fn CVPixelBufferGetPlaneCount(pb: CVPixelBufferRef) -> usize;
    fn CVPixelBufferGetBaseAddressOfPlane(pb: CVPixelBufferRef, plane: usize) -> *const u8;
    fn CVPixelBufferGetBytesPerRowOfPlane(pb: CVPixelBufferRef, plane: usize) -> usize;
    fn CVPixelBufferGetHeightOfPlane(pb: CVPixelBufferRef, plane: usize) -> usize;
}

#[link(name = "VideoToolbox", kind = "framework")]
extern "C" {
    static kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder: CFStringRef;
    static kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder: CFStringRef;
    static kVTDecompressionPropertyKey_RealTime: CFStringRef;
    fn VTDecompressionSessionCreate(
        alloc: *const c_void,
        format: CMFormatDescriptionRef,
        decoder_spec: CFDictionaryRef,
        image_attrs: CFDictionaryRef,
        callback: *const OutputCallbackRecord,
        out: *mut VTDecompressionSessionRef,
    ) -> OSStatus;
    fn VTDecompressionSessionDecodeFrame(
        s: VTDecompressionSessionRef,
        sample: CMSampleBufferRef,
        flags: u32,
        frame_refcon: *mut c_void,
        info_out: *mut u32,
    ) -> OSStatus;
    fn VTDecompressionSessionWaitForAsynchronousFrames(s: VTDecompressionSessionRef) -> OSStatus;
    fn VTDecompressionSessionCanAcceptFormatDescription(s: VTDecompressionSessionRef, f: CMFormatDescriptionRef) -> u8;
    fn VTDecompressionSessionInvalidate(s: VTDecompressionSessionRef);
    fn VTSessionSetProperty(s: VTDecompressionSessionRef, key: CFStringRef, value: CFTypeRef) -> OSStatus;
}

/// kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange ('420v') and its full-range
/// sibling ('420f'): NV12.
const NV12_VIDEO: u32 = u32::from_be_bytes(*b"420v");
const NV12_FULL: u32 = u32::from_be_bytes(*b"420f");
/// kCFNumberSInt32Type
const CF_SINT32: isize = 3;
/// kCVPixelBufferLock_ReadOnly
const LOCK_READ: u64 = 1;
/// kCMBlockBufferAssureMemoryNowFlag
const ASSURE_MEMORY: u32 = 1;
/// kVTInvalidSessionErr: the session must be made again (after a sleep, a GPU
/// change...).
const INVALID_SESSION: OSStatus = -12903;
/// Access units in a row that failed before the decoder gives up (and the
/// caller falls back to the processor): a few seconds of the stream.
const MAX_FAILS: u32 = 240;

/// A CoreFoundation object we own (released on drop).
struct Cf(CFTypeRef);

impl Drop for Cf {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

fn dict(pairs: &[(CFStringRef, CFTypeRef)]) -> Cf {
    let keys: Vec<CFTypeRef> = pairs.iter().map(|p| p.0).collect();
    let values: Vec<CFTypeRef> = pairs.iter().map(|p| p.1).collect();
    unsafe {
        Cf(CFDictionaryCreate(
            null(),
            keys.as_ptr(),
            values.as_ptr(),
            pairs.len() as isize,
            &kCFTypeDictionaryKeyCallBacks as *const u8 as *const c_void,
            &kCFTypeDictionaryValueCallBacks as *const u8 as *const c_void,
        ))
    }
}

fn err(what: &str, status: OSStatus) -> String {
    format!("VideoToolbox {what} (error {status})")
}

/// What the output callback hands over: the newest picture (retained) and the
/// tag of its access unit.
struct Slot {
    picture: CVPixelBufferRef,
    tag: i64,
    /// a picture came out since the last look
    fresh: bool,
}

// The pixel buffer is a CoreFoundation object, safe to pass between threads.
unsafe impl Send for Slot {}

extern "C" fn on_output(
    refcon: *mut c_void,
    frame_refcon: *mut c_void,
    status: OSStatus,
    _info: u32,
    image: CVPixelBufferRef,
    _pts: CMTime,
    _duration: CMTime,
) {
    if status != 0 || image.is_null() || refcon.is_null() {
        return;
    }
    // SAFETY: refcon is the decoder's boxed slot, alive for as long as its session
    let slot = unsafe { &*(refcon as *const Mutex<Slot>) };
    let mut s = slot.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        CFRetain(image as CFTypeRef);
        if !s.picture.is_null() {
            CFRelease(s.picture as CFTypeRef);
        }
    }
    s.picture = image;
    s.tag = frame_refcon as i64;
    s.fresh = true;
}

/// The stream's parameter sets, as NAL units from their header byte on.
#[derive(Default, Clone, PartialEq)]
struct ParamSets {
    /// H.265 only
    vps: Option<Vec<u8>>,
    sps: Option<Vec<u8>>,
    /// by id (H.264 may carry several)
    pps: Vec<(u32, Vec<u8>)>,
}

impl ParamSets {
    fn complete(&self, codec: Codec) -> bool {
        self.sps.is_some() && !self.pps.is_empty() && (codec == Codec::H264 || self.vps.is_some())
    }

    fn list(&self) -> Vec<&[u8]> {
        let mut v: Vec<&[u8]> = Vec::new();
        v.extend(self.vps.as_deref());
        v.extend(self.sps.as_deref());
        v.extend(self.pps.iter().map(|p| p.1.as_slice()));
        v
    }

    fn pps_for(&self, id: u32) -> Option<&[u8]> {
        self.pps.iter().find(|p| p.0 == id).map(|p| p.1.as_slice())
    }
}

/// The NAL unit's type (H.264: 5 bits; H.265: 6 bits).
fn nal_type(nal: &[u8], codec: Codec) -> u8 {
    match codec {
        Codec::H264 => nal[0] & 0x1f,
        Codec::H265 => (nal[0] >> 1) & 0x3f,
    }
}

/// Exp-Golomb reader over the first bytes of a NAL payload. Emulation
/// prevention bytes are not removed: only the first few fields are read, which
/// never hold two zero bytes in a row in the streams handled here.
struct Ue<'a> {
    b: &'a [u8],
    pos: usize,
}

impl Ue<'_> {
    fn bit(&mut self) -> Option<u32> {
        let byte = *self.b.get(self.pos / 8)?;
        let v = (byte >> (7 - self.pos % 8)) & 1;
        self.pos += 1;
        Some(v as u32)
    }

    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let mut v = 0u32;
        for _ in 0..zeros {
            v = (v << 1) | self.bit()?;
        }
        Some((1u32 << zeros) - 1 + v)
    }
}

/// VideoToolbox's decoder for one codec, created on the stream's first
/// parameter sets.
pub struct Mf {
    codec: Codec,
    hw: bool,
    ps: ParamSets,
    /// the parameter sets changed since the format was made
    dirty: bool,
    format: Option<Cf>,
    session: VTDecompressionSessionRef,
    /// boxed so the callback's pointer stays put
    slot: Box<Mutex<Slot>>,
    /// a new session: the next access unit must give it a full picture
    need_start: bool,
    fails: u32,
    /// the newest picture, copied out
    pic: Vec<u8>,
    w: usize,
    h: usize,
    stride: usize,
    copied: bool,
    frame: i64,
}

// Used from one thread at a time (the decode thread owns it).
unsafe impl Send for Mf {}

impl Mf {
    /// VideoToolbox's decoder for `codec`: on the media engine if `gpu`
    /// (refusing the processor), else on the processor. The session itself is
    /// made on the stream's first parameter sets.
    pub fn new(codec: Codec, gpu: bool) -> Result<Self, String> {
        Ok(Self {
            codec,
            hw: gpu,
            ps: ParamSets::default(),
            dirty: false,
            format: None,
            session: null_mut(),
            slot: Box::new(Mutex::new(Slot { picture: null_mut(), tag: -1, fresh: false })),
            need_start: true,
            fails: 0,
            pic: Vec::new(),
            w: 0,
            h: 0,
            stride: 0,
            copied: false,
            frame: 0,
        })
    }

    pub fn on_gpu(&self) -> bool {
        self.hw
    }

    /// Keep the parameter sets in `au`.
    fn learn(&mut self, au: &[u8]) {
        let before = self.ps.clone();
        for n in h264::nals(au) {
            if n.len() < 2 {
                continue;
            }
            match (self.codec, nal_type(n, self.codec)) {
                (Codec::H264, 7) | (Codec::H265, 33) => self.ps.sps = Some(n.to_vec()),
                (Codec::H265, 32) => self.ps.vps = Some(n.to_vec()),
                (Codec::H264, 8) => {
                    let id = Ue { b: &n[1..], pos: 0 }.ue().unwrap_or(0);
                    self.ps.pps.retain(|p| p.0 != id);
                    self.ps.pps.push((id, n.to_vec()));
                }
                (Codec::H265, 34) => self.ps.pps = vec![(0, n.to_vec())],
                _ => {}
            }
        }
        if self.ps != before {
            self.dirty = true;
        }
    }

    /// A format description for the parameter sets, and a session that takes
    /// it: the current one when it can, else a new one.
    fn ensure_session(&mut self) -> Result<(), String> {
        if !(self.dirty || self.session.is_null()) || !self.ps.complete(self.codec) {
            return Ok(());
        }
        self.dirty = false;
        let sets = self.ps.list();
        let ptrs: Vec<*const u8> = sets.iter().map(|s| s.as_ptr()).collect();
        let sizes: Vec<usize> = sets.iter().map(|s| s.len()).collect();
        let mut format: CMFormatDescriptionRef = null();
        let status = unsafe {
            match self.codec {
                Codec::H264 => CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    null(),
                    sets.len(),
                    ptrs.as_ptr(),
                    sizes.as_ptr(),
                    4,
                    &mut format,
                ),
                Codec::H265 => CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                    null(),
                    sets.len(),
                    ptrs.as_ptr(),
                    sizes.as_ptr(),
                    4,
                    null(),
                    &mut format,
                ),
            }
        };
        if status != 0 || format.is_null() {
            // parameter sets it does not take: wait for the next ones
            return Ok(());
        }
        let format = Cf(format);
        if !self.session.is_null() && unsafe { VTDecompressionSessionCanAcceptFormatDescription(self.session, format.0) } != 0 {
            self.format = Some(format);
            return Ok(());
        }
        self.close_session();
        unsafe {
            let spec = if self.hw {
                dict(&[
                    (kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder, kCFBooleanTrue),
                    (kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder, kCFBooleanTrue),
                ])
            } else {
                dict(&[(kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder, kCFBooleanFalse)])
            };
            let fourcc = NV12_VIDEO as i32;
            let number = Cf(CFNumberCreate(null(), CF_SINT32, &fourcc as *const i32 as *const c_void));
            let attrs = dict(&[(kCVPixelBufferPixelFormatTypeKey, number.0)]);
            let record = OutputCallbackRecord {
                callback: on_output,
                refcon: &*self.slot as *const Mutex<Slot> as *mut c_void,
            };
            let mut session = null_mut();
            let status = VTDecompressionSessionCreate(null(), format.0, spec.0, attrs.0, &record, &mut session);
            if status != 0 || session.is_null() {
                return Err(err(if self.hw { "hardware decoder" } else { "decoder" }, status));
            }
            let _ = VTSessionSetProperty(session, kVTDecompressionPropertyKey_RealTime, kCFBooleanTrue);
            self.session = session;
        }
        self.format = Some(format);
        self.need_start = true;
        Ok(())
    }

    fn close_session(&mut self) {
        if !self.session.is_null() {
            unsafe {
                VTDecompressionSessionWaitForAsynchronousFrames(self.session);
                VTDecompressionSessionInvalidate(self.session);
                CFRelease(self.session as CFTypeRef);
            }
            self.session = null_mut();
        }
    }

    /// For a new session joined in the middle of an H.264 stream: a grey
    /// picture in the stream's own SPS standing for `au` (None: `au` is
    /// decoded as it is).
    fn grey_start(&self, au: &[u8]) -> Option<Vec<u8>> {
        let slice = h264::nals(au).into_iter().find(|n| matches!(n[0] & 0x1f, 1 | 5))?;
        let mut r = Ue { b: slice.get(1..)?, pos: 0 };
        r.ue()?; // first_mb_in_slice
        r.ue()?; // slice_type
        let pps = self.ps.pps_for(r.ue()?)?;
        h264::start_picture(self.ps.sps.as_deref()?, pps, au, |_, _, _| 128)
    }

    /// `au` without its parameter sets and delimiters, each NAL unit behind
    /// its 4-byte length (None: no slice in it).
    fn avcc(&self, au: &[u8]) -> Option<Vec<u8>> {
        let mut out = Vec::with_capacity(au.len() + 16);
        let mut slices = false;
        for n in h264::nals(au) {
            let ty = nal_type(n, self.codec);
            let keep = match self.codec {
                Codec::H264 => !matches!(ty, 7..=9),
                Codec::H265 => !matches!(ty, 32..=35),
            };
            if !keep {
                continue;
            }
            slices |= match self.codec {
                Codec::H264 => (1..=5).contains(&ty),
                Codec::H265 => ty <= 31,
            };
            out.extend_from_slice(&(n.len() as u32).to_be_bytes());
            out.extend_from_slice(n);
        }
        slices.then_some(out)
    }

    /// Feed one access unit (Annex B) and its tag; the tag of the newest
    /// picture that came out, if any (-1: unknown). Its pixels: `picture`.
    pub fn decode(&mut self, data: &[u8], tag: i64) -> Result<Option<i64>, String> {
        self.learn(data);
        self.ensure_session()?;
        if self.session.is_null() {
            // nothing is decodable before the stream's parameter sets
            return Ok(None);
        }
        let start = if self.need_start && self.codec == Codec::H264 && !h264::is_key(data, self.codec) {
            self.grey_start(data)
        } else {
            None
        };
        if let Some(s) = &start {
            // its PPS of its own joins the format
            self.learn(s);
            self.ensure_session()?;
        }
        let Some(avcc) = self.avcc(start.as_deref().unwrap_or(data)) else {
            return Ok(None);
        };
        let format = self.format.as_ref().map_or(null(), |f| f.0);
        let status = unsafe { self.decode_avcc(&avcc, format, tag) };
        match status {
            0 => {}
            INVALID_SESSION => {
                // made again on the next parameter sets
                self.close_session();
                self.dirty = true;
                return Ok(None);
            }
            s => {
                self.fails += 1;
                if self.fails > MAX_FAILS {
                    return Err(err("decoding", s));
                }
                return Ok(None);
            }
        }
        self.need_start = false;
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if !slot.fresh {
            self.fails += 1;
            if self.fails > MAX_FAILS {
                return Err("VideoToolbox gives no pictures".into());
            }
            return Ok(None);
        }
        slot.fresh = false;
        self.fails = 0;
        self.copied = false;
        Ok(Some(slot.tag))
    }

    unsafe fn decode_avcc(&mut self, avcc: &[u8], format: CMFormatDescriptionRef, tag: i64) -> OSStatus {
        let mut block: CMBlockBufferRef = null_mut();
        let s = CMBlockBufferCreateWithMemoryBlock(
            null(),
            null_mut(),
            avcc.len(),
            null(),
            null(),
            0,
            avcc.len(),
            ASSURE_MEMORY,
            &mut block,
        );
        if s != 0 {
            return s;
        }
        let block = Cf(block as CFTypeRef);
        let s = CMBlockBufferReplaceDataBytes(avcc.as_ptr() as *const c_void, block.0 as CMBlockBufferRef, 0, avcc.len());
        if s != 0 {
            return s;
        }
        let timing = CMSampleTimingInfo {
            duration: CMTime::INVALID,
            presentation: CMTime::new(self.frame, 60),
            decode: CMTime::INVALID,
        };
        self.frame += 1;
        let size = avcc.len();
        let mut sample: CMSampleBufferRef = null_mut();
        let s = CMSampleBufferCreateReady(null(), block.0 as CMBlockBufferRef, format, 1, 1, &timing, 1, &size, &mut sample);
        if s != 0 {
            return s;
        }
        let sample = Cf(sample as CFTypeRef);
        let mut info = 0u32;
        let s = VTDecompressionSessionDecodeFrame(self.session, sample.0 as CMSampleBufferRef, 0, tag as *mut c_void, &mut info);
        VTDecompressionSessionWaitForAsynchronousFrames(self.session);
        s
    }

    /// The newest picture that came out (copied out of the decoder at the
    /// first call).
    pub fn picture(&mut self) -> Result<Nv12<'_>, String> {
        if !self.copied {
            unsafe { self.copy_out()? };
            self.copied = true;
        }
        let rows = self.h.div_ceil(2) * 2;
        let ysize = self.stride * rows;
        if self.pic.len() < ysize + self.stride * (rows / 2) {
            return Err("incomplete picture".into());
        }
        Ok(Nv12 { w: self.w, h: self.h, stride: self.stride, y: &self.pic[..ysize], uv: &self.pic[ysize..] })
    }

    unsafe fn copy_out(&mut self) -> Result<(), String> {
        let slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        let pb = slot.picture;
        if pb.is_null() {
            return Err("no picture".into());
        }
        let format = CVPixelBufferGetPixelFormatType(pb);
        if !matches!(format, NV12_VIDEO | NV12_FULL) || CVPixelBufferGetPlaneCount(pb) != 2 {
            return Err(format!("picture format {format:#x}, not NV12"));
        }
        if CVPixelBufferLockBaseAddress(pb, LOCK_READ) != 0 {
            return Err("picture not readable".into());
        }
        let (w, h) = (CVPixelBufferGetWidth(pb), CVPixelBufferGetHeight(pb));
        let rows = h.div_ceil(2) * 2;
        let (y_row, uv_row) = (CVPixelBufferGetBytesPerRowOfPlane(pb, 0), CVPixelBufferGetBytesPerRowOfPlane(pb, 1));
        let (y_rows, uv_rows) = (CVPixelBufferGetHeightOfPlane(pb, 0), CVPixelBufferGetHeightOfPlane(pb, 1));
        let (yp, uvp) = (CVPixelBufferGetBaseAddressOfPlane(pb, 0), CVPixelBufferGetBaseAddressOfPlane(pb, 1));
        let ok = !yp.is_null() && !uvp.is_null() && w > 0 && h > 0 && y_row >= w && uv_row >= w;
        if ok {
            // one stride for both planes, as the decoders' pictures have
            let stride = y_row.max(uv_row);
            self.pic.clear();
            self.pic.resize(stride * rows * 3 / 2, 0);
            let (dst_y, dst_uv) = self.pic.split_at_mut(stride * rows);
            for r in 0..rows.min(y_rows) {
                let src = std::slice::from_raw_parts(yp.add(r * y_row), w);
                dst_y[r * stride..r * stride + w].copy_from_slice(src);
            }
            for r in 0..(rows / 2).min(uv_rows) {
                let src = std::slice::from_raw_parts(uvp.add(r * uv_row), w);
                dst_uv[r * stride..r * stride + w].copy_from_slice(src);
            }
            (self.w, self.h, self.stride) = (w, h, stride);
        }
        CVPixelBufferUnlockBaseAddress(pb, LOCK_READ);
        if ok {
            Ok(())
        } else {
            Err("picture not readable".into())
        }
    }
}

impl Drop for Mf {
    fn drop(&mut self) {
        self.close_session();
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if !slot.picture.is_null() {
            unsafe { CFRelease(slot.picture as CFTypeRef) };
            slot.picture = null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A grey I_PCM IDR (the H.264 helper's), decoded by VideoToolbox: the
    /// whole path, parameter sets, AVCC, the session and the copy out.
    #[test]
    fn decodes_a_grey_idr() {
        let (w, h) = (320, 240);
        let idr = h264::grey_idr(w, h).expect("grey IDR");
        for gpu in [true, false] {
            let mut d = match Mf::new(Codec::H264, gpu) {
                Ok(d) => d,
                Err(e) => panic!("decoder: {e}"),
            };
            let tag = match d.decode(&idr, 7) {
                Ok(t) => t,
                // no media engine for this stream on this Mac: the processor is
                // the fallback, checked on the next turn
                Err(_) if gpu => continue,
                Err(e) => panic!("decode: {e}"),
            };
            assert_eq!(tag, Some(7));
            let p = d.picture().expect("picture");
            assert_eq!((p.w, p.h), (w, h));
            let mid = p.y[(h / 2) * p.stride + w / 2];
            assert!((120..=136).contains(&mid), "grey luma, got {mid}");
            let mut rgba = vec![0u8; w * h * 4];
            nv12_to_rgba(&p, &mut rgba);
        }
    }

    /// A real stream joined in the middle, as the LiveView joins the goggles'
    /// (`OPENG3_TEST_H264`: an Annex B H.264 file with access unit delimiters,
    /// e.g. from `ffmpeg … -x264-params intra-refresh=1:aud=1 -f h264`). The
    /// pictures must come out from the first access unit on, and end up equal
    /// to those of a decoder that had the stream from its start.
    #[test]
    #[ignore = "needs OPENG3_TEST_H264"]
    fn joins_a_stream_in_the_middle() {
        let Some(path) = std::env::var_os("OPENG3_TEST_H264") else { return };
        let data = std::fs::read(path).expect("read the stream");
        // access units, split at their delimiters
        let mut units: Vec<Vec<u8>> = Vec::new();
        for n in h264::nals(&data) {
            if n[0] & 0x1f == 9 || units.is_empty() {
                units.push(Vec::new());
            }
            let u = units.last_mut().unwrap();
            u.extend_from_slice(&[0, 0, 0, 1]);
            u.extend_from_slice(n);
        }
        let last_y = |d: &mut Mf| {
            let p = d.picture().expect("picture");
            (0..p.h).flat_map(|y| p.y[y * p.stride..y * p.stride + p.w].to_vec()).collect::<Vec<u8>>()
        };
        // from the start
        let mut full = Mf::new(Codec::H264, true).unwrap();
        for (i, u) in units.iter().enumerate() {
            full.decode(u, i as i64).expect("decode");
        }
        let want = last_y(&mut full);
        // joined at the 10th unit (not a full picture), with the parameter sets
        // the tap sends a late joiner
        let ps: Vec<u8> = h264::nals(&units[0])
            .into_iter()
            .filter(|n| matches!(n[0] & 0x1f, 7 | 8))
            .flat_map(|n| [&[0u8, 0, 0, 1][..], n].concat())
            .collect();
        let at = 10;
        assert!(!h264::is_key(&units[at], Codec::H264));
        let mut joined = Mf::new(Codec::H264, true).unwrap();
        let mut out = 0;
        for (i, u) in units.iter().enumerate().skip(at) {
            let u = if i == at { [ps.clone(), u.clone()].concat() } else { u.clone() };
            if joined.decode(&u, i as i64).expect("decode") == Some(i as i64) {
                out += 1;
            }
        }
        let got = last_y(&mut joined);
        let start = joined.grey_start(&[ps.clone(), units[at].clone()].concat()).is_some();
        let diff = want.iter().zip(&got).map(|(a, b)| a.abs_diff(*b) as u64).sum::<u64>() as f64 / want.len() as f64;
        eprintln!(
            "joined (grey start picture: {start}): {out} of {} pictures out, mean luma difference at the end {diff:.2}",
            units.len() - at
        );
        assert!(out >= (units.len() - at) * 9 / 10, "pictures held back");
        assert!(diff < 2.0, "the joined decoder did not converge (mean difference {diff:.2})");
    }

    /// An H.265 stream (`OPENG3_TEST_H265`: Annex B with access unit
    /// delimiters, e.g. `ffmpeg … -c:v libx265 -x265-params aud=1 -f hevc`),
    /// decoded from its start: a picture for every access unit.
    #[test]
    #[ignore = "needs OPENG3_TEST_H265"]
    fn decodes_h265() {
        let Some(path) = std::env::var_os("OPENG3_TEST_H265") else { return };
        let data = std::fs::read(path).expect("read the stream");
        let mut units: Vec<Vec<u8>> = Vec::new();
        for n in h264::nals(&data) {
            if (n[0] >> 1) & 0x3f == 35 || units.is_empty() {
                units.push(Vec::new());
            }
            let u = units.last_mut().unwrap();
            u.extend_from_slice(&[0, 0, 0, 1]);
            u.extend_from_slice(n);
        }
        let mut d = Mf::new(Codec::H265, true).unwrap();
        let mut out = 0;
        for (i, u) in units.iter().enumerate() {
            if d.decode(u, i as i64).expect("decode") == Some(i as i64) {
                out += 1;
            }
        }
        let p = d.picture().expect("picture");
        eprintln!("H.265: {out} of {} pictures out, {}x{}", units.len(), p.w, p.h);
        assert_eq!(out, units.len());
    }

    #[test]
    fn reads_exp_golomb() {
        // 1 → 0, 010 → 1, 011 → 2, 00100 → 3
        let b = [0b1010_0110, 0b0100_0000];
        let mut r = Ue { b: &b, pos: 0 };
        assert_eq!((r.ue(), r.ue(), r.ue(), r.ue()), (Some(0), Some(1), Some(2), Some(3)));
    }
}
