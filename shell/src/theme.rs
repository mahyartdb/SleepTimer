//! Calm night palette, fonts, and the procedural moon mark (from v2).

use std::sync::Arc;

use eframe::egui;
use egui::{Color32, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle, Visuals};

pub const BG: Color32 = Color32::from_rgb(0x0b, 0x12, 0x20);
pub const BG_RAISED: Color32 = Color32::from_rgb(0x11, 0x1c, 0x2e);
pub const BG_CARD: Color32 = Color32::from_rgb(0x13, 0x20, 0x33);
pub const BG_BUTTON: Color32 = Color32::from_rgb(0x1a, 0x2a, 0x3c);
pub const BG_BUTTON_HOVER: Color32 = Color32::from_rgb(0x24, 0x38, 0x48);
pub const BG_INPUT: Color32 = Color32::from_rgb(0x0f, 0x1a, 0x2b);
pub const BORDER: Color32 = Color32::from_rgb(0x22, 0x34, 0x48);
pub const FG: Color32 = Color32::from_rgb(0xe8, 0xee, 0xf6);
pub const FG_MUTED: Color32 = Color32::from_rgb(0x8b, 0xa1, 0xb5);
pub const FG_DIM: Color32 = Color32::from_rgb(0x5a, 0x70, 0x80);
pub const ACCENT: Color32 = Color32::from_rgb(0x7e, 0xb8, 0xe0);
pub const ACCENT_DEEP: Color32 = Color32::from_rgb(0x2c, 0x4d, 0x68);
pub const ON_ACCENT: Color32 = Color32::from_rgb(0x08, 0x0f, 0x1a);
pub const WARN: Color32 = Color32::from_rgb(0xe8, 0xa0, 0x70);
pub const WARN_BG: Color32 = Color32::from_rgb(0x2a, 0x1f, 0x16);
pub const DANGER: Color32 = Color32::from_rgb(0xe0, 0x80, 0x70);
pub const DANGER_BG: Color32 = Color32::from_rgb(0x3a, 0x22, 0x22);
/// Unused today but part of the palette contract (status success green).
#[allow(dead_code)]
pub const SUCCESS: Color32 = Color32::from_rgb(0x7e, 0xd0, 0x9a);

const SEMIBOLD_KEY: &str = "ui-semibold";

pub fn semibold() -> FontFamily {
    FontFamily::Name(SEMIBOLD_KEY.into())
}

pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let dir = std::env::var_os("SystemRoot")
        .map(|root| std::path::PathBuf::from(root).join("Fonts"))
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows\Fonts"));

    add_font(
        &mut fonts,
        &dir,
        "segoeui.ttf",
        "ui",
        FontFamily::Proportional,
    );
    add_font(
        &mut fonts,
        &dir,
        "consola.ttf",
        "mono",
        FontFamily::Monospace,
    );

    // Seed the semibold family with the proportional stack so a missing
    // Segoe UI Semibold still renders instead of dropping the text.
    let fallback = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    fonts
        .families
        .insert(FontFamily::Name(SEMIBOLD_KEY.into()), fallback);
    add_font(
        &mut fonts,
        &dir,
        "seguisb.ttf",
        SEMIBOLD_KEY,
        FontFamily::Name(SEMIBOLD_KEY.into()),
    );

    ctx.set_fonts(fonts);
    ctx.set_theme(egui::ThemePreference::Dark);

    let mut style = (*ctx.style_of(egui::Theme::Dark)).clone();
    style.text_styles = [
        (TextStyle::Heading, FontId::proportional(16.0)),
        (TextStyle::Body, FontId::proportional(12.5)),
        (TextStyle::Button, FontId::proportional(12.5)),
        (TextStyle::Small, FontId::proportional(10.5)),
        (TextStyle::Monospace, FontId::monospace(12.5)),
    ]
    .into();
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(10.0, 6.0);

    let mut v = Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = BG_RAISED;
    v.extreme_bg_color = BG_INPUT;
    v.faint_bg_color = BG_CARD;
    v.override_text_color = Some(FG_MUTED);
    v.window_stroke = Stroke::new(1.0, BORDER);
    v.window_corner_radius = egui::CornerRadius::same(12);
    v.selection.bg_fill = ACCENT_DEEP;
    v.selection.stroke = Stroke::new(1.0, ACCENT);
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    v.widgets.inactive.weak_bg_fill = BG_BUTTON;
    v.widgets.inactive.bg_fill = BG_BUTTON;
    v.widgets.inactive.corner_radius = egui::CornerRadius::same(8);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0, FG_MUTED);
    v.widgets.inactive.expansion = 0.0;
    v.widgets.hovered.weak_bg_fill = BG_BUTTON_HOVER;
    v.widgets.hovered.bg_fill = BG_BUTTON_HOVER;
    v.widgets.hovered.fg_stroke = Stroke::new(1.0, FG);
    v.widgets.hovered.expansion = 0.0;
    v.widgets.active.weak_bg_fill = ACCENT_DEEP;
    v.widgets.active.bg_fill = ACCENT_DEEP;
    v.widgets.active.corner_radius = egui::CornerRadius::same(8);
    v.widgets.active.fg_stroke = Stroke::new(1.0, FG);
    style.visuals = v;
    ctx.set_style_of(egui::Theme::Dark, style);
}

fn add_font(
    fonts: &mut FontDefinitions,
    dir: &std::path::Path,
    file: &str,
    key: &str,
    family: FontFamily,
) {
    let Ok(bytes) = std::fs::read(dir.join(file)) else {
        return;
    };
    fonts
        .font_data
        .insert(key.to_owned(), Arc::new(FontData::from_owned(bytes)));
    let list = fonts.families.entry(family).or_default();
    if !list.iter().any(|name| name == key) {
        list.insert(0, key.to_owned());
    }
}

/// Anti-aliased crescent moon, RGBA8, used for the window and tray icons.
pub fn moon_rgba(size: u32) -> Vec<u8> {
    let mut px = vec![0u8; (size * size * 4) as usize];
    let c = size as f32 / 2.0;
    let r = size as f32 * 0.40;
    let bite = egui::vec2(r * 0.46, -r * 0.34);
    for y in 0..size {
        for x in 0..size {
            let p = egui::vec2(x as f32 + 0.5, y as f32 + 0.5);
            let outer = cover(r, (p - egui::Vec2::splat(c)).length());
            let inner = cover(r * 0.94, (p - (egui::Vec2::splat(c) + bite)).length());
            let i = ((y * size + x) * 4) as usize;
            px[i] = ACCENT.r();
            px[i + 1] = ACCENT.g();
            px[i + 2] = ACCENT.b();
            px[i + 3] = (outer * (1.0 - inner) * 255.0).round() as u8;
        }
    }
    px
}

fn cover(radius: f32, distance: f32) -> f32 {
    ((radius - distance) + 0.5).clamp(0.0, 1.0)
}
