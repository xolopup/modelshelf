//! The window without the title bar of Windows: moving it by the top row, its three buttons and its edges.
use crate::{theme, widgets};
use eframe::egui::{self, viewport::ResizeDirection, Color32, CursorIcon, PointerButton, Pos2, Rect, Response, Sense, Stroke, Ui, ViewportCommand};

/// Width of the three buttons together.
pub const BUTTONS: f32 = 3.0 * BUTTON;
const BUTTON: f32 = 42.0;
/// How far from the edge a press resizes the window, and how long the corners are.
const EDGE: f32 = 5.0;
const CORNER: f32 = 14.0;

pub fn builder() -> egui::ViewportBuilder {
    egui::ViewportBuilder::default().with_inner_size([1500.0, 950.0]).with_min_inner_size([900.0, 480.0]).with_title("modelshelf").with_decorations(false)
}

fn maximized(ui: &Ui) -> bool {
    ui.input(|i| i.viewport().maximized.unwrap_or(false))
}

/// The empty parts of the top row move the window, a double click fills the screen. Call it before the row's own
/// controls, so that they get their clicks first.
pub fn top_bar(ui: &mut Ui, bar: Rect) {
    let r = ui.interact(bar, egui::Id::unique("top_bar"), Sense::click_and_drag());
    let full = maximized(ui);
    if r.double_clicked() {
        ui.ctx().send_viewport_cmd(ViewportCommand::Maximized(!full));
    } else if r.drag_started_by(PointerButton::Primary) {
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    }
    let at = |n: f32| Rect::from_min_size(egui::pos2(bar.right() - n * BUTTON, bar.top()), egui::vec2(BUTTON, bar.height()));
    if button(ui, at(3.0), "Minimize", |p, c, s| {
        p.line_segment([c + egui::vec2(-5.0, 0.0), c + egui::vec2(5.0, 0.0)], s);
    }) {
        ui.ctx().send_viewport_cmd(ViewportCommand::Minimized(true));
    }
    if button(ui, at(2.0), if full { "Restore" } else { "Maximize" }, |p, c, s| {
        let square = |c: Pos2, half: f32| Rect::from_center_size(c, egui::Vec2::splat(half * 2.0));
        if full {
            p.line_segment([c + egui::vec2(-2.0, -5.0), c + egui::vec2(5.0, -5.0)], s);
            p.line_segment([c + egui::vec2(5.0, -5.0), c + egui::vec2(5.0, 2.0)], s);
            p.rect_stroke(square(c + egui::vec2(-1.5, 1.5), 3.5), 0.0, s, egui::StrokeKind::Middle);
        } else {
            p.rect_stroke(square(c, 5.0), 0.0, s, egui::StrokeKind::Middle);
        }
    }) {
        ui.ctx().send_viewport_cmd(ViewportCommand::Maximized(!full));
    }
    if button(ui, at(1.0), "Close", |p, c, s| widgets::cross(p, c, 5.0, s.color)) {
        ui.ctx().send_viewport_cmd(ViewportCommand::Close);
    }
}

fn button(ui: &mut Ui, rect: Rect, name: &str, draw: impl FnOnce(&egui::Painter, Pos2, Stroke)) -> bool {
    let p = widgets::pal(ui);
    // it takes drags too, or they would move the window
    let r: Response = ui.interact(rect, egui::Id::unique(("window", name)), Sense::click_and_drag());
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
    let color: Color32 = if r.hovered() {
        ui.painter().rect_filled(rect, 0.0, if name == "Close" { p.accent } else { p.field });
        if name == "Close" { p.on_accent } else { p.text }
    } else if ui.input(|i| i.focused) {
        p.text
    } else {
        p.muted
    };
    draw(ui.painter(), rect.center().round(), Stroke::new(1.0, color));
    r.on_hover_text(name).clicked()
}

/// A line around the window, and its edges to resize it. Call it last, so that the edges come before what is under them.
pub fn edges(ui: &mut Ui, line: Color32) {
    if maximized(ui) {
        return;
    }
    let all = ui.ctx().content_rect();
    ui.painter().with_clip_rect(all).rect_stroke(all, 0.0, Stroke::new(1.0, line), egui::StrokeKind::Inside);
    let strips = [
        Rect::from_min_max(all.min, egui::pos2(all.right(), all.top() + EDGE)),
        Rect::from_min_max(egui::pos2(all.left(), all.bottom() - EDGE), all.max),
        Rect::from_min_max(all.min, egui::pos2(all.left() + EDGE, all.bottom())),
        Rect::from_min_max(egui::pos2(all.right() - EDGE, all.top()), all.max),
    ];
    for (n, strip) in strips.into_iter().enumerate() {
        let r = ui.interact(strip, egui::Id::unique(("edge", n)), Sense::click_and_drag());
        if !r.hovered() && !r.is_pointer_button_down_on() {
            continue;
        }
        let Some(dir) = ui.input(|i| i.pointer.latest_pos()).and_then(|at| edge(all, at)) else { continue };
        ui.ctx().set_cursor_icon(cursor(dir));
        if r.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_pressed()) {
            ui.ctx().send_viewport_cmd(ViewportCommand::BeginResize(dir));
        }
    }
}

