// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenG3 contributors

//! H.264 encoding with Apple's VideoToolbox, for PC Mirroring on macOS: the
//! media engine of the Apple silicon chip (else the processor), set the way the
//! Windows encoders are (see [`crate::sim`]): real time, no frame reordering
//! (no B-frames), peak-constrained rate, an IDR every 2 s, the fastest preset.
//!
//! VideoToolbox gives length-prefixed slices (AVCC) and keeps the SPS/PPS out
//! of band; the goggles' `sim_receiver` reads Annex B with the SPS/PPS before
//! each IDR, so each access unit is put back in that form here.
//!
//! The encoder works on its own thread: a picture goes in with
//! [`Encoder::encode`] and comes out of [`Encoder::take`] once encoded, with
//! the capture time it went in with. Only the C API is used, through the same
//! kind of hand-written bindings as [`crate::vtdec`]; the property keys are
//! looked up by name at run time, so a key a macOS version lacks fails one
//! setting instead of the app's start.

use std::ffi::{c_char, c_void, CStr};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Mutex};

type OSStatus = i32;
type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CMSampleBufferRef = *mut c_void;
type CVPixelBufferRef = *mut c_void;
type VTCompressionSessionRef = *mut c_void;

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
    /// `v` in 100 ns units (kCMTimeFlags_Valid)
    fn hns(v: i64) -> Self {
        CMTime { value: v, timescale: 10_000_000, flags: 1, epoch: 0 }
    }
}

type OutputCallback =
    extern "C" fn(refcon: *mut c_void, frame_refcon: *mut c_void, status: OSStatus, info: u32, sample: CMSampleBufferRef);

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFTypeDictionaryKeyCallBacks: u8;
    static kCFTypeDictionaryValueCallBacks: u8;
    static kCFTypeArrayCallBacks: u8;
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
    fn CFArrayCreate(alloc: *const c_void, values: *const CFTypeRef, n: isize, callbacks: *const c_void) -> CFTypeRef;
    fn CFArrayGetCount(a: CFTypeRef) -> isize;
    fn CFArrayGetValueAtIndex(a: CFTypeRef, i: isize) -> CFTypeRef;
    fn CFDictionaryGetValue(d: CFDictionaryRef, key: CFTypeRef) -> CFTypeRef;
    fn CFNumberCreate(alloc: *const c_void, ty: isize, value: *const c_void) -> CFTypeRef;
    fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    fn CFRelease(cf: CFTypeRef);
}

#[link(name = "CoreMedia", kind = "framework")]
extern "C" {
    static kCMSampleAttachmentKey_NotSync: CFStringRef;
    fn CMSampleBufferGetDataBuffer(sb: CMSampleBufferRef) -> *mut c_void;
    fn CMSampleBufferGetFormatDescription(sb: CMSampleBufferRef) -> *const c_void;
    fn CMSampleBufferGetSampleAttachmentsArray(sb: CMSampleBufferRef, create: u8) -> CFTypeRef;
    fn CMBlockBufferGetDataLength(bb: *mut c_void) -> usize;
    fn CMBlockBufferCopyDataBytes(bb: *mut c_void, offset: usize, len: usize, dest: *mut c_void) -> OSStatus;
    fn CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
        f: *const c_void,
        index: usize,
        set: *mut *const u8,
        size: *mut usize,
        count: *mut usize,
        nal_header_len: *mut i32,
    ) -> OSStatus;
}

