#!/usr/bin/env sh
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright (C) 2026 OpenG3 contributors
# Build the two OpenG3 apps for macOS (Apple silicon) as app bundles, in dist/:
#
#   NDK=/path/to/android-ndk sh scripts/build-macos-app.sh
#
#   dist/OpenG3.app          installer, mod settings, LiveView & Studio
#   dist/OpenG3 Bridge.app   the studio-PC app
#
# Needs: Xcode's command-line tools, Rust with the aarch64-unknown-linux-musl
# target (for the goggles' g3stream), the Android NDK (r27c or newer; Homebrew:
# `brew install --cask android-ndk`, then NDK=/opt/homebrew/share/android-ndk),
# and adb (`brew install --cask android-platform-tools`), copied into each app
# with its NOTICE so the apps need nothing else installed. ADB=/path/to/adb picks
# another one. Without NDK, the goggles' files already built under goggles/ are
# used (the desktop build stops if they are missing).
#
# UNIVERSAL=1 also builds for Intel Macs (rustup target add x86_64-apple-darwin)
# and joins both into universal binaries.
#
# The apps are signed ad hoc (no Apple developer identity), with their bundle
# identifier as their requirement so a rebuild keeps the permissions macOS gave
# (Screen Recording for PC Mirroring): macOS runs them on the Mac that built them. Copied to another Mac, the first launch needs a
# right-click › Open (or `xattr -dr com.apple.quarantine "OpenG3.app"`).
set -e
ROOT=$(cd "$(dirname "$0")/.." && pwd)
[ "$(uname -s)" = Darwin ] || { echo "build-macos-app.sh runs on macOS" >&2; exit 1; }
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/desktop/Cargo.toml" | head -n 1)
DIST="$ROOT/dist"

if [ -n "$NDK" ]; then
    echo "[1/4] goggles mods (NDK)…"
    ( cd "$ROOT/goggles" && NDK="$NDK" sh build.sh )
    echo "[1/4] g3stream helper (aarch64)…"
    ( cd "$ROOT/goggles/g3stream" && cargo build --release )
else
    echo "[1/4] NDK unset: using the goggles' files already built"
fi

echo "[2/4] desktop apps (release)…"
TARGETS=aarch64-apple-darwin
[ -n "$UNIVERSAL" ] && TARGETS="aarch64-apple-darwin x86_64-apple-darwin"
for t in $TARGETS; do
    ( cd "$ROOT/desktop" && cargo build --release --target "$t" -p openg3 -p openg3-bridge )
done

ADB=${ADB:-$(command -v adb || true)}
[ -n "$ADB" ] && [ -f "$ADB" ] || { echo "adb not found: brew install --cask android-platform-tools, or set ADB=" >&2; exit 1; }
ADB=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$ADB")
ADB_NOTICE="$(dirname "$ADB")/NOTICE.txt"

echo "[3/4] icon…"
ICONSET=$(mktemp -d)/OpenG3.iconset
mkdir -p "$ICONSET"
for s in 16 32 128 256; do
    sips -z $s $s "$ROOT/assets/icons/openg3.png" --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
    d=$((s * 2))
    sips -z $d $d "$ROOT/assets/icons/openg3.png" --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
ICNS="$(dirname "$ICONSET")/OpenG3.icns"
iconutil -c icns "$ICONSET" -o "$ICNS"

# bundle <bin> <app name> <bundle id>
bundle() {
    bin=$1; name=$2; id=$3
    app="$DIST/$name.app"
    echo "[4/4] $app"
    rm -rf "$app"
    mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
    set --
    for t in $TARGETS; do set -- "$@" "$ROOT/desktop/target/$t/release/$bin"; done
    if [ $# -gt 1 ]; then
        lipo -create "$@" -output "$app/Contents/MacOS/$bin"
    else
        cp "$1" "$app/Contents/MacOS/$bin"
    fi
    # adb next to the app's binary, where openg3-core's adb::locate looks first
    cp "$ADB" "$app/Contents/MacOS/adb"
    [ -f "$ADB_NOTICE" ] && cp "$ADB_NOTICE" "$app/Contents/Resources/adb-NOTICE.txt"
    cp "$ICNS" "$app/Contents/Resources/OpenG3.icns"
    cp "$ROOT/LICENSE" "$ROOT/NOTICE" "$app/Contents/Resources/"
    cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key><string>en</string>
    <key>CFBundleExecutable</key><string>$bin</string>
    <key>CFBundleIconFile</key><string>OpenG3</string>
    <key>CFBundleIdentifier</key><string>$id</string>
    <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
    <key>CFBundleName</key><string>$name</string>
    <key>CFBundleDisplayName</key><string>$name</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$VERSION</string>
    <key>CFBundleVersion</key><string>$VERSION</string>
    <key>LSMinimumSystemVersion</key><string>11.0</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSHumanReadableCopyright</key><string>OpenG3 contributors, AGPL-3.0-or-later</string>
</dict>
</plist>
PLIST
    # ad hoc signature: the nested adb first, then the bundle. An ad hoc
    # signature's own requirement is the binary's hash, which every build
    # changes: macOS would take each rebuild for another app and drop the
    # Screen Recording permission PC Mirroring needs. The bundle's requirement
    # is its identifier instead, so a rebuild keeps the permission.
    codesign --force --sign - "$app/Contents/MacOS/adb"
    codesign --force --sign - --requirements "=designated => identifier \"$id\"" "$app"
}

mkdir -p "$DIST"
bundle openg3 "OpenG3" org.openg3.app
bundle openg3-bridge "OpenG3 Bridge" org.openg3.bridge
echo "done:"
echo "  $DIST/OpenG3.app"
echo "  $DIST/OpenG3 Bridge.app"
