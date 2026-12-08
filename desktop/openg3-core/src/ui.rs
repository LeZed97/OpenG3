// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenG3 contributors

//! Shared egui widgets used by both desktop apps: a background status poller,
//! the status view, the studio settings view and the mods' settings view.
//! Keeping them here means the apps render the goggles state and options the
//! exact same way.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui;

use crate::adb::{self, Adb};
use crate::device::{self, DevStatus};
use crate::mods::{self, Which};
use crate::studio;

use egui::Color32;

// OpenG3 palette — modelled on the goggles' Theme 3: a near-black blue base,
// a warm orange accent, and the theme's brown→purple panel-gradient corners.
pub(crate) const BG: Color32 = Color32::from_rgb(0x0B, 0x0C, 0x12); // app background (Theme 3 base)
pub(crate) const CARD: Color32 = Color32::from_rgb(0x15, 0x14, 0x1D); // section surface (warm-dark)
pub(crate) const CARD_HI: Color32 = Color32::from_rgb(0x1E, 0x1C, 0x28); // hovered surface
pub(crate) const INPUT: Color32 = Color32::from_rgb(0x25, 0x20, 0x2E); // inputs / inactive
pub(crate) const STROKE: Color32 = Color32::from_rgb(0x36, 0x2E, 0x40); // hairlines
pub(crate) const TEXT: Color32 = Color32::from_rgb(0xEC, 0xE8, 0xEF); // primary text
pub(crate) const ACCENT: Color32 = Color32::from_rgb(0xFF, 0x96, 0x28); // Theme 3 orange
pub(crate) const ACCENT_DK: Color32 = Color32::from_rgb(0x4D, 0x34, 0x1F); // Theme 3 gradient brown (fills)
// The header band's warm Theme 3 top colours (left brown, right purple); the
// bottom fades to BG.
const GRAD_TL: Color32 = Color32::from_rgb(0x4D, 0x34, 0x1F);
const GRAD_BR: Color32 = Color32::from_rgb(0x4D, 0x25, 0x3D);

pub(crate) const GREEN: Color32 = Color32::from_rgb(0x3F, 0xC7, 0x6A);
pub(crate) const AMBER: Color32 = Color32::from_rgb(0xF2, 0xC2, 0x00);
pub(crate) const RED: Color32 = Color32::from_rgb(0xFF, 0x5A, 0x4D);
pub(crate) const GREY: Color32 = Color32::from_rgb(0x8C, 0x8A, 0x9A);

/// A point-in-time view of the device, produced by [`Poller`].
#[derive(Default, Clone)]
pub struct Snapshot {
    /// USB mode of the goggles: absent / normal / ADB (passive scan).
    pub usb: crate::usb::Mode,
    /// `adb get-state`: `device` / `offline` / `unauthorized` / `None`.
    pub state: Option<String>,
    /// Full device status, when connected over ADB.
    pub status: Option<DevStatus>,
    /// Last status-query error, if any.
    pub error: Option<String>,
}

impl Snapshot {
    /// The goggles are reachable over ADB (so the mods can be managed).
    pub fn adb_ready(&self) -> bool {
        self.state.as_deref() == Some("device")
    }
    /// Boot persistence is installed (only knowable over ADB).
    pub fn persistent(&self) -> bool {
        self.status.as_ref().is_some_and(|s| s.persistent)
    }
    /// The Studio capture is running on the goggles (tapped media server).
    pub fn studio(&self) -> bool {
        self.status.as_ref().is_some_and(|s| s.studio)
    }
}

/// Polls device status on a background thread so the UI never blocks on ADB.
pub struct Poller {
    shared: Arc<Mutex<Snapshot>>,
}

impl Poller {
    /// Start polling every ~2 s, requesting a repaint of `ctx` after each poll.
    pub fn start(ctx: egui::Context) -> Self {
        let shared = Arc::new(Mutex::new(Snapshot::default()));
        let s = shared.clone();
        std::thread::spawn(move || {
            let adb = Adb::new(adb::locate());
            adb.start_server();
            loop {
                let usb = crate::usb::scan().mode;
                let state = adb.state();
                let query = (state.as_deref() == Some("device")).then(|| device::query(&adb));
                {
                    let mut snap = s.lock().unwrap();
                    snap.usb = usb;
                    snap.state = state;
                    match query {
                        Some(Ok(st)) => {
                            // keep the PC-side marker in sync: reading ADB status is the one
                            // moment we actually know whether persistence is installed.
                            crate::marker::set_persistent(st.persistent);
                            snap.status = Some(st);
                            snap.error = None;
                        }
                        Some(Err(e)) => {
                            snap.status = None;
                            snap.error = Some(e);
                        }
                        None => {
                            snap.status = None;
                            snap.error = None;
                        }
                    }
                }
                ctx.request_repaint();
                std::thread::sleep(Duration::from_secs(2));
            }
        });
        Self { shared }
    }

    /// The latest snapshot (cheap clone; call once per frame).
    pub fn snapshot(&self) -> Snapshot {
        self.shared.lock().unwrap().clone()
    }
}

/// Dimmed helper text.
pub fn note(ui: &mut egui::Ui, text: impl Into<String>) {
    ui.label(egui::RichText::new(text.into()).color(GREY).size(12.5));
}

/// A stream's live figures, in the accent colour, with what they are on hover.
pub fn figures(ui: &mut egui::Ui, text: impl Into<String>, tip: impl Into<String>) {
    ui.colored_label(ACCENT, text.into()).on_hover_text(tip.into());
}

/// Dimmed helper text with more detail on hover.
pub fn note_with_tip(ui: &mut egui::Ui, text: impl Into<String>, tip: impl Into<String>) {
    ui.label(egui::RichText::new(text.into()).color(GREY).size(12.5)).on_hover_text(tip.into());
}

/// Apply the OpenG3 look: dark theme, teal accent, rounded surfaces, the brand
/// font and a clear type scale. Call once at startup (both apps use it).
pub fn apply_theme(ctx: &egui::Context) {
    // Brand font (Orbitron) for the wordmark; egui's defaults for everything else.
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "orbitron".to_owned(),
        std::sync::Arc::new(egui::FontData::from_static(include_bytes!("../../../assets/fonts/Orbitron.ttf"))),
    );
    fonts.families.insert(egui::FontFamily::Name("brand".into()), vec!["orbitron".to_owned()]);
    ctx.set_fonts(fonts);

    let mut style = (*ctx.style()).clone();
    let round = egui::CornerRadius::same(7);

    let v = &mut style.visuals;
    v.dark_mode = true;
    v.panel_fill = BG;
    v.window_fill = CARD;
    v.extreme_bg_color = INPUT;
    v.faint_bg_color = CARD_HI;
    v.override_text_color = Some(TEXT);
    v.hyperlink_color = ACCENT;
    v.window_stroke = egui::Stroke::new(1.0, STROKE);
    v.window_corner_radius = egui::CornerRadius::same(10);
    v.selection.bg_fill = ACCENT_DK;
    v.selection.stroke = egui::Stroke::new(1.0, ACCENT);

    let set = |w: &mut egui::style::WidgetVisuals, fill: Color32, stroke: Color32, fg: Color32| {
        w.bg_fill = fill;
        w.weak_bg_fill = fill;
        w.bg_stroke = egui::Stroke::new(1.0, stroke);
        w.fg_stroke = egui::Stroke::new(1.0, fg);
        w.corner_radius = round;
    };
    set(&mut v.widgets.noninteractive, CARD, STROKE, GREY);
    set(&mut v.widgets.inactive, INPUT, STROKE, TEXT);
    set(&mut v.widgets.hovered, CARD_HI, ACCENT, TEXT);
    set(&mut v.widgets.active, ACCENT_DK, ACCENT, TEXT);
    set(&mut v.widgets.open, INPUT, STROKE, TEXT);

    let s = &mut style.spacing;
    s.item_spacing = egui::vec2(10.0, 9.0);
    s.button_padding = egui::vec2(13.0, 7.0);
    s.interact_size.y = 30.0;

    use egui::{FontFamily, FontId, TextStyle};
    style.text_styles = [
        (TextStyle::Heading, FontId::new(20.0, FontFamily::Proportional)),
        (TextStyle::Body, FontId::new(14.5, FontFamily::Proportional)),
        (TextStyle::Button, FontId::new(14.5, FontFamily::Proportional)),
        (TextStyle::Small, FontId::new(12.0, FontFamily::Proportional)),
        (TextStyle::Monospace, FontId::new(13.0, FontFamily::Monospace)),
    ]
    .into();

    ctx.set_style(style);
}

