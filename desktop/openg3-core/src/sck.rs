// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenG3 contributors

//! ScreenCaptureKit, for PC Mirroring and the overlay's PC window on macOS:
//! the windows the user can pick (their CGWindowID in place of an HWND), and a
//! window's pictures, scaled on the GPU to a fixed size and format with black
//! bars keeping the window's shape — what the Windows video processor does
//! there ([`crate::sim`]). So a picture comes ready for the encoder (NV12) or
//! the overlay (BGRA), straight from the window server, with no copy.
//!
//! Needs macOS 14 (scaling to fit), and the Screen Recording permission
//! (System Settings › Privacy & Security), asked for at the first use.
//! ScreenCaptureKit is linked weakly (openg3's build.rs), so the app still
//! starts on older macOS, where only PC Mirroring is missing.

use std::ffi::c_void;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, AllocAnyThread, DefinedClass};
use objc2_core_foundation::{CFString, CGRect};
use objc2_core_graphics::CGColor;
use objc2_core_media::{CMSampleBuffer, CMTime, CMTimeFlags};
use objc2_foundation::{NSError, NSObject, NSObjectProtocol, NSOperatingSystemVersion, NSProcessInfo};
use objc2_screen_capture_kit::{
    SCContentFilter, SCFrameStatus, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamDelegate,
    SCStreamFrameInfoDisplayTime, SCStreamFrameInfoStatus, SCStreamOutput, SCStreamOutputType, SCWindow,
};

use crate::sim::SimWindow;
use crate::vtenc::PixelBuffer;

/// The pixel formats asked of ScreenCaptureKit: NV12 video range (PC
/// Mirroring's encoder) and BGRA (the overlay).
pub(crate) const NV12: u32 = crate::vtenc::NV12;
pub(crate) const BGRA: u32 = u32::from_be_bytes(*b"BGRA");

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFArrayGetCount(a: *const c_void) -> isize;
    fn CFArrayGetValueAtIndex(a: *const c_void, i: isize) -> *const c_void;
    fn CFDictionaryGetValue(d: *const c_void, key: *const c_void) -> *const c_void;
    fn CFNumberGetValue(n: *const c_void, ty: isize, out: *mut c_void) -> u8;
}

#[link(name = "CoreMedia", kind = "framework")]
extern "C" {
    fn CMSampleBufferGetImageBuffer(sb: *mut c_void) -> *mut c_void;
    fn CMSampleBufferGetSampleAttachmentsArray(sb: *mut c_void, create: u8) -> *const c_void;
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    static kCGColorBlack: *const c_void;
    static kCGDisplayStreamYCbCrMatrix_ITU_R_601_4: *const c_void;
    fn CGColorGetConstantColor(name: *const c_void) -> *const c_void;
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
    fn CGGetDisplaysWithRect(rect: CGRect, max: u32, displays: *mut u32, count: *mut u32) -> i32;
    fn CGDisplayCopyDisplayMode(display: u32) -> *const c_void;
    fn CGDisplayModeGetRefreshRate(mode: *const c_void) -> f64;
    fn CGDisplayModeRelease(mode: *const c_void);
}

/// CVTime
#[repr(C)]
struct CvTime {
    value: i64,
    scale: i32,
    flags: i32,
}

#[link(name = "CoreVideo", kind = "framework")]
extern "C" {
    fn CVDisplayLinkCreateWithCGDisplay(display: u32, out: *mut *mut c_void) -> i32;
    fn CVDisplayLinkGetNominalOutputVideoRefreshPeriod(link: *mut c_void) -> CvTime;
    fn CVDisplayLinkRelease(link: *mut c_void);
}

#[repr(C)]
struct Timebase {
    numer: u32,
    denom: u32,
}

extern "C" {
    fn mach_absolute_time() -> u64;
    fn mach_timebase_info(info: *mut Timebase) -> i32;
}

/// kCFNumberSInt64Type
const CF_SINT64: isize = 4;

/// `t` (mach_absolute_time units: ScreenCaptureKit's display times) in 100 ns.
fn mach_to_100ns(t: u64) -> i64 {
    static TB: std::sync::OnceLock<(u64, u64)> = std::sync::OnceLock::new();
    let (n, d) = *TB.get_or_init(|| {
        let mut tb = Timebase { numer: 1, denom: 1 };
        unsafe { mach_timebase_info(&mut tb) };
        (tb.numer.max(1) as u64, tb.denom.max(1) as u64 * 100)
    });
    (t as u128 * n as u128 / d as u128) as i64
}

/// The host clock in 100 ns units: the time base of a captured picture's
/// display time.
pub(crate) fn clock_100ns() -> i64 {
    mach_to_100ns(unsafe { mach_absolute_time() })
}