#[link(name = "CoreVideo", kind = "framework")]
extern "C" {
    fn CVPixelBufferLockBaseAddress(pb: CVPixelBufferRef, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(pb: CVPixelBufferRef, flags: u64) -> i32;
    fn CVPixelBufferGetWidth(pb: CVPixelBufferRef) -> usize;
    fn CVPixelBufferGetHeight(pb: CVPixelBufferRef) -> usize;
    fn CVPixelBufferGetPlaneCount(pb: CVPixelBufferRef) -> usize;
    fn CVPixelBufferGetBaseAddressOfPlane(pb: CVPixelBufferRef, plane: usize) -> *const u8;
    fn CVPixelBufferGetBytesPerRowOfPlane(pb: CVPixelBufferRef, plane: usize) -> usize;
    fn CVPixelBufferGetHeightOfPlane(pb: CVPixelBufferRef, plane: usize) -> usize;
    fn CVPixelBufferGetBaseAddress(pb: CVPixelBufferRef) -> *const u8;
    fn CVPixelBufferGetBytesPerRow(pb: CVPixelBufferRef) -> usize;
    #[cfg(all(test, feature = "mirror"))]
    fn CVPixelBufferPoolCreatePixelBuffer(alloc: *const c_void, pool: *mut c_void, out: *mut CVPixelBufferRef) -> i32;
}

#[link(name = "VideoToolbox", kind = "framework")]
extern "C" {
    fn VTCompressionSessionCreate(
        alloc: *const c_void,
        width: i32,
        height: i32,
        codec: u32,
        encoder_spec: CFDictionaryRef,
        source_attrs: CFDictionaryRef,
        compressed_alloc: *const c_void,
        callback: OutputCallback,
        refcon: *mut c_void,
        out: *mut VTCompressionSessionRef,
    ) -> OSStatus;
    fn VTCompressionSessionPrepareToEncodeFrames(s: VTCompressionSessionRef) -> OSStatus;
    fn VTCompressionSessionEncodeFrame(
        s: VTCompressionSessionRef,
        image: CVPixelBufferRef,
        pts: CMTime,
        duration: CMTime,
        frame_props: CFDictionaryRef,
        frame_refcon: *mut c_void,
        info_out: *mut u32,
    ) -> OSStatus;
    fn VTCompressionSessionCompleteFrames(s: VTCompressionSessionRef, until: CMTime) -> OSStatus;
    #[cfg(all(test, feature = "mirror"))]
    fn VTCompressionSessionGetPixelBufferPool(s: VTCompressionSessionRef) -> *mut c_void;
    fn VTCompressionSessionInvalidate(s: VTCompressionSessionRef);
    fn VTSessionSetProperty(s: VTCompressionSessionRef, key: CFStringRef, value: CFTypeRef) -> OSStatus;
}

extern "C" {
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

/// kCMVideoCodecType_H264
const H264: u32 = u32::from_be_bytes(*b"avc1");
/// kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange: NV12, video range (what
/// ScreenCaptureKit gives, and the Windows video processor makes)
pub(crate) const NV12: u32 = u32::from_be_bytes(*b"420v");
/// kCFNumberSInt32Type, kCFNumberFloat64Type
const CF_SINT32: isize = 3;
const CF_FLOAT64: isize = 6;
/// kVTEncodeInfo_FrameDropped
const DROPPED: u32 = 2;
/// The Annex B start code put before each NAL unit.
const START: [u8; 4] = [0, 0, 0, 1];

/// A CoreFoundation constant (a VideoToolbox or CoreVideo key, a profile...)
/// by its symbol name; null where this macOS lacks it.
fn sym(name: &CStr) -> CFStringRef {
    // RTLD_DEFAULT: every image loaded (VideoToolbox is, through the link above)
    let p = unsafe { dlsym(-2isize as *mut c_void, name.as_ptr()) } as *const CFStringRef;
    if p.is_null() {
        null()
    } else {
        unsafe { *p }
    }
}

/// A CoreFoundation object we own (released on drop).
struct Cf(CFTypeRef);

impl Drop for Cf {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

fn int(v: i32) -> Cf {
    Cf(unsafe { CFNumberCreate(null(), CF_SINT32, &v as *const i32 as *const c_void) })
}

fn float(v: f64) -> Cf {
    Cf(unsafe { CFNumberCreate(null(), CF_FLOAT64, &v as *const f64 as *const c_void) })
}

/// A dictionary of the `pairs` whose key this macOS has.
fn dict(pairs: &[(&CStr, CFTypeRef)]) -> Cf {
    let (keys, values): (Vec<CFTypeRef>, Vec<CFTypeRef>) =
        pairs.iter().map(|(k, v)| (sym(k), *v)).filter(|(k, _)| !k.is_null()).unzip();
    Cf(unsafe {
        CFDictionaryCreate(
            null(),
            keys.as_ptr(),
            values.as_ptr(),
            keys.len() as isize,
            &kCFTypeDictionaryKeyCallBacks as *const u8 as *const c_void,
            &kCFTypeDictionaryValueCallBacks as *const u8 as *const c_void,
        )
    })
}

fn err(what: &str, status: OSStatus) -> String {
    format!("{what} (VideoToolbox error {status})")
}

// ── pictures ────────────────────────────────────────────────────────────────

/// A CoreVideo picture we hold a reference to (ScreenCaptureKit's, or one of
/// the encoder's pool).
pub(crate) struct PixelBuffer(CVPixelBufferRef);

// CoreVideo buffers are reference-counted thread-safely; ours is only read
// (or written while no one else has it) under its lock.
unsafe impl Send for PixelBuffer {}

impl PixelBuffer {
    /// Takes a reference to `pb` (None: null).
    pub(crate) fn retain(pb: *mut c_void) -> Option<Self> {
        (!pb.is_null()).then(|| Self(unsafe { CFRetain(pb) } as CVPixelBufferRef))
    }

    pub(crate) fn size(&self) -> (usize, usize) {
        unsafe { (CVPixelBufferGetWidth(self.0), CVPixelBufferGetHeight(self.0)) }
    }

    /// `f` on the picture's planes, locked in memory: each one's start, bytes
    /// per row and rows (one plane for a packed format like BGRA).
    pub(crate) fn with_planes<R>(&self, read_only: bool, f: impl FnOnce(&[(*mut u8, usize, usize)]) -> R) -> Result<R, String> {
        let flags = read_only as u64; // kCVPixelBufferLock_ReadOnly
        unsafe {
            if CVPixelBufferLockBaseAddress(self.0, flags) != 0 {
                return Err("picture not readable".into());
            }
            let n = CVPixelBufferGetPlaneCount(self.0);
            let planes: Vec<(*mut u8, usize, usize)> = if n == 0 {
                vec![(CVPixelBufferGetBaseAddress(self.0) as *mut u8, CVPixelBufferGetBytesPerRow(self.0), CVPixelBufferGetHeight(self.0))]
            } else {
                (0..n)
                    .map(|i| {
                        let p = CVPixelBufferGetBaseAddressOfPlane(self.0, i) as *mut u8;
                        (p, CVPixelBufferGetBytesPerRowOfPlane(self.0, i), CVPixelBufferGetHeightOfPlane(self.0, i))
                    })
                    .collect()
            };
            let ok = planes.iter().all(|p| !p.0.is_null());
            let r = ok.then(|| f(&planes));
            CVPixelBufferUnlockBaseAddress(self.0, flags);
            r.ok_or_else(|| "picture not readable".into())
        }
    }

    /// The latency probe's square (white or black) at the top left of an NV12
    /// picture, written in place (see `crate::latency::DisplayProbe`).
    pub(crate) fn mark_nv12(&self, white: bool) -> Result<(), String> {
        let m = crate::latency::MARK as usize;
        self.with_planes(false, |p| {
            if p.len() != 2 {
                return;
            }
            let ((y, ys, yh), (uv, uvs, uvh)) = (p[0], p[1]);
            unsafe {
                for r in 0..m.min(yh) {
                    std::ptr::write_bytes(y.add(r * ys), if white { 235 } else { 16 }, m.min(ys));
                }
                for r in 0..(m / 2).min(uvh) {
                    std::ptr::write_bytes(uv.add(r * uvs), 128, m.min(uvs));
                }
            }
        })
    }
}

impl Clone for PixelBuffer {
    fn clone(&self) -> Self {
        Self(unsafe { CFRetain(self.0) } as CVPixelBufferRef)
    }
}

impl Drop for PixelBuffer {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) };
    }
}

