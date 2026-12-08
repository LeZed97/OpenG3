// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenG3 contributors
//
// Embeds the goggles-side artifacts into the one-click installer. They are
// built from source (goggles/), never committed, and staged into OUT_DIR so
// src/install.rs can `include_bytes!` them: the shipped exe carries everything
// it needs to provision a device in one click.
//
// (adb is embedded by openg3-core's `bundled-adb` feature, see its build.rs.)
//
// Build order (a release script, scripts/build-release.* does both for you):
//   1. cd goggles && NDK=/path/to/android-ndk-r27c sh build.sh   (the C mods)
//   2. cd goggles/g3stream && cargo build --release               (the helper)
//   3. cargo build -p openg3 --release                            (this crate)
//
// Or point OPENG3_PAYLOAD_DIR at a folder holding the goggles-side files.

use std::path::{Path, PathBuf};

/// Goggles-side artifacts: (embedded name, default source path relative to repo root).
const ARTIFACTS: &[(&str, &str)] = &[
    ("openg3_tap.so", "goggles/build/openg3_tap.so"),
    ("g3stream", "goggles/g3stream/target/aarch64-unknown-linux-musl/release/g3stream"),
    ("openg3_studio.sh", "goggles/scripts/openg3_studio.sh"),
    ("openg3_inject.sh", "goggles/scripts/openg3_inject.sh"),
    ("openg3_boot.sh", "goggles/scripts/openg3_boot.sh"),
    ("openg3_loader.so", "goggles/build/openg3_loader.so"),
    ("mod_control.so", "goggles/build/mod_control.so"),
    ("mod_theme.so", "goggles/build/mod_theme.so"),
    ("openg3_bitmap.so", "goggles/build/openg3_bitmap.so"),
    ("sim_receiver", "goggles/build/sim/sim_receiver"),
];

fn main() {
    media_cfgs();
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let repo = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap())
        .join("..")
        .join("..");
    let override_dir = std::env::var_os("OPENG3_PAYLOAD_DIR").map(PathBuf::from);
    println!("cargo:rerun-if-env-changed=OPENG3_PAYLOAD_DIR");

    for (name, rel) in ARTIFACTS {
        let src: PathBuf = match &override_dir {
            Some(d) => d.join(name),
            None => repo.join(rel),
        };
        println!("cargo:rerun-if-changed={}", src.display());
        if !src.is_file() {
            missing_artifact(name, &src);
        }
        std::fs::copy(&src, out.join(name))
            .unwrap_or_else(|e| panic!("staging {name}: {e} (from {})", src.display()));
    }
}

/// Which on-screen video features this build has, from the `media` feature and
/// the target OS (not this script's own, so cross-builds get it right):
///   * `liveview`: the LiveView & Studio window, on the OS's own decoders
///     (Media Foundation on Windows, VideoToolbox on macOS);
///   * `pc_mirroring`: PC Mirroring and the overlay's PC window (capture and
///     encode on the graphics hardware: Windows.Graphics.Capture + Media
///     Foundation on Windows, ScreenCaptureKit + VideoToolbox on macOS).
///
/// On macOS, ScreenCaptureKit is linked weakly: it came with macOS 12.3, and
/// the app (macOS 11 and later) must still start where it is missing — PC
/// Mirroring then says it needs macOS 14 (`openg3_core::sim::availability`).
fn media_cfgs() {
    println!("cargo::rustc-check-cfg=cfg(liveview)");
    println!("cargo::rustc-check-cfg=cfg(pc_mirroring)");
    if std::env::var_os("CARGO_FEATURE_MEDIA").is_none() {
        return;
    }
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if os == "windows" || os == "macos" {
        println!("cargo::rustc-cfg=liveview");
    }
    if os == "windows" || os == "macos" {
        println!("cargo::rustc-cfg=pc_mirroring");
    }
    if os == "macos" {
        println!("cargo::rustc-link-arg=-Wl,-weak_framework,ScreenCaptureKit");
    }
}

fn missing_artifact(name: &str, src: &Path) -> ! {
    panic!(
        "device artifact `{name}` not found at {}.\n\
         Build the goggles side first (or set OPENG3_PAYLOAD_DIR):\n\
           cd goggles && NDK=/path/to/android-ndk-r27c sh build.sh\n\
           cd goggles/g3stream && cargo build --release",
        src.display()
    );
}

