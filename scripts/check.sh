#!/usr/bin/env sh
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright (C) 2026 OpenG3 contributors
# Local checks for OpenG3 — everything builds and runs on YOUR machine, not in
# the cloud. Run from the repo root before pushing or cutting a release:
#
#   sh scripts/check.sh                               # desktop only
#   NDK=/path/to/android-ndk-r27c sh scripts/check.sh # + goggles build + macOS check
#
# Gates: clippy (-D warnings), the test suite, and the builds. rustfmt is not
# checked — the project uses a deliberate dense style and does not enforce it.
# The goggles step needs the Android NDK (r27c+) and the Rust target
# aarch64-unknown-linux-musl; it is skipped when NDK is unset. The macOS check
# needs the Rust target aarch64-apple-darwin, and a Mac or the NDK (below).
set -e
ROOT=$(cd "$(dirname "$0")/.." && pwd)

echo "[desktop] clippy (deny warnings)…"
( cd "$ROOT/desktop" && cargo clippy --workspace --all-targets -- -D warnings )

echo "[desktop] test…"
( cd "$ROOT/desktop" && cargo test --workspace )

echo "[desktop] build…"
( cd "$ROOT/desktop" && cargo build --workspace )

# The design-review renders (tests/snapshot.rs) are behind a feature the steps
# above leave off: lint them too, so they never rot unseen. Nothing is rendered.
echo "[desktop] snapshot renders (lint only)…"
( cd "$ROOT/desktop" && cargo clippy -p openg3-core --features snapshot,mirror,update --all-targets -- -D warnings )

# Keep the apps portable (Linux has no media backend; macOS has no PC Mirroring):
# the main app must still compile and lint clean without its `media` feature.
# Runs from any host — it just disables the per-OS video features.
echo "[desktop] portable build (no media backend)…"
( cd "$ROOT/desktop" && cargo clippy -p openg3 --no-default-features --all-targets -- -D warnings )

# The real macOS check: the apps and the engine linted for aarch64-apple-darwin,
# where code under cfg(windows) is left out (unlike the step above). Clippy
# never links, so no macOS SDK is needed — only a C compiler for the objects of
# `ring` (the update check's TLS): Xcode's on a Mac; elsewhere the NDK's clang,
# with ring's no-libc mode and a stub of the one Apple header it reads.
MAC=aarch64-apple-darwin
mac_clippy() {
    cd "$ROOT/desktop"
    # the apps as shipped on a Mac (LiveView & Studio on VideoToolbox), and without media
    cargo clippy -p openg3 -p openg3-bridge --target $MAC --all-targets -- -D warnings
    cargo clippy -p openg3 -p openg3-bridge --no-default-features --target $MAC --all-targets -- -D warnings
    cargo clippy -p openg3-core --features ui,update,mirror --target $MAC --all-targets -- -D warnings
}
if ! rustup target list --installed 2>/dev/null | grep -qx "$MAC"; then
    echo "[desktop] macOS check skipped — rustup target add $MAC"
elif [ "$(uname -s)" = Darwin ]; then
    echo "[desktop] macOS check…"
    ( mac_clippy )
elif [ -n "$NDK" ]; then
    echo "[desktop] macOS check (cross, the NDK's clang for ring)…"
    (
        case "$(uname -s)" in
            MINGW*|MSYS*|CYGWIN*) HOST=windows-x86_64; EXE=.exe ;;
            *)                    HOST=linux-x86_64;   EXE= ;;
        esac
        BIN="$NDK/toolchains/llvm/prebuilt/$HOST/bin"
        SDK=$(mktemp -d)
        trap 'rm -rf "$SDK"' EXIT
        mkdir -p "$SDK/usr/include"
        printf '%s\n' '#pragma once' '#define TARGET_OS_MAC 1' '#define TARGET_OS_OSX 1' \
            '#define TARGET_OS_IPHONE 0' > "$SDK/usr/include/TargetConditionals.h"
        SDK_ARG=$SDK
        # the compiler is a Windows program under Git Bash: give it C:/ paths
        if command -v cygpath >/dev/null 2>&1; then
            BIN=$(cygpath -m "$BIN")
            SDK_ARG=$(cygpath -m "$SDK")
        fi
        export CC_aarch64_apple_darwin="$BIN/clang$EXE" AR_aarch64_apple_darwin="$BIN/llvm-ar$EXE"
        export CFLAGS_aarch64_apple_darwin="--target=arm64-apple-macosx11.0 -DRING_CORE_NOSTDLIBINC=1"
        export SDKROOT="$SDK_ARG"
        mac_clippy
    )
else
    echo "[desktop] macOS check skipped — set NDK=… (its clang builds ring's objects), or run on a Mac"
fi

if [ -n "$NDK" ]; then
    echo "[goggles] mods (NDK)…"
    ( cd "$ROOT/goggles" && NDK="$NDK" sh build.sh )
    echo "[goggles] g3stream (aarch64)…"
    ( cd "$ROOT/goggles/g3stream" && cargo build --release )
else
    echo "[goggles] skipped — set NDK=/path/to/android-ndk-r27c to include the on-device build"
fi

echo "all checks passed."
