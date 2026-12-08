// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenG3 contributors

//! OpenG3 Bridge — the studio (control-room) PC app.
//!
//! Shows the goggles connection + health, lets the operator pick the OSD items
//! for the studio output, and runs that output: the drone's native stream to OBS
//! on :9100 (unchanged) and the picked OSD zones as a browser layer on :9101.
//! No LiveView, no remote control, no reboots — this app views and serves the
//! studio, it never installs or manages the mods.
//!
//! It is self-contained: it carries its own adb, switches the goggles to ADB
//! mode when they come up in normal USB mode (they do at every boot), and starts
//! the capture on them itself (SELinux permissive, then the tapped media server),
//! assuming the mods are already installed (they persist across boots), and
//! stops it again with the studio output and before it closes, so the goggles
//! do not keep it running for nothing. The engine is std-only and cross-platform; only the OBS window — the drone's video
//! decoded here, for OBS's "Window Capture" without a player's delay — is per-OS
//! (Windows so far: Media Foundation on the graphics card).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;
use openg3_core::adb::{self, Adb};
#[cfg(any(windows, target_os = "macos"))]
use openg3_core::obs;
use openg3_core::ui::{self, Poller};
use openg3_core::{capture, duml, studio, usb};

/// The design system's error red (kept local so the shared `ui` palette need
/// not be made public just for this).
const ERR: egui::Color32 = egui::Color32::from_rgb(0xFF, 0x5A, 0x4D);

fn main() -> eframe::Result<()> {
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([460.0, 680.0])
        .with_min_inner_size([380.0, 520.0]);
    if let Some(icon) = ui::app_icon() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native(
        "OpenG3 Bridge",
        options,
        Box::new(|cc| Ok(Box::new(BridgeApp::new(cc)))),
    )
}

struct BridgeApp {
    poller: Poller,
    updater: ui::Updater,
    adb: Arc<Adb>,
    studio: studio::Settings,
    studio_ctl: studio::Control,
    /// a capture start in progress (`capture::ensure_running` on a thread); once
    /// it comes up, the studio output is started with this look.
    starting: Option<(mpsc::Receiver<Result<(), String>>, studio::Look)>,
    /// why the last capture start failed, for the operator to see
    capture_error: Option<String>,
    /// the capture on the goggles was started here: it stops with the studio
    /// output, and before the app closes
    capture_ours: bool,
    /// a capture stop in progress (on a thread)
    stopping: Option<mpsc::Receiver<()>>,
    /// the app closes once the capture is stopped (at the latest then)
    close_at: Option<Instant>,
    /// a switch of the goggles to ADB mode in progress (on a thread)
    switching: Option<mpsc::Receiver<Result<(), String>>>,
    /// the automatic switch, tried again a few times if it fails (re-armed in
    /// ADB or unplugged)
    auto_switch: ui::AutoSwitch,
    /// why the last switch to ADB mode failed
    switch_error: Option<String>,
    /// the OBS window, while it is open
    #[cfg(any(windows, target_os = "macos"))]
    obs: Option<obs::ObsWindow>,
}

