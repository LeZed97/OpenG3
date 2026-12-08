// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenG3 contributors

//! OpenG3 — the main control app.
//!
//! Live device status, the switch from normal USB mode to ADB, the persistent
//! install of the interface mods and its one-button removal (wipe + reboot to
//! a clean stock device), the mods' settings, and the LiveView & Studio window
//! (the goggles' screen with their remote, and the Studio output to OBS). Everything the goggles need is embedded in this exe.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod install;
mod theme;
mod wallpaper;

use std::sync::{Arc, Mutex};
use std::time::Duration;
#[cfg(liveview)]
use std::time::Instant;

use eframe::egui;
use openg3_core::adb::{self, Adb};
use openg3_core::ui::{self, Poller};
#[cfg(liveview)]
use openg3_core::mirror::{self, Hooks, MirrorWindow};
#[cfg(liveview)]
use openg3_core::capture;
#[cfg(pc_mirroring)]
use openg3_core::{overlay_stream, sim};
use openg3_core::{duml, mods, studio, usb};

const RED: egui::Color32 = egui::Color32::from_rgb(0xFF, 0x5A, 0x4D);
const GREEN: egui::Color32 = egui::Color32::from_rgb(0x3F, 0xC7, 0x6A);
/// What a PC→goggles stream's figures are, on hover (full screen and overlay).
#[cfg(pc_mirroring)]
const FIGURES_TIP: &str = "Pictures sent a second, the stream's rate, and the latency: from the PC drawing \
     the window to the goggles' screen showing it. That one is measured through the LiveView, which sees the \
     goggles' screen: every 30 s while it is open, a small square in the top-left corner of the mirrored \
     picture turns black and white for 4 s, and the LiveView times each change (its own capture encodes the \
     screen first, so the figure errs a few milliseconds high, never low). Until then, the latency shown is \
     up to where the goggles take the picture in (their decoder, or the interface for the overlay).";
/// How often the latency to the goggles' screen is measured again while the
/// LiveView shows that screen.
#[cfg(pc_mirroring)]
const REMEASURE: Duration = Duration::from_secs(30);

fn main() -> eframe::Result<()> {
    // Headless install commands (no window): `openg3 install-mods` / `install-studio`.
    if let Some(cmd) = std::env::args().nth(1) {
        std::process::exit(run_cli(&cmd));
    }
    let mut viewport = egui::ViewportBuilder::default()
        // wide enough for the Menu and OSD settings side by side
        .with_inner_size([860.0, 860.0])
        .with_min_inner_size([520.0, 560.0]);
    if let Some(icon) = ui::app_icon() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        // a picture is shown as soon as it is drawn, without waiting for the
        // screen's next refresh (up to one refresh less latency in the
        // LiveView; the app only repaints when something changes)
        vsync: false,
        ..Default::default()
    };
    eframe::run_native("OpenG3", options, Box::new(|cc| Ok(Box::new(MainApp::new(cc)))))
}

/// Run a headless command and return its process exit code.
fn run_cli(cmd: &str) -> i32 {
    let adb = Arc::new(Adb::new(adb::bundled()));
    adb.start_server();
    let log = |m: String| println!("{m}");
    match cmd {
        "install-mods" => match install::install_mods(&adb, &log) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        },
        "start-mods" => match install::launch_mods(&adb, &log) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        },
        "stop-mods" => {
            install::stop_mods(&adb, &log);
            0
        }
        "install-persist" => match install::install_persist(&adb, &log, true, &|_| {}) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        },
        // re-push the persistent mods over an existing install, keeping the
        // user's settings, with no reboot (the UI reloads them on its next
        // restart). Used to swap in freshly-built mods during development.
        "reinstall-persist" => match install::reinstall_persist(&adb, &log) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        },
        "remove-persist" => {
            install::remove_persist(&adb, &log);
            0
        }
        "reboot" => match install::reboot(&adb, &log) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        },
        "install-studio" => {
            let zones = studio::Settings::load().look().zones;
            match install::enable_studio(&adb, &zones, &log) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("error: {e}");
                    1
                }
            }
        }
        "switch-adb" => match duml::switch_to_adb(&log) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        },
        "install-winusb" => match usb::install_winusb_iface4(&log) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        },
        other => {
            eprintln!("unknown command: {other}");
            eprintln!("usage: openg3 [install-mods|start-mods|stop-mods|install-persist|reinstall-persist|remove-persist|reboot|install-studio|switch-adb|install-winusb]");
            2
        }
    }
}

/// A background device action (ADB is slow), reporting status into the UI. Only
/// one runs at a time.
struct Job {
    status: Arc<Mutex<String>>,
    /// for a job that reports how far it is (an install): its title and
    /// progress (0.0 to 1.0), shown instead of its log
    progress: Option<(&'static str, Arc<Mutex<f32>>)>,
    result: Arc<Mutex<Option<Result<(), String>>>>,
}

impl Job {
    fn spawn(
        ctx: egui::Context,
        work: impl FnOnce(&dyn Fn(String)) -> Result<(), String> + Send + 'static,
    ) -> Self {
        Self::start(ctx, None, move |log, _| work(log))
    }

    /// A job shown as `title` and a percentage only, however much it logs.
    fn spawn_progress(
        ctx: egui::Context,
        title: &'static str,
        work: impl FnOnce(&dyn Fn(String), &dyn Fn(f32)) -> Result<(), String> + Send + 'static,
    ) -> Self {
        Self::start(ctx, Some(title), work)
    }