// ── the encoder ─────────────────────────────────────────────────────────────

/// The encoders to try, best first.
///
/// Not the media engine's low-latency mode (`EnableLowLatencyRateControl`, the
/// one FaceTime uses): its H.264 keeps up to 16 reference pictures, long-term
/// ones among them, says so in its VUI (a 16-picture buffer, which no level cap
/// undoes), and marks references on most pictures. The goggles' decoder works on
/// the receiver's 10 buffers as they are, so it would hold them all (see
/// [`MAX_LEVEL`]). The plain real-time mode is as fast here (each picture out in
/// ~6 ms) and keeps one reference picture, as the Windows encoders do.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Kind {
    /// the media engine, real time, no frame reordering
    Hardware,
    /// Apple's software encoder, on the processor
    Software,
}

impl Kind {
    pub(crate) const ALL: [Kind; 2] = [Kind::Hardware, Kind::Software];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Kind::Hardware => "VideoToolbox H.264 (Apple media engine)",
            Kind::Software => "VideoToolbox H.264 (software, on the processor)",
        }
    }
}

/// An encoded access unit: Annex B, the SPS/PPS before an IDR; and the capture
/// time its picture went in with.
pub(crate) struct Encoded {
    pub(crate) au: Vec<u8>,
    pub(crate) shot: Option<i64>,
}