/// The OpenG3 window / taskbar icon, decoded from the embedded PNG (eframe's
/// own PNG loader, so no image dependency). `None` only if decoding fails.
pub fn app_icon() -> Option<std::sync::Arc<egui::IconData>> {
    eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/icons/openg3.png"))
        .ok()
        .map(std::sync::Arc::new)
}

/// The OpenG3 wordmark in the brand font (falls back to bold until the brand
/// font is bound — the family is registered a frame later by [`apply_theme`]).
pub fn brand(ui: &mut egui::Ui, size: f32) {
    let fam = egui::FontFamily::Name("brand".into());
    let bound = ui.ctx().fonts(|f| f.families().contains(&fam));
    let txt = egui::RichText::new("OpenG3").size(size).color(ACCENT);
    ui.label(if bound { txt.family(fam) } else { txt.strong() });
}

/// Fill `rect` with a four-corner gradient (the goggles' Theme 3 panel look).
fn gradient_rect(ui: &egui::Ui, rect: egui::Rect, tl: Color32, tr: Color32, br: Color32, bl: Color32) {
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(rect.left_top(), tl);
    mesh.colored_vertex(rect.right_top(), tr);
    mesh.colored_vertex(rect.right_bottom(), br);
    mesh.colored_vertex(rect.left_bottom(), bl);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    ui.painter().add(egui::Shape::mesh(mesh));
}

/// The app header: the wordmark on a warm Theme 3 band whose bottom fades to the
/// app background, so the banner melts into the UI. The subtitle is optional
/// (empty = just the wordmark).
pub fn header(ui: &mut egui::Ui, subtitle: &str) {
    let rect = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), 68.0));
    ui.allocate_rect(rect, egui::Sense::hover());
    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
        // warm along the top (brown → purple), fading down to the app background;
        // no bottom line, so it blends seamlessly into the UI below.
        gradient_rect(ui, rect, GRAD_TL, GRAD_BR, BG, BG);
        ui.add_space(9.0);
        ui.horizontal(|ui| {
            ui.add_space(2.0);
            ui.vertical(|ui| {
                brand(ui, 28.0);
                if !subtitle.is_empty() {
                    ui.label(egui::RichText::new(subtitle).color(TEXT).size(13.0));
                }
            });
        });
    });
    ui.add_space(12.0);
}

/// A status pill: a coloured dot + label on a filled, rounded chip.
pub fn badge(ui: &mut egui::Ui, color: Color32, label: &str) {
    egui::Frame::default()
        .fill(CARD)
        .stroke(egui::Stroke::new(1.0, STROKE))
        .corner_radius(egui::CornerRadius::same(18))
        .inner_margin(egui::Margin::symmetric(11, 5))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 7.0;
                let (rect, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                ui.painter().circle_filled(rect.center(), 4.0, color);
                ui.label(egui::RichText::new(label).size(12.5));
            });
        });
}

/// A titled section surface: a rounded card with a small uppercase header.
pub fn card<R>(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::default()
        .fill(CARD)
        .stroke(egui::Stroke::new(1.0, STROKE))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::same(14))
        .show(ui, |ui| {
            // every card spans the window's width, whatever it holds
            ui.set_min_width(ui.available_width());
            ui.label(egui::RichText::new(title.to_uppercase()).size(11.0).color(GREY).strong());
            ui.add_space(9.0);
            add(ui)
        })
        .inner
}

/// A section title inside a card (e.g. "Appearance"), marked by a short accent
/// bar under it.
pub fn subheading(ui: &mut egui::Ui, text: &str) {
    ui.label(egui::RichText::new(text).size(18.0).color(TEXT));
    let (bar, _) = ui.allocate_exact_size(egui::vec2(26.0, 2.0), egui::Sense::hover());
    ui.painter().rect_filled(bar, 1.0, ACCENT);
}

/// A titled group inside a card — what the goggles show as a page of its own
/// (e.g. Menu, OSD): an inset surface under a small accent title.
pub fn group<R>(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::default()
        .fill(BG)
        .stroke(egui::Stroke::new(1.0, STROKE))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin { left: 12, right: 12, top: 10, bottom: 12 })
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(egui::RichText::new(title.to_uppercase()).size(11.0).color(ACCENT).strong());
            add(ui)
        })
        .inner
}

/// A full-width button with its text centred (egui places a button's text by
/// the layout it sits in).
fn centred(ui: &mut egui::Ui, enabled: bool, btn: egui::Button) -> bool {
    ui.with_layout(egui::Layout::top_down(egui::Align::Center), |ui| ui.add_enabled(enabled, btn).clicked()).inner
}

/// A primary (accent-filled) action button, full width. Returns true on click.
pub fn primary_button(ui: &mut egui::Ui, text: &str, enabled: bool) -> bool {
    let fg = if enabled { Color32::from_rgb(8, 20, 18) } else { GREY };
    let btn = egui::Button::new(egui::RichText::new(text).color(fg).strong())
        .fill(if enabled { ACCENT } else { INPUT })
        .corner_radius(egui::CornerRadius::same(7))
        .min_size(egui::vec2(ui.available_width(), 34.0));
    centred(ui, enabled, btn)
}

/// A secondary (outlined) action button, full width.
pub fn secondary_button(ui: &mut egui::Ui, text: &str, enabled: bool) -> bool {
    let btn = egui::Button::new(egui::RichText::new(text).color(TEXT))
        .fill(INPUT)
        .stroke(egui::Stroke::new(1.0, STROKE))
        .corner_radius(egui::CornerRadius::same(7))
        .min_size(egui::vec2(ui.available_width(), 34.0));
    centred(ui, enabled, btn)
}

/// A remote key, from the mirror window's d-pad or the keyboard.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    Ok,
    Back,
}

/// An on/off toggle followed by its label, both clickable (the whole area).
pub fn switch(ui: &mut egui::Ui, on: bool, text: &str) -> egui::Response {
    let galley = egui::WidgetText::from(egui::RichText::new(text).strong()).into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        f32::INFINITY,
        egui::TextStyle::Button,
    );
    let h = 22.0;
    let track = egui::vec2(h * 1.8, h);
    let gap = 9.0;
    let size = egui::vec2(track.x + gap + galley.size().x, h.max(galley.size().y));
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let t = ui.ctx().animate_bool_responsive(resp.id, on);
        let track_rect = egui::Rect::from_min_size(egui::pos2(rect.left(), rect.center().y - h / 2.0), track);
        let r = h / 2.0;
        let off = if resp.hovered() { CARD_HI } else { INPUT };
        ui.painter().rect_filled(track_rect, r, if on { ACCENT } else { off });
        let x = egui::lerp(track_rect.left() + r..=track_rect.right() - r, t);
        ui.painter().circle_filled(egui::pos2(x, track_rect.center().y), r - 3.0, Color32::WHITE);
        let at = egui::pos2(track_rect.right() + gap, rect.center().y - galley.size().y / 2.0);
        ui.painter().galley(at, galley, TEXT);
    }
    resp
}