    fn start(
        ctx: egui::Context,
        title: Option<&'static str>,
        work: impl FnOnce(&dyn Fn(String), &dyn Fn(f32)) -> Result<(), String> + Send + 'static,
    ) -> Self {
        let status = Arc::new(Mutex::new("Working…".to_string()));
        let progress = Arc::new(Mutex::new(0.0f32));
        let result = Arc::new(Mutex::new(None));
        let (s, p, r, c) = (status.clone(), progress.clone(), result.clone(), ctx);
        std::thread::spawn(move || {
            let log = |m: String| {
                *s.lock().unwrap() = m;
                c.request_repaint();
            };
            let report = |v: f32| {
                *p.lock().unwrap() = v.clamp(0.0, 1.0);
                c.request_repaint();
            };
            let res = work(&log, &report);
            *r.lock().unwrap() = Some(res);
            c.request_repaint();
        });
        Self { status, progress: title.map(|t| (t, progress)), result }
    }

    /// The live status line while running ("Installing… 42%" for a job with
    /// progress), or `None` once finished.
    fn running_status(&self) -> Option<String> {
        if self.result.lock().unwrap().is_some() {
            return None;
        }
        Some(match &self.progress {
            Some((title, p)) => format!("{title}… {:.0}%", *p.lock().unwrap() * 100.0),
            None => self.status.lock().unwrap().clone(),
        })
    }
}

/// What the settings thread brings back: the mods' settings, and the previews of
/// DJI's wallpaper and the custom one.
type SettingsRead = (mods::Settings, Option<egui::ColorImage>, Option<egui::ColorImage>);

/// The goggles action waiting for the user's confirmation.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Confirm {
    Install,
    /// a clean re-push of every mod over already-installed mods (keeps settings)
    Reinstall,
    Uninstall,
}

struct MainApp {
    poller: Poller,
    updater: ui::Updater,
    adb: Arc<Adb>,
    /// the LiveView & Studio window, while it is open (`liveview`: Windows, macOS)
    #[cfg(liveview)]
    mirror: Option<MirrorWindow>,
    /// the app closes once the LiveView & Studio window's capture is stopped
    /// (at the latest then)
    #[cfg(liveview)]
    close_at: Option<Instant>,
    job: Option<Job>,
    note: Option<(bool, String)>,
    mod_settings: mods::Settings,
    settings_loaded: bool,
    settings_rx: Option<std::sync::mpsc::Receiver<SettingsRead>>,
    /// the two wallpapers' previews, read from the goggles with the settings
    wallpapers: ui::WallpaperThumbs,
    /// the running job is a wallpaper import (its status shows by the
    /// wallpapers), and how the last import went
    importing: bool,
    import_note: Option<(bool, String)>,
    /// a setting the goggles refused (written by the thread that applies it)
    apply_error: Arc<Mutex<Option<String>>>,
    /// the automatic switch to ADB (goggles seen in normal mode with the
    /// WinUSB driver ready), tried again a few times if it fails
    auto_switch: ui::AutoSwitch,
    /// the running job is a switch to ADB, and how the last one failed (shown
    /// while the goggles stay in normal mode)
    switching: bool,
    switch_error: Option<String>,
    /// the install / uninstall confirmation dialog, while it is open
    confirm: Option<Confirm>,
    /// the Overlay row's PC-mirroring picker (windows, pick, status). The data
    /// is portable; only the streaming behind it is the media backend.
    overlay_pick: ui::OverlayPick,

    // The media backend (Windows and macOS): PC-window simulator and overlay PC
    // mirroring. These fields, and the methods that use them, are absent
    // without `pc_mirroring` (no `media` feature, or another OS — see build.rs).
    /// the running PC-window simulator, while it streams
    #[cfg(pc_mirroring)]
    sim: Option<sim::Streamer>,
    /// the windows offered to stream, and the one picked (by its id: HWND on
    /// Windows, CGWindowID on macOS)
    #[cfg(pc_mirroring)]
    sim_windows: Vec<sim::SimWindow>,
    #[cfg(pc_mirroring)]
    sim_pick: Option<isize>,
    /// a simulator start in flight (Streamer::start blocks on the goggles + card)
    #[cfg(pc_mirroring)]
    sim_rx: Option<std::sync::mpsc::Receiver<Result<sim::Streamer, String>>>,
    #[cfg(pc_mirroring)]
    sim_note: Option<(bool, String)>,
    /// the window list's drop-down was open last frame (it is read again
    /// each time it opens)
    #[cfg(pc_mirroring)]
    sim_list_open: bool,
    /// the running overlay PC-mirroring streamer, while it streams
    #[cfg(pc_mirroring)]
    overlay: Option<overlay_stream::Streamer>,
    /// an overlay stream start in flight
    #[cfg(pc_mirroring)]
    overlay_rx: Option<std::sync::mpsc::Receiver<Result<overlay_stream::Streamer, String>>>,
    /// the window the overlay stream runs for (to notice the user picks another)
    #[cfg(pc_mirroring)]
    overlay_hwnd: Option<isize>,
    /// a failed overlay start, shown under the Mod settings card
    #[cfg(pc_mirroring)]
    overlay_note: Option<String>,
    /// a PC→goggles stream (PC Mirroring or the overlay's) stopping off the UI
    /// thread; the next one starts once it is done (see `stop_stream`)
    #[cfg(pc_mirroring)]
    stream_stopping: Option<std::thread::JoinHandle<()>>,
    /// PC Mirroring's latency to the goggles' screen (full screen or the
    /// overlay's), measured through the LiveView (shared by the streams and the
    /// LiveView & Studio window)
    #[cfg(pc_mirroring)]
    display_probe: Arc<openg3_core::latency::DisplayProbe>,
    /// when the running stream's last latency measurement started (None: none
    /// yet), see `auto_measure`
    #[cfg(pc_mirroring)]
    measured_at: Option<Instant>,
}