/// Whether PC Mirroring can run here, and if not, why (for the user).
pub fn availability() -> Result<(), String> {
    let v = NSOperatingSystemVersion { majorVersion: 14, minorVersion: 0, patchVersion: 0 };
    if !NSProcessInfo::processInfo().isOperatingSystemAtLeastVersion(v) {
        return Err("PC Mirroring needs macOS 14 (Sonoma) or later.".into());
    }
    if !unsafe { CGPreflightScreenCaptureAccess() } {
        return Err("PC Mirroring needs the Screen Recording permission: in System Settings › Privacy & Security › \
                    Screen & System Audio Recording, turn OpenG3 on, then quit and reopen it."
            .into());
    }
    Ok(())
}

/// The windows and displays ScreenCaptureKit offers.
fn shareable(on_screen_only: bool) -> Result<Retained<SCShareableContent>, String> {
    // the completion comes on ScreenCaptureKit's own queue
    struct Sendable(Retained<SCShareableContent>);
    unsafe impl Send for Sendable {}
    let (tx, rx) = mpsc::channel::<Result<Sendable, String>>();
    let done = RcBlock::new(move |content: *mut SCShareableContent, error: *mut NSError| {
        let r = match unsafe { Retained::retain(content) } {
            Some(c) => Ok(Sendable(c)),
            None => Err(unsafe { error.as_ref() }.map_or("no windows to capture".into(), |e| e.localizedDescription().to_string())),
        };
        let _ = tx.send(r);
    });
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(true, on_screen_only, &done)
    };
    match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(r) => r.map(|s| s.0),
        Err(_) => Err("ScreenCaptureKit is not responding".into()),
    }
}

fn find(content: &SCShareableContent, id: u32) -> Option<Retained<SCWindow>> {
    unsafe { content.windows() }.iter().find(|w| unsafe { w.windowID() } == id)
}

/// Every window on screen with a title or an application, front first, but
/// ours and the system's (menu bar, Dock...). The first call asks for the
/// Screen Recording permission (none until it is given).
pub fn list_windows() -> Vec<SimWindow> {
    if availability().is_err() {
        // asked once a run (the system's own dialog, the first time); later,
        // the setting is in System Settings
        static ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !unsafe { CGPreflightScreenCaptureAccess() } && !ASKED.swap(true, std::sync::atomic::Ordering::Relaxed) {
            unsafe { CGRequestScreenCaptureAccess() };
        }
        return Vec::new();
    }
    let Ok(content) = shareable(true) else {
        return Vec::new();
    };
    let me = std::process::id() as i32;
    let mut list = Vec::new();
    for w in unsafe { content.windows() }.iter() {
        unsafe {
            let f = w.frame();
            if w.windowLayer() != 0 || f.size.width < 40.0 || f.size.height < 40.0 {
                continue;
            }
            let app = w.owningApplication();
            if app.as_ref().is_some_and(|a| a.processID() == me) {
                continue;
            }
            let title = w.title().map(|t| t.to_string()).unwrap_or_default();
            let name = app.map(|a| a.applicationName().to_string()).unwrap_or_default();
            let label = match (title.is_empty(), name.is_empty()) {
                (true, true) => continue,
                (false, false) if title != name => format!("{title} — {name}"),
                (false, _) => title,
                (true, false) => name,
            };
            list.push(SimWindow { hwnd: w.windowID() as isize, title: label });
        }
    }
    list
}

/// The refresh rate of the screen showing window `id` (0: unknown).
pub(crate) fn screen_hz(id: u32) -> u32 {
    let Some(w) = shareable(false).ok().and_then(|c| find(&c, id)) else {
        return 0;
    };
    unsafe {
        let (mut d, mut n) = (0u32, 0u32);
        if CGGetDisplaysWithRect(w.frame(), 1, &mut d, &mut n) != 0 || n == 0 {
            return 0;
        }
        let mode = CGDisplayCopyDisplayMode(d);
        let mut hz = 0.0;
        if !mode.is_null() {
            hz = CGDisplayModeGetRefreshRate(mode);
            CGDisplayModeRelease(mode);
        }
        // a built-in screen has no mode rate: its nominal one
        if hz < 1.0 {
            let mut link = std::ptr::null_mut();
            if CVDisplayLinkCreateWithCGDisplay(d, &mut link) == 0 && !link.is_null() {
                let t = CVDisplayLinkGetNominalOutputVideoRefreshPeriod(link);
                if t.value > 0 && t.flags & 1 == 0 {
                    hz = t.scale as f64 / t.value as f64;
                }
                CVDisplayLinkRelease(link);
            }
        }
        hz.round() as u32
    }
}

// ── capture ────────────────────────────────────────────────────────────────