/// The remote's joystick as a small d-pad (painted arrows, crisp at any size).
/// Returns the arrow pressed, if any.
pub fn dpad(ui: &mut egui::Ui) -> Option<Key> {
    let key = egui::vec2(24.0, 20.0);
    let gap = 2.0;
    let size = egui::vec2(3.0 * key.x + 2.0 * gap, 3.0 * key.y + 2.0 * gap);
    let (area, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let arrows = [
        (Key::Up, 1.0, 0.0, egui::vec2(0.0, -1.0)),
        (Key::Left, 0.0, 1.0, egui::vec2(-1.0, 0.0)),
        (Key::Right, 2.0, 1.0, egui::vec2(1.0, 0.0)),
        (Key::Down, 1.0, 2.0, egui::vec2(0.0, 1.0)),
    ];
    let mut pressed = None;
    for (i, (k, col, row, dir)) in arrows.into_iter().enumerate() {
        let at = area.min + egui::vec2(col * (key.x + gap), row * (key.y + gap));
        let rect = egui::Rect::from_min_size(at, key);
        let resp = ui.interact(rect, ui.id().with(("dpad", i)), egui::Sense::click());
        if resp.clicked() {
            pressed = Some(k);
        }
        if ui.is_rect_visible(rect) {
            let w = ui.style().interact(&resp);
            ui.painter().rect(rect, w.corner_radius, w.weak_bg_fill, w.bg_stroke, egui::StrokeKind::Inside);
            let (c, r) = (rect.center(), key.y * 0.26);
            let (side, back) = (egui::vec2(-dir.y, dir.x) * r, c - dir * (0.6 * r));
            let tri = vec![c + dir * r, back + side, back - side];
            ui.painter().add(egui::Shape::convex_polygon(tri, w.fg_stroke.color, egui::Stroke::NONE));
        }
    }
    pressed
}

/// A horizontal segmented control: `labels` side by side, the picked one filled
/// with the accent. Returns the newly-clicked index (never the current one).
pub fn segmented(ui: &mut egui::Ui, id_salt: &str, labels: &[&str], picked: usize) -> Option<usize> {
    let (h, pad) = (28.0, 9.0);
    let font = egui::FontId::proportional(13.0);
    let p = ui.painter().clone();
    let galleys: Vec<_> = labels.iter().map(|t| p.layout_no_wrap((*t).to_owned(), font.clone(), TEXT)).collect();
    let widths: Vec<f32> = galleys.iter().map(|g| g.size().x + 2.0 * pad).collect();
    let total: f32 = widths.iter().sum();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(total, h), egui::Sense::hover());
    p.rect(rect, egui::CornerRadius::same(7), INPUT, egui::Stroke::new(1.0, STROKE), egui::StrokeKind::Inside);
    let mut clicked = None;
    let mut x = rect.left();
    for (i, (g, w)) in galleys.into_iter().zip(&widths).enumerate() {
        let seg = egui::Rect::from_min_size(egui::pos2(x, rect.top()), egui::vec2(*w, h));
        x += w;
        let resp = ui.interact(seg, ui.id().with((id_salt, i)), egui::Sense::click());
        let on = i == picked;
        if resp.clicked() && !on {
            clicked = Some(i);
        }
        let fg = if on {
            p.rect_filled(seg.shrink(3.0), egui::CornerRadius::same(5), ACCENT);
            Color32::from_rgb(0x20, 0x14, 0x06)
        } else if resp.hovered() {
            p.rect_filled(seg.shrink(3.0), egui::CornerRadius::same(5), CARD_HI);
            TEXT
        } else {
            GREY
        };
        p.galley(seg.center() - g.size() / 2.0, g, fg);
    }
    clicked
}

/// A wrapped row of colour swatches (`colors` as RRGGBB); the first is a "DJI"
/// chip (the goggles' own colour). Returns the newly-clicked index.
pub fn swatches(ui: &mut egui::Ui, id_salt: &str, colors: &[(&str, &str)], picked: usize) -> Option<usize> {
    let mut clicked = None;
    ui.push_id(id_salt, |ui| {
      ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
        for (i, (hex, name)) in colors.iter().enumerate() {
            let on = i == picked;
            let (rect, resp) = ui.allocate_exact_size(egui::vec2(26.0, 26.0), egui::Sense::click());
            resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, on, *name));
            if resp.clicked() && !on {
                clicked = Some(i);
            }
            if ui.is_rect_visible(rect) {
                let p = ui.painter();
                let fill = rect.shrink(4.0);
                if let Some(rgb) = parse_hex(hex) {
                    p.rect_filled(fill, 5, rgb);
                    p.rect_stroke(fill, 5, egui::Stroke::new(1.0, STROKE), egui::StrokeKind::Outside);
                } else {
                    // the "DJI" chip (no explicit colour): a dashed/neutral chip with "D"
                    p.rect(fill, 5, INPUT, egui::Stroke::new(1.0, STROKE), egui::StrokeKind::Inside);
                    p.text(fill.center(), egui::Align2::CENTER_CENTER, "D", egui::FontId::proportional(12.0), GREY);
                }
                let ring = if on {
                    Some(egui::Stroke::new(2.0, ACCENT))
                } else if resp.hovered() {
                    Some(egui::Stroke::new(1.0, TEXT))
                } else {
                    None
                };
                if let Some(s) = ring {
                    p.rect_stroke(rect, 7, s, egui::StrokeKind::Inside);
                }
            }
            resp.on_hover_text(*name);
        }
      });
    });
    clicked
}

fn parse_hex(hex: &str) -> Option<Color32> {
    if hex.len() != 6 {
        return None;
    }
    let n = u32::from_str_radix(hex, 16).ok()?;
    Some(Color32::from_rgb((n >> 16) as u8, (n >> 8) as u8, n as u8))
}