impl BridgeApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let studio = studio::Settings::load();
        let ctx = cc.egui_ctx.clone();
        ui::apply_theme(&ctx);
        let adb = Arc::new(Adb::new(adb::bundled()));
        Self {
            updater: ui::Updater::start(&ctx, openg3_core::update::App::Bridge, env!("CARGO_PKG_VERSION")),
            poller: Poller::start(ctx),
            studio_ctl: studio::Control::new(adb.clone()),
            adb,
            studio,
            starting: None,
            capture_error: None,
            capture_ours: false,
            stopping: None,
            close_at: None,
            switching: None,
            auto_switch: ui::AutoSwitch::default(),
            switch_error: None,
            #[cfg(any(windows, target_os = "macos"))]
            obs: None,
        }
    }

    /// Start the capture on the goggles on a thread (it may restart their video
    /// server for a few seconds), then start the studio output once it is up.
    fn begin_start(&mut self, ctx: &egui::Context) {
        if self.starting.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let (adb, ctx) = (self.adb.clone(), ctx.clone());
        std::thread::spawn(move || {
            let r = capture::ensure_running(&adb, &|_| {});
            // the goggles' Mods menu shows "Studio output" on
            if r.is_ok() {
                let _ = capture::set_studio_on(&adb, true);
            }
            let _ = tx.send(r);
            ctx.request_repaint();
        });
        self.starting = Some((rx, self.studio.look()));
        self.capture_error = None;
    }

    /// Stop the studio output and, on a thread, the capture started here: DJI's
    /// own video server comes back (a few seconds, on the ground) and the
    /// goggles' Mods menu shows "Studio output" off.
    fn begin_stop(&mut self, ctx: &egui::Context) {
        self.studio_ctl.stop();
        if !self.capture_ours || self.stopping.is_some() {
            return;
        }
        self.capture_ours = false;
        let (tx, rx) = mpsc::channel();
        let (adb, ctx) = (self.adb.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = capture::script_stop(&adb);
            let _ = capture::set_studio_on(&adb, false);
            let _ = tx.send(());
            ctx.request_repaint();
        });
        self.stopping = Some(rx);
    }

    /// Switch the goggles from normal USB mode to ADB on a thread (the first time
    /// on this PC, Windows asks once for the WinUSB driver).
    fn begin_switch(&mut self, ctx: &egui::Context) {
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(duml::switch_to_adb(&|_| {}));
            ctx.request_repaint();
        });
        self.switching = Some(rx);
        self.switch_error = None;
    }

    /// Restart the drone's video from a full picture ("Start picture"), on a
    /// thread (it talks to the goggles); the running relay then picks up the
    /// clean feed. The goggles' video freezes about half a second: on the ground.
    fn begin_resync(&self, ctx: &egui::Context) {
        let (adb, ctx) = (self.adb.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = capture::resync(&adb);
            ctx.request_repaint();
        });
    }
}

