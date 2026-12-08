// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenG3 contributors
//
// macOS: ScreenCaptureKit linked weakly. The Bridge does not use it, but built
// in one go with the main app (scripts/build-macos-app.sh), openg3-core comes
// with PC Mirroring's capture, which links it; it came with macOS 12.3, and the
// Bridge must still start on macOS 11 (see openg3's build.rs).

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo::rustc-link-arg=-Wl,-weak_framework,ScreenCaptureKit");
    }
}