/// What the capture's queue hands the worker: the newest picture and when the
/// screen showed it ([`clock_100ns`]), and why the capture stopped, if it did.
#[derive(Default)]
struct Mailbox {
    newest: Option<(PixelBuffer, Option<i64>)>,
    stopped: Option<String>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Output no Drop.
    #[unsafe(super = NSObject)]
    #[name = "OpenG3WindowCapture"]
    #[ivars = Arc<Mutex<Mailbox>>]
    struct Output;

    unsafe impl NSObjectProtocol for Output {}

    unsafe impl SCStreamOutput for Output {
        // SAFETY: the signature is ScreenCaptureKit's.
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn did_output(&self, _stream: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            if kind == SCStreamOutputType::Screen {
                if let Some(pic) = unsafe { picture(sample) } {
                    self.ivars().lock().unwrap_or_else(|e| e.into_inner()).newest = Some(pic);
                }
            }
        }
    }

    unsafe impl SCStreamDelegate for Output {
        // SAFETY: the signature is ScreenCaptureKit's.
        #[unsafe(method(stream:didStopWithError:))]
        fn did_stop(&self, _stream: &SCStream, error: &NSError) {
            let e = error.localizedDescription().to_string();
            self.ivars().lock().unwrap_or_else(|e| e.into_inner()).stopped = Some(e);
        }
    }
);

impl Output {
    fn new(mailbox: Arc<Mutex<Mailbox>>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(mailbox);
        unsafe { msg_send![super(this), init] }
    }
}

/// A new picture of the window in `sample` (None: no change since the last,
/// or no picture), and when the screen showed it.
unsafe fn picture(sample: &CMSampleBuffer) -> Option<(PixelBuffer, Option<i64>)> {
    let sb = sample as *const CMSampleBuffer as *mut c_void;
    let att = CMSampleBufferGetSampleAttachmentsArray(sb, 0);
    if att.is_null() || CFArrayGetCount(att) == 0 {
        return None;
    }
    let info = CFArrayGetValueAtIndex(att, 0);
    let number = |key: &objc2_foundation::NSString| {
        let n = CFDictionaryGetValue(info, key as *const _ as *const c_void);
        let mut v = 0i64;
        (!n.is_null() && CFNumberGetValue(n, CF_SINT64, &mut v as *mut i64 as *mut c_void) != 0).then_some(v)
    };
    // only a complete picture is a new one (Idle: the window did not change)
    if number(SCStreamFrameInfoStatus) != Some(SCFrameStatus::Complete.0 as i64) {
        return None;
    }
    let shot = number(SCStreamFrameInfoDisplayTime).filter(|&t| t > 0).map(|t| mach_to_100ns(t as u64));
    Some((PixelBuffer::retain(CMSampleBufferGetImageBuffer(sb))?, shot))
}

/// A window's pictures, `size` pixels, `format` ([`NV12`] or [`BGRA`]), at most
/// `fps` a second, each as soon as the window changes.
pub(crate) struct Capture {
    stream: Retained<SCStream>,
    _output: Retained<Output>,
    _queue: DispatchRetained<DispatchQueue>,
    mailbox: Arc<Mutex<Mailbox>>,
}

impl Capture {
    pub(crate) fn new(id: u32, size: (u32, u32), format: u32, fps: u32) -> Result<Self, String> {
        availability()?;
        let window = shareable(false).and_then(|c| find(&c, id).ok_or_else(|| "the window is gone".into()))?;
        unsafe {
            let filter = SCContentFilter::initWithDesktopIndependentWindow(SCContentFilter::alloc(), &window);
            let config = SCStreamConfiguration::new();
            config.setWidth(size.0 as usize);
            config.setHeight(size.1 as usize);
            config.setPixelFormat(format);
            // the window's shape kept, centred, black bars (as on Windows)
            config.setScalesToFit(true);
            config.setPreservesAspectRatio(true);
            if let Some(black) = (CGColorGetConstantColor(kCGColorBlack) as *const CGColor).as_ref() {
                config.setBackgroundColor(black);
            }
            if format == NV12 {
                // BT.601, as the Windows video processor makes (and vtenc says)
                config.setColorMatrix(&*(kCGDisplayStreamYCbCrMatrix_ITU_R_601_4 as *const CFString));
            }
            config.setShowsCursor(false);
            config.setMinimumFrameInterval(CMTime { value: 1, timescale: fps.max(1) as i32, flags: CMTimeFlags(1), epoch: 0 });
            // the pictures we hold (the newest, the last one sent, those in the
            // encoder) and those being drawn
            config.setQueueDepth(6);

            let mailbox = Arc::new(Mutex::new(Mailbox::default()));
            let output = Output::new(mailbox.clone());
            let stream = SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &filter,
                &config,
                Some(ProtocolObject::from_ref(&*output)),
            );
            let queue = DispatchQueue::new("openg3.window-capture", None);
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(ProtocolObject::from_ref(&*output), SCStreamOutputType::Screen, Some(&queue))
                .map_err(|e| format!("window capture: {}", e.localizedDescription()))?;
            wait(|done| stream.startCaptureWithCompletionHandler(Some(done)))
                .map_err(|e| format!("window capture: {e}"))?;
            Ok(Self { stream, _output: output, _queue: queue, mailbox })
        }
    }

    /// The newest picture since the last call, and when the screen showed it
    /// ([`clock_100ns`]).
    pub(crate) fn newest(&mut self) -> Option<(PixelBuffer, Option<i64>)> {
        self.mailbox.lock().unwrap_or_else(|e| e.into_inner()).newest.take()
    }

    /// Why the capture stopped (the window closed...), if it did.
    pub(crate) fn stopped(&self) -> Option<String> {
        self.mailbox.lock().unwrap_or_else(|e| e.into_inner()).stopped.clone()
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = wait(|done| unsafe { self.stream.stopCaptureWithCompletionHandler(Some(done)) });
    }
}