impl eframe::App for BridgeApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // a capture start finished: start the studio output, or show the error
        let done = self.starting.as_ref().and_then(|(rx, _)| rx.try_recv().ok());
        if let Some(r) = done {
            let (_, look) = self.starting.take().unwrap();
            match r {
                Ok(()) => {
                    self.capture_ours = true;
                    if self.close_at.is_some() {
                        self.begin_stop(ctx);
                    } else {
                        self.studio_ctl.start(look);
                    }
                }
                Err(e) => self.capture_error = Some(e),
            }
        }

        // a capture stop finished: the app closes now if it was asked to
        if self.stopping.as_ref().is_some_and(|rx| !matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty))) {
            self.stopping = None;
        }
        // Closing stops what the app started on the goggles first (the window
        // says so meanwhile), then closes for good — at the latest after 15 s,
        // should the goggles not answer.
        let busy = self.capture_ours || self.starting.is_some() || self.stopping.is_some() || self.studio_ctl.running();
        if ctx.input(|i| i.viewport().close_requested()) && busy {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.close_at.get_or_insert_with(|| Instant::now() + Duration::from_secs(15));
            if self.starting.is_none() {
                self.begin_stop(ctx);
            }
        }
        if let Some(at) = self.close_at {
            if !busy || Instant::now() >= at {
                self.capture_ours = false;
                self.stopping = None;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.add_space(40.0);
                    ui.vertical_centered(|ui| {
                        ui.spinner();
                        ui.label("Stopping the capture on the goggles…");
                    });
                });
                ctx.request_repaint_after(Duration::from_millis(200));
                return;
            }
        }

        // a switch to ADB finished: the poller sees ADB come up, or show the error
        if let Some(r) = self.switching.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.switching = None;
            self.switch_error = r.err().map(|e| {
                if self.auto_switch.failed() { format!("{e} — trying again in a few seconds…") } else { e }
            });
        }

        let snap = self.poller.snapshot();
        let connected = snap.state.as_deref() == Some("device");
        if snap.adb_ready() || snap.usb == usb::Mode::Absent {
            self.auto_switch.reset();
            self.switch_error = None;
        }
        // the version/update bar at the bottom; an update waits for a capture
        // start or a switch to ADB to end (it restarts the app)
        self.updater.show(ctx, self.starting.is_some() || self.switching.is_some() || self.stopping.is_some());
        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.add_space(2.0);
                ui::header(ui, "Studio PC — status, OSD items & output");
                ui::status_ui(ui, &snap);
                // not reachable yet: the cable, or the switch to ADB mode
                if snap.usb == usb::Mode::Absent {
                    ui.add_space(8.0);
                    ui::note(ui, ui::CABLE_NOTE);
                } else if !snap.adb_ready() && snap.usb == usb::Mode::Normal {
                    ui.add_space(8.0);
                    if ui::adb_switch_ui(ui, self.switching.is_some(), &mut self.auto_switch) {
                        self.begin_switch(ui.ctx());
                    }
                }
                if let Some(e) = &self.switch_error {
                    ui.colored_label(ERR, format!("ADB mode: {e}"));
                }
                ui.add_space(12.0);

                ui::card(ui, "Studio output", |ui| {
                    let busy = match (self.starting.is_some(), self.stopping.is_some()) {
                        (true, _) => Some("Starting the capture…"),
                        (_, true) => Some("Stopping the capture…"),
                        _ => None,
                    };
                    if let Some(what) = busy {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(what);
                        });
                        ui::note(ui, "The goggles' video server restarts for a few seconds: on the ground only.");
                    } else {
                        let stats = self.studio_ctl.stats();
                        let running = stats.is_some();
                        // the OBS window: Windows decodes it so far
                        #[cfg(any(windows, target_os = "macos"))]
                        let obs_window = Some(self.obs.is_some());
                        #[cfg(not(any(windows, target_os = "macos")))]
                        let obs_window = None;
                        match ui::studio_output_ui(ui, stats.as_ref(), connected, obs_window) {
                            Some(ui::StudioAction::Start) => self.begin_start(ui.ctx()),
                            Some(ui::StudioAction::Stop) => self.begin_stop(ui.ctx()),
                            Some(ui::StudioAction::Resync) => self.begin_resync(ui.ctx()),
                            Some(ui::StudioAction::ObsWindow) => {
                                #[cfg(any(windows, target_os = "macos"))]
                                {
                                    self.obs = if self.obs.is_some() { None } else { Some(obs::ObsWindow::default()) };
                                }
                            }
                            None => {}
                        }
                        if !running && connected {
                            ui.add_space(4.0);
                            ui::note(
                                ui,
                                "Starting restarts the goggles' video server briefly (on the ground). The mods must already be installed.",
                            );
                        }
                    }
                    if let Some(e) = &self.capture_error {
                        ui.colored_label(ERR, format!("Capture: {e}"));
                    }
                    if let Some(e) = &self.studio_ctl.error {
                        ui.colored_label(ERR, format!("Studio: {e}"));
                    }
                });
                ui.add_space(10.0);

                ui::card(ui, "OSD items", |ui| {
                    ui::note(ui, "Picked zones of the goggles OSD that go to the :9101 layer.");
                    ui.add_space(6.0);
                    if ui::studio_settings_ui(ui, &mut self.studio) {
                        self.studio.save();
                        self.studio_ctl.apply(self.studio.look());
                    }
                });
                ui.add_space(6.0);
            });
        });

        // the OBS window, while open (it closes with the Studio output)
        #[cfg(any(windows, target_os = "macos"))]
        obs::show(ctx, &mut self.obs, &self.studio_ctl);

        // refresh while the output runs or a start is in progress
        if self.studio_ctl.running() || self.starting.is_some() {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
    }
}