/// Register fonts for previews, each as a family named after its file stem
/// ("Orbitron.ttf" → "Orbitron"): the font picker of [`mod_settings_ui`] then
/// draws each font's name in that font.
pub fn add_preview_fonts(ctx: &egui::Context, fonts: &[(&str, &'static [u8])]) {
    use egui::epaint::text::{FontInsert, FontPriority, InsertFontFamily};
    for (file, data) in fonts {
        let name = file.rsplit_once('.').map_or(*file, |(stem, _)| stem);
        let family = InsertFontFamily { family: egui::FontFamily::Name(name.into()), priority: FontPriority::Highest };
        ctx.add_font(FontInsert::new(name, egui::FontData::from_static(data), vec![family]));
    }
}

/// A font's name, drawn in that font when the app has it (see
/// [`add_preview_fonts`]), else in the UI font.
fn font_text(ui: &egui::Ui, name: &str) -> egui::RichText {
    let fam = egui::FontFamily::Name(name.into());
    let txt = egui::RichText::new(name);
    if ui.ctx().fonts(|f| f.families().contains(&fam)) {
        txt.family(fam)
    } else {
        txt
    }
}

/// A settings row's label, above its control.
fn row_label(ui: &mut egui::Ui, label: &str) {
    ui.add_space(8.0);
    ui.label(label);
    ui.add_space(2.0);
}

fn index_of(opts: &[mods::Opt], value: &str) -> usize {
    opts.iter().position(|(v, _)| *v == value).unwrap_or(0)
}

/// A row with a segmented control. Returns the newly picked value.
fn choice_row(ui: &mut egui::Ui, label: &str, id: &str, opts: &[mods::Opt], cur: &str) -> Option<String> {
    row_label(ui, label);
    let labels: Vec<&str> = opts.iter().map(|(_, l)| *l).collect();
    segmented(ui, id, &labels, index_of(opts, cur)).map(|i| opts[i].0.to_owned())
}

/// The Overlay row's PC-mirroring state, owned by the app (the streamer is its
/// job): the windows to offer, the one picked, and the live status to show.
#[derive(Default)]
pub struct OverlayPick {
    /// windows to choose from (id: HWND or CGWindowID, title), refreshed by the
    /// app as the list opens
    pub windows: Vec<(isize, String)>,
    /// the window picked, by its id
    pub pick: Option<isize>,
    /// the list was open on the last frame (so it is re-read only as it opens)
    pub list_open: bool,
    /// the list just opened this frame — the app re-reads `windows`
    pub just_opened: bool,
    /// a line shown under the row while streaming (e.g. "30 img/s · 8 Mbit/s
    /// · 40 ms to the screen")
    pub status: Option<String>,
    /// what its figures are, on hover
    pub tip: Option<String>,
    /// a helper line under it
    pub note: Option<String>,
}

/// The "Overlay" row: Off / Camera / PC mirroring, with — for PC mirroring — a
/// window picker beside the choice and a status line under it. Returns the newly
/// picked mode ("" / "camera" / "pc").
fn overlay_row(ui: &mut egui::Ui, cur: &str, o: &mut OverlayPick) -> Option<String> {
    row_label(ui, "Overlay");
    let mut picked = None;
    ui.horizontal(|ui| {
        let labels: Vec<&str> = mods::OVERLAY.iter().map(|(_, l)| *l).collect();
        if let Some(i) = segmented(ui, "overlay", &labels, index_of(mods::OVERLAY, cur)) {
            picked = Some(mods::OVERLAY[i].0.to_owned());
        }
        if cur == "pc" {
            ui.add_space(8.0);
            let current = o.pick.and_then(|h| o.windows.iter().find(|(hw, _)| *hw == h)).map(|(_, t)| t.clone());
            let mut open = false;
            egui::ComboBox::from_id_salt("overlay_pc_window")
                .selected_text(current.unwrap_or_else(|| "Pick a window…".into()))
                .width((ui.available_width() - 4.0).max(150.0))
                .show_ui(ui, |ui| {
                    open = true;
                    for (hw, title) in &o.windows {
                        let label: String = title.chars().take(60).collect();
                        ui.selectable_value(&mut o.pick, Some(*hw), label);
                    }
                });
            o.just_opened = open && !o.list_open;
            o.list_open = open;
        } else {
            o.just_opened = false;
        }
    });
    if cur == "pc" {
        if let Some(st) = &o.status {
            ui.add_space(2.0);
            match &o.tip {
                Some(t) => figures(ui, st, t),
                None => {
                    ui.colored_label(ACCENT, st);
                }
            }
        }
        if let Some(n) = &o.note {
            note(ui, n);
        }
    }
    picked
}

/// A row of colour swatches. Returns the newly picked value.
fn colour_row(ui: &mut egui::Ui, label: &str, id: &str, cur: &str) -> Option<String> {
    row_label(ui, label);
    swatches(ui, id, mods::COLOURS, index_of(mods::COLOURS, cur)).map(|i| mods::COLOURS[i].0.to_owned())
}

/// A font picker: the goggles' own font, then their library, each name drawn
/// in its font. Returns the newly picked file name ("" = the goggles' own).
fn font_row(ui: &mut egui::Ui, label: &str, id: &str, fonts: &[(String, String)], cur: &str) -> Option<String> {
    row_label(ui, label);
    let all = std::iter::once(("", "DJI")).chain(fonts.iter().map(|(f, n)| (f.as_str(), n.as_str())));
    let shown = fonts.iter().find(|(f, _)| f == cur).map_or("DJI", |(_, n)| n.as_str());
    let mut picked = None;
    // tall enough to show the built-in library without scrolling
    let combo = egui::ComboBox::from_id_salt(id).selected_text(font_text(ui, shown)).width(220.0).height(320.0);
    combo.show_ui(ui, |ui| {
        for (file, name) in all {
            if ui.selectable_label(file == cur, font_text(ui, name)).clicked() && file != cur {
                picked = Some(file.to_owned());
            }
        }
    });
    picked
}

/// The two wallpapers' previews, when the app has read them from the goggles
/// (DJI's own, and the custom one).
#[derive(Default)]
pub struct WallpaperThumbs {
    pub dji: Option<egui::TextureHandle>,
    pub custom: Option<egui::TextureHandle>,
}

/// What the user did in the mods' settings.
#[derive(Debug, PartialEq)]
pub enum ModAction {
    /// a setting's new value, to write to the goggles
    Set(Which, String),
    /// "Import…": pick a picture on the PC for the custom wallpaper
    ImportWallpaper,
}

/// A wallpaper preview's size (16:9, as the goggles' screen).
const TILE: egui::Vec2 = egui::vec2(192.0, 108.0);

/// One wallpaper as a clickable preview with its name under it; the picked one
/// outlined in the accent with a check mark.
fn wallpaper_tile(ui: &mut egui::Ui, label: &str, tex: Option<&egui::TextureHandle>, on: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(TILE.x, TILE.y + 24.0), egui::Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, on, label));
    if ui.is_rect_visible(rect) {
        let pic = egui::Rect::from_min_size(rect.min, TILE);
        let p = ui.painter();
        match tex {
            Some(t) => {
                egui::Image::new((t.id(), TILE)).corner_radius(6).paint_at(ui, pic);
            }
            None => {
                p.rect_filled(pic, 6.0, INPUT);
                p.text(pic.center(), egui::Align2::CENTER_CENTER, "Read from the goggles", egui::FontId::proportional(12.0), GREY);
            }
        }
        let ring = if on {
            egui::Stroke::new(2.5, ACCENT)
        } else if resp.hovered() {
            egui::Stroke::new(1.5, TEXT)
        } else {
            egui::Stroke::new(1.0, STROKE)
        };
        p.rect_stroke(pic, 6.0, ring, egui::StrokeKind::Inside);
        if on {
            // a check mark in an accent disc, top right
            let c = pic.right_top() + egui::vec2(-14.0, 14.0);
            p.circle_filled(c, 9.0, ACCENT);
            let ink = egui::Stroke::new(2.0, Color32::from_rgb(0x20, 0x14, 0x06));
            p.line_segment([c + egui::vec2(-4.0, 0.0), c + egui::vec2(-1.0, 3.0)], ink);
            p.line_segment([c + egui::vec2(-1.0, 3.0), c + egui::vec2(4.5, -3.5)], ink);
        }
        let (font, color) = (egui::FontId::proportional(13.0), if on { ACCENT } else { TEXT });
        p.text(egui::pos2(pic.center().x, pic.bottom() + 13.0), egui::Align2::CENTER_CENTER, label, font, color);
    }
    resp
}

/// The wallpapers as two previews to click (DJI's, the custom one), and the
/// button that imports a custom one, on the custom one's right — the three
/// centred in the section (egui lays a row out from its left edge, so the
/// row's width is added up first and the free space put before it).
fn wallpaper_row(ui: &mut egui::Ui, cur: &str, thumbs: &WallpaperThumbs) -> (Option<String>, bool) {
    const GAP: f32 = 14.0;
    const IMPORT_W: f32 = 120.0;
    row_label(ui, "Wallpaper");
    let (mut picked, mut import) = (None, false);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = GAP;
        let row = 2.0 * TILE.x + IMPORT_W + 2.0 * GAP;
        let pad = (ui.available_width() - row) / 2.0;
        if pad > 0.0 {
            ui.add_space(pad);
        }
        for (i, (value, label)) in mods::WALLPAPER.iter().enumerate() {
            let tex = if i == 0 { thumbs.dji.as_ref() } else { thumbs.custom.as_ref() };
            if wallpaper_tile(ui, label, tex, cur == *value).clicked() && cur != *value {
                picked = Some((*value).to_owned());
            }
        }
        // centred on the previews
        ui.allocate_ui_with_layout(egui::vec2(IMPORT_W, TILE.y), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            let b = egui::Button::new(egui::RichText::new("Import…").color(TEXT))
                .fill(INPUT)
                .stroke(egui::Stroke::new(1.0, STROKE))
                .corner_radius(egui::CornerRadius::same(7))
                .min_size(egui::vec2(IMPORT_W, 34.0));
            import = ui
                .add(b)
                .on_hover_text("Pick a picture on this PC: it becomes the custom wallpaper (cropped to fill 1920×1080).")
                .clicked();
        });
    });
    (picked, import)
}

/// A [`group`] whose content is at least `min_h` tall, for groups shown side by
/// side at the same height; also returns its content's own height. (egui's
/// `set_min_height` reserves from the cursor down, so it goes first, and the
/// content's height is the cursor's move.)
fn group_sized<R>(ui: &mut egui::Ui, title: &str, min_h: f32, add: impl FnOnce(&mut egui::Ui) -> R) -> (R, f32) {
    group(ui, title, |ui| {
        ui.set_min_height(min_h);
        let start = ui.cursor().top();
        let r = add(ui);
        let natural = (ui.cursor().top() - start - ui.spacing().item_spacing.y).max(0.0);
        (r, natural)
    })
}

/// Below this width the Menu and OSD groups are stacked instead of side by side.
const SIDE_BY_SIDE_MIN: f32 = 700.0;

