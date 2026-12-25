//! Avipack TUI controls, drawn by hand: [ buttons ], ●/○ chips, boxed tags, underlined fields,
//! bar sliders, line-box sections with the title cut into the top line, ⓘ tips, menu rows.
use crate::theme::{self, Palette, ROW};
use eframe::egui::{self, text::LayoutJob, Align2, Color32, Pos2, Rect, Response, Sense, Stroke, TextFormat, Ui};
use std::sync::Arc;

pub fn pal(ui: &Ui) -> Palette {
    Palette::of(ui.ctx())
}

fn fmt(font: egui::FontId, color: Color32) -> TextFormat {
    TextFormat { font_id: font, color, ..Default::default() }
}

fn job(parts: &[(&str, TextFormat)]) -> LayoutJob {
    let mut j = LayoutJob::default();
    for (t, f) in parts {
        j.append(t, 0.0, f.clone());
    }
    j
}

fn galley(ui: &Ui, j: LayoutJob) -> Arc<egui::Galley> {
    ui.painter().layout_job(j)
}

fn paint_centered_y(ui: &Ui, rect: Rect, x: f32, g: Arc<egui::Galley>) {
    let y = rect.center().y - g.size().y / 2.0;
    ui.painter().galley(Pos2::new(x, y), g, Color32::PLACEHOLDER);
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Normal,
    Primary,
    Ghost,
    Link,
}

/// `[ label ]`: brackets muted, label turning accent on hover.
pub fn button(ui: &mut Ui, label: &str) -> Response {
    styled_button(ui, label, Kind::Normal)
}

/// The one main action of a screen: `[ label ]` on an accent fill.
pub fn primary(ui: &mut Ui, label: &str) -> Response {
    styled_button(ui, label, Kind::Primary)
}

/// Quiet action: muted label, text colour on hover.
pub fn ghost(ui: &mut Ui, label: &str) -> Response {
    styled_button(ui, label, Kind::Ghost)
}

/// `+ Add …` in accent.
pub fn link(ui: &mut Ui, label: &str) -> Response {
    styled_button(ui, label, Kind::Link)
}

