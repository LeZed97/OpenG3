<div align="center">

<img src="docs/media/hero.webp" alt="OpenG3 — the open-source modding platform for the DJI Goggles 3" width="100%">

<br><br>

<a href="LICENSE"><img alt="License: AGPL-3.0" src="https://img.shields.io/badge/license-AGPL--3.0-FF9628?style=for-the-badge&labelColor=1B1924"></a>
<a href="#get-started"><img alt="Windows: ready" src="https://img.shields.io/badge/windows-ready-FF9628?style=for-the-badge&labelColor=1B1924"></a>
<a href="#on-a-mac"><img alt="macOS: beta" src="https://img.shields.io/badge/macos-beta-FF9628?style=for-the-badge&labelColor=1B1924"></a>
<a href="#get-started"><img alt="Goggles 3 firmware 01.00.1600" src="https://img.shields.io/badge/goggles_3-fw_01.00.1600-FF9628?style=for-the-badge&labelColor=1B1924"></a>
<a href="#build-from-source"><img alt="Built with Rust and C" src="https://img.shields.io/badge/built_with-rust_%C2%B7_c-FF9628?style=for-the-badge&labelColor=1B1924"></a>

**[Why OpenG3](#why-openg3)** &nbsp;·&nbsp; **[A word from the author](#a-word-from-the-author)** &nbsp;·&nbsp; **[Features](#features)** &nbsp;·&nbsp; **[Desktop suite](#the-desktop-suite)** &nbsp;·&nbsp; **[Studio for OBS](#studio-for-obs)** &nbsp;·&nbsp; **[How it works](#how-it-works)** &nbsp;·&nbsp; **[The mods](#the-mods)** &nbsp;·&nbsp; **[Help wanted](#help-wanted)** &nbsp;·&nbsp; **[Get started](#get-started)** &nbsp;·&nbsp; **[Buy me a coffee](#buy-me-a-coffee)** &nbsp;·&nbsp; **[Download](#download)** &nbsp;·&nbsp; **[Build from source](#build-from-source)** &nbsp;·&nbsp; **[Contributing](#contributing)** &nbsp;·&nbsp; **[Contact](#contact)** &nbsp;·&nbsp; **[Safety & legal](#safety--legal)** &nbsp;·&nbsp; **[Credits](#credits)** &nbsp;·&nbsp; **[License](#license)**

</div>

<br>

## Why OpenG3

The Goggles 3 are a superb FPV display with a closed interface. OpenG3 opens it up — **safely, reversibly, and
without redistributing DJI's firmware or libraries.**

**Persistence is the key that opens everything else.** The hard part was never a theme or a video stream: it was
getting code of our own to load inside the goggles **at every boot** — with nothing plugged in, under the goggles' own
security policy — and being able to take it all back out. OpenG3 does exactly that: its own **mod loader**, started at
every boot, guarded by a watchdog, removable in one click.

Once that door is open, **almost anything the goggles' hardware can do becomes possible as a mod.** The themed
interface, LiveView, the Studio, PC Mirroring, the overlay and the warning filter are only the **first mods** on that
foundation: a new feature is a new mod, not a new way into the device.

<img src="docs/media/mods-menu.webp" alt="The Mods menu OpenG3 adds to the goggles' own settings" width="100%">

## A word from the author

I started OpenG3 on **18 November 2026**, with one goal above all: mods that survive a reboot. Getting my own code to
load in the goggles at every start — with no PC, under their own security policy, and with a safe way back to stock —
took most of that time. It is the part I am proudest of, and to my knowledge this is the **first open-source boot
persistence for the DJI Goggles 3**.

I am making the project public earlier than I planned. I knew a team was working on a project similar to mine, and my
goal was to release OpenG3 as open source, **analog video mode** included, before them. They released their analog
mode a few days ago, so I preferred to publish now — to be sure to be the first to document the boot persistence
publicly. The rest of the work was done anyway: all that was left was the analog mode, and perhaps polishing PC
Mirroring into something truly perfect, even though it already works very well.

To be clear: I did all of this on my own, and I really wanted to think it through my own way. OpenG3 comes from my
own research on my own goggles; the few public sources it builds on are credited [below](#credits).

I may pick the analog mode up again in **early January 2027**. Until then, my research is in
[docs/ANALOG.md](docs/ANALOG.md): if you get it working on your side, a pull request is very welcome.

I only had one **DJI Avata 2** and one pair of **Goggles 3** on hand to test all of this. So I have not checked that everything — the themes, the OSD and the rest — works as it should with the **O4 Air Unit Pro** or
the other drones and air units the goggles pair with. If anyone wants to take that part on with a pull request, I
would be delighted.

## Features

<table>
<tr>
<td width="33%" valign="top">
<img src="docs/media/icons/persist.svg" width="40" alt=""><br>
<b>Persistent mods</b><br>
The mods load themselves at every boot — no PC, nothing to re-run — for about 5 seconds more boot time. A watchdog
falls back to stock if a boot goes wrong, and one click puts the original goggles back.
</td>
<td width="33%" valign="top">
<img src="docs/media/icons/themes.svg" width="40" alt=""><br>
<b>Themes &amp; OSD</b><br>
Menu and OSD themes, free fonts, font colours, a curved OSD, the crosshair colour and your own wallpaper — from the
app or the goggles' own <i>Mods</i> menu, applied live.
</td>
<td width="33%" valign="top">
<img src="docs/media/icons/liveview.svg" width="40" alt=""><br>
<b>LiveView &amp; remote</b><br>
The goggles' screen live on the PC, H.264 and H.265 decoded on the graphics card, with an on-screen remote for the
goggles' buttons.
</td>
</tr>
<tr>
<td width="33%" valign="top">
<img src="docs/media/icons/studio.svg" width="40" alt=""><br>
<b>Studio for OBS</b><br>
The drone's own stream, not re-encoded (over 60 Mbit/s once armed), plus a transparent layer with only the OSD
items you pick.
</td>
<td width="33%" valign="top">
<img src="docs/media/icons/mirroring.svg" width="40" alt=""><br>
<b>PC Mirroring</b><br>
Any PC window, full screen in the goggles at up to 100 img/s — the goggles' screen switches to 60 or 100 Hz to
match your PC's, encoded on your graphics card and played by the goggles' own video chain. Made for simulators.
</td>
<td width="33%" valign="top">
<img src="docs/media/icons/overlay.svg" width="40" alt=""><br>
<b>Overlay</b><br>
The goggles' own camera — or a PC window, up to 60 img/s — in a corner over the interface.
</td>
</tr>
<tr>
<td width="33%" valign="top">
<img src="docs/media/icons/warnings.svg" width="40" alt=""><br>
<b>Warning filter</b><br>
Choose which of DJI's warning pop-ups to hide: one On/Off switch per message in the goggles' <i>Mods</i> menu.
Every message shows until you turn it off, and your choices survive reboots.
</td>
<td width="33%" valign="top">
<img src="docs/media/icons/usbc.svg" width="40" alt=""><br>
<b>USB-C PC mode</b><br>
One USB-C ↔ USB-C cable for both data and charging, for long sessions — switched on from the goggles' <i>Mods</i>
menu.
</td>
<td width="33%" valign="top">
<img src="docs/media/icons/latency.svg" width="40" alt=""><br>
<b>Measured latency</b><br>
LiveView, the drone's video, the Studio (in its OBS figures too), PC Mirroring and the overlay each show their delay
live, in milliseconds — and PC Mirroring, full screen or in the overlay, is measured all the way to the goggles'
screen while LiveView is open.
</td>
</tr>
</table>

## The desktop suite

<img src="docs/media/suite.webp" alt="OpenG3 and OpenG3 Bridge side by side" width="100%">

| App | For | What it does |
|---|---|---|
| **OpenG3** | your PC | Installs the mods with boot persistence and removes them cleanly · every mod setting, applied live · LiveView & Studio · PC Mirroring · the overlay |
| **OpenG3 Bridge** | the studio PC | **The Studio stream, and nothing else.** The goggles' status, the OSD items you pick and the OBS window — no install, no mod settings, no LiveView, no remote, no reboots. It switches the goggles to ADB and starts their capture itself — and stops it again when you stop the output or close the app: plug in goggles that carry the mods and go live |

Both are single executables with everything inside (adb included) and share one engine — **OpenG3 Core**. They
**update themselves**: a new release opens a window with its notes, and **Update now** downloads it, checks it,
swaps it in and reopens the app — nothing is installed without that click. Both also show the **version of the mods**
on the goggles, in orange when it is older than the app.

**OpenG3 Bridge is deliberately minimal.** It manages one thing — the Studio stream to OBS — so there is nothing to
learn and nothing to break: a light, simple app you can hand to a professional operator or a control room. Plug in
goggles that already carry the mods, pick the OSD items, go live. All the install, tuning and flight controls live in
the main app, out of the operator's way.

## Studio for OBS

<img src="docs/media/studio.webp" alt="Both OpenG3 and OpenG3 Bridge open the same OpenG3 Studio window for OBS" width="100%">

The Studio serves the drone's video **exactly as the goggles receive it** — H.264 or H.265, not re-encoded — and a
separate transparent layer with **only the OSD items you choose**, in the goggles' look or a colour of yours. Three
ways to bring it into OBS:

| In OBS | Source | Why |
|---|---|---|
| **The OBS window** | *Window Capture* → “OpenG3 Studio” | The most responsive: video and items already assembled and decoded on the GPU, a few tens of milliseconds behind the goggles |
| **The video** | *Media Source* → `tcp://127.0.0.1:9100` | The exact original stream (MPEG-TS) — OBS's player buffers about a second |
| **The OSD layer** | *Browser*, 1920×1080 → `http://127.0.0.1:9101` | A transparent layer, above the video |

- OBS can join at any time, even in flight. **Start picture** restarts the stream from a full picture when it is
  damaged or a player is waiting (the goggles' video freezes for half a second: drone on the ground).
- The **transmission figures** — codec, picture size, img/s, Mbit/s and latency — can be shown over the video, as an
  OSD item of their own.
- While a menu or a dialog covers the OSD on the goggles, the items keep their last picture.
- Both servers listen on **this PC only** (`127.0.0.1`).
- The drone throttles its bitrate on the ground; the full rate kicks in once it is armed.

## How it works

<img src="docs/media/architecture.webp" alt="How OpenG3 works: the loader in the goggles, the desktop apps over USB, OBS" width="100%">

- **The loader.** OpenG3's own loader is preloaded (`LD_PRELOAD`) into the goggles' interface process and starts
  each mod; the mods change the interface by interposing its functions. No firmware image is flashed, and DJI's
  radio link is never touched.
- **Boot persistence.** A small constructor is added to a library the goggles load at boot. That library is DJI's,
  so OpenG3 never ships it: the installer pulls **your own** copy, checks it is exactly the one it knows (SHA-256),
  patches it on your PC and pushes it back. A boot watchdog falls back to stock if the interface does not come up,
  and **Uninstall** puts the original back.
- **The link to the PC.** Everything goes over ADB on USB. The goggles come up in their normal USB mode at every
  boot; the apps switch them to ADB through DJI's own USB interface (the first time on a PC, Windows asks once to
  install the WinUSB driver).

More in [ARCHITECTURE.md](docs/ARCHITECTURE.md) and [PROVISIONING.md](docs/PROVISIONING.md).

## The mods

Every feature is a **mod**: a small library the loader preloads into one of the goggles' own processes. Each one can
be switched on or off on its own, and they only change the goggles by interposing their functions — no firmware is
flashed, the radio is never touched.

### Foundation — what makes everything else possible

| Mod | Runs in | What it does |
|---|---|---|
| **Boot persistence** | every boot | A small constructor, added to your own copy of a library the goggles load at boot, starts OpenG3's launcher; a watchdog falls back to stock if the interface does not come up, and one click puts the original back. |
| **Loader** · `openg3_loader.so` | the interface (`dji_glasses`) | Preloaded ahead of the mods, it starts each one and gives them the goggles' *Settings › Mods* menu. It injects nothing itself. |

### Interface

| Mod | Runs in | What it does |
|---|---|---|
| **Control** · `mod_control.so` | the interface | The goggles' own *Settings › Mods* page — appearance, overlay, Studio output, USB-C PC mode — and the **warning filter**: one On/Off switch per DJI warning message seen so far, everything shown until you turn it off. It also switches the USB-C role and starts the PC Mirroring player. |
| **Theme** · `mod_theme.so` | the interface | Fonts, menu and OSD themes, text colours, the curved OSD and the crosshair colour; replaced fonts keep DJI's metrics, so no layout ever moves. It also draws the overlay corner (camera or PC window) and copies the OSD items the Studio sends. |
| **Wallpaper** · `openg3_bitmap.so` | the interface | Your own home-screen picture: DJI's read-only interface images are served from a writable copy when you set one. |

### Video

| Mod | Runs in | What it does |
|---|---|---|
| **Tap** · `openg3_tap.so` | the media server (`dji_media_server`) | The source of LiveView and the Studio: it copies frames out of DJI's own video pipeline to one local reader — never re-encoding them, never making DJI's threads wait. |
| **PC Mirroring player** · `sim_receiver` | its own process | Plays a PC window full screen through the goggles' hardware decoder and display plane, at up to 100 img/s. |
| **Relay** · `g3stream` | its own process, over ADB | Carries the tapped video and the OSD items to the PC, answers the latency clock, and presses the goggles' buttons for the on-screen remote. |

### How the video flows — LiveView & Studio

```text
  Drone ───── O4 radio ─────▶  DJI Goggles 3
                                     │
                                     ▼
                              dji_media_server  ◀──  openg3_tap.so  (OpenG3 mod)
                                     │               copies two points of DJI's own
                                     │               pipeline: never re-encodes them,
                                     │               never makes DJI wait
               ┌─────────────────────┴─────────────────────┐
               ▼                                           ▼
        share encoder                            drone's video, as received
   (DJI's LiveView, re-encoded)                (H.264 / H.265, untouched)
               └─────────────────────┬─────────────────────┘
                                     ▼
                 g3stream --capture  (+ the OSD items, from mod_theme)
                                     │
                                     │  adb forward tunnel · one USB stream
                                     ▼
                             PC · OpenG3 Core
               ┌─────────────────────┴─────────────────────┐
               ▼                                           ▼
           LiveView                                     Studio
     decoded on the GPU                   :9100  video (MPEG-TS), as received
     window + on-screen remote            :9101  OSD layer (your picked items)
                                          OBS window (decoded, items placed)
                                                           │
                                                           ▼
                                                          OBS
```

- **LiveView** is DJI's share encoder: the goggles re-encode their screen for it, and OpenG3 caps its bitrate so
  the cable keeps room for the Studio.
- **The Studio** is the drone's own stream, untouched — the exact H.264 or H.265 the goggles received, over
  60 Mbit/s once the drone is armed.
- **One relay carries both**, LiveView first, so the preview stays responsive. With the Studio off, the drone's
  frames are not sent — only their size and timing, so the PC still shows the drone's frame rate, bitrate and latency.

## Help wanted

OpenG3 does what I set out to do. Here is what is left — if you want to take one on, open an issue to say so, then
send a pull request ([CONTRIBUTING.md](CONTRIBUTING.md) first):

| What | Where to start |
|---|---|
| **macOS reports** | Both apps run on Apple silicon Macs, PC Mirroring included ([On a Mac](#on-a-mac)), tried on one M3 MacBook with Goggles 3: reports from other Macs, and from the overlay's PC window, are very welcome. |
| **Analog video mode** | Display only, no RF. My research so far is in [ANALOG.md](docs/ANALOG.md); I may pick it up again in early January 2027, and a pull request that gets there first is very welcome. |
| **Import your own themes** | Menu and OSD themes of your own, picked from the app and pushed to the goggles like the built-in ones ([assets/themes](assets/themes)). |
| **Import your own fonts** | Fonts of your own added to the library the installer puts on the goggles ([assets/fonts](assets/fonts)). |
| **Goggles N3 and Goggles 2** | The same mods on DJI's other goggles: their firmware, their libraries' functions and their boot differ. |

## Get started

> [!NOTE]
> Get the apps from the [latest release](#download), or build them [from source](#build-from-source).

**You need** a Windows 10 or 11 PC, DJI Goggles 3 on firmware **01.00.1600**, and a **USB-A to USB-C** data cable
(plus OBS Studio for the Studio).

**About your PC.** OpenG3 was developed on a PC with an AMD Radeon graphics card. PC Mirroring uses whichever H.264
encoder the graphics card offers — NVIDIA, AMD or Intel — and, where none will open, Windows' own software encoder,
slower but on every PC; the app shows which one it uses. Feedback from Intel and NVIDIA PCs is very welcome.
PC Mirroring at 100 img/s needs Windows 11 24H2 or later (older versions capture a window at about 60 img/s at most),
and OpenG3's own video windows decode the drone's H.265 video with Microsoft's *HEVC Video Extensions* (Microsoft
Store; already there on many PCs).

> [!TIP]
> **Install with a USB-A to USB-C cable.** Out of the box the goggles' USB-C port works the other way round — it
> sends their video *to* a phone — so a USB-C to USB-C cable does not connect them to a PC. Once the mods are in,
> turn on **USB-C PC mode**: from then on a USB-C to USB-C cable carries both data and charging.

1. **Plug the goggles in, power them on, and open OpenG3.**
2. **First time on this PC?** Click **Switch to ADB mode** and accept the one Windows prompt (the WinUSB driver).
   From then on, OpenG3 switches the goggles to ADB by itself.
3. **Install mods + persistence.** The goggles reboot with the mods — and keep them at every boot, which takes about
   5 seconds longer than a stock boot. The installer first checks your goggles' library against the one it knows,
   and stops before changing anything if it differs.
4. **Make them yours** in *Mod settings* or in the goggles' own *Settings › Mods*: themes, fonts, colours, the OSD,
   your wallpaper, the overlay, USB-C PC mode, and the warnings you want hidden.
5. **LiveView & Studio.** Click **Open LiveView & Studio** in OpenG3. Leave **Studio output** (*Settings › Mods* on
   the goggles) **Off**: the capture behind LiveView and the Studio then does not run all the time, which saves the
   goggles' resources. It starts by itself when you open LiveView or the Studio, and stops when you close them.
6. **Going live from a studio PC?** Run **OpenG3 Bridge** there: it connects to the modded goggles and serves OBS.
7. **A new version?** The apps offer it themselves: click **Update now** and the app downloads it, checks it,
   replaces itself and reopens. Then look at the mods' status, at the top: it shows the version the mods were
   installed with and turns orange when it is older than the app — click **Reinstall mods** in OpenG3 (your
   settings are kept), so the goggles get the mods that match the app.
8. **Changed your mind?** **Uninstall, clean & reboot** removes every OpenG3 file and puts the original library back:
   the goggles boot stock. A reflash with DJI Assistant remains the ultimate recovery.

## Buy me a coffee

OpenG3 is free, and built on my own time. If it is useful to you, a coffee helps keep it going:

<a href="https://paypal.me/zedperf"><img alt="Buy me a coffee on PayPal" src="https://img.shields.io/badge/buy_me_a_coffee-paypal.me%2Fzedperf-FF9628?style=for-the-badge&logo=paypal&logoColor=white&labelColor=1B1924"></a>

**[paypal.me/zedperf](https://paypal.me/zedperf)** — thank you!

## Download

**[Download OpenG3 and OpenG3 Bridge from the latest release](https://github.com/LeZed97/OpenG3/releases/latest)** —
`openg3.exe` and `openg3-bridge.exe`, for Windows 10 and 11. Each is a single file with everything inside: nothing to
install, and they update themselves from then on.

The executables are not code-signed, so on first launch Windows SmartScreen may say *Windows protected your PC*:
click **More info**, then **Run anyway**.

## Build from source

You need Rust (stable) with the `aarch64-unknown-linux-musl` target, the Android NDK **r27c**, and a POSIX shell
(Git Bash on Windows).

```sh
# the release: the goggles' mods, then the two desktop apps that embed them
NDK=/path/to/android-ndk-r27c sh scripts/build-release.sh

# every check, run locally before pushing (there is no cloud CI)
NDK=/path/to/android-ndk-r27c sh scripts/check.sh
```

`check.sh` runs clippy with `-D warnings`, the tests and the builds — including a build without the media code
and, with the `aarch64-apple-darwin` target installed, a **macOS compile check** of both apps (natively on a Mac, or
from Windows and Linux with the NDK's clang).

### On a Mac

Both apps run on Apple silicon Macs (M1 and later, macOS 11+): the installer, the mod settings, the switch to ADB (no
driver needed on a Mac) and LiveView & Studio, decoded by VideoToolbox on the chip's media engine. **PC Mirroring and
the overlay's PC window** need macOS 14 or later: ScreenCaptureKit captures the window and the chip's media engine
encodes it (VideoToolbox). The first time you open the window list, macOS asks for the **Screen Recording**
permission (System Settings › Privacy & Security › Screen & System Audio Recording; turn OpenG3 on, then reopen it);
a rebuild keeps it. Tried with Goggles 3 on an M3 MacBook: the picture plays with nothing dropped, at the window's own
rate up to the goggles' 100 img/s. To build the two app bundles:

```sh
brew install --cask android-ndk android-platform-tools
rustup target add aarch64-unknown-linux-musl
NDK=/opt/homebrew/share/android-ndk sh scripts/build-macos-app.sh
open dist/OpenG3.app
```

This gives `dist/OpenG3.app` and `dist/OpenG3 Bridge.app`, each with adb inside, signed ad hoc for the Mac that built
them (on another Mac, the first launch needs a right-click › **Open**). `UNIVERSAL=1` adds Intel Macs. They do not
update themselves: build them again from a newer checkout. For the Studio's OBS window, OBS's *macOS Screen Capture*
source captures the "OpenG3 Studio" window.

### Repository layout

| Path | What |
|---|---|
| [`desktop/openg3`](desktop/openg3) | The main app — installer, mod settings, LiveView & Studio, PC Mirroring |
| [`desktop/openg3-bridge`](desktop/openg3-bridge) | The studio-PC app |
| [`desktop/openg3-core`](desktop/openg3-core) | The shared engine: ADB and USB, the Studio, the shared interface, GPU decode, the updates |
| [`goggles`](goggles) | The on-device loader and mods (C, Android NDK) and the `g3stream` relay (Rust) |
| [`assets`](assets) | Free fonts (SIL OFL), themes, the wallpaper and the icon |
| [`docs`](docs) | Architecture, provisioning, safety, the analog research |

## Contributing

Issues and pull requests are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md) first: English only, never any DJI
firmware or library, the anti-brick rules of [SAFETY.md](docs/SAFETY.md), and `sh scripts/check.sh` before you push.

## Contact

Questions, ideas, or want to take on one of the [Help wanted](#help-wanted) items? Open an issue, or reach me through
**[linktr.ee/zedperf](https://linktr.ee/zedperf)** — I am most active on Instagram.

## Safety & legal

- **No DJI firmware or library is redistributed** — every install works from the user's own goggles.
- **Reversible by design** — a restore-to-stock path always exists, and DJI Assistant remains the ultimate recovery.
- **Out of scope** — defeating signed firmware, modifying the radio, or changing RF behaviour.

[SAFETY.md](docs/SAFETY.md) has the anti-brick rules and the scope boundary.

## Credits

OpenG3's loader, mods, Studio, mirroring, theming, warning filter, USB-C PC mode and persistence are original work. It
builds on public community research by **knpuma** (the LiveView share-session protocol), **EVilm1** (the custom OSD
design the built-in OSD themes are redrawn after) and **toolya** (the session-only SELinux switch) — the full
attributions are in [NOTICE](NOTICE).

## License

**AGPL-3.0-or-later** — see [LICENSE](LICENSE). Strong copyleft by choice: any distributed or network-served
derivative stays open source under the same license.

<br>

<div align="center">
<img src="assets/icons/openg3.png" width="52" alt="OpenG3"><br>
<sub>Made by the OpenG3 contributors, for FPV pilots.</sub>
</div>