/// The mods' settings, in the order and groups of the goggles' Settings > Mods
/// page: Appearance (the wallpaper on top, then the Menu and OSD groups side by
/// side; in the app, Curved OSD then the crosshair colour come last in the OSD
/// group), then Features. `s` is updated in place; returns what the user did
/// this frame (a setting's new value for the caller to write to the goggles,
/// or a wallpaper to import).
pub fn mod_settings_ui(ui: &mut egui::Ui, s: &mut mods::Settings, thumbs: &WallpaperThumbs, overlay: &mut OverlayPick) -> Option<ModAction> {
    let mut changed = None;
    let mut pick = |w: Which, v: Option<String>| {
        if let Some(v) = v {
            changed = Some((w, v));
        }
    };
    let cur = |w: Which| s.get(w);

    subheading(ui, "Appearance");
    let (wallpaper, import) = wallpaper_row(ui, cur(Which::Wallpaper), thumbs);
    pick(Which::Wallpaper, wallpaper);
    ui.add_space(12.0);
    let menu = |ui: &mut egui::Ui, pick: &mut dyn FnMut(Which, Option<String>)| {
        pick(Which::MenuTheme, choice_row(ui, "Theme", "menu_theme", mods::MENU_THEMES, cur(Which::MenuTheme)));
        pick(Which::MenuFont, font_row(ui, "Font", "menu_font", &s.fonts, cur(Which::MenuFont)));
        pick(Which::MenuColour, colour_row(ui, "Font colour", "menu_colour", cur(Which::MenuColour)));
    };
    let osd = |ui: &mut egui::Ui, pick: &mut dyn FnMut(Which, Option<String>)| {
        pick(Which::OsdTheme, choice_row(ui, "Theme", "osd_theme", mods::OSD_THEMES, cur(Which::OsdTheme)));
        pick(Which::OsdFont, font_row(ui, "Font", "osd_font", &s.fonts, cur(Which::OsdFont)));
        pick(Which::OsdColour, colour_row(ui, "Font colour", "osd_colour", cur(Which::OsdColour)));
        pick(Which::Curved, choice_row(ui, "Curved OSD", "osd_curve", mods::CURVE, cur(Which::Curved)));
        pick(Which::OsdMire, colour_row(ui, "Crosshair colour", "osd_mire", cur(Which::OsdMire)));
    };
    if ui.available_width() >= SIDE_BY_SIDE_MIN {
        // Menu on the left, OSD on the right, at the height of the taller one
        // (measured on the previous frame)
        let id = ui.id().with("menu_osd_height");
        let h = ui.ctx().data(|d| d.get_temp::<f32>(id)).unwrap_or(0.0);
        let mut tallest = 0.0f32;
        ui.columns(2, |cols| {
            tallest = tallest.max(group_sized(&mut cols[0], "Menu", h, |ui| menu(ui, &mut pick)).1);
            tallest = tallest.max(group_sized(&mut cols[1], "OSD", h, |ui| osd(ui, &mut pick)).1);
        });
        if tallest != h {
            ui.ctx().data_mut(|d| d.insert_temp(id, tallest));
            ui.ctx().request_repaint();
        }
    } else {
        group(ui, "Menu", |ui| menu(ui, &mut pick));
        ui.add_space(10.0);
        group(ui, "OSD", |ui| osd(ui, &mut pick));
    }
    ui.add_space(16.0);
    subheading(ui, "Features");
    pick(Which::Overlay, overlay_row(ui, cur(Which::Overlay), overlay));
    note(ui, "A picture in a small window in the top-left corner, over the interface. Camera: the goggles' own camera — the goggles' PiP (picture-in-picture) view, the other way around. PC mirroring: a PC window, like full-screen PC Mirroring but in the corner (they cannot run at the same time).");
    ui.add_space(8.0);
    pick(Which::Otg, choice_row(ui, "USB-C PC mode", "otg", mods::OTG, cur(Which::Otg)));
    note(ui, "Off, the goggles are not seen over USB-C while they are on. On forces OTG mode so one USB-C ↔ USB-C cable gives both data and charging — for long sessions. A USB-C-to-USB-A cable does not charge the goggles.");

    if let Some((w, v)) = &changed {
        s.set(*w, v);
    }
    match changed {
        Some((w, v)) => Some(ModAction::Set(w, v)),
        None if import => Some(ModAction::ImportWallpaper),
        None => None,
    }
}

/// A destructive action button (red when enabled), full width.
pub fn danger_button(ui: &mut egui::Ui, text: &str, enabled: bool) -> bool {
    let fg = if enabled { Color32::from_rgb(0x20, 0x08, 0x08) } else { GREY };
    let fill = if enabled { RED } else { INPUT };
    let btn = egui::Button::new(egui::RichText::new(text).color(fg).strong())
        .fill(fill)
        .corner_radius(egui::CornerRadius::same(7))
        .min_size(egui::vec2(ui.available_width(), 34.0));
    centred(ui, enabled, btn)
}

/// The goggles connection: plugged in? in normal or ADB mode? the mods
/// installed or not? — as a wrapped row of status pills.
pub fn status_ui(ui: &mut egui::Ui, snap: &Snapshot) {
    use crate::usb::Mode;
    // the two pills' labels (depends on the state), used to centre the row:
    // egui's cursor layout places widgets left-to-right from the start of the
    // row, so we pre-compute the row's width from the text and add the
    // matching left space.
    let left_label = if snap.adb_ready() {
        "Connected · ADB mode"
    } else {
        match snap.usb {
            Mode::Normal => "Connected · Normal mode",
            Mode::Adb | Mode::Other => "Connected · connecting…",
            Mode::Absent => "Not connected",
        }
    };
    // the mods, with the version they were installed by
    let mods = snap.status.as_ref().filter(|s| snap.adb_ready() && s.persistent);
    let outdated = mods.is_some_and(|s| s.mods_outdated());
    let right_label = if snap.adb_ready() {
        Some(match mods.map(|s| s.mods_version.as_deref()) {
            Some(Some(v)) => format!("Mods: installed · {}", crate::shown_version(v)),
            Some(None) => "Mods: installed · older version".to_owned(),
            None => "Mods: not installed".to_owned(),
        })
    } else if snap.usb == Mode::Normal {
        Some("Switch to ADB mode to manage".to_owned())
    } else {
        None
    };
    // each badge: 11 px padding on each side, 8 px dot + 7 px gap, 1 px stroke
    // on each side. One badge = text + 44 px.
    let pill_width = |text: &str| -> f32 {
        ui.painter().layout_no_wrap(text.into(), egui::FontId::proportional(12.5), TEXT).size().x + 44.0
    };
    let gap = 20.0;
    let total = pill_width(left_label) + right_label.as_deref().map_or(0.0, |t| pill_width(t) + gap);

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        let pad = ((ui.available_width() - total) / 2.0).max(0.0);
        if pad > 0.0 {
            ui.add_space(pad);
        }
        // connection + USB mode (ADB is the ground truth for ADB access).
        let left_color = match (snap.adb_ready(), snap.usb) {
            (true, _) => GREEN,
            (false, Mode::Normal) => AMBER,
            (false, Mode::Adb | Mode::Other) => AMBER,
            (false, Mode::Absent) => GREY,
        };
        badge(ui, left_color, left_label);
        if let Some(rl) = &right_label {
            let right_color = match mods {
                Some(_) if outdated => ACCENT,
                Some(_) => GREEN,
                None => GREY,
            };
            badge(ui, right_color, rl);
        }
    });

    // mods older than this app: a reinstall brings them up to date
    if let Some(s) = mods.filter(|_| outdated) {
        let app = crate::shown_version(crate::VERSION);
        let which = match &s.mods_version {
            Some(v) => format!("The mods on the goggles are {}, older than this app ({app})", crate::shown_version(v)),
            None => format!("The mods on the goggles are older than this app ({app})"),
        };
        ui.add_space(6.0);
        ui.vertical_centered(|ui| {
            ui.label(egui::RichText::new(format!("{which}: reinstall the mods to update them.")).size(12.5).color(ACCENT));
        });
    }

    if let Some(e) = &snap.error {
        ui.add_space(6.0);
        ui.colored_label(RED, format!("Status error: {e}"));
    }
}

