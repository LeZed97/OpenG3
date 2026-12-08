// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenG3 contributors

//! OpenG3 Core — the device-facing engine shared by the OpenG3 apps.
//!
//! Everything that talks to the goggles lives here so every app runs the same
//! code:
//!   * [`proc`]   — child-process helpers (no console window, hard timeouts);
//!   * [`adb`]    — a thin wrapper around the Android `adb` executable;
//!   * [`device`] — goggles status (SELinux, mods, persistence, traces);
//!   * [`mods`]   — the installed mods' settings, read and written over ADB;
//!   * [`studio`]  — studio output: settings, the OBS video + OSD servers;
//!   * [`h264`]   — H.264/H.265 bitstream helpers for the studio output;
//!   * [`ts`]     — MPEG-TS muxer and OBS server (`:9100`) for the studio output;
//!   * [`capture`] — the `g3stream` relay protocol read from the goggles;
//!   * [`provision`] — verified push, the write-safety rule, SELinux switch;
//!   * [`gpshook`] — boot persistence: the GPS-HAL `DT_INIT` patch.

pub mod adb;
pub mod capture;
pub mod device;
pub mod duml;
pub mod gpshook;
pub mod h264;
pub mod marker;
pub mod mods;
pub mod proc;
pub mod provision;
pub mod studio;
pub mod ts;
pub mod usb;

/// Shared egui widgets for the desktop apps (status poller, status view, studio
/// settings). Behind the `ui` feature so the engine stays egui-free by default.
#[cfg(feature = "ui")]
pub mod ui;

// The LiveView & Studio window (`mirror` feature, Windows and macOS): the
// OS's own decoders on the graphics hardware (Media Foundation + Direct3D 11 on
// Windows, VideoToolbox on macOS), the stream relayed from the goggles'
// capture, the remote, the window itself, and the OBS window it shares with the
// Bridge.
#[cfg(all(feature = "mirror", any(windows, target_os = "macos")))]
pub mod keys;
#[cfg(all(feature = "mirror", windows))]
pub mod mfdec;
#[cfg(all(feature = "mirror", any(windows, target_os = "macos")))]
pub mod mirror;
#[cfg(all(feature = "mirror", any(windows, target_os = "macos")))]
pub mod nv12;
#[cfg(all(feature = "mirror", any(windows, target_os = "macos")))]
pub mod obs;
#[cfg(all(feature = "mirror", any(windows, target_os = "macos")))]
pub mod stream;
#[cfg(all(feature = "mirror", any(windows, target_os = "macos")))]
pub mod video;
#[cfg(all(feature = "mirror", target_os = "macos"))]
pub mod vtdec;

// The PC-window simulator (`sim` feature, Windows and macOS): capture a PC
// window, fit and encode it on the graphics hardware, and feed it to the
// goggles' sim_receiver.
#[cfg(all(feature = "sim", any(windows, target_os = "macos")))]
pub mod sim;

// The overlay's "PC mirroring" source (`sim` feature, Windows and macOS):
// capture a PC window, downscale it to a small raw picture on the graphics
// hardware, and feed it to the goggles' overlay corner (no encoder — the
// picture is small).
#[cfg(all(feature = "sim", any(windows, target_os = "macos")))]
pub mod overlay_stream;

// Their macOS pieces: ScreenCaptureKit (the window list and capture) and
// VideoToolbox's H.264 encoder.
#[cfg(all(feature = "sim", target_os = "macos"))]
pub(crate) mod sck;
#[cfg(all(feature = "sim", target_os = "macos"))]
pub(crate) mod vtenc;

// End-to-end display-latency estimator for the two PC→goggles paths above. Pure
// arithmetic (no platform code), so it is not Windows-gated and its unit tests
// run under a plain `cargo test --features sim`.
#[cfg(any(feature = "sim", feature = "mirror"))]
pub mod latency;

/// Updates from the GitHub releases, for both apps. Behind the `update`
/// feature so the engine does not pull an HTTP/TLS stack by default.
#[cfg(feature = "update")]
pub mod update;

use std::path::PathBuf;

/// Per-user working directory for OpenG3 (the located `adb`, staging, logs).
///
/// Resolved per-OS so the macOS/Linux ports share one rule:
///   * Windows: `%LOCALAPPDATA%\OpenG3`
///   * macOS:   `~/Library/Application Support/OpenG3`
///   * Linux:   `$XDG_DATA_HOME/OpenG3` (or `~/.local/share/OpenG3`)
pub fn data_dir() -> PathBuf {
    let base = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
    };
    base.unwrap_or_else(std::env::temp_dir).join("OpenG3")
}

/// OpenG3's version: one for the three crates, the apps and the mods they
/// install (stamped on the goggles, see [`device::VERSION_STAMP`]). A release's
/// tag is this version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Parse `x.y.z` (optionally `vX.Y.Z`, with a `-pre`/`+build` suffix) into
/// comparable numbers.
fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    let s = s.trim().trim_start_matches(['v', 'V']);
    let mut it = s.split('.').map(|p| p.split(['-', '+']).next().unwrap_or(p).parse::<u64>().ok());
    Some((it.next()??, it.next()??, it.next().flatten().unwrap_or(0)))
}

/// Is `latest` a newer version than `current`?
pub fn newer_version(latest: &str, current: &str) -> bool {
    matches!((parse_version(latest), parse_version(current)), (Some(l), Some(c)) if l > c)
}

/// A version as shown: `v0.2.0`, from a tag or a version, with or without its `v`.
pub fn shown_version(version: &str) -> String {
    format!("v{}", version.trim().trim_start_matches(['v', 'V']))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(newer_version("v0.2.0", "0.1.0"));
        assert!(newer_version("0.1.1", "0.1.0"));
        assert!(newer_version("1.0.0", "0.9.9"));
        assert!(!newer_version("0.1.0", "0.1.0"));
        assert!(!newer_version("0.1.0", "0.2.0"));
        assert!(!newer_version("garbage", "0.1.0"));
        assert_eq!(parse_version("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("0.1"), Some((0, 1, 0)));
        assert_eq!(parse_version("1.2.3-beta"), Some((1, 2, 3)));
        assert_eq!((shown_version("v0.2.0"), shown_version("0.2.0")), ("v0.2.0".into(), "v0.2.0".into()));
    }
}