/// Which edge or corner of the window a point is on.
fn edge(all: Rect, at: Pos2) -> Option<ResizeDirection> {
    use ResizeDirection::*;
    let (l, r, t, b) = (at.x - all.left(), all.right() - at.x, at.y - all.top(), all.bottom() - at.y);
    if l.min(r).min(t).min(b) > EDGE {
        return None;
    }
    Some(match (l <= CORNER, r <= CORNER, t <= CORNER, b <= CORNER) {
        (true, _, true, _) => NorthWest,
        (_, true, true, _) => NorthEast,
        (true, _, _, true) => SouthWest,
        (_, true, _, true) => SouthEast,
        (true, ..) => West,
        (_, true, ..) => East,
        (_, _, true, _) => North,
        _ => South,
    })
}

fn cursor(d: ResizeDirection) -> CursorIcon {
    use ResizeDirection::*;
    match d {
        North | South => CursorIcon::ResizeVertical,
        East | West => CursorIcon::ResizeHorizontal,
        NorthWest | SouthEast => CursorIcon::ResizeNwSe,
        NorthEast | SouthWest => CursorIcon::ResizeNeSw,
    }
}

/// Height of the top row with its margins.
pub const BAR: f32 = theme::ROW + 16.0;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edges_and_corners() {
        use ResizeDirection::*;
        let all = Rect::from_min_size(Pos2::ZERO, egui::vec2(1000.0, 600.0));
        let at = |x, y| edge(all, egui::pos2(x, y));
        assert_eq!([at(2.0, 300.0), at(998.0, 300.0), at(500.0, 2.0), at(500.0, 598.0)], [Some(West), Some(East), Some(North), Some(South)]);
        assert_eq!([at(2.0, 10.0), at(990.0, 2.0), at(10.0, 598.0), at(998.0, 590.0)], [Some(NorthWest), Some(NorthEast), Some(SouthWest), Some(SouthEast)]);
        assert_eq!([at(10.0, 10.0), at(500.0, 300.0)], [None, None]);
    }

    /// Clicks and drags in the bar, with a control in it, as the app builds it.
    #[test]
    fn bar_buttons_and_moving() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(1000.0, 600.0));
        let mut time = 0.0;
        let mut frame = |events: Vec<egui::Event>| {
            time += 0.05;
            let mut hit = false;
            let raw = egui::RawInput { screen_rect: Some(screen), time: Some(time), events, ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| {
                top_bar(ui, Rect::from_min_size(Pos2::ZERO, egui::vec2(1000.0, BAR)));
                hit = ui.put(Rect::from_min_size(egui::pos2(100.0, 8.0), egui::vec2(80.0, 22.0)), egui::Button::new("x")).clicked();
                edges(ui, Color32::GRAY);
            });
            out.textures_delta.clear();
            (out.viewport_output[&egui::ViewportId::ROOT].commands.clone(), hit)
        };
        let press = |x: f32, y: f32, pressed| egui::Event::PointerButton { pos: egui::pos2(x, y), button: PointerButton::Primary, pressed, modifiers: Default::default() };
        let mut go = |from: (f32, f32), to: (f32, f32)| {
            let mut cmds = vec![];
            let mut hit = false;
            for e in [vec![], vec![], vec![egui::Event::PointerMoved(from.into())], vec![press(from.0, from.1, true)], vec![egui::Event::PointerMoved(to.into())], vec![press(to.0, to.1, false)], vec![]] {
                let (c, h) = frame(e);
                cmds.extend(c.into_iter().filter(|c| !matches!(c, ViewportCommand::SetTheme(_))));
                hit |= h;
            }
            for _ in 0..20 {
                frame(vec![]); // apart from the next click, so that two are not a double click
            }
            (cmds, hit)
        };
        let mut click = |x: f32, y: f32| go((x, y), (x, y));
        assert_eq!(click(980.0, 19.0).0, [ViewportCommand::Close]);
        assert_eq!(click(937.0, 19.0).0, [ViewportCommand::Maximized(true)]);
        assert_eq!(click(895.0, 19.0).0, [ViewportCommand::Minimized(true)]);
        assert_eq!(click(140.0, 19.0), (vec![], true));
        assert_eq!(click(998.0, 300.0).0, [ViewportCommand::BeginResize(ResizeDirection::East)]);
        assert_eq!(go((500.0, 19.0), (560.0, 60.0)).0, [ViewportCommand::StartDrag]);
        assert_eq!(go((980.0, 19.0), (500.0, 300.0)).0, [], "let go of a button outside it");
    }
}
