//! The window's sprite parts: sharp pictures on whole pixels, the folder's models / sprites / both chips,
//! the frames list and group buttons of the details panel, and the hint for folders that only hold images.
use crate::gui::{self, Action, Load, ThumbCache};
use crate::{db, sprites, theme, widgets};
use anyhow::Result;
use eframe::egui::{self, load::SizedTexture, Color32, Pos2, Rect, Ui, Vec2};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

/// Frames listed before "Show all".
const FRAMES_SHOWN: usize = 8;
/// Pictures decoded for small places (grid tiles, frame rows) are at most this big.
const SMALL: u32 = 256;
/// Side of a checkerboard square.
const CHECK: f32 = 8.0;

// ---------------------------------------------------------------- pictures

/// How much to enlarge a picture for the room it has, both in screen pixels: by the largest whole number that fits,
/// so that every pixel stays a same-sized square. Bigger pictures are shrunk to fit.
fn fit(size: Vec2, room: Vec2) -> f32 {
    let s = (room / size.max(Vec2::splat(1.0))).min_elem();
    if s >= 1.0 { s.floor() } else { s.max(0.0) }
}

/// Where a picture goes in `area` (points): centred and exactly on screen pixels.
fn place(size: Vec2, area: Rect, pixels_per_point: f32) -> Rect {
    let area = area * pixels_per_point;
    let size = (size * fit(size, area.size())).round().max(Vec2::splat(1.0));
    Rect::from_min_size((area.center() - size / 2.0).round(), size) / pixels_per_point
}

/// Draws a sprite as large as fits in `area`, with its transparency.
pub fn paint(ui: &Ui, area: Rect, t: SizedTexture) {
    let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    ui.painter().image(t.id, place(t.size, area, ui.ctx().pixels_per_point()), uv, Color32::WHITE);
}

/// A sprite's thumbnail for a place of `room` points.
pub fn thumb(ui: &Ui, cache: &mut ThumbCache, thumbs: &Path, name: &str, room: f32, frame_no: u64) -> Option<SizedTexture> {
    let file = format!("{name}.png");
    let path = thumbs.join(&file);
    // what is shrunk anyway looks smoother when most of it is done beforehand
    if room * ui.ctx().pixels_per_point() <= SMALL as f32 {
        cache.get(format!("{file}@{SMALL}"), path, Load::Sprite(Some(SMALL)), frame_no)
    } else {
        cache.get(file, path, Load::Sprite(None), frame_no)
    }
}

/// The number of frames, in the corner of an animation's tile.
pub fn badge(ui: &Ui, tile: Rect, frames: i64) {
    let p = widgets::pal(ui);
    let g = ui.painter().layout_no_wrap(frames.to_string(), theme::small(), p.text);
    let size = g.size() + egui::vec2(8.0, 2.0);
    let r = Rect::from_min_size(tile.right_top() + egui::vec2(-size.x - 4.0, 4.0), size);
    ui.painter().rect(r, 0.0, p.bg, egui::Stroke::new(1.0, p.line), egui::StrokeKind::Inside);
    ui.painter().galley(r.min + egui::vec2(4.0, 1.0), g, p.text);
}

/// The large picture of the details panel, on a checkerboard that shows what is transparent.
pub fn preview(ui: &mut Ui, cache: &mut ThumbCache, thumbs: &Path, name: &str, frame_no: u64) {
    let p = widgets::pal(ui);
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, w), egui::Sense::hover());
    checkerboard(ui, rect);
    if let Some(t) = thumb(ui, cache, thumbs, name, w, frame_no) {
        paint(ui, rect.shrink(1.0), t);
    }
    ui.painter().rect_stroke(rect, 0.0, egui::Stroke::new(1.0, p.line), egui::StrokeKind::Inside);
}