/// What the encoder's thread shares with us.
struct Shared {
    tx: Mutex<mpsc::Sender<Result<Encoded, String>>>,
    inflight: AtomicUsize,
}

pub(crate) struct Encoder {
    s: VTCompressionSessionRef,
    shared: *const Shared,
    rx: mpsc::Receiver<Result<Encoded, String>>,
    kind: Kind,
}

impl Encoder {
    /// A `w`×`h` NV12 → H.264 encoder of `kind` for `fps` pictures a second,
    /// at `mean` bit/s on average and `peak` at most over a second.
    pub(crate) fn open(kind: Kind, w: u32, h: u32, fps: u32, mean: u32, peak: u32) -> Result<Self, String> {
        let t = unsafe { kCFBooleanTrue };
        let spec = match kind {
            Kind::Hardware => dict(&[
                (c"kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder", t),
                (c"kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder", t),
            ]),
            Kind::Software => dict(&[(c"kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder", unsafe { kCFBooleanFalse })]),
        };
        // the pictures it takes: NV12 of our size (a pool of them for us too)
        let (pw, ph, pf, no) = (int(w as i32), int(h as i32), int(NV12 as i32), dict(&[]));
        let attrs = dict(&[
            (c"kCVPixelBufferPixelFormatTypeKey", pf.0),
            (c"kCVPixelBufferWidthKey", pw.0),
            (c"kCVPixelBufferHeightKey", ph.0),
            (c"kCVPixelBufferIOSurfacePropertiesKey", no.0),
        ]);
        let (tx, rx) = mpsc::channel();
        let shared = Box::into_raw(Box::new(Shared { tx: Mutex::new(tx), inflight: AtomicUsize::new(0) }));
        let mut s = null_mut();
        let st = unsafe {
            VTCompressionSessionCreate(null(), w as i32, h as i32, H264, spec.0, attrs.0, null(), on_encoded, shared as *mut c_void, &mut s)
        };
        if st != 0 || s.is_null() {
            drop(unsafe { Box::from_raw(shared) });
            return Err(err("encoder", st));
        }
        let enc = Self { s, shared, rx, kind };
        enc.setup(fps, mean, peak)?;
        Ok(enc)
    }

    fn set(&self, key: &CStr, value: CFTypeRef) -> OSStatus {
        let k = sym(key);
        if k.is_null() {
            return -12900; // kVTPropertyNotSupportedErr
        }
        unsafe { VTSessionSetProperty(self.s, k, value) }
    }

    fn setup(&self, fps: u32, mean: u32, peak: u32) -> Result<(), String> {
        let (t, f) = unsafe { (kCFBooleanTrue, kCFBooleanFalse) };
        let must = |key: &CStr, value: CFTypeRef, what: &str| match self.set(key, value) {
            0 => Ok(()),
            st => Err(err(what, st)),
        };
        must(c"kVTCompressionPropertyKey_RealTime", t, "real time")?;
        must(c"kVTCompressionPropertyKey_AllowFrameReordering", f, "no B-frames")?;
        // Main profile: what a High-profile decoder takes, as the goggles' is
        // (the Windows encoders send High)
        let profiles: &[&CStr] = &[c"kVTProfileLevel_H264_Main_AutoLevel"];
        if !profiles.iter().any(|p| !sym(p).is_null() && self.set(c"kVTCompressionPropertyKey_ProfileLevel", sym(p)) == 0) {
            return Err("no H.264 profile the goggles take".into());
        }
        // the rest as far as the encoder takes it (as on Windows)
        let (mean, rate) = (int(mean as i32), float(fps as f64));
        self.set(c"kVTCompressionPropertyKey_AverageBitRate", mean.0);
        let (bytes, secs) = (int((peak / 8) as i32), float(1.0));
        let limits = Cf(unsafe { CFArrayCreate(null(), [bytes.0, secs.0].as_ptr(), 2, &kCFTypeArrayCallBacks as *const u8 as *const c_void) });
        self.set(c"kVTCompressionPropertyKey_DataRateLimits", limits.0);
        self.set(c"kVTCompressionPropertyKey_ExpectedFrameRate", rate.0);
        let (gop, gop_s) = (int(fps as i32 * 2), float(2.0));
        self.set(c"kVTCompressionPropertyKey_MaxKeyFrameInterval", gop.0);
        self.set(c"kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration", gop_s.0);
        // the fastest preset: fewer milliseconds per picture (the bitrate is
        // what keeps the picture sharp)
        self.set(c"kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality", t);
        // the pictures are BT.601 (ScreenCaptureKit is asked for it, as the
        // Windows video processor makes): say so in the stream
        for (key, value) in [
            (c"kVTCompressionPropertyKey_YCbCrMatrix", c"kCVImageBufferYCbCrMatrix_ITU_R_601_4"),
            (c"kVTCompressionPropertyKey_ColorPrimaries", c"kCVImageBufferColorPrimaries_SMPTE_C"),
        ] {
            if !sym(value).is_null() {
                self.set(key, sym(value));
            }
        }
        match unsafe { VTCompressionSessionPrepareToEncodeFrames(self.s) } {
            0 => Ok(()),
            st => Err(err("encoder start", st)),
        }
    }

