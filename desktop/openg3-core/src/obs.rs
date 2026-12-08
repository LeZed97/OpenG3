// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenG3 contributors

//! The OBS window: a window "OpenG3 Studio" for OBS's "Window Capture", with
//! the Studio's video decoded on this PC (without the delay of OBS's own
//! player) and the picked OSD items at their place over it.
//!
//! Shared by the main app's LiveView & Studio window and the Bridge. The Studio
//! output decodes the drone's video for it, on the graphics card, only while it
//! is open (Media Foundation + Direct3D 11 on Windows, VideoToolbox on macOS).

use std::time::Duration;

use eframe::egui::{self, Color32, FontId, RichText};

use crate::stream::TapStream;
use crate::studio;
use crate::ui::{self, GREY};

/// Whatever runs the Studio output the window shows.
pub trait StudioOutput {
    /// `f` run on the Studio output while it runs; None while it is off.
    fn with_output<R>(&self, f: impl FnOnce(&studio::Output) -> R) -> Option<R>;
}

/// The main app's LiveView & Studio stream.
impl StudioOutput for TapStream {
    fn with_output<R>(&self, f: impl FnOnce(&studio::Output) -> R) -> Option<R> {
        self.with_studio(f)
    }
}

/// The Bridge's Studio control.
impl StudioOutput for studio::Control {
    fn with_output<R>(&self, f: impl FnOnce(&studio::Output) -> R) -> Option<R> {
        self.output().map(f)
    }
}

/// The OBS window's pictures, while it is open.
#[derive(Default)]
pub struct ObsWindow {
    video: Option<egui::TextureHandle>,
    zones: Vec<((u16, u16), egui::TextureHandle)>,
    /// zones the window has (see studio::news)
    sent: Vec<(u16, u16, u32)>,
}

/// Show the OBS window while `win` holds one — it closes, and `win` empties,
/// when the user closes it or the Studio stops — and keep the Studio from
/// decoding for it otherwise. Call every frame.
pub fn show(ctx: &egui::Context, win: &mut Option<ObsWindow>, src: &impl StudioOutput) {
    let open = match win {
        Some(w) => w.draw(ctx, src),
        None => false,
    };
    if !open {
        *win = None;
        src.with_output(|o| o.set_window(None));
    }
}

impl ObsWindow {
    /// Draw the window: the drone's video stretched to it as the goggles
    /// stretch it to their screen, the OSD items at their place over it. False
    /// once closed (by the user, or because the Studio stopped).
    fn draw(&mut self, ctx: &egui::Context, src: &impl StudioOutput) -> bool {
        let ppp = ctx.pixels_per_point();
        let mut builder =
            egui::ViewportBuilder::default().with_title("OpenG3 Studio").with_inner_size([1920.0 / ppp, 1080.0 / ppp]);
        if let Some(icon) = ui::app_icon() {
            builder = builder.with_icon(icon);
        }
        let lin = egui::TextureOptions::LINEAR;
        let mut closed = false;
        ctx.show_viewport_immediate(egui::ViewportId::from_hash_of("openg3_studio_obs"), builder, |ctx, _| {
            // the Studio stopped: the window goes with it
            if src.with_output(|s| s.set_window(Some(ctx))).is_none() {
                closed = true;
                return;
            }
            if let Some(img) = src.with_output(|s| s.take_screen()).flatten() {
                match &mut self.video {
                    Some(t) => t.set(img, lin),
                    None => self.video = Some(ctx.load_texture("studio_video", img, lin)),
                }
            }
            let (mut stats, mut color) = (String::new(), None);
            if let Some((new, gone, c, s)) = src.with_output(|s| s.osd_news(&mut self.sent)) {
                self.zones.retain(|(k, _)| !gone.contains(k));
                for p in new {
                    let img = studio::zone_image(&p, c);
                    match self.zones.iter_mut().find(|(k, _)| *k == (p.x, p.y)) {
                        Some((_, t)) => t.set(img, lin),
                        None => self.zones.push(((p.x, p.y), ctx.load_texture("studio_zone", img, lin))),
                    }
                }
                (stats, color) = (s, c);
            }
            // the figures change once a second, and go once stale
            if !stats.is_empty() {
                ctx.request_repaint_after(Duration::from_secs(1));
            }
            egui::CentralPanel::default().frame(egui::Frame::NONE.fill(Color32::BLACK)).show(ctx, |ui| {
                let rect = ui.max_rect();
                let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                match &self.video {
                    Some(t) => {
                        ui.painter().image(t.id(), rect, uv, Color32::WHITE);
                    }
                    None => {
                        ui.centered_and_justified(|ui| ui.label(RichText::new("Waiting for the drone's video…").color(GREY)));
                    }
                }
                let (sx, sy) = (rect.width() / 1920.0, rect.height() / 1080.0);
                for ((x, y), t) in &self.zones {
                    let [w, h] = t.size();
                    let at = rect.min + egui::vec2(*x as f32 * sx, *y as f32 * sy);
                    ui.painter().image(t.id(), egui::Rect::from_min_size(at, egui::vec2(w as f32 * sx, h as f32 * sy)), uv, Color32::WHITE);
                }
                if !stats.is_empty() {
                    // as on the OBS page: the chosen colour (white otherwise)
                    // with a dark outline
                    let at = rect.min + egui::vec2(studio::STATS_AT.0 * sx, studio::STATS_AT.1 * sy);
                    let font = FontId::proportional(studio::STATS_PX * sy);
                    let p = ui.painter();
                    for (dx, dy) in [(-2.0, 0.0), (2.0, 0.0), (0.0, -2.0), (0.0, 2.0)] {
                        p.text(at + egui::vec2(dx * sy, dy * sy), egui::Align2::LEFT_TOP, &stats, font.clone(), Color32::BLACK);
                    }
                    let c = color.map_or(Color32::WHITE, |[r, g, b]| Color32::from_rgb(r, g, b));
                    p.text(at, egui::Align2::LEFT_TOP, &stats, font, c);
                }
            });
            closed |= ctx.input(|i| i.viewport().close_requested());
        });
        !closed
    }
}