fn checkerboard(ui: &Ui, rect: Rect) {
    let p = widgets::pal(ui);
    ui.painter().rect_filled(rect, 0.0, p.bg);
    let mut mesh = egui::Mesh::default();
    let color = p.bg.lerp_to_gamma(p.field, 0.6);
    for y in 0..(rect.height() / CHECK).ceil() as usize {
        for x in (y % 2..(rect.width() / CHECK).ceil() as usize).step_by(2) {
            let min = rect.min + egui::vec2(x as f32, y as f32) * CHECK;
            mesh.add_colored_rect(Rect::from_min_size(min, Vec2::splat(CHECK)).intersect(rect), color);
        }
    }
    ui.painter().add(mesh);
}

// ---------------------------------------------------------------- folders

/// models / sprites / both of the selected folder. Returns the new choice.
pub fn kind_chips(ui: &mut Ui, now: db::Kinds) -> Option<db::Kinds> {
    let mut new = None;
    for (k, tip) in [
        (db::Kinds::Models, "Only 3D models. This is how folders start, so that texture files don't flood the shelf."),
        (db::Kinds::Sprites, "Only 2D sprites: every PNG is its own entry, numbered frames are one animation."),
        (db::Kinds::Both, "3D models, and every PNG as a sprite, textures included."),
    ] {
        if widgets::chip(ui, k == now, false, k.as_str(), "").on_hover_text(tip).clicked() && k != now {
            new = Some(k);
        }
    }
    new
}

/// What the entries of all folders together are called: models, sprites or entries.
pub fn unit(roots: &[db::Root]) -> &'static str {
    let kinds = match (roots.iter().any(|r| r.kinds.models()), roots.iter().any(|r| r.kinds.sprites())) {
        (true, true) => db::Kinds::Both,
        (false, true) => db::Kinds::Sprites,
        _ => db::Kinds::Models,
    };
    crate::unit(kinds)
}

/// Finds out whether a new folder without models holds images, to suggest switching it to sprites.
#[derive(Default)]
pub struct ImageHint {
    /// added, but not indexed yet
    new: Vec<i64>,
    found: Vec<i64>,
    rx: Option<mpsc::Receiver<i64>>,
}

impl ImageHint {
    pub fn added(&mut self, root: i64) {
        // ids of removed folders are used again
        self.found.retain(|id| *id != root);
        self.new.push(root);
    }

    fn wanted(r: &db::Root) -> bool {
        r.models == 0 && r.kinds == db::Kinds::Models
    }

    /// Call when every new folder has been indexed. Looks for images on a thread.
    pub fn check(&mut self, roots: &[db::Root], ctx: &egui::Context) {
        let new = std::mem::take(&mut self.new);
        let dirs: Vec<(i64, PathBuf)> =
            roots.iter().filter(|r| new.contains(&r.id) && Self::wanted(r)).map(|r| (r.id, PathBuf::from(&r.path))).collect();
        if dirs.is_empty() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            for (id, dir) in dirs {
                if sprites::any_in(&dir) && tx.send(id).is_ok() {
                    ctx.request_repaint();
                }
            }
        });
    }

    /// A line for the status bar when images were found.
    pub fn poll(&mut self, roots: &[db::Root]) -> Option<String> {
        let id = self.rx.as_ref()?.try_recv().ok()?;
        self.found.push(id);
        let r = roots.iter().find(|r| r.id == id && Self::wanted(r))?;
        Some(format!("No models in {}, but PNG images: select it under Folders and choose sprites to see them", r.path))
    }

    /// The same under the selected folder's chips.
    pub fn show(&self, ui: &mut Ui, r: &db::Root) {
        if Self::wanted(r) && self.found.contains(&r.id) {
            let text = "No models here, but PNG images. Choose sprites to see them.";
            ui.add(egui::Label::new(egui::RichText::new(text).color(widgets::pal(ui).warning)).wrap());
        }
    }
}

// ---------------------------------------------------------------- details

/// The key of the split group a selected sprite came from.
pub fn split_group(c: &rusqlite::Connection, d: &db::Detail) -> Option<String> {
    if d.kind != db::Kind::Sprite || d.files.len() > 1 {
        return None;
    }
    sprites::ungrouped_key(c, &d.path).ok().flatten()
}