pub fn styled_button(ui: &mut Ui, label: &str, kind: Kind) -> Response {
    let p = pal(ui);
    let enabled = ui.is_enabled();
    let f = theme::body();
    let probe = galley(ui, job(&[(&format!("[ {label} ]"), fmt(f.clone(), p.text))]));
    let w = match kind {
        Kind::Normal | Kind::Primary => probe.size().x + if kind == Kind::Primary { 8.0 } else { 0.0 },
        Kind::Ghost | Kind::Link => galley(ui, job(&[(label, fmt(f.clone(), p.text))])).size().x,
    };
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, ROW), Sense::click());
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let hov = enabled && resp.hovered();
    let (br, lab) = match kind {
        Kind::Primary if enabled => (p.on_accent, p.on_accent),
        Kind::Primary => (p.disabled, p.disabled),
        _ if !enabled => (p.disabled, p.disabled),
        Kind::Normal => (p.muted, if hov { p.accent } else { p.text }),
        Kind::Ghost => (p.muted, if hov { p.text } else { p.muted }),
        Kind::Link => (p.accent, if hov { p.text } else { p.accent }),
    };
    if kind == Kind::Primary {
        ui.painter().rect_filled(rect, 0.0, if enabled { p.accent } else { p.field });
    }
    let g = match kind {
        Kind::Normal | Kind::Primary => galley(ui, job(&[("[ ", fmt(f.clone(), br)), (label, fmt(f.clone(), lab)), (" ]", fmt(f, br))])),
        _ => galley(ui, job(&[(label, fmt(f, lab))])),
    };
    let x = rect.center().x - g.size().x / 2.0;
    paint_centered_y(ui, rect, x, g);
    if resp.has_focus() {
        ui.painter().rect_stroke(rect, 0.0, Stroke::new(1.0, p.accent), egui::StrokeKind::Inside);
    }
    if hov {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

/// On/off filter drawn as text: `● name 12` (accent) / `○ name 12` (muted); struck through when excluded.
pub fn chip(ui: &mut Ui, on: bool, excluded: bool, label: &str, note: &str) -> Response {
    let p = pal(ui);
    let f = theme::body();
    let probe = galley(ui, job(&[(&format!("● {label} {note}"), fmt(f.clone(), p.text))]));
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(probe.size().x, ROW), Sense::click());
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let hov = resp.hovered();
    let col = if excluded {
        p.disabled
    } else if on {
        p.accent
    } else if hov {
        p.text
    } else {
        p.muted
    };
    let mut lf = fmt(f.clone(), col);
    if excluded {
        lf.strikethrough = Stroke::new(1.0, p.disabled);
    }
    let dot = if on || excluded { "● " } else { "○ " };
    let g = galley(ui, job(&[(dot, fmt(f.clone(), col)), (label, lf), (&format!(" {note}"), fmt(f, if excluded { p.disabled } else { p.muted }))]));
    paint_centered_y(ui, rect, rect.left(), g);
    if hov {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

/// A small boxed word (11px). `accent` frames it in accent. With `removable`, a drawn × sits at the right.
/// Returns the response and whether the × was clicked.
pub fn tag(ui: &mut Ui, text: &str, accent: bool, removable: bool) -> (Response, bool) {
    let p = pal(ui);
    let g = galley(ui, job(&[(text, fmt(theme::small(), if accent { p.accent } else { p.muted }))]));
    let x_w = if removable { 14.0 } else { 0.0 };
    let size = egui::vec2(g.size().x + 10.0 + x_w, 18.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let hov = resp.hovered();
    let frame = if accent || hov { p.accent } else { p.line };
    ui.painter().rect_stroke(rect, 0.0, Stroke::new(1.0, frame), egui::StrokeKind::Inside);
    let g = if hov && !accent { galley(ui, job(&[(text, fmt(theme::small(), p.text))])) } else { g };
    paint_centered_y(ui, rect, rect.left() + 5.0, g);
    let mut removed = false;
    if removable {
        let xr = Rect::from_min_max(Pos2::new(rect.right() - x_w - 2.0, rect.top()), rect.right_bottom());
        let over = resp.hover_pos().is_some_and(|q| xr.contains(q));
        cross(ui.painter(), xr.center(), 3.0, if over { p.error } else { p.muted });
        removed = resp.clicked() && resp.interact_pointer_pos().is_some_and(|q| xr.contains(q));
    }
    if hov {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    (resp, removed)
}

/// Drawn ✕ (the font has no glyph for it).
pub fn cross(painter: &egui::Painter, c: Pos2, r: f32, color: Color32) {
    let s = Stroke::new(1.5, color);
    painter.line_segment([c + egui::vec2(-r, -r), c + egui::vec2(r, r)], s);
    painter.line_segment([c + egui::vec2(-r, r), c + egui::vec2(r, -r)], s);
}

/// Ghost ✕ button.
pub fn close_button(ui: &mut Ui) -> Response {
    let p = pal(ui);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(16.0, ROW), Sense::click());
    cross(ui.painter(), rect.center(), 4.0, if resp.hovered() { p.text } else { p.muted });
    resp
}

/// One-line field with no box: a 1px line under it (muted, accent while typing).
pub fn field(ui: &mut Ui, text: &mut String, hint: &str, width: f32) -> Response {
    let p = pal(ui);
    let r = ui.add(
        egui::TextEdit::singleline(text)
            .frame(egui::Frame::NONE)
            .font(theme::body())
            .text_color(p.text)
            .hint_text(egui::RichText::new(hint).color(p.muted))
            .desired_width(width)
            .min_size(egui::vec2(width, ROW))
            .align(egui::Align2::LEFT_CENTER)
            .margin(egui::vec2(2.0, 3.0)),
    );
    let y = r.rect.bottom() - 0.5;
    let col = if r.has_focus() { p.accent } else if r.hovered() { p.text } else { p.muted };
    ui.painter().hline(r.rect.x_range(), y, Stroke::new(1.0, col));
    r
}

/// Square bar slider: field track, accent fill up to the value, label left and value right.
pub fn slider(ui: &mut Ui, value: &mut f32, range: std::ops::RangeInclusive<f32>, label: &str, width: f32) -> Response {
    slider_noted(ui, value, range, label, |v| format!("{v:.0}"), width)
}

/// `slider` with its own text for the value.
pub fn slider_noted(ui: &mut Ui, value: &mut f32, range: std::ops::RangeInclusive<f32>, label: &str, note: impl Fn(f32) -> String, width: f32) -> Response {
    let p = pal(ui);
    let (rect, mut resp) = ui.allocate_exact_size(egui::vec2(width, ROW), Sense::click_and_drag());
    let (lo, hi) = (*range.start(), *range.end());
    if let Some(pos) = resp.interact_pointer_pos() {
        if resp.dragged() || resp.clicked() {
            let t = ((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
            let nv = lo + t * (hi - lo);
            if nv != *value {
                *value = nv;
                resp.mark_changed();
            }
        }
    }
    let t = ((*value - lo) / (hi - lo).max(f32::MIN_POSITIVE)).clamp(0.0, 1.0);
    let fill = Rect::from_min_max(rect.min, Pos2::new(rect.left() + rect.width() * t, rect.bottom()));
    ui.painter().rect_filled(rect, 0.0, p.field);
    ui.painter().rect_filled(fill, 0.0, p.accent);
    let note = note(*value);
    let draw = |painter: &egui::Painter, c: Color32| {
        painter.text(Pos2::new(rect.left() + 6.0, rect.center().y), Align2::LEFT_CENTER, label, theme::body(), c);
        painter.text(Pos2::new(rect.right() - 6.0, rect.center().y), Align2::RIGHT_CENTER, &note, theme::body(), c);
    };
    draw(ui.painter(), p.text);
    draw(&ui.painter().with_clip_rect(fill), p.on_accent);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    resp
}

/// ⓘ: a 12px ring with an i (drawn), explanation on hover.
pub fn tip(ui: &mut Ui, text: &str) -> Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(14.0, ROW), Sense::hover());
    paint_tip(ui, rect.center(), resp.hovered());
    resp.on_hover_text(text)
}

fn paint_tip(ui: &Ui, c: Pos2, hov: bool) {
    let p = pal(ui);
    let col = if hov { p.accent } else { p.muted };
    ui.painter().circle_stroke(c, 6.0, Stroke::new(1.0, col));
    ui.painter().text(c + egui::vec2(0.0, 0.5), Align2::CENTER_CENTER, "i", theme::small(), col);
}

/// A box of 1px lines with the title cut into the top line: `── Title ⓘ ─────────`.
pub fn section<R>(ui: &mut Ui, title: &str, tip_text: Option<&str>, add: impl FnOnce(&mut Ui) -> R) -> R {
    let p = pal(ui);
    let tg = galley(ui, job(&[(title, fmt(theme::heading(), p.text))]));
    let th = tg.size().y;
    let inner = egui::Frame::NONE
        .inner_margin(egui::Margin { left: 8, right: 8, top: (th + 4.0) as i8, bottom: 8 })
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            add(ui)
        });
    let r = inner.response.rect.shrink2(egui::vec2(0.5, 0.0));
    let y = r.top() + th / 2.0;
    let s = Stroke::new(1.0, p.line);
    let painter = ui.painter();
    let tx = r.left() + 10.0;
    let mut title_end = tx + tg.size().x + 4.0;
    painter.galley(Pos2::new(tx, r.top()), tg, Color32::PLACEHOLDER);
    if let Some(t) = tip_text {
        let c = Pos2::new(title_end + 8.0, y);
        let hr = Rect::from_center_size(c, egui::vec2(14.0, 14.0));
        let resp = ui.interact(hr, ui.scope_id().with(("section_tip", title)), Sense::hover());
        paint_tip(ui, c, resp.hovered());
        resp.on_hover_text(t);
        title_end += 18.0;
    }
    let painter = ui.painter();
    painter.hline(r.left()..=tx - 4.0, y, s);
    painter.hline(title_end..=r.right(), y, s);
    painter.vline(r.left(), y..=r.bottom(), s);
    painter.vline(r.right(), y..=r.bottom(), s);
    painter.hline(r.left()..=r.right(), r.bottom() - 0.5, s);
    ui.add_space(theme::SECTION);
    inner.inner
}

/// A menu / list row: hovered `field` fill, selected in inverse video with ▸, note right-aligned.
pub fn menu_row(ui: &mut Ui, selected: bool, text: &str, note: &str, width: f32) -> Response {
    list_row(ui, selected, text, note, width, Sense::click())
}

/// `menu_row` with a chosen sense (e.g. click_and_drag for rows that can be dragged out).
pub fn list_row(ui: &mut Ui, selected: bool, text: &str, note: &str, width: f32, sense: Sense) -> Response {
    let p = pal(ui);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, ROW), sense);
    let (fg, nt) = if selected {
        ui.painter().rect_filled(rect, 0.0, p.accent);
        (p.on_accent, p.on_accent)
    } else {
        if resp.hovered() {
            ui.painter().rect_filled(rect, 0.0, p.field);
        }
        (p.text, p.muted)
    };
    let mark = if selected { "▸ " } else { "  " };
    let painter = ui.painter().with_clip_rect(rect);
    painter.text(Pos2::new(rect.left() + 4.0, rect.center().y), Align2::LEFT_CENTER, format!("{mark}{text}"), theme::body(), fg);
    painter.text(Pos2::new(rect.right() - 6.0, rect.center().y), Align2::RIGHT_CENTER, note, theme::body(), nt);
    resp
}