/// The automatic switch to ADB (both apps): it starts on its own when the
/// goggles show up in normal mode with the WinUSB driver ready and, if it
/// fails, tries again a few times, a few seconds apart — goggles that just
/// booted show their USB interface a moment before they answer on it (the one
/// try there was then failed, "unknown error", until the app restarted).
#[derive(Default)]
pub struct AutoSwitch {
    tries: u32,
    next: Option<std::time::Instant>,
}

impl AutoSwitch {
    const TRIES: u32 = 5;
    const GAP: Duration = Duration::from_secs(3);

    /// The goggles reached ADB, or left: the next time starts afresh.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// A switch failed: whether another automatic try follows (in a few
    /// seconds).
    pub fn failed(&mut self) -> bool {
        self.next = Some(std::time::Instant::now() + Self::GAP);
        self.tries < Self::TRIES
    }

    /// Time for an automatic try (it is counted); else, the next one's wait.
    fn due(&mut self) -> Result<(), Option<Duration>> {
        if self.tries >= Self::TRIES {
            return Err(None);
        }
        let now = std::time::Instant::now();
        if let Some(t) = self.next.filter(|t| now < *t) {
            return Err(Some(t - now));
        }
        self.tries += 1;
        self.next = None;
        Ok(())
    }
}

/// With no goggles on the bus (both apps): the cable that works. Out of the box
/// their USB-C port works the other way round (it sends their video to a phone).
pub const CABLE_NOTE: &str = "Connect the goggles with a USB-A to USB-C cable — a USB-C to USB-C cable only works \
     once the mods' USB-C PC mode is on.";

/// The goggles in normal USB mode: the switch to ADB (both apps). When the
/// WinUSB driver is already bound it starts on its own ([`AutoSwitch`]), so
/// plugging the goggles in brings the app straight to ADB — no click, no
/// prompt. Where the driver is not set up yet it waits for a click, so the
/// one-time Windows driver prompt is never a surprise. `busy`: a switch is
/// running. Returns `true` to start one ([`crate::duml::switch_to_adb`]).
pub fn adb_switch_ui(ui: &mut egui::Ui, busy: bool, auto: &mut AutoSwitch) -> bool {
    use crate::usb::Zadig;
    if busy {
        note(ui, "Switching to ADB mode…");
        return false;
    }
    // probed only while idle, so it never claims interface 4 while a switch needs it
    #[cfg(windows)]
    let zadig = crate::usb::check_zadig();
    #[cfg(not(windows))]
    let zadig = Zadig::Ok;
    if zadig == Zadig::Ok {
        let start = match auto.due() {
            Ok(()) => true,
            Err(wait) => {
                if let Some(w) = wait {
                    ui.ctx().request_repaint_after(w);
                }
                false
            }
        };
        note(ui, "Goggles in normal mode — switching to ADB automatically to read their state.");
        ui.add_space(6.0);
        return secondary_button(ui, "Switch to ADB mode (retry)", true) || start;
    }
    let start = primary_button(ui, "Switch to ADB mode", true);
    ui.add_space(6.0);
    note(ui, if let Zadig::Busy(_) = zadig {
        "Interface 4 is busy — close DJI Assistant (or any tool using the goggles), then switch to ADB mode."
    } else {
        "First time on this PC: the WinUSB driver (interface 4) is installed with one Windows prompt, then the goggles switch to ADB."
    });
    start
}

/// The studio settings: which OSD items go to the output (two by row, then the
/// figures of its video) and the colour they are sent in — the same in both apps.
/// Returns `true` when anything changed (the caller saves).
pub fn studio_settings_ui(ui: &mut egui::Ui, settings: &mut studio::Settings) -> bool {
    let mut changed = studio_items(ui, settings);
    section(ui, "ITEM COLOUR");
    changed |= studio_colours(ui, &mut settings.color);
    changed
}

const STATS_TIP: &str = "The resolution, pictures per second and bitrate of the drone's video the Studio \
    receives (updated every second), top left of the picture.";

/// The items sent to the Studio, two by row, then the figures of its video.
fn studio_items(ui: &mut egui::Ui, s: &mut studio::Settings) -> bool {
    let mut changed = false;
    egui::Grid::new("studio_items").num_columns(2).spacing([28.0, 6.0]).show(ui, |ui| {
        for (i, item) in studio::ITEMS.iter().enumerate() {
            changed |= ui.checkbox(&mut s.items[i], item.name).changed();
            if i % 2 == 1 {
                ui.end_row();
            }
        }
        changed |= ui.checkbox(&mut s.stats, studio::STATS_NAME).on_hover_text(STATS_TIP).changed();
    });
    changed
}

/// The colour of the Studio's items: as on the goggles ("D"), white, or one of
/// the goggles' text colours.
fn studio_colours(ui: &mut egui::Ui, color: &mut Option<[u8; 3]>) -> bool {
    let list: Vec<(&str, &str)> = [("", "Like the goggles"), ("FFFFFF", "White")]
        .into_iter()
        .chain(mods::COLOURS.iter().copied().filter(|(hex, _)| !hex.is_empty()))
        .collect();
    let picked = match color {
        None => 0,
        Some(rgb) => list.iter().position(|(hex, _)| studio::parse_rgb(hex) == Some(*rgb)).unwrap_or(usize::MAX),
    };
    match swatches(ui, "studio_colour", &list, picked) {
        Some(i) => {
            *color = studio::parse_rgb(list[i].0);
            true
        }
        None => false,
    }
}

/// A part of a menu or a card, under its small capitalised title.
pub(crate) fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(14.0);
    ui.label(egui::RichText::new(title).size(11.0).extra_letter_spacing(0.8).color(ACCENT).strong());
    ui.add_space(4.0);
}

/// What the operator did in the studio output panel ([`studio_output_ui`]).
pub enum StudioAction {
    /// start the output (the caller also starts the capture, if it manages it)
    Start,
    /// stop the output
    Stop,
    /// restart the drone's video from a full picture ("Start picture")
    Resync,
    /// open or close the OBS window (where this build decodes one)
    ObsWindow,
}

// Hover texts the studio panel and the LiveView & Studio window share.
pub(crate) const OBS_TIP: &str = "A window “OpenG3 Studio” with the drone's video and the picked items, already \
    decoded: in OBS, “Window Capture” shows it without the delay of a media source.";
pub(crate) const RESYNC_TIP: &str = "Restarts the goggles' video: the Studio and waiting players start again from a \
    full picture. The goggles' video freezes half a second: drone on the ground.";
pub(crate) const WAITING_TIP: &str = "They wait for the drone's first full picture: “Start picture” (drone on the \
    ground), or the drone connecting.";

/// The studio picture's state from its figures: a colour, a short label, and
/// what it means (for a hover). Amber while players wait for a clean picture.
pub(crate) fn studio_state(s: &studio::Stats) -> (Color32, &'static str, &'static str) {
    let (c, label, about) = match s.clean {
        Some(true) => (GREEN, "Clean picture", "the drone's video arrives whole, from a full picture."),
        Some(false) => (
            AMBER,
            "Damaged picture",
            "the drone's video was joined mid-stream, or pictures were lost: grey or frozen areas possible. \
             “Start picture” makes it clean, drone on the ground.",
        ),
        None => (GREY, "Waiting for the drone's video", "nothing arrives from the drone yet."),
    };
    (if s.waiting > 0 { AMBER } else { c }, label, about)
}

/// A small coloured status dot.
pub(crate) fn status_dot(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(9.0, 9.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.5, color);
}