/// "Ungroup" for an animation, "Group again" for a frame of a split one. Returns the outcome when clicked;
/// it shows after the next index run.
pub fn group_button(ui: &mut Ui, c: &rusqlite::Connection, d: &db::Detail, split: Option<&str>) -> Option<Result<()>> {
    if d.files.len() > 1 {
        let tip = "Show every frame as a sprite of its own. To undo it, select one of the frames and click Group again. The group's own tags are kept until then.";
        widgets::button(ui, "Ungroup").on_hover_text(tip).clicked().then(|| sprites::ungroup(c, &d.key))
    } else {
        let tip = "Make the numbered frames this sprite belongs to one animation again.";
        let key = split?;
        widgets::button(ui, "Group again").on_hover_text(tip).clicked().then(|| sprites::regroup(c, key))
    }
}

pub fn incomplete_note(ui: &mut Ui, d: &db::Detail) {
    if d.tags.iter().any(|(t, s)| t == "incomplete" && s == "auto") {
        let text = "Incomplete: a frame is missing or has a different size.";
        ui.add(egui::Label::new(egui::RichText::new(text).color(widgets::pal(ui).warning)).wrap());
    }
}

/// Pixel size, frames and file size.
pub fn facts(ui: &mut Ui, d: &db::Detail) {
    let p = widgets::pal(ui);
    let n = d.frames.unwrap_or(1);
    widgets::section(ui, "Sprite", None, |ui| {
        egui::Grid::new("sprite_stats").num_columns(2).spacing(egui::vec2(12.0, 5.0)).show(ui, |ui| {
            let mut row = |k: &str, v: String| {
                ui.label(egui::RichText::new(k).color(p.muted));
                ui.label(egui::RichText::new(v).color(p.text));
                ui.end_row();
            };
            if let (Some(w), Some(h)) = (d.px_w, d.px_h) {
                row("size", format!("{w} × {h} px"));
            }
            if n > 1 {
                row("frames", n.to_string());
            }
            row(if n > 1 { "files" } else { "file" }, format!(".{} · {}", d.format, gui::fmt_size(d.bytes)));
        });
    });
}

/// What was done to a row of the frames list.
pub enum FrameEvent {
    Act(String, Action),
    /// the file, and the picture to drag along
    Drag(PathBuf, Option<PathBuf>),
}