    pub(crate) fn kind(&self) -> Kind {
        self.kind
    }

    /// Pictures given and not out yet.
    pub(crate) fn inflight(&self) -> usize {
        unsafe { &*self.shared }.inflight.load(Ordering::Relaxed)
    }

    /// `pic` to encode, at `pts` (100 ns units, rising), taken at `shot`
    /// ([`crate::sim::clock_100ns`]) if known. Its access unit comes out of
    /// [`Self::take`].
    pub(crate) fn encode(&mut self, pic: &PixelBuffer, pts: i64, shot: Option<i64>) -> Result<(), String> {
        let shared = unsafe { &*self.shared };
        shared.inflight.fetch_add(1, Ordering::Relaxed);
        // the capture time rides along as the picture's refcon (0: none)
        let refcon = std::ptr::without_provenance_mut::<c_void>(shot.map_or(0, |t| t.max(0) as usize + 1));
        let st = unsafe { VTCompressionSessionEncodeFrame(self.s, pic.0, CMTime::hns(pts), CMTime::INVALID, null(), refcon, null_mut()) };
        if st != 0 {
            shared.inflight.fetch_sub(1, Ordering::Relaxed);
            return Err(err("encoding", st));
        }
        // the software encoder holds pictures back (for lookahead, and
        // MaxFrameDelayCount is not offered): made to give each one out
        // before the next, as Windows' software encoder does (synchronous)
        if self.kind == Kind::Software {
            unsafe { VTCompressionSessionCompleteFrames(self.s, CMTime::hns(pts)) };
        }
        Ok(())
    }

    /// The next access unit out, if any (never waits).
    pub(crate) fn take(&self) -> Option<Result<Encoded, String>> {
        self.rx.try_recv().ok()
    }

    /// Every picture given out of the encoder (then all in [`Self::take`]).
    #[cfg(all(test, feature = "mirror"))]
    pub(crate) fn flush(&mut self) {
        unsafe { VTCompressionSessionCompleteFrames(self.s, CMTime::INVALID) };
    }

    /// A blank picture of the encoder's size and format, from its pool.
    #[cfg(all(test, feature = "mirror"))]
    pub(crate) fn picture(&self) -> Result<PixelBuffer, String> {
        let pool = unsafe { VTCompressionSessionGetPixelBufferPool(self.s) };
        let mut pb = null_mut();
        if pool.is_null() || unsafe { CVPixelBufferPoolCreatePixelBuffer(null(), pool, &mut pb) } != 0 || pb.is_null() {
            return Err("no picture from the encoder's pool".into());
        }
        Ok(PixelBuffer(pb))
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            // invalidation waits for the callbacks in flight: none runs after it
            VTCompressionSessionInvalidate(self.s);
            CFRelease(self.s);
            drop(Box::from_raw(self.shared as *mut Shared));
        }
    }
}