impl MainApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let ctx = cc.egui_ctx.clone();
        ui::apply_theme(&ctx);
        // the font picker draws each built-in font's name in that font.
        ui::add_preview_fonts(&ctx, theme::FONTS);
        let adb = Arc::new(Adb::new(adb::bundled()));
        adb.start_server();
        Self {
            updater: ui::Updater::start(&ctx, openg3_core::update::App::Main, env!("CARGO_PKG_VERSION")),
            poller: Poller::start(ctx),
            #[cfg(liveview)]
            mirror: None,
            #[cfg(liveview)]
            close_at: None,
            adb,
            job: None,
            note: None,
            mod_settings: mods::Settings::default(),
            settings_loaded: false,
            settings_rx: None,
            wallpapers: ui::WallpaperThumbs::default(),
            importing: false,
            import_note: None,
            apply_error: Arc::new(Mutex::new(None)),
            auto_switch: ui::AutoSwitch::default(),
            switching: false,
            switch_error: None,
            confirm: None,
            overlay_pick: ui::OverlayPick::default(),
            #[cfg(pc_mirroring)]
            sim: None,
            #[cfg(pc_mirroring)]
            sim_windows: Vec::new(),
            #[cfg(pc_mirroring)]
            sim_pick: None,
            #[cfg(pc_mirroring)]
            sim_rx: None,
            #[cfg(pc_mirroring)]
            sim_note: None,
            #[cfg(pc_mirroring)]
            sim_list_open: false,
            #[cfg(pc_mirroring)]
            overlay: None,
            #[cfg(pc_mirroring)]
            overlay_rx: None,
            #[cfg(pc_mirroring)]
            overlay_hwnd: None,
            #[cfg(pc_mirroring)]
            overlay_note: None,
            #[cfg(pc_mirroring)]
            stream_stopping: None,
            #[cfg(pc_mirroring)]
            display_probe: Arc::new(Default::default()),
            #[cfg(pc_mirroring)]
            measured_at: None,
        }
    }

    /// Finish a completed background job (called each frame, UI thread).
    fn poll_job(&mut self) {
        let Some(job) = &self.job else { return };
        let Some(res) = job.result.lock().unwrap().take() else { return };
        self.job = None;
        if std::mem::take(&mut self.switching) {
            self.switch_error = res.err().map(|e| {
                if self.auto_switch.failed() { format!("{e} — trying again in a few seconds…") } else { e }
            });
            return;
        }
        if res.is_ok() {
            // an install or a new wallpaper: read the settings and previews again
            self.settings_loaded = false;
        }
        if std::mem::take(&mut self.importing) {
            self.import_note = Some(match res {
                Ok(()) => (true, "Custom wallpaper installed.".into()),
                Err(e) => (false, format!("Wallpaper: {e}")),
            });
        } else {
            self.note = Some(match res {
                Ok(()) => (true, "Done.".into()),
                Err(e) => (false, e),
            });
        }
    }

    /// Launch the DUML flip (and, on Windows, install WinUSB first if missing)
    /// in a background job so the UI stays responsive. Used both by the manual
    /// button and by the auto-flip when the WinUSB driver is ready.
    fn spawn_switch_to_adb(&mut self, ctx: &egui::Context) {
        self.note = None;
        self.switching = true;
        self.job = Some(Job::spawn(ctx.clone(), move |log| duml::switch_to_adb(log)));
    }

    /// Normal-mode controls: the switch to ADB ([`ui::adb_switch_ui`]). We cannot
    /// read the mods over ADB until we are in ADB, so the automatic switch is the
    /// only way the top pills can show "Mods: installed" after a plug-in.
    fn normal_mode_section(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if ui::adb_switch_ui(ui, self.job.is_some(), &mut self.auto_switch) {
            self.spawn_switch_to_adb(ctx);
        }
    }

    /// The two primary actions: install the mods with boot persistence (left),
    /// or uninstall everything and restore the stock device (right). Exactly one
    /// is clickable, decided by whether the goggles already carry the mods.
    fn manage_section(&mut self, ui: &mut egui::Ui, snap: &ui::Snapshot, ctx: &egui::Context) {
        let idle = self.job.is_none();
        let adb = snap.adb_ready();
        let persistent = snap.persistent();

        // In normal USB mode we show a different control (the flip to ADB) —
        // nothing of the ADB-only install/remove UI is relevant.
        if !adb && snap.usb == usb::Mode::Normal {
            self.normal_mode_section(ui, ctx);
            ui.add_space(8.0);
            if let Some(s) = self.job.as_ref().filter(|_| !self.importing).and_then(Job::running_status) {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(s);
                });
            } else if let Some(e) = &self.switch_error {
                ui.colored_label(RED, format!("ADB mode: {e}"));
            } else if let Some((ok, msg)) = &self.note {
                ui.colored_label(if *ok { GREEN } else { RED }, msg);
            }
            return;
        }

        // In ADB mode, or unplugged: the next time in normal mode switches
        // afresh (and the last switch's error is over).
        if adb || snap.usb == usb::Mode::Absent {
            self.auto_switch.reset();
            self.switch_error = None;
        }

        // anything of OpenG3 on the goggles (persistent or not) can be wiped.
        let traces = snap.status.as_ref().is_some_and(|s| s.traces);
        // when the mods are already there, the left button reinstalls them cleanly
        let can_install = adb && idle;
        let can_remove = adb && (persistent || traces) && idle;
        let (install_label, install_action) = if persistent {
            ("Reinstall mods", Confirm::Reinstall)
        } else {
            ("Install mods + persistence", Confirm::Install)
        };
        ui.columns(2, |cols| {
            // both ask first: each one changes the goggles and reboots them
            if ui::primary_button(&mut cols[0], install_label, can_install) {
                self.confirm = Some(install_action);
            }
            if ui::danger_button(&mut cols[1], "Uninstall, clean & reboot", can_remove) {
                self.confirm = Some(Confirm::Uninstall);
            }
        });
        ui.add_space(8.0);
        if let Some(s) = self.job.as_ref().filter(|_| !self.importing).and_then(Job::running_status) {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(s);
            });
        } else if let Some((ok, msg)) = &self.note {
            ui.colored_label(if *ok { GREEN } else { RED }, msg);
        } else if snap.usb == usb::Mode::Absent {
            ui::note(ui, ui::CABLE_NOTE);
        } else if !adb {
            ui::note(ui, "Connect the goggles in ADB mode to install or remove the mods.");
        } else if persistent || traces {
            ui::note(ui, "Uninstall removes every OpenG3 file and reboots the goggles clean, without the mods.");
        } else {
            ui::note(ui, "Installs the interface mods with boot persistence, then reboots the goggles to bring them up (reversible).");
        }
    }

    /// Stop a PC→goggles stream (PC Mirroring's or the overlay's, dropped here)
    /// off the UI thread: a stop waits for the stream's worker and for adb —
    /// seconds when the goggles lag, during which the window stopped
    /// responding and Windows closed the app. The next stream starts once this
    /// is done ([`Self::stream_stopping`]): the stop kills its tunnel's bridge.
    #[cfg(pc_mirroring)]
    fn stop_stream(&mut self, stream: impl Send + 'static) {
        let before = self.stream_stopping.take();
        self.stream_stopping = Some(std::thread::spawn(move || {
            if let Some(h) = before {
                let _ = h.join();
            }
            drop(stream);
        }));
    }

    /// A stream stop still running ([`Self::stop_stream`]).
    #[cfg(pc_mirroring)]
    fn stream_stopping(&mut self) -> bool {
        if self.stream_stopping.as_ref().is_some_and(|h| h.is_finished()) {
            self.stream_stopping = None;
        }
        self.stream_stopping.is_some()
    }

    #[cfg(liveview)]
    fn open_mirror(&mut self, ctx: &egui::Context) {
        let hooks = Hooks {
            streamer: Arc::new(install::ensure_streamer),
            start_capture: Arc::new(|adb: &Adb, log: &dyn Fn(String)| install::start_capture(adb, log)),
            #[cfg(pc_mirroring)]
            display_probe: Some(self.display_probe.clone()),
            #[cfg(not(pc_mirroring))]
            display_probe: None,
        };
        self.mirror = Some(MirrorWindow::open(self.adb.clone(), ctx, hooks));
    }

    /// The latency to the goggles' screen, measured on its own while a
    /// PC→goggles stream runs and the LiveView shows that screen: at once, then
    /// every [`REMEASURE`]. The square shows in the picture's top-left corner:
    /// the screen's for the full screen, the overlay corner's for the overlay.
    #[cfg(pc_mirroring)]
    fn auto_measure(&mut self) {
        let at = if self.sim.is_some() {
            (0, 0)
        } else if self.overlay.is_some() {
            overlay_stream::SCREEN_AT
        } else {
            return;
        };
        let sees = self.mirror.as_ref().is_some_and(|m| m.sees_screen());
        if !sees || self.display_probe.state().0 || self.measured_at.is_some_and(|t| t.elapsed() < REMEASURE) {
            return;
        }
        self.display_probe.start(4, at);
        self.measured_at = Some(Instant::now());
    }

    /// A stream's figures: pictures a second, rate, then the latency — to the
    /// goggles' screen once measured, else (none measured yet) `echo` (ms), up
    /// to where the goggles take the picture in (`to`).
    #[cfg(pc_mirroring)]
    fn figures(&self, st: &sim::SimStats, to: &str) -> String {
        let latency = match (self.display_probe.state(), st.e2e_ms) {
            ((_, Some(ms)), _) => format!(" · {ms:.0} ms to the screen"),
            ((true, None), _) => " · measuring the latency…".into(),
            (_, Some(ms)) => format!(" · {ms:.0} ms to {to}"),
            _ => String::new(),
        };
        format!("Mirroring · {:.0} img/s · {:.1} Mbit/s{latency}", st.fps, st.mbps)
    }

    /// No figure to the goggles' screen yet, and no LiveView to measure one.
    #[cfg(pc_mirroring)]
    fn no_screen_latency(&self) -> bool {
        self.display_probe.state() == (false, None) && !self.mirror.as_ref().is_some_and(|m| m.sees_screen())
    }

    /// Start/stop the overlay's PC-mirroring stream to match the Overlay mode
    /// and the picked window. Called every frame (so it also stops on a
    /// disconnect, when the settings card does not draw). The overlay and the
    /// full-screen PC Mirroring never stream together.
    #[cfg(pc_mirroring)]
    fn manage_overlay_stream(&mut self, snap: &ui::Snapshot, ctx: &egui::Context) {
        // collect a start that finished
        if let Some(rx) = &self.overlay_rx {
            if let Ok(res) = rx.try_recv() {
                self.overlay_rx = None;
                match res {
                    Ok(s) => self.overlay = Some(s),
                    Err(e) => {
                        self.overlay = None;
                        self.overlay_hwnd = None;
                        self.overlay_note = Some(e);
                    }
                }
            }
        }
        // a running stream that broke
        if let Some(e) = self.overlay.as_ref().and_then(|s| s.stats().error) {
            if let Some(s) = self.overlay.take() {
                self.stop_stream(s);
            }
            self.overlay_hwnd = None;
            self.overlay_note = Some(e);
        }

        let connected = snap.adb_ready() && snap.persistent();
        let sim_busy = self.sim.is_some() || self.sim_rx.is_some();
        let want = self.mod_settings.get(mods::Which::Overlay) == "pc" && connected && !sim_busy;
        let pick = self.overlay_pick.pick;

        // stop when we should no longer stream, or the picked window changed
        if self.overlay.is_some() && (!want || pick != self.overlay_hwnd) {
            if let Some(s) = self.overlay.take() {
                self.stop_stream(s);
            }
            self.overlay_hwnd = None;
        }
        // (re)start when wanted, a window is picked, nothing runs/starts yet,
        // and the last stream's stop is done
        let stopping = self.stream_stopping();
        if let Some(hwnd) = pick.filter(|_| want && self.overlay.is_none() && self.overlay_rx.is_none() && !stopping) {
            let (adb, probe) = (self.adb.clone(), self.display_probe.clone());
            // the figure shown is the new stream's own
            probe.clear();
            self.measured_at = None;
            let (tx, rx) = std::sync::mpsc::channel();
            let c = ctx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(overlay_stream::Streamer::start(adb, hwnd, probe));
                c.request_repaint();
            });
            self.overlay_rx = Some(rx);
            self.overlay_hwnd = pick;
            self.overlay_note = None;
        }
        if self.overlay.is_some() || self.overlay_rx.is_some() || stopping {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }

    /// The installed mods' settings, read from the device (once, in the
    /// background), in the order and groups of the goggles' own Mods page. A
    /// change is written back and applied live.
    fn settings_section(&mut self, ui: &mut egui::Ui, snap: &ui::Snapshot) {
        if !snap.adb_ready() || !snap.persistent() {
            // read again after the next reconnection or install
            self.settings_loaded = false;
            ui::note(ui, if snap.adb_ready() {
                "Install the mods first — their settings appear here."
            } else {
                "Connect the goggles in ADB mode to configure the mods."
            });
            return;
        }
        if let Some(rx) = &self.settings_rx {
            if let Ok((s, dji, custom)) = rx.try_recv() {
                self.mod_settings = s;
                let tex = |name: &str, img: Option<egui::ColorImage>| {
                    img.map(|i| ui.ctx().load_texture(name, i, egui::TextureOptions::LINEAR))
                };
                self.wallpapers = ui::WallpaperThumbs { dji: tex("wallpaper_dji", dji), custom: tex("wallpaper_custom", custom) };
                self.settings_loaded = true;
                self.settings_rx = None;
            }
        }
        if !self.settings_loaded && self.settings_rx.is_none() {
            let (tx, rx) = std::sync::mpsc::channel();
            let adb = self.adb.clone();
            let ctx = ui.ctx().clone();
            std::thread::spawn(move || {
                let s = mods::Settings::read(&adb).unwrap_or_default();
                let (dji, custom) = install::read_wallpapers(&adb);
                let preview = |j: Option<Vec<u8>>| j.as_deref().and_then(wallpaper::preview);
                let _ = tx.send((s, preview(dji), preview(custom)));
                ctx.request_repaint();
            });
            self.settings_rx = Some(rx);
        }
        if !self.settings_loaded {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Reading settings…");
            });
            ui.ctx().request_repaint_after(Duration::from_millis(200));
            return;
        }

        // the live status under the Overlay row (shown only when its PC
        // mirroring mode is on). Without the media backend there is no PC
        // mirroring, so no status.
        #[cfg(pc_mirroring)]
        {
            self.overlay_pick.status = if self.sim.is_some() || self.sim_rx.is_some() {
                Some("Stop full-screen PC Mirroring first — they cannot run together.".into())
            } else if self.overlay_rx.is_some() {
                Some("Starting the mirroring…".into())
            } else if let Some(s) = &self.overlay {
                Some(self.figures(&s.stats(), "the interface"))
            } else if self.overlay_pick.pick.is_none() && self.mod_settings.get(mods::Which::Overlay) == "pc" {
                Some("Pick a PC window to mirror into the corner.".into())
            } else {
                None
            };
        }

        // what the figures are, and how to get the latency to the screen (the
        // overlay echoes each picture as the interface takes it in: what shows
        // it comes after)
        #[cfg(pc_mirroring)]
        {
            let on = self.overlay.is_some();
            self.overlay_pick.tip = on.then(|| FIGURES_TIP.to_string());
            self.overlay_pick.note = (on && self.no_screen_latency())
                .then(|| "Open LiveView & Studio to see the latency to the goggles' screen: it is measured on its own.".into());
            // no window to pick: why, where the OS says (macOS: its version, the
            // Screen Recording permission)
            if self.overlay_pick.windows.is_empty() && self.mod_settings.get(mods::Which::Overlay) == "pc" {
                self.overlay_pick.note = sim::availability().err().or(self.overlay_pick.note.take());
            }
        }

        let action = ui::mod_settings_ui(ui, &mut self.mod_settings, &self.wallpapers, &mut self.overlay_pick);
        // the overlay's window list is read again each time its drop-down opens
        #[cfg(pc_mirroring)]
        if self.overlay_pick.just_opened {
            self.overlay_pick.windows = sim::list_windows().into_iter().map(|w| (w.hwnd, w.title)).collect();
            ui.ctx().request_repaint();
        }
        // a picked window that has since closed (only judge against a real list)
        if !self.overlay_pick.windows.is_empty()
            && self.overlay_pick.pick.is_some_and(|h| !self.overlay_pick.windows.iter().any(|(hw, _)| *hw == h))
        {
            self.overlay_pick.pick = None;
        }
        #[cfg(pc_mirroring)]
        if let Some(e) = &self.overlay_note {
            ui.add_space(4.0);
            ui.colored_label(RED, format!("Overlay: {e}"));
        }
        match action {
            Some(ui::ModAction::Set(which, value)) => {
                let (adb, slot, ctx) = (self.adb.clone(), self.apply_error.clone(), ui.ctx().clone());
                self.import_note = None;
                std::thread::spawn(move || {
                    if let Err(e) = mods::apply(&adb, which, &value) {
                        *slot.lock().unwrap() = Some(e);
                        ctx.request_repaint();
                    }
                });
            }
            Some(ui::ModAction::ImportWallpaper) if self.job.is_none() => {
                let picked = rfd::FileDialog::new()
                    .set_title("Custom wallpaper for the goggles")
                    .add_filter("Pictures", &["jpg", "jpeg", "png", "bmp", "webp"])
                    .pick_file();
                if let Some(path) = picked {
                    let adb = self.adb.clone();
                    self.import_note = None;
                    self.importing = true;
                    self.job = Some(Job::spawn(ui.ctx().clone(), move |log| {
                        log("Preparing the wallpaper (1920×1080)…".into());
                        let jpeg = wallpaper::convert(&path)?;
                        install::set_wallpaper(&adb, &jpeg, log)
                    }));
                }
            }
            _ => {}
        }
        // an import in progress or done: its status under the settings
        if let Some(s) = self.job.as_ref().filter(|_| self.importing).and_then(Job::running_status) {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(s);
            });
        } else if let Some(e) = self.apply_error.lock().unwrap().take() {
            self.import_note = Some((false, format!("Setting not applied: {e}")));
            ui.ctx().request_repaint();
        } else if let Some((ok, msg)) = &self.import_note {
            ui.colored_label(if *ok { GREEN } else { RED }, msg);
        }
    }

    /// The button that opens (or closes) the LiveView & Studio window.
    #[cfg(liveview)]
    fn live_section(&mut self, ui: &mut egui::Ui, connected: bool, studio_on: bool, ctx: &egui::Context) {
        ui::note(
            ui,
            "The goggles' screen with their remote, to fly from the PC, and the Studio output to OBS: the \
             drone's video, not re-encoded, with the OSD items you pick.",
        );
        ui.add_space(4.0);
        ui::note(
            ui,
            "The drone's transmission bitrate is throttled until it is armed or in flight: the full rate \
             (over 60 Mbit/s) only kicks in once the drone is armed.",
        );
        ui.add_space(8.0);
        let window_open = self.mirror.is_some();
        if window_open {
            if ui::secondary_button(ui, "Close LiveView & Studio", true) {
                self.mirror = None;
            }
        } else if ui::primary_button(ui, "Open LiveView & Studio", connected) {
            self.open_mirror(ctx);
        }
        if !connected && !window_open {
            ui.add_space(4.0);
            ui::note(ui, "Connect the goggles in ADB mode to open it.");
        }

        // the Studio capture on the goggles (the tapped media server). It turns
        // on with the window and off when it closes; this switches it by hand.
        ui.add_space(8.0);
        let mut on = studio_on || window_open;
        let resp = ui.add_enabled(connected && !window_open, egui::Checkbox::new(&mut on, "Studio capture running on the goggles"));
        if resp.changed() {
            let adb = self.adb.clone();
            std::thread::spawn(move || {
                let _ = if on { capture::script_start(&adb) } else { capture::script_stop(&adb) };
                let _ = capture::set_studio_on(&adb, on);
            });
        }
        ui::note(
            ui,
            "Feeds LiveView and the Studio output to OBS. It turns on by itself while the window above is open \
             and off when you close it, to free the goggles — switch it here to keep it for OBS without the \
             window. The goggles' video blips for a few seconds (on the ground) each time it starts or stops.",
        );
    }

    /// PC mirroring: pick a window, encode it on the graphics card and play it
    /// full screen in the goggles through their own hardware decoder.
    #[cfg(pc_mirroring)]
    fn sim_section(&mut self, ui: &mut egui::Ui, connected: bool, studio_on: bool, ctx: &egui::Context) {
        ui::note(
            ui,
            "Mirror a PC window into the goggles, full screen at up to 100 img/s (the goggles' refresh rate) — \
             for a flight simulator, for instance. Encoded on your graphics hardware, or on the processor where \
             it has no encoder. The goggles' screen follows your PC screen's: 100 Hz from a 90 Hz screen up, else \
             60 Hz.",
        );
        ui.add_space(4.0);
        ui::note(
            ui,
            "For the best result, run the simulator windowed, at 1920×1080, with its frame rate capped at \
             the goggles' rate (100 or 60 fps, shown once mirroring): each frame then shows exactly once, never \
             scaled, and none is drawn for nothing.",
        );
        ui.add_space(8.0);

        // collect a start that finished (Streamer::start runs on its own thread)
        if let Some(rx) = &self.sim_rx {
            if let Ok(res) = rx.try_recv() {
                self.sim_rx = None;
                match res {
                    Ok(s) => self.sim = Some(s),
                    Err(e) => self.sim_note = Some((false, e)),
                }
            }
        }

        if self.sim.is_some() {
            let st = self.sim.as_ref().unwrap().stats();
            if let Some(e) = st.error.clone() {
                if let Some(s) = self.sim.take() {
                    self.stop_stream(s);
                }
                self.sim_note = Some((false, e));
            } else {
                // the latency that matters is to the goggles' screen, measured
                // through the LiveView (their decoder's echo stops where it
                // takes a picture in)
                ui::figures(ui, self.figures(&st, "their decoder"), FIGURES_TIP);
                let mut setup = format!("{} · goggles at {} Hz", st.encoder, st.goggles_hz);
                if !st.skipped.is_empty() {
                    setup += &format!(" · skipped: {}", st.skipped);
                }
                ui::note(ui, setup);
                // the LiveView's capture, if not running yet, restarts the
                // goggles' video server, which this stream goes through
                if self.no_screen_latency() {
                    ui::note(
                        ui,
                        if studio_on {
                            "Open LiveView & Studio to see the latency to the goggles' screen: it is measured on its own."
                        } else {
                            "To see the latency to the goggles' screen, open LiveView & Studio before starting the \
                             mirroring (it is then measured on its own): its capture restarts the goggles' video, \
                             which would cut the mirroring."
                        },
                    );
                }
                ui.add_space(6.0);
                if ui::secondary_button(ui, "Stop mirroring", true) {
                    if let Some(s) = self.sim.take() {
                        self.stop_stream(s);
                    }
                    self.sim_note = None;
                }
                ctx.request_repaint_after(Duration::from_millis(500));
            }
        } else if self.sim_rx.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Starting the mirroring…");
            });
            ctx.request_repaint_after(Duration::from_millis(200));
        } else {
            if self.sim_windows.is_empty() {
                self.sim_windows = sim::list_windows();
            }
            let windows = self.sim_windows.clone();
            let mut pick = self.sim_pick;
            let current = pick.and_then(|h| windows.iter().find(|w| w.hwnd == h)).map(|w| w.title.clone());
            let mut open = false;
            egui::ComboBox::from_id_salt("sim_window")
                .selected_text(current.unwrap_or_else(|| "Pick a window…".into()))
                .width(ui.available_width())
                .show_ui(ui, |ui| {
                    open = true;
                    for w in &windows {
                        let label: String = w.title.chars().take(70).collect();
                        ui.selectable_value(&mut pick, Some(w.hwnd), label);
                    }
                });
            // the list is read again each time it opens (shown from the next frame)
            if open && !self.sim_list_open {
                self.sim_windows = sim::list_windows();
                ctx.request_repaint();
            }
            self.sim_list_open = open;
            // a picked window that has since closed
            if pick.is_some_and(|h| !self.sim_windows.iter().any(|w| w.hwnd == h)) {
                pick = None;
            }
            self.sim_pick = pick;
            // no window to pick: why, where the OS says (macOS: its version,
            // the Screen Recording permission)
            if self.sim_windows.is_empty() {
                if let Err(e) = sim::availability() {
                    ui.add_space(4.0);
                    ui.colored_label(RED, e);
                }
            }
            ui.add_space(6.0);
            // after the last stream's stop is done (it kills its tunnel's bridge)
            let stopping = self.stream_stopping();
            if stopping {
                ctx.request_repaint_after(Duration::from_millis(300));
            }
            let can = connected && self.sim_pick.is_some() && !stopping;
            if ui::primary_button(ui, "Start mirroring", can) {
                if let Some(hwnd) = self.sim_pick {
                    // the overlay and the full screen never stream together (the
                    // overlay's tunnel is its own: no need to wait for its stop)
                    if let Some(s) = self.overlay.take() {
                        self.stop_stream(s);
                    }
                    self.overlay_hwnd = None;
                    let (adb, probe) = (self.adb.clone(), self.display_probe.clone());
                    // the figure shown is the new stream's own
                    probe.clear();
                    self.measured_at = None;
                    let (tx, rx) = std::sync::mpsc::channel();
                    let c = ctx.clone();
                    std::thread::spawn(move || {
                        let _ = tx.send(sim::Streamer::start(adb, hwnd, probe));
                        c.request_repaint();
                    });
                    self.sim_rx = Some(rx);
                    self.sim_note = None;
                }
            }
            if !connected {
                ui.add_space(4.0);
                ui::note(ui, "Connect the goggles in ADB mode (mods installed) to mirror a window.");
            }
        }

        if let Some((ok, msg)) = &self.sim_note {
            ui.add_space(4.0);
            ui.colored_label(if *ok { GREEN } else { RED }, msg);
        }
    }
}