/// The frames in order, or the one file. Each can be dragged out alone.
pub fn frames(ui: &mut Ui, cache: &mut ThumbCache, thumbs: &Path, d: &db::Detail, all: &mut bool, frame_no: u64) -> Option<FrameEvent> {
    let mut event = None;
    let n = d.files.len();
    let (title, tip) = if n > 1 {
        (format!("Frames · {n}"), "The files of this animation in order. Drag one out to get only that frame, double-click to open, or right-click for more.")
    } else {
        ("File".to_string(), "Drag it out, double-click to open, or right-click for more.")
    };
    widgets::section(ui, &title, Some(tip), |ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        let shown = if *all { n } else { FRAMES_SHOWN };
        for (path, bytes) in d.files.iter().take(shown) {
            let next = Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), widgets::PREVIEW + 4.0));
            // a long list must not load every frame at once
            let pic = if ui.is_rect_visible(next) {
                cache.get(format!("sprite:{path}"), path.into(), Load::Sprite(Some(SMALL)), frame_no)
            } else {
                None
            };
            let name = Path::new(path).file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
            let r = widgets::image_row(ui, None, &name, &gui::fmt_size(*bytes));
            if let Some(t) = pic {
                paint(ui, Rect::from_min_size(r.rect.min + Vec2::splat(2.0), Vec2::splat(widgets::PREVIEW)), t);
            }
            let r = r.on_hover_text(path);
            if r.drag_started_by(egui::PointerButton::Primary) {
                // Windows draws it at full size: a big image gets the entry's thumbnail
                let small = d.px_w.max(d.px_h).is_some_and(|x| x <= crate::index::THUMB as i64);
                let img = if small { Some(path.into()) } else { d.thumb.as_ref().map(|t| thumbs.join(format!("{t}.png"))) };
                event = Some(FrameEvent::Drag(path.into(), img));
            }
            if r.double_clicked() {
                event = Some(FrameEvent::Act(path.clone(), Action::Open));
            }
            r.context_menu(|ui| {
                if let Some(a) = gui::file_menu(ui, false, 1) {
                    event = Some(FrameEvent::Act(path.clone(), a));
                }
            });
        }
        if n > FRAMES_SHOWN {
            let label = if *all { "Show fewer".to_string() } else { format!("Show all {n}") };
            if widgets::ghost(ui, &label).clicked() {
                *all = !*all;
            }
        }
    });
    event
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{pos2, vec2};

    #[test]
    fn fits_by_whole_numbers() {
        let f = |w, h, room| fit(vec2(w, h), vec2(room, room));
        assert_eq!(f(9.0, 9.0, 168.0), 18.0);
        assert_eq!(f(64.0, 16.0, 168.0), 2.0);
        assert_eq!(f(168.0, 10.0, 168.0), 1.0);
        assert_eq!(f(100.0, 100.0, 168.0), 1.0);
        assert_eq!(f(336.0, 100.0, 168.0), 0.5);
        assert_eq!(fit(vec2(10.0, 10.0), vec2(100.0, 35.0)), 3.0);
        assert!(f(0.0, 0.0, 168.0).is_finite() && f(9.0, 9.0, 0.0) == 0.0);
    }

    #[test]
    fn placed_on_screen_pixels() {
        let area = Rect::from_min_size(pos2(10.3, 20.7), vec2(168.0, 168.0));
        for ppp in [1.0, 1.25, 1.5, 2.0] {
            for size in [vec2(9.0, 9.0), vec2(64.0, 33.0), vec2(512.0, 1.0), vec2(512.0, 288.0)] {
                let r = place(size, area, ppp) * ppp;
                for v in [r.min.x, r.min.y, r.width(), r.height()] {
                    assert!((v - v.round()).abs() < 0.01, "{size} at {ppp}: {r}");
                }
                assert!(r.width() >= 1.0 && r.height() >= 1.0);
                assert!((area * ppp).expand(0.51).contains_rect(r), "{size} at {ppp}: {r}");
                if size.x <= 64.0 {
                    let k = r.width() / size.x;
                    assert!((k - k.round()).abs() < 0.01 && (r.height() / size.y - k).abs() < 0.01);
                }
            }
        }
    }

    #[test]
    fn hints_at_images() {
        let base = std::env::temp_dir().join(format!("modelshelf-hint-{}", std::process::id()));
        let root = |id: i64, dir: &str, file: &str, kinds| {
            let d = base.join(dir);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join(file), "").unwrap();
            db::Root { id, path: d.to_string_lossy().to_string(), flip: false, kinds, models: 0 }
        };
        let roots = [
            root(1, "text", "a.txt", db::Kinds::Models),
            root(2, "art", "a.PNG", db::Kinds::Models),
            root(3, "set", "a.png", db::Kinds::Sprites),
            root(4, "old", "a.png", db::Kinds::Models),
        ];
        let mut h = ImageHint::default();
        [1, 2, 3].into_iter().for_each(|id| h.added(id));
        h.check(&roots, &egui::Context::default());
        let found: Vec<i64> = h.rx.take().unwrap().iter().collect(); // ends with the thread
        std::fs::remove_dir_all(&base).unwrap();
        assert_eq!(found, [2]);
        let (tx, rx) = mpsc::channel();
        tx.send(2).unwrap();
        h.rx = Some(rx);
        assert!(h.poll(&roots).unwrap().contains(&roots[1].path));
        assert!(h.poll(&roots).is_none() && h.found == [2]);
        h.added(2);
        assert!(h.found.is_empty());
    }

    #[test]
    fn names_the_entries() {
        let root = |kinds| db::Root { id: 1, path: String::new(), flip: false, kinds, models: 0 };
        let u = |k: &[db::Kinds]| unit(&k.iter().map(|k| root(*k)).collect::<Vec<_>>());
        use db::Kinds::*;
        assert_eq!([u(&[]), u(&[Models]), u(&[Sprites]), u(&[Both]), u(&[Models, Sprites])], ["models", "models", "sprites", "entries", "entries"]);
    }
}