/// VideoToolbox's output callback (its thread): the access unit, in Annex B,
/// to the channel.
extern "C" fn on_encoded(refcon: *mut c_void, frame_refcon: *mut c_void, status: OSStatus, info: u32, sample: CMSampleBufferRef) {
    let shared = unsafe { &*(refcon as *const Shared) };
    let _ = shared.inflight.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1));
    let out = if status != 0 {
        Err(err("encoding", status))
    } else if sample.is_null() || info & DROPPED != 0 {
        return;
    } else {
        match unsafe { annex_b(sample) } {
            Some(au) => {
                let shot = frame_refcon.addr().checked_sub(1).map(|t| t as i64);
                Ok(Encoded { au, shot })
            }
            None => return,
        }
    };
    let _ = shared.tx.lock().unwrap_or_else(|e| e.into_inner()).send(out);
}

/// An encoded sample as an Annex B access unit, the SPS/PPS first if it is a
/// key frame.
unsafe fn annex_b(sample: CMSampleBufferRef) -> Option<Vec<u8>> {
    let bb = CMSampleBufferGetDataBuffer(sample);
    if bb.is_null() {
        return None;
    }
    let len = CMBlockBufferGetDataLength(bb);
    let mut data = vec![0u8; len];
    if CMBlockBufferCopyDataBytes(bb, 0, len, data.as_mut_ptr() as *mut c_void) != 0 {
        return None;
    }
    // a key frame unless marked NotSync
    let att = CMSampleBufferGetSampleAttachmentsArray(sample, 0);
    let key = att.is_null()
        || CFArrayGetCount(att) == 0
        || CFDictionaryGetValue(CFArrayGetValueAtIndex(att, 0), kCMSampleAttachmentKey_NotSync) != kCFBooleanTrue;
    let fd = CMSampleBufferGetFormatDescription(sample);
    let (mut count, mut nal_len) = (0usize, 4i32);
    let (mut p, mut n) = (null(), 0usize);
    if fd.is_null() || CMVideoFormatDescriptionGetH264ParameterSetAtIndex(fd, 0, &mut p, &mut n, &mut count, &mut nal_len) != 0 {
        return None;
    }
    let mut au = Vec::with_capacity(len + 128);
    if key {
        for i in 0..count {
            if CMVideoFormatDescriptionGetH264ParameterSetAtIndex(fd, i, &mut p, &mut n, null_mut(), null_mut()) == 0 && !p.is_null() {
                au.extend_from_slice(&START);
                let at = au.len();
                au.extend_from_slice(std::slice::from_raw_parts(p, n));
                cap_level(&mut au[at..]);
            }
        }
    }
    avcc_to_annex_b(&data, nal_len as usize, &mut au);
    Some(au)
}

/// The highest level an SPS may say: 4.2.
///
/// VideoToolbox labels 1080p at 100 img/s level 5.1 and writes no VUI bitstream
/// restriction, so a decoder must assume the level's whole picture buffer: 16
/// pictures at 1080p. The goggles' decoder works on the receiver's 10 buffers as
/// they are, and with 16 to keep it held them all: a picture went through only
/// every ~100 ms (PC Mirroring at 8 img/s, nothing on screen). Tried on the
/// goggles with the same stream: level 5.1 stalls; 4.0 and 4.2 play at 100 img/s
/// with nothing dropped, as does x264's level 5.1 with its restriction of one
/// picture. At 4.2 (4 pictures at 1080p) the decoder keeps up, and the
/// pictures are not changed in any way.
const MAX_LEVEL: u8 = 42;

/// Lower the level of an H.264 SPS (a NAL unit from its header byte on) to
/// [`MAX_LEVEL`]; any other NAL unit is left as it is. level_idc is a whole
/// byte (the payload's third), and neither value can make or break an
/// emulation prevention sequence (bytes 0-3).
fn cap_level(nal: &mut [u8]) {
    if nal.len() > 3 && nal[0] & 0x1f == 7 && nal[3] > MAX_LEVEL {
        nal[3] = MAX_LEVEL;
    }
}