/// `call` with a completion block, waited for (5 s at most): its error, if any.
fn wait(call: impl FnOnce(&block2::DynBlock<dyn Fn(*mut NSError)>)) -> Result<(), String> {
    let (tx, rx) = mpsc::channel::<Option<String>>();
    let done = RcBlock::new(move |e: *mut NSError| {
        let _ = tx.send(unsafe { e.as_ref() }.map(|e| e.localizedDescription().to_string()));
    });
    call(&done);
    match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(None) => Ok(()),
        Ok(Some(e)) => Err(e),
        Err(_) => Err("ScreenCaptureKit is not responding".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A real window through ScreenCaptureKit and, with the LiveView's decoder
    /// there, through the encoder and back. Needs the Screen Recording
    /// permission for whatever runs it (the terminal), so it only runs asked:
    /// `cargo test -p openg3-core --features sim,mirror -- --ignored sck`.
    #[test]
    #[ignore]
    fn captures_a_window() {
        // the window server's session, which the app has from its window
        // (CoreGraphics' display calls stop a bare process without it)
        let _: Retained<NSObject> = unsafe { msg_send![objc2::class!(NSApplication), sharedApplication] };
        availability().unwrap();
        let list = list_windows();
        for w in &list {
            eprintln!("{:>8}  {}", w.hwnd, w.title);
        }
        let w = list.first().expect("no window to capture");
        eprintln!("screen at {} Hz", screen_hz(w.hwnd as u32));
        // the overlay's picture: BGRA at its size
        let mut cap = Capture::new(w.hwnd as u32, (480, 270), BGRA, 60).unwrap();
        let t0 = std::time::Instant::now();
        let (pic, shot) = loop {
            if let Some(p) = cap.newest() {
                break p;
            }
            assert!(t0.elapsed() < Duration::from_secs(3), "no picture");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(pic.size(), (480, 270));
        let age = shot.map(|s| (clock_100ns() - s) as f64 / 10_000.0);
        eprintln!("overlay picture, {age:?} ms old");
        assert!(age.is_some_and(|a| (0.0..1000.0).contains(&a)));
        drop(cap);
        // PC Mirroring's: NV12 1920×1080, encoded, decoded
        let mut cap = Capture::new(w.hwnd as u32, (1920, 1080), NV12, 100).unwrap();
        let t0 = std::time::Instant::now();
        let pic = loop {
            if let Some((p, _)) = cap.newest() {
                break p;
            }
            assert!(t0.elapsed() < Duration::from_secs(3), "no picture");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(pic.size(), (1920, 1080));
        #[cfg(feature = "mirror")]
        {
            use crate::vtenc::{Encoder, Kind};
            let mut enc = Encoder::open(Kind::Hardware, 1920, 1080, 100, 30_000_000, 50_000_000).unwrap();
            enc.encode(&pic, 0, None).unwrap();
            enc.flush();
            let au = enc.take().unwrap().unwrap().au;
            let mut dec = crate::vtdec::Mf::new(crate::h264::Codec::H264, true).unwrap();
            assert_eq!(dec.decode(&au, 7).unwrap(), Some(7));
            let p = dec.picture().unwrap();
            // the window's picture, not a blank one
            let (lo, hi) = p.y.iter().step_by(97).fold((255u8, 0u8), |(lo, hi), &v| (lo.min(v), hi.max(v)));
            eprintln!("encoded {} bytes; decoded luma {lo}..{hi}", au.len());
            assert!(hi > lo + 20);
        }
    }
}