/// "0 players", "1 player", "2 players".
pub(crate) fn count(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

/// A remark under a control, smaller (menus and how-tos).
pub(crate) fn small_note(ui: &mut egui::Ui, text: &str) {
    ui.add(egui::Label::new(egui::RichText::new(text).size(11.5).color(GREY)).wrap());
}

/// One numbered step of a how-to.
fn step(ui: &mut egui::Ui, n: usize, text: &str) {
    ui.horizontal_top(|ui| {
        ui.label(egui::RichText::new(format!("{n}.")).color(ACCENT));
        ui.add(egui::Label::new(text).wrap());
    });
}

/// An address to type in OBS, under its step, and a button that copies it.
fn address(ui: &mut egui::Ui, value: &str) {
    ui.horizontal(|ui| {
        ui.add_space(18.0);
        egui::Frame::new()
            .fill(ui.visuals().extreme_bg_color)
            .corner_radius(4.0)
            .inner_margin(egui::Margin::symmetric(6, 2))
            .show(ui, |ui| ui.label(egui::RichText::new(value).monospace()));
        if ui.small_button("Copy").on_hover_text("Copy the address").clicked() {
            ui.ctx().copy_text(value.to_owned());
        }
    });
    ui.add_space(2.0);
}

/// The OBS source that captures the OBS window, per OS.
#[cfg(not(target_os = "macos"))]
const OBS_CAPTURE_STEP: &str = "In OBS: Window Capture, window “OpenG3 Studio”, capture method “Windows 10”.";
#[cfg(target_os = "macos")]
const OBS_CAPTURE_STEP: &str =
    "In OBS: macOS Screen Capture, method “Window Capture”, window “OpenG3 Studio” (allow OBS to record the screen).";

/// How to connect OBS, under a collapsed "Connect OBS": through the OBS window
/// when this build decodes one (`obs_window`), and through the Media Source and
/// Browser sources. Both servers listen on this PC only (127.0.0.1).
pub(crate) fn studio_obs_help(ui: &mut egui::Ui, obs_window: bool) {
    egui::CollapsingHeader::new(egui::RichText::new("Connect OBS").strong()).id_salt("studio_obs_help").show(ui, |ui| {
        if obs_window {
            ui.label(egui::RichText::new("The OBS window — the most responsive").strong());
            step(ui, 1, "“Open the OBS window”, above.");
            step(ui, 2, OBS_CAPTURE_STEP);
            step(ui, 3, "Keep the window open: it may go behind others, but not be minimised.");
            small_note(
                ui,
                "The video and items are already assembled and decoded there: a few tens of milliseconds of delay \
                 instead of about 1 s.",
            );
            ui.add_space(12.0);
            ui.label(egui::RichText::new("Media Source + Browser — the exact original stream").strong());
        }
        step(ui, 1, "The video: Media Source, untick “Local File”, input format mpegts, network buffering 0 MB, input:");
        address(ui, &format!("tcp://127.0.0.1:{}", studio::VIDEO_PORT));
        step(ui, 2, "Right-click the source › Transform › Fit to screen (as in the goggles). OBS can connect at any time, even in flight.");
        step(ui, 3, "The items: Browser, width 1920, height 1080, above the video (transparent background), URL:");
        address(ui, &format!("http://127.0.0.1:{}", studio::OSD_PORT));
        small_note(
            ui,
            "About 1 s of delay in OBS: its player decodes some twenty pictures ahead. OBS opened before the \
             Studio: “Refresh” in the Browser's properties. Black video after a Studio stop: select the media \
             source, then “Restart” under the preview.",
        );
    });
}

/// The studio output panel: a Start button when stopped; while it runs, the
/// picture's state, the drone's live figures and the OBS players, then Stop, the
/// OBS window, a "Start picture" when the picture is damaged or players wait,
/// and how to connect OBS. `stats` is the running output's figures (`None` when
/// stopped); `can_start` enables Start (goggles connected with the mods);
/// `obs_window` is whether the OBS window is open, `None` where this build has
/// no decoder for it. Returns the action the caller runs — it owns the session
/// (and, for the Bridge, the capture).
pub fn studio_output_ui(
    ui: &mut egui::Ui,
    stats: Option<&studio::Stats>,
    can_start: bool,
    obs_window: Option<bool>,
) -> Option<StudioAction> {
    let mut action = None;
    match stats {
        Some(s) => {
            let (color, state, about) = studio_state(s);
            ui.horizontal(|ui| {
                status_dot(ui, color);
                ui.label(egui::RichText::new(state).strong()).on_hover_text(about);
                if !s.status.is_empty() && s.status != "live" {
                    ui.label(egui::RichText::new(&s.status).color(GREY));
                }
            });
            let codec = s.codec.map(|c| format!("{} · ", c.name())).unwrap_or_default();
            let size = s.size.map(|(w, h)| format!("{w}×{h} · ")).unwrap_or_default();
            let lat = s.latency_ms.map(|ms| format!(" · {ms:.0} ms")).unwrap_or_default();
            ui.label(egui::RichText::new(format!("{codec}{size}{:.0} img/s · {:.1} Mbit/s{lat}", s.fps, s.mbps)).monospace());
            ui.horizontal(|ui| {
                ui.label(count(s.players, "player"));
                if s.waiting > 0 {
                    ui.label(egui::RichText::new(format!("· {} waiting for a start picture", s.waiting)).color(AMBER))
                        .on_hover_text(WAITING_TIP);
                }
            });
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                let b = |text: &str| egui::Button::new(text).min_size(egui::vec2(0.0, 28.0));
                if ui.add(b("Stop studio output")).clicked() {
                    action = Some(StudioAction::Stop);
                }
                if let Some(open) = obs_window {
                    let text = if open { "Close the OBS window" } else { "Open the OBS window" };
                    if ui.add(b(text)).on_hover_text(OBS_TIP).clicked() {
                        action = Some(StudioAction::ObsWindow);
                    }
                }
                if (s.clean == Some(false) || s.waiting > 0) && ui.add(b("Start picture")).on_hover_text(RESYNC_TIP).clicked() {
                    action = Some(StudioAction::Resync);
                }
            });
            ui.add_space(8.0);
            studio_obs_help(ui, obs_window.is_some());
        }
        None => {
            if primary_button(ui, "Start studio output", can_start) {
                action = Some(StudioAction::Start);
            }
            if !can_start {
                ui.add_space(4.0);
                note(ui, "Connect the goggles with the mods installed to start.");
            }
        }
    }
    action
}

/// The app's updates, the same in both apps: a look for a newer release in the
/// background (at most once a day), the footer's button, and the window that
/// offers it — "Update now" downloads it, puts it in place and restarts the app
/// with nothing else to do.
#[cfg(feature = "update")]
pub struct Updater {
    app: crate::update::App,
    current: &'static str,
    state: Arc<Mutex<UpdateState>>,
}

#[cfg(feature = "update")]
#[derive(Default)]
struct UpdateState {
    /// the newer release found
    found: Option<crate::update::Update>,
    /// its window is open
    open: bool,
    step: UpdateStep,
}

/// Where the update stands.
#[cfg(feature = "update")]
#[derive(Clone, Default, PartialEq)]
enum UpdateStep {
    #[default]
    Idle,
    Checking,
    UpToDate,
    CheckFailed(String),
    /// the download, from 0 to 1
    Downloading(f32),
    Failed(String),
    /// the new version is starting: this one closes
    Restarting,
}

#[cfg(feature = "update")]
impl Updater {
    /// Start looking in the background: at start, then every hour, at most once
    /// a day; a newer release opens its window. `current`: the running version
    /// (`env!("CARGO_PKG_VERSION")`).
    pub fn start(ctx: &egui::Context, app: crate::update::App, current: &'static str) -> Self {
        let state = Arc::new(Mutex::new(UpdateState::default()));
        let (s, ctx) = (state.clone(), ctx.clone());
        std::thread::spawn(move || {
            crate::update::cleanup();
            loop {
                if let Some(u) = crate::update::check_daily(current, app) {
                    let mut st = s.lock().unwrap();
                    if !matches!(st.step, UpdateStep::Downloading(_) | UpdateStep::Restarting) {
                        st.found = Some(u);
                        st.open = true;
                        ctx.request_repaint();
                    }
                }
                std::thread::sleep(Duration::from_secs(3600));
            }
        });
        Self { app, current, state }
    }

    /// The footer pinned to the window's bottom (call it before the central
    /// panel), and the update's window when open. `busy`: the app is doing
    /// something a restart would cut short; the update waits for it.
    pub fn show(&self, ctx: &egui::Context, busy: bool) {
        egui::TopBottomPanel::bottom("footer")
            .frame(egui::Frame::default().fill(BG).inner_margin(egui::Margin::ZERO))
            .show_separator_line(false)
            .exact_height(40.0)
            .show(ctx, |ui| self.footer(ui, busy));
        if !busy {
            self.window(ctx);
        }
    }