/// Length-prefixed NAL units (`len_size`-byte big-endian lengths) appended to
/// `out` with start codes.
fn avcc_to_annex_b(data: &[u8], len_size: usize, out: &mut Vec<u8>) {
    let mut i = 0;
    while len_size > 0 && i + len_size <= data.len() {
        let n = data[i..i + len_size].iter().fold(0usize, |a, &b| a << 8 | b as usize);
        i += len_size;
        if n == 0 || i + n > data.len() {
            break;
        }
        out.extend_from_slice(&START);
        out.extend_from_slice(&data[i..i + n]);
        i += n;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "mirror")]
    use crate::sim::{nal_types, Headers};

    #[test]
    fn caps_the_sps_level() {
        // SPS: header, Main (77), constraints, level 5.1, then the rest
        let mut sps = [0x67, 77, 0x40, 51, 0xac, 0x34];
        cap_level(&mut sps);
        assert_eq!(sps, [0x67, 77, 0x40, 42, 0xac, 0x34]);
        // a lower level, and other NAL units, as they are
        let mut low = [0x67, 77, 0x40, 40, 0xac];
        cap_level(&mut low);
        assert_eq!(low[3], 40);
        let mut slice = [0x65, 0x88, 0x80, 51];
        cap_level(&mut slice);
        assert_eq!(slice[3], 51);
    }

    #[test]
    fn turns_avcc_into_annex_b() {
        let mut out = Vec::new();
        avcc_to_annex_b(&[0, 0, 0, 2, 0x65, 0xaa, 0, 0, 0, 1, 0x41], 4, &mut out);
        assert_eq!(out, [0, 0, 0, 1, 0x65, 0xaa, 0, 0, 0, 1, 0x41]);
        // a cut-off unit is left out
        let mut out = Vec::new();
        avcc_to_annex_b(&[0, 0, 0, 9, 0x65], 4, &mut out);
        assert!(out.is_empty());
    }

    /// Synthetic NV12 pictures through each encoder that opens and back
    /// through the LiveView's decoder: the stream the goggles get starts on an
    /// IDR with its SPS/PPS, in a profile their decoder takes, has no
    /// reordering (each access unit gives its own picture at once), and comes
    /// back with the picture's content.
    #[cfg(feature = "mirror")]
    #[test]
    fn encodes_pictures_the_decoder_gives_back() {
        let (w, h) = (crate::sim::OUT_W, crate::sim::OUT_H);
        let mut opened = Vec::new();
        for kind in Kind::ALL {
            let Ok(mut enc) = Encoder::open(kind, w, h, 100, crate::sim::MEAN_BITRATE, crate::sim::PEAK_BITRATE) else {
                continue;
            };
            round_trip(&mut enc);
            opened.push(kind);
        }
        // the Mac's own media engine at least
        assert!(opened.first().is_some_and(|k| *k != Kind::Software), "opened: {opened:?}");
    }

    /// max_num_ref_frames of an H.264 SPS (`sps`: its payload, from
    /// profile_idc on), for the profiles without scaling matrices.
    fn max_num_ref_frames(sps: &[u8]) -> Option<u32> {
        // the payload without its emulation prevention bytes
        let mut b = Vec::new();
        for &x in sps.iter().take(64) {
            if x == 3 && b.ends_with(&[0, 0]) {
                continue;
            }
            b.push(x);
        }
        let mut pos = 0usize;
        let mut bit = || -> Option<u32> {
            let v = (*b.get(pos / 8)? >> (7 - pos % 8)) & 1;
            pos += 1;
            Some(v as u32)
        };
        let u = |n: u32, bit: &mut dyn FnMut() -> Option<u32>| -> Option<u32> { (0..n).try_fold(0, |v, _| Some(v << 1 | bit()?)) };
        let ue = |bit: &mut dyn FnMut() -> Option<u32>| -> Option<u32> {
            let mut zeros = 0;
            while bit()? == 0 {
                zeros += 1;
            }
            let mut v = 0;
            for _ in 0..zeros {
                v = v << 1 | bit()?;
            }
            Some((1 << zeros) - 1 + v)
        };
        let profile = u(8, &mut bit)?;
        u(16, &mut bit)?; // constraint flags, level
        ue(&mut bit)?; // seq_parameter_set_id
        if matches!(profile, 100 | 110 | 122 | 244) {
            if ue(&mut bit)? == 3 {
                bit()?;
            }
            ue(&mut bit)?;
            ue(&mut bit)?;
            bit()?;
            if bit()? == 1 {
                return None; // scaling matrices: not read here
            }
        }
        ue(&mut bit)?; // log2_max_frame_num_minus4
        match ue(&mut bit)? {
            0 => {
                ue(&mut bit)?;
            }
            1 => return None, // not read here
            _ => {}
        }
        ue(&mut bit)
    }

    #[cfg(feature = "mirror")]
    fn round_trip(enc: &mut Encoder) {
        use crate::h264::Codec;
        let (w, h) = (crate::sim::OUT_W as usize, crate::sim::OUT_H as usize);
        // pictures: dark left half, light right half, a bright bar moving down
        let mut aus = Vec::new();
        let mut headers = Headers(Vec::new());
        for i in 0..20i64 {
            let pic = enc.picture().unwrap();
            pic.with_planes(false, |p| unsafe {
                let ((y, ys, yh), (uv, uvs, uvh)) = (p[0], p[1]);
                for r in 0..yh {
                    let row = std::slice::from_raw_parts_mut(y.add(r * ys), w);
                    let bar = (r as i64 / 40) == i;
                    for (x, v) in row.iter_mut().enumerate() {
                        *v = if bar { 235 } else if x < w / 2 { 40 } else { 200 };
                    }
                }
                for r in 0..uvh {
                    std::ptr::write_bytes(uv.add(r * uvs), 128, w);
                }
            })
            .unwrap();
            enc.encode(&pic, i * 100_000, Some(1000 + i)).unwrap();
            enc.flush();
            while let Some(e) = enc.take() {
                let e = e.unwrap();
                aus.push((headers.complete(e.au), e.shot));
            }
        }
        let name = enc.kind().name();
        assert_eq!(aus.len(), 20, "{name}: one access unit a picture");
        assert_eq!(enc.inflight(), 0);
        // the capture times come back in order, one per picture
        assert!(aus.iter().enumerate().all(|(i, a)| a.1 == Some(1000 + i as i64)), "{name}");
        let first = nal_types(&aus[0].0);
        let types: Vec<u8> = first.iter().map(|n| n.0).collect();
        assert!(types.contains(&7) && types.contains(&8) && types.contains(&5), "{name}: first {types:?}");
        // the SPS: Baseline (66), Main (77) or High (100), all the goggles take
        let sps = first.iter().find(|n| n.0 == 7).map(|n| n.1).unwrap();
        let at = sps + if aus[0].0[sps + 2] == 1 { 3 } else { 4 };
        let profile = aus[0].0[at + 1];
        assert!(matches!(profile, 66 | 77 | 100), "{name}: profile {profile}");
        // few reference pictures: the goggles' decoder holds one of the
        // receiver's 10 buffers for each (see `Kind`)
        let refs = max_num_ref_frames(&aus[0].0[at + 1..]);
        assert!(refs.is_some_and(|r| r <= 2), "{name}: {refs:?} reference pictures");
        // a level whose picture buffer fits the goggles' decoder (see MAX_LEVEL)
        let level = aus[0].0[at + 3];
        assert!(level <= MAX_LEVEL, "{name}: level {level}");
        let mut dec = crate::vtdec::Mf::new(Codec::H264, true).unwrap();
        for (i, (au, _)) in aus.iter().enumerate() {
            let out = dec.decode(au, i as i64).unwrap();
            assert_eq!(out, Some(i as i64), "{name}: access unit {i} gave no picture of its own");
            let p = dec.picture().unwrap();
            assert_eq!((p.w, p.h), (w, h));
            // the halves and the bar where they were
            let at = |x: usize, y: usize| p.y[y * p.stride + x] as i32;
            let bar_y = i * 40 + 20;
            assert!((at(200, bar_y) - 235).abs() < 20, "{name}: bar {}", at(200, bar_y));
            let other_y = if bar_y > 540 { 100 } else { 900 };
            assert!((at(200, other_y) - 40).abs() < 20, "{name}: left {}", at(200, other_y));
            assert!((at(1700, other_y) - 200).abs() < 20, "{name}: right {}", at(1700, other_y));
        }
        eprintln!("{name}: profile {profile}, {} bytes for the first picture", aus[0].0.len());

        // each picture comes out without waiting for the next one (nothing
        // held back for reordering or lookahead): what PC Mirroring's latency
        // rests on
        let mut worst = std::time::Duration::ZERO;
        for i in 20..40i64 {
            let pic = enc.picture().unwrap();
            let t = std::time::Instant::now();
            enc.encode(&pic, i * 100_000, None).unwrap();
            loop {
                if let Some(e) = enc.take() {
                    e.unwrap();
                    break;
                }
                assert!(t.elapsed() < std::time::Duration::from_millis(500), "{name}: picture {i} held back");
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
            worst = worst.max(t.elapsed());
        }
        eprintln!("{name}: each picture out alone, {worst:?} at most");
    }
}
