# OpenG3 architecture

<img src="media/architecture.webp" alt="How OpenG3 works: the loader in the goggles, the desktop apps over USB, OBS" width="100%">

Two sides: **the goggles** run OpenG3's own loader and mods, made persistent by a boot hook; **the PC** runs two
apps on one shared engine, talking to the goggles over ADB on USB.

## Goggles side (`goggles/`)

- **Loader** (`goggles/loader`) — OpenG3's own loader, `LD_PRELOAD`-interposed into the goggles' interface process;
  it drives each enabled mod's init/register handshake.
- **Mods** (`goggles/mods`):
  - `control` — the on-device agent: the Settings "Mods" page, video-state commands, USB-C PC mode (DJI's PC OTG
    role), the Studio toggle, and it launches the PC Mirroring receiver.
  - `theme` — interface fonts, menu and OSD themes, text recolour, the crosshair colour, the wallpaper, the overlay
    (the camera or a PC window) and the curved OSD.
  - `studio` — the tap preloaded into the media server: the drone's native stream and the OSD zones for the Studio,
    and the share encoder the LiveView uses.
  - `sim` — the PC Mirroring receiver: the PC's H.264 played through DJI's own hardware video chain.
- **`g3stream`** — a small static aarch64 helper driven over ADB: relays the tapped video to the PC,
  answers clock pings, injects the remote's buttons.
- **Persistence** — a constructor (`DT_INIT`) added to a library that loads at boot runs OpenG3's boot launcher,
  which relaunches the interface with the enabled mods preloaded; a fail counter falls back to a stock boot. Always
  reversible — see [PROVISIONING.md](PROVISIONING.md) and [SAFETY.md](SAFETY.md).

## PC side (`desktop/`)

A Cargo workspace:

- **`openg3-core`** — the engine both apps share: the ADB transport (and, with the `bundled-adb` feature, the
  embedded Windows adb), USB detection and the switch to ADB mode (DUML, WinUSB driver), device status, provisioning
  helpers, the capture and the Studio servers, the shared egui interface (`ui`), and the updater (the release check
  and the self-update). The media code sits behind two features: `mirror` (the LiveView & Studio window and the
  OBS window, decoded with Media Foundation + Direct3D 11 on Windows, VideoToolbox on macOS) and `sim` (PC Mirroring
  and the overlay's PC window: Windows.Graphics.Capture and the graphics card's H.264 encoder, or Windows' software
  one where no card's encoder opens; ScreenCaptureKit and VideoToolbox's encoder on macOS).
- **`openg3`** — the main app: install, reinstall and uninstall with boot persistence, live mod settings, the
  LiveView & Studio window, PC Mirroring and the overlay. It embeds everything the goggles need.
- **`openg3-bridge`** — the studio-PC app: the goggles' status, the Studio output with its OSD items, and the OBS
  window. It switches the goggles to ADB and starts their capture itself, but installs nothing: it expects goggles
  that already carry the mods. No LiveView, no remote, no reboots.

### Links

- **ADB over USB** — control and status, and the single source of truth for "are the goggles connected". The
  goggles come up in their normal USB mode at every boot; the apps switch them to ADB over DUML (interface 4, bound
  to WinUSB on Windows — one prompt, the first time on a PC).
- **The capture** — `g3stream` relays the drone's stream and the OSD zones through an `adb forward` tunnel (a
  `toybox nc` bridge on the goggles): 215 Mbit/s measured on the goggles' USB link, where `adb exec-out` gave 47.
- **The Studio servers** — on the PC, `127.0.0.1` only: the drone's stream as MPEG-TS on **:9100**, the OSD layer
  on **:9101**. The OBS window (Windows) shows both, already decoded, for OBS's *Window Capture*. H.264 goes out as
  received; H.265 with its pictures renumbered (slice headers only): DJI's pictures name a reference one picture
  back while the goggles receive every other one on the ground, which the goggles' own decoder tolerates and
  standard ones do not.
- **PC Mirroring and the overlay** — the PC's pictures go through an `adb forward` and a small bridge on the
  goggles to their receiver. PC Mirroring: H.264 from the graphics card (from Windows' software encoder, on the
  processor, where no card's encoder opens: slower, but PC Mirroring works on every PC), played by the goggles'
  hardware decoder, up to 100 img/s, the goggles' screen refreshing at the PC screen's rate (60 or 100 Hz: each picture on screen
  for the same time). The panel takes its pictures through a bridge chip set up for a few rates, and the device
  tree lists the timings each rate takes: 60 Hz is DJI's own `60_0000HZ_2` timing, set only where that list has it
  (a timing it does not list left the panel white until the goggles restarted). The overlay corner: the window
  scaled by the PC's graphics card, sent as raw I420, drawn by the interface itself at its own pace (about
  50 img/s). The curved OSD bends only what the interface redraws (its update regions, column by column): bending
  it all every frame held the interface, and the corner with it, to about 12 img/s.

### Latency, measured

- **LiveView and the Studio** — the goggles time each picture; their clock is put on the PC's by round trips
  through `g3stream --clock`.
- **PC Mirroring** — the receiver echoes each picture as it hands it to the hardware decoder. Up to the screen,
  whenever the LiveView is open (at once, then every 30 s): for 4 s a small square in the corner turns black and
  white, and the LiveView — which sees the goggles' screen — times each change as the screen shows it. The figure
  shows after the pictures a second and the rate.
