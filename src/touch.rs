//! Touch screens: a finger scrolls, also over things a mouse drags out of the window. Windows only drags files with a
//! mouse button held, so a finger could not drag them out anyway; press and hold opens the menu.
use eframe::egui::{self, Context, Event, Id, PointerButton, RawInput, ScrollArea, Sense, TouchId, TouchPhase};
use egui::containers::scroll_area::{DragScroll, ScrollSource};
use std::collections::BTreeSet;

/// Tells fingers and mouse apart, press by press.
#[derive(Default)]
pub struct Touch {
    /// the last press was a finger's
    on: bool,
    fingers: BTreeSet<TouchId>,
    /// a press and what came after it, for the next frame
    held: Vec<Event>,
}

impl Touch {
    /// Call before egui gets the input. egui gives a press to what the frame before it had in that place, so a press
    /// that changes between finger and mouse waits one frame, in which everything is laid out for it.
    pub fn filter(&mut self, ctx: &Context, raw: &mut RawInput) {
        let new = std::mem::take(&mut raw.events);
        let mut events = std::mem::take(&mut self.held);
        events.extend(new);
        for i in 0..events.len() {
            match events[i] {
                Event::Touch { id, phase: TouchPhase::Start, .. } => {
                    self.fingers.insert(id);
                }
                Event::Touch { id, phase: TouchPhase::End | TouchPhase::Cancel, .. } => {
                    self.fingers.remove(&id);
                }
                Event::PointerButton { button: PointerButton::Primary, pressed: true, .. } if self.on == self.fingers.is_empty() => {
                    self.on = !self.on;
                    ctx.data_mut(|d| d.insert_temp(flag(), self.on));
                    self.held = events.split_off(i);
                    break;
                }
                _ => {}
            }
        }
        raw.events = events;
    }

    /// Another frame is needed at once.
    pub fn waiting(&self) -> bool {
        !self.held.is_empty()
    }
}

fn flag() -> Id {
    Id::unique("touch")
}

/// Whether the last press was a finger's.
pub fn on(ctx: &Context) -> bool {
    ctx.data(|d| d.get_temp(flag())).unwrap_or(false)
}

/// For what can be clicked, and dragged out with the mouse.
pub fn drag_out(ctx: &Context) -> Sense {
    if on(ctx) { Sense::CLICK } else { Sense::click_and_drag() }
}

/// A vertical scroll area that fills its place and follows a finger, but not a mouse dragging in it.
pub fn scroll_area(ctx: &Context) -> ScrollArea {
    let drag = if on(ctx) { DragScroll::Always } else { DragScroll::Never };
    ScrollArea::vertical().auto_shrink(false).scroll_source(ScrollSource { drag, ..Default::default() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Pos2, Rect, pos2, vec2};

    /// A window full of tiles.
    #[derive(Default)]
    struct Window {
        ctx: Context,
        touch: Touch,
        time: f64,
        scroll: f32,
        clicks: usize,
        drags: usize,
        menus: usize,
    }

    impl Window {
        fn frame(&mut self, events: Vec<Event>) {
            self.time += 1.0 / 60.0;
            let mut raw = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(300.0, 300.0))),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            self.touch.filter(&self.ctx, &mut raw);
            let ctx = self.ctx.clone();
            let mut out = ctx.run_ui(raw, |ui| {
                let out = scroll_area(&ctx).show(ui, |ui| {
                    for _ in 0..50 {
                        let (_, r) = ui.allocate_exact_size(vec2(280.0, 100.0), drag_out(&ctx));
                        self.clicks += r.clicked() as usize;
                        self.drags += r.drag_started_by(PointerButton::Primary) as usize;
                        self.menus += r.secondary_clicked() as usize;
                    }
                });
                self.scroll = out.state.clamped_offset().y;
            });
            out.textures_delta.clear();
            if self.touch.waiting() {
                self.frame(vec![]);
            }
        }

        fn idle(&mut self, frames: usize) {
            (0..frames).for_each(|_| self.frame(vec![]));
        }

        /// The events of egui-winit.
        fn finger(&mut self, phase: TouchPhase, y: f32) {
            let pos = pos2(100.0, y);
            let mut e = vec![Event::Touch { device_id: egui::TouchDeviceId(1), id: TouchId(7), phase, pos, force: None }];
            match phase {
                TouchPhase::Start => e.extend([Event::PointerMoved(pos), button(pos, true)]),
                TouchPhase::Move => e.push(Event::PointerMoved(pos)),
                _ => e.extend([button(pos, false), Event::PointerGone]),
            }
            self.frame(e);
        }

        fn swipe(&mut self, from: f32, to: f32) {
            self.finger(TouchPhase::Start, from);
            for i in 1..=10 {
                self.finger(TouchPhase::Move, from + (to - from) * i as f32 / 10.0);
            }
            self.finger(TouchPhase::End, to);
        }

        fn mouse_drag(&mut self, from: f32, to: f32) {
            self.frame(vec![button(pos2(100.0, from), true)]);
            for i in 1..=10 {
                self.frame(vec![Event::PointerMoved(pos2(100.0, from + (to - from) * i as f32 / 10.0))]);
            }
            self.frame(vec![button(pos2(100.0, to), false)]);
        }
    }

    fn button(pos: Pos2, pressed: bool) -> Event {
        Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Default::default() }
    }

    #[test]
    fn finger_scrolls() {
        let mut w = Window::default();
        w.idle(3);
        // the very first touch, too
        w.swipe(250.0, 100.0);
        let at = w.scroll;
        assert!(at > 120.0, "{at}");
        w.idle(5);
        assert!(w.scroll > at, "goes on after a swipe");
        w.idle(300);
        let at = w.scroll;
        w.swipe(100.0, 200.0);
        assert!(w.scroll < at - 70.0, "and back: {at} {}", w.scroll);
        assert_eq!((w.drags, w.clicks, w.menus), (0, 0, 0));
    }

    #[test]
    fn finger_taps_and_holds() {
        let mut w = Window::default();
        w.idle(3);
        w.finger(TouchPhase::Start, 150.0);
        w.finger(TouchPhase::End, 150.0);
        assert_eq!((w.clicks, w.drags, w.menus), (1, 0, 0));
        w.idle(60);
        w.finger(TouchPhase::Start, 150.0);
        w.idle(60);
        w.finger(TouchPhase::End, 150.0);
        assert_eq!((w.clicks, w.drags, w.menus), (1, 0, 1));
        assert_eq!(w.scroll, 0.0);
    }

    #[test]
    fn quick_tap_in_one_frame() {
        let mut w = Window::default();
        w.idle(3);
        let pos = pos2(100.0, 150.0);
        let touch = |phase| Event::Touch { device_id: egui::TouchDeviceId(1), id: TouchId(7), phase, pos, force: None };
        w.frame(vec![
            touch(TouchPhase::Start), Event::PointerMoved(pos), button(pos, true),
            touch(TouchPhase::End), button(pos, false), Event::PointerGone,
        ]);
        assert_eq!((w.clicks, w.drags), (1, 0));
        assert!(w.touch.fingers.is_empty());
    }

    #[test]
    fn mouse_still_drags_out() {
        let mut w = Window::default();
        w.idle(3);
        w.mouse_drag(250.0, 100.0);
        assert_eq!((w.drags, w.scroll), (1, 0.0));
        w.swipe(250.0, 100.0);
        w.idle(300);
        let at = w.scroll;
        // straight after touching, without moving the mouse first
        w.mouse_drag(250.0, 100.0);
        assert_eq!((w.drags, w.scroll), (2, at));
    }
}