/// Side of the picture in an `image_row`.
pub const PREVIEW: f32 = 40.0;

/// A draggable row with a small picture: name on the first line, muted note under it.
pub fn image_row(ui: &mut Ui, image: Option<egui::load::SizedTexture>, text: &str, note: &str) -> Response {
    let p = pal(ui);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), PREVIEW + 4.0), crate::touch::drag_out(ui.ctx()));
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    if resp.hovered() {
        ui.painter().rect_filled(rect, 0.0, p.field);
    }
    let pic = Rect::from_min_size(rect.min + egui::vec2(2.0, 2.0), egui::vec2(PREVIEW, PREVIEW));
    if let Some(t) = image {
        let fit = t.size * (PREVIEW / t.size.max_elem().max(1.0));
        egui::Image::from_texture(t).paint_at(ui, Rect::from_center_size(pic.center(), fit));
    }
    ui.painter().rect_stroke(pic, 0.0, Stroke::new(1.0, p.line), egui::StrokeKind::Outside);
    let painter = ui.painter().with_clip_rect(rect);
    let x = pic.right() + 8.0;
    if note.is_empty() {
        painter.text(Pos2::new(x, rect.center().y), Align2::LEFT_CENTER, text, theme::body(), p.text);
    } else {
        painter.text(Pos2::new(x, rect.center().y - 9.0), Align2::LEFT_CENTER, text, theme::body(), p.text);
        painter.text(Pos2::new(x, rect.center().y + 9.0), Align2::LEFT_CENTER, note, theme::body(), p.muted);
    }
    resp
}

/// Frame for floating menus: bg fill, 1px line box, hard shadow, square.
pub fn menu_frame(ui: &Ui) -> egui::Frame {
    let p = pal(ui);
    egui::Frame::NONE
        .fill(p.bg)
        .stroke(Stroke::new(1.0, p.line))
        .inner_margin(egui::Margin::same(4))
        .shadow(egui::Shadow { offset: [4, 4], blur: 0, spread: 0, color: p.shadow })
}