- **The overlay** — echoed when the interface takes the picture in. Up to the screen as for PC Mirroring (the
  square in the corner's own top left).

### SELinux

Boot persistence runs under SELinux **enforcing**. The features the PC drives (install, capture, live settings, PC
Mirroring, the overlay) switch it to permissive for the session, with a public technique credited in
[NOTICE](../NOTICE); the next reboot restores enforcing. Nothing of it is persisted.

## Cross-cutting

### Updates

Both apps ask GitHub's Releases API for the newest release at start and then every hour, at most once a day, or
when the footer's **Check for updates** is clicked. A newer release opens a window with its notes: **Update now**,
**Next time**, or **Skip this version** (offered again only by a newer one). **Update now** does the rest by itself:
it downloads the app's own executable from the release, checks its size and the SHA-256 GitHub gives for it, moves
the running executable aside (Windows lets a running program's file be renamed, not replaced), puts the new one in
its place, starts it and closes; the new version removes the old file. Nothing is installed without that click, and
an update waits for a goggles job to end. On other systems, the window opens the release page
(`openg3-core::update`).

The installer stamps the mods with the app's version (an empty `/vendor/openg3/version-X.Y.Z`, written last).
Both apps show it by the mods' status, and when the goggles carry older mods (or mods from before the stamp) the
status turns orange and asks for a reinstall — after an app update, for instance.

**Releasing:** a GitHub release tagged `vX.Y.Z` (the version in `desktop/Cargo.toml`), its notes as its
description, with `openg3.exe` and `openg3-bridge.exe` attached. The releases must be public: the apps ask GitHub
without an account.

### Packaging

Each app is one self-contained executable — no installer, no registry: the main app embeds the goggles' files and
adb, the Bridge embeds adb (on macOS, adb sits in each app bundle instead). Settings live in the user's data folder: `%LOCALAPPDATA%\OpenG3`,
`~/Library/Application Support/OpenG3`, or `$XDG_DATA_HOME/OpenG3`.

### Portability — macOS

The engine, the interface and both apps are cross-platform; only the media backends are per-OS:

| | Windows | macOS |
|---|---|---|
| LiveView & Studio decode (`mirror` feature) | `mfdec.rs`: Media Foundation + Direct3D 11 | `vtdec.rs`: VideoToolbox |
| PC Mirroring, the overlay's PC window (`sim` feature) | `sim/win.rs`, `overlay_stream/win.rs`: Windows.Graphics.Capture + the video processor + a Media Foundation encoder | `sim/mac.rs`, `overlay_stream/mac.rs`: `sck.rs` (ScreenCaptureKit, macOS 14+) + `vtenc.rs` (VideoToolbox encoder) |
| The switch to ADB (DUML on interface 4) | WinUSB driver, installed once | nothing to install |
| adb | embedded (`bundled-adb`), extracted at run time | in the app bundle (`Contents/MacOS/adb`), else Homebrew's or the Android SDK's |
| Packaging | one `.exe` each, self-updating | `scripts/build-macos-app.sh`: two `.app` bundles, signed ad hoc, no self-update |

Both decoders give [`video.rs`](../desktop/openg3-core/src/video.rs) the same interface and NV12 pictures
(`nv12.rs`). VideoToolbox takes its parameter sets out of band, so `vtdec.rs` keeps the stream's SPS/PPS (VPS) and
turns each access unit into length-prefixed NAL units; a stream joined in the middle starts on a grey picture made
in the stream's own SPS (`h264::start_picture`), where Windows starts on a grey IDR of its own.

PC Mirroring's protocol, pacing and figures are shared (`sim.rs`: the tunnel, `Headers` putting the SPS/PPS before
each IDR, `Link` sending the access units and pings; `overlay_stream.rs`: the I420 pictures and their pacing); each OS
brings its capture and encoder. On macOS, ScreenCaptureKit captures the picked window (its CGWindowID stands in for
the HWND) already fitted on the GPU — 1920×1080 NV12 (BT.601, as the Windows video processor makes) for PC Mirroring,
480×270 BGRA for the overlay, black bars keeping the window's shape — and a picture goes to the encoder with no copy.
`vtenc.rs` opens the media engine's real-time mode (Main), else Apple's software encoder (Main, each picture
completed before the next): no frame reordering, 30 Mbit/s with a 50 Mbit/s peak, an IDR every 2 s, as on Windows.
Two things keep the stream within the goggles' decoder, which works on the receiver's 10 buffers as they are (both
found on the goggles: PC Mirroring at ~8 img/s, nothing on screen). The media engine's low-latency mode is not used:
its stream keeps up to 16 reference pictures and says so. And the SPS's level is capped at 4.2: VideoToolbox labels
1080p100 level 5.1 with no VUI bitstream restriction, so the decoder sized its picture buffer for 16 pictures and
held every buffer; at 4.2 (4 pictures) the same stream plays at 100 img/s with nothing dropped. VideoToolbox gives
length-prefixed slices with the SPS/PPS out of band; `vtenc.rs` puts them back in Annex B, the parameter sets before
each key frame, which is what the goggles' `sim_receiver` reads. Its test encodes synthetic pictures with every
encoder that opens and decodes them back with `vtdec.rs`; `sck.rs` has a hands-on test of a real window
(`cargo test -p openg3-core --features sim,mirror -- --ignored sck`, needs the Screen Recording permission).
ScreenCaptureKit needs the user's **Screen Recording** permission, asked for the first time the window list opens;
`scripts/build-macos-app.sh` signs ad hoc with the bundle identifier as the designated requirement (an ad hoc
signature's own is the binary's hash), so a rebuild keeps the permission. ScreenCaptureKit (macOS 12.3)
is linked weakly by both apps' `build.rs`, so they still start on macOS 11, where PC Mirroring says it needs macOS 14.

The main app's `media` feature turns on what the target has (`desktop/openg3/build.rs`): `cfg(liveview)` and
`cfg(pc_mirroring)` on Windows and macOS. `scripts/check.sh` lints both apps and the engine for
`aarch64-apple-darwin` (natively on a Mac, or from Windows and Linux with the NDK's clang).
