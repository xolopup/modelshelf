//! Avipack TUI look (design system "Avipack TUI"): a desktop UI that looks like a terminal.
//! One monospace font at one size, 1px line boxes, square corners, inverse video (accent fill)
//! for whatever is current or selected, hard offset shadows on menus only.
//! Dark is the main theme; light follows the OS setting.
use eframe::egui::{self, Color32, CornerRadius, FontFamily, FontId, Shadow, Stroke, TextStyle};

#[derive(Clone, Copy)]
pub struct Palette {
    pub bg: Color32,
    pub field: Color32,
    pub line: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub disabled: Color32,
    pub accent: Color32,
    pub on_accent: Color32,
    pub success: Color32,
    pub warning: Color32,
    pub error: Color32,
    #[allow(dead_code)]
    pub info: Color32,
    pub shadow: Color32,
}

const fn hex(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

impl Palette {
    pub const DARK: Palette = Palette {
        bg: hex(0x181818),
        field: hex(0x2a2a2a),
        line: hex(0x3d3d3d),
        text: hex(0xd6d6d6),
        muted: hex(0x9e9e9e),
        disabled: hex(0x5a5a5a),
        accent: hex(0xa259f0),
        on_accent: hex(0xffffff),
        success: hex(0x5fcf86),
        warning: hex(0xf0b54a),
        error: hex(0xf06a6a),
        info: hex(0x6aa8f0),
        shadow: Color32::BLACK,
    };
    pub const LIGHT: Palette = Palette {
        bg: hex(0xf4f4f4),
        field: hex(0xe0e0e0),
        line: hex(0xc4c4c4),
        text: hex(0x222222),
        muted: hex(0x6b6b6b),
        disabled: hex(0xa8a8a8),
        accent: hex(0x8a3fd8),
        on_accent: hex(0xffffff),
        success: hex(0x1f8048),
        warning: hex(0xa86a00),
        error: hex(0xc83c3c),
        info: hex(0x2a68b8),
        shadow: Color32::from_black_alpha(60),
    };

    pub fn of(ctx: &egui::Context) -> Palette {
        match ctx.theme() {
            egui::Theme::Dark => Self::DARK,
            egui::Theme::Light => Self::LIGHT,
        }
    }
}

/// Size tokens (px).
pub const ROW: f32 = 22.0;
pub const BODY: f32 = 13.0;
pub const HEADING: f32 = 14.0;
pub const SMALL: f32 = 11.0;
pub const SPACE_X: f32 = 8.0;
pub const SPACE_Y: f32 = 5.0;
pub const SECTION: f32 = 8.0;
#[allow(dead_code)]
pub const PAGE: f32 = 12.0;

pub fn body() -> FontId {
    FontId::new(BODY, FontFamily::Monospace)
}
pub fn heading() -> FontId {
    FontId::new(HEADING, FontFamily::Monospace)
}
pub fn small() -> FontId {
    FontId::new(SMALL, FontFamily::Monospace)
}

/// Set egui's dark and light styles to the TUI look (egui picks one from the OS theme).
pub fn apply(ctx: &egui::Context) {
    ctx.style_mut_of(egui::Theme::Dark, |s| style(s, &Palette::DARK));
    ctx.style_mut_of(egui::Theme::Light, |s| style(s, &Palette::LIGHT));
}

fn style(s: &mut egui::Style, p: &Palette) {
    s.text_styles = [
        (TextStyle::Small, small()),
        (TextStyle::Body, body()),
        (TextStyle::Button, body()),
        (TextStyle::Monospace, body()),
        (TextStyle::Heading, heading()),
    ]
    .into();
    s.spacing.item_spacing = egui::vec2(SPACE_X, SPACE_Y);
    s.spacing.button_padding = egui::vec2(6.0, 2.0);
    s.spacing.interact_size.y = ROW;
    s.spacing.menu_margin = egui::Margin::same(4);
    s.spacing.window_margin = egui::Margin::same(10);
    s.spacing.scroll.bar_width = 8.0;
    s.spacing.scroll.floating = false;

    let v = &mut s.visuals;
    v.dark_mode = p.bg == Palette::DARK.bg;
    v.override_text_color = None;
    v.panel_fill = p.bg;
    v.window_fill = p.bg;
    v.extreme_bg_color = p.bg;
    v.faint_bg_color = p.field;
    v.window_stroke = Stroke::new(1.0, p.line);
    v.window_corner_radius = CornerRadius::ZERO;
    v.menu_corner_radius = CornerRadius::ZERO;
    let hard = Shadow { offset: [4, 4], blur: 0, spread: 0, color: p.shadow };
    v.popup_shadow = hard;
    v.window_shadow = hard;
    v.hyperlink_color = p.accent;
    v.warn_fg_color = p.warning;
    v.error_fg_color = p.error;
    v.selection.bg_fill = p.accent;
    v.selection.stroke = Stroke::new(1.0, p.on_accent);
    v.text_cursor.stroke = Stroke::new(2.0, p.accent);
    v.slider_trailing_fill = true;
    v.handle_shape = egui::style::HandleShape::Rect { aspect_ratio: 0.5 };

    let w = &mut v.widgets;
    for (ws, bg, stroke, fg) in [
        (&mut w.noninteractive, p.bg, p.line, p.text),
        (&mut w.inactive, p.bg, p.bg, p.text),
        (&mut w.hovered, p.field, p.field, p.accent),
        (&mut w.active, p.accent, p.accent, p.on_accent),
        (&mut w.open, p.field, p.line, p.text),
    ] {
        ws.bg_fill = bg;
        ws.weak_bg_fill = bg;
        ws.bg_stroke = Stroke::new(1.0, stroke);
        ws.fg_stroke = Stroke::new(1.0, fg);
        ws.corner_radius = CornerRadius::ZERO;
        ws.expansion = 0.0;
    }
    // panel separators and Separator widgets
    w.noninteractive.bg_stroke = Stroke::new(1.0, p.line);
    w.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
}