impl eframe::App for MainApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let snap = self.poller.snapshot();
        let rctx = ctx.clone();
        self.poll_job();
        #[cfg(pc_mirroring)]
        {
            self.manage_overlay_stream(&snap, ctx);
            self.auto_measure();
        }
        // The version/update bar, pinned to the window's bottom (added before
        // the central panel, which then fills the space above it); an update
        // waits for a goggles job to end (it restarts the app).
        self.updater.show(ctx, self.job.is_some());

        // No panel margin, so the banner sits flush against the window edges;
        // the content below gets its own horizontal padding.
        let panel = egui::Frame::central_panel(&ctx.style()).inner_margin(egui::Margin::ZERO);
        egui::CentralPanel::default().frame(panel).show(ctx, |ui| {
            ui::header(ui, "");
            egui::ScrollArea::vertical().show(ui, |ui| {
                egui::Frame::default().inner_margin(egui::Margin::symmetric(12, 0)).show(ui, |ui| {
                    ui::status_ui(ui, &snap);
                    ui.add_space(12.0);

                    // the two primary actions, right under the status.
                    self.manage_section(ui, &snap, &rctx);
                    ui.add_space(12.0);

                    // the on-screen video features: LiveView & Studio and PC
                    // Mirroring (Windows and macOS); see build.rs
                    #[cfg(liveview)]
                    {
                        let connected = snap.state.as_deref() == Some("device");
                        let studio_on = snap.studio();
                        ui::card(ui, "LiveView & Studio", |ui| self.live_section(ui, connected, studio_on, &rctx));
                        ui.add_space(10.0);
                        #[cfg(pc_mirroring)]
                        {
                            ui::card(ui, "PC Mirroring", |ui| self.sim_section(ui, connected, studio_on, &rctx));
                            ui.add_space(10.0);
                        }
                    }

                    ui::card(ui, "Mod settings", |ui| self.settings_section(ui, &snap));
                    ui.add_space(6.0);
                });
            });
        });

        // the LiveView & Studio window, in a viewport of its own
        #[cfg(liveview)]
        if let Some(m) = &mut self.mirror {
            if !m.show(ctx) {
                self.mirror = None;
            }
        }

        // Closing the app with that window open stops the capture it started
        // first, as closing the window does (the goggles would keep it running
        // otherwise), then closes — at the latest after 15 s, should the
        // goggles not answer.
        #[cfg(liveview)]
        {
            let closing = ctx.input(|i| i.viewport().close_requested());
            if closing && self.close_at.is_none() && (self.mirror.is_some() || mirror::stopping()) {
                self.mirror = None;
                self.close_at = Some(Instant::now() + Duration::from_secs(15));
            }
            if let Some(at) = self.close_at {
                if mirror::stopping() && Instant::now() < at {
                    if closing {
                        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    }
                    egui::Window::new("closing")
                        .title_bar(false)
                        .resizable(false)
                        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                        .show(ctx, |ui| {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label("Stopping the capture on the goggles…");
                            });
                        });
                    ctx.request_repaint_after(Duration::from_millis(200));
                } else {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }

        // confirm before changing the goggles (both actions reboot them)
        if let Some(what) = self.confirm {
            let (title, body, action) = match what {
                Confirm::Install => (
                    "Install the mods?",
                    "This installs OpenG3's interface mods on the goggles with boot persistence, then reboots \
                     them to bring the mods up. They come back in normal mode and the app switches them to ADB \
                     on its own. You can uninstall at any time.",
                    "Install & reboot",
                ),
                Confirm::Reinstall => (
                    "Reinstall the mods?",
                    "This cleanly re-pushes every OpenG3 mod file over the mods already on the goggles (handy if \
                     something looks off or after an app update), then reboots. Your settings and wallpaper are \
                     kept.",
                    "Reinstall & reboot",
                ),
                Confirm::Uninstall => (
                    "Uninstall the mods?",
                    "This removes every OpenG3 file from the goggles, restores the stock GPS library, and \
                     reboots to a clean, unmodified device. The goggles will come back in normal mode.",
                    "Uninstall, clean & reboot",
                ),
            };
            let (mut go, mut cancel) = (false, false);
            let resp = egui::Modal::new(egui::Id::new("confirm_action")).show(ctx, |ui| {
                ui.set_width(380.0);
                ui.heading(title);
                ui.add_space(8.0);
                ui::note(ui, body);
                ui.add_space(14.0);
                ui.columns(2, |cols| {
                    cancel = ui::secondary_button(&mut cols[0], "Cancel", true);
                    go = match what {
                        Confirm::Install | Confirm::Reinstall => ui::primary_button(&mut cols[1], action, true),
                        Confirm::Uninstall => ui::danger_button(&mut cols[1], action, true),
                    };
                });
            });
            if go {
                self.confirm = None;
                let adb = self.adb.clone();
                self.note = None;
                self.job = Some(match what {
                    Confirm::Install => Job::spawn_progress(rctx.clone(), "Installing", move |log, progress| {
                        install::install_and_reboot(&adb, log, true, progress)
                    }),
                    Confirm::Reinstall => Job::spawn_progress(rctx.clone(), "Installing", move |log, progress| {
                        install::install_and_reboot(&adb, log, false, progress)
                    }),
                    Confirm::Uninstall => Job::spawn(rctx.clone(), move |log| install::wipe_and_reboot(&adb, log)),
                });
            } else if cancel || resp.should_close() {
                self.confirm = None;
            }
        }

        if self.job.is_some() {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
    }
}