    fn footer(&self, ui: &mut egui::Ui, busy: bool) {
        let (newer, note) = {
            let st = self.state.lock().unwrap();
            let note = match &st.step {
                UpdateStep::Checking => Some(("Checking…".to_owned(), GREY)),
                UpdateStep::UpToDate => Some(("Up to date".to_owned(), GREEN)),
                UpdateStep::CheckFailed(e) => Some((format!("No answer: {e}"), RED)),
                _ => None,
            };
            (st.found.as_ref().map(|u| crate::shown_version(&u.version)), note)
        };
        let note = note.as_ref().map(|(text, c)| (text.as_str(), *c));
        match footer(ui, self.current, newer.as_deref(), note, !busy) {
            Some(FooterAction::Update) => self.state.lock().unwrap().open = true,
            Some(FooterAction::Check) => self.check_now(ui.ctx()),
            None => {}
        }
    }

    /// Look for a newer release now (the footer's button), skipped ones too.
    fn check_now(&self, ctx: &egui::Context) {
        self.state.lock().unwrap().step = UpdateStep::Checking;
        let (s, ctx, app, current) = (self.state.clone(), ctx.clone(), self.app, self.current);
        std::thread::spawn(move || {
            let r = crate::update::latest(current, app);
            let mut st = s.lock().unwrap();
            match r {
                Ok(Some(u)) => {
                    st.found = Some(u);
                    st.open = true;
                    st.step = UpdateStep::Idle;
                }
                Ok(None) => st.step = UpdateStep::UpToDate,
                Err(e) => st.step = UpdateStep::CheckFailed(e),
            }
            ctx.request_repaint();
        });
    }

    /// The window offering the newer release: its notes, then "Update now"
    /// (download, swap, restart, by themselves), "Next time" or "Skip this
    /// version".
    fn window(&self, ctx: &egui::Context) {
        let (u, step) = {
            let st = self.state.lock().unwrap();
            match (&st.found, st.open) {
                (Some(u), true) => (u.clone(), st.step.clone()),
                _ => return,
            }
        };
        if step == UpdateStep::Restarting {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        let working = matches!(step, UpdateStep::Downloading(_) | UpdateStep::Restarting);
        let name = match self.app {
            crate::update::App::Main => "OpenG3",
            crate::update::App::Bridge => "OpenG3 Bridge",
        };
        let (mut now, mut later, mut skip) = (false, false, false);
        // as wide as the window allows (the Bridge's is narrow)
        let width = (ctx.content_rect().width() - 64.0).clamp(280.0, 440.0);
        let resp = egui::Modal::new(egui::Id::new("update")).show(ctx, |ui| {
            ui.set_width(width);
            ui.heading("Update available");
            ui.add_space(6.0);
            ui.label(format!(
                "{name} {} is out — you have {}.",
                crate::shown_version(&u.version),
                crate::shown_version(self.current)
            ));
            if !u.notes.is_empty() {
                ui.add_space(8.0);
                egui::Frame::new()
                    .fill(BG)
                    .stroke(egui::Stroke::new(1.0, STROKE))
                    .corner_radius(8.0)
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(egui::RichText::new(crate::update::plain(&u.notes)).size(12.5).color(TEXT));
                        });
                    });
            }
            ui.add_space(12.0);
            match &step {
                UpdateStep::Downloading(p) => {
                    ui.add(egui::ProgressBar::new(*p).text(format!("Downloading… {:.0}%", p * 100.0)));
                }
                UpdateStep::Restarting => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Starting the new version…");
                    });
                }
                UpdateStep::Failed(e) => {
                    ui.colored_label(RED, format!("The update failed: {e}"));
                    ui.hyperlink_to("Download it from the release page", &u.page);
                    ui.add_space(8.0);
                }
                _ => {}
            }
            if !working {
                now = primary_button(ui, if u.asset.is_some() { "Update now" } else { "Open the release page" }, true);
                ui.add_space(4.0);
                ui.columns(2, |cols| {
                    later = secondary_button(&mut cols[0], "Next time", true);
                    skip = secondary_button(&mut cols[1], "Skip this version", true);
                });
                ui.add_space(6.0);
                note(
                    ui,
                    if u.asset.is_some() {
                        "The app closes, updates itself and opens again, in a few seconds."
                    } else {
                        "On this system, the update comes from the release page."
                    },
                );
            }
        });
        let mut st = self.state.lock().unwrap();
        if now {
            match u.asset {
                Some(asset) => {
                    st.step = UpdateStep::Downloading(0.0);
                    drop(st);
                    self.install(ctx, asset);
                }
                None => {
                    ctx.open_url(egui::OpenUrl::new_tab(&u.page));
                    st.open = false;
                }
            }
        } else if skip {
            crate::update::skip(&u.version);
            (st.found, st.open, st.step) = (None, false, UpdateStep::Idle);
        } else if later || (resp.should_close() && !working) {
            (st.open, st.step) = (false, UpdateStep::Idle);
        }
    }

    /// An updater with `update` found and its window open, for design review.
    #[cfg(feature = "snapshot")]
    pub fn preview(app: crate::update::App, current: &'static str, update: crate::update::Update) -> Self {
        let state = UpdateState { found: Some(update), open: true, step: UpdateStep::Idle };
        Self { app, current, state: Arc::new(Mutex::new(state)) }
    }

    /// Download and install `asset` on a thread; the window then closes the app.
    fn install(&self, ctx: &egui::Context, asset: crate::update::Asset) {
        let (s, ctx) = (self.state.clone(), ctx.clone());
        std::thread::spawn(move || {
            let progress = |p: f32| {
                s.lock().unwrap().step = UpdateStep::Downloading(p);
                ctx.request_repaint();
            };
            let r = crate::update::install(&asset, &progress);
            s.lock().unwrap().step = match r {
                Ok(()) => UpdateStep::Restarting,
                Err(e) => UpdateStep::Failed(e),
            };
            ctx.request_repaint();
        });
    }
}

/// What the footer's update button asks for.
#[derive(Debug, PartialEq)]
pub enum FooterAction {
    /// open the window offering the newer version
    Update,
    /// look for a newer version now
    Check,
}

/// The bottom bar: a warm Theme 3 gradient band (the header's, upside down) with
/// the running version on the left and a small update button on the right —
/// "Update to …" when `newer` was found (unless `can_update` is false), else
/// "Check for updates" — with `note` (the last check's outcome) beside it.
pub fn footer(
    ui: &mut egui::Ui,
    version: &str,
    newer: Option<&str>,
    note: Option<(&str, Color32)>,
    can_update: bool,
) -> Option<FooterAction> {
    let mut action = None;
    let rect = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), 40.0));
    ui.allocate_rect(rect, egui::Sense::hover());
    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
        // warm along the bottom, fading up into the app background (header flipped)
        gradient_rect(ui, rect, BG, BG, GRAD_BR, GRAD_TL);
        ui.scope_builder(egui::UiBuilder::new().max_rect(rect.shrink2(egui::vec2(14.0, 0.0))), |ui| {
            ui.horizontal_centered(|ui| {
                ui.label(egui::RichText::new(format!("v{version}")).size(12.0).color(GREY));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (btn, enabled) = match newer {
                        Some(ver) => (
                            egui::Button::new(
                                egui::RichText::new(format!("Update to {ver}")).size(12.0).color(Color32::from_rgb(8, 20, 18)).strong(),
                            )
                            .fill(ACCENT),
                            can_update,
                        ),
                        None => (
                            egui::Button::new(egui::RichText::new("Check for updates").size(12.0).color(TEXT))
                                .fill(INPUT)
                                .stroke(egui::Stroke::new(1.0, STROKE)),
                            true,
                        ),
                    };
                    let resp = ui.add_enabled(enabled, btn.corner_radius(egui::CornerRadius::same(6)));
                    if resp.on_disabled_hover_text("Once the goggles are done: updating restarts the app.").clicked() {
                        action = Some(if newer.is_some() { FooterAction::Update } else { FooterAction::Check });
                    }
                    if let Some((text, color)) = note {
                        ui.add_space(8.0);
                        ui.add(egui::Label::new(egui::RichText::new(text).size(12.0).color(color)).truncate());
                    }
                });
            });
        });
    });
    action
}
