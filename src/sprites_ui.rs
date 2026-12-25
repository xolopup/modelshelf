//! The window's sprite parts: sharp pictures on whole pixels, the folder's models / sprites / both chips,
//! the details panel's play controls, correction form, frames list and group buttons, dragging as Resonite packages,
//! and the hint for folders that only hold images. What plays is in player.rs.
use crate::anim::{self, Anim, Fix, Source};
use crate::gui::{self, Action, Load, ThumbCache};
use crate::index::Library;
use crate::packer::{self, For, Packer, Taken};
use crate::player::{Player, Sheet, SheetTask};
use crate::resonite::Sprite;
use crate::{db, sprites, theme, widgets};
use anyhow::{Result, bail};
use eframe::egui::{self, load::SizedTexture, Color32, Pos2, Rect, Ui, Vec2};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

/// Frames listed before "Show all".
const FRAMES_SHOWN: usize = 8;
/// Pictures decoded for small places (grid tiles, frame rows) are at most this big.
pub const SMALL: u32 = 256;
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
    paint_part(ui, area, t, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)));
}

/// The same with a part of a texture; the size is that of the part.
pub fn paint_part(ui: &Ui, area: Rect, t: SizedTexture, uv: Rect) {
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

/// The large picture of the details panel, on a checkerboard that shows what is transparent: the whole sheet while its
/// columns and rows are corrected, else the animation, else the thumbnail.
pub fn preview(ui: &mut Ui, cache: &mut ThumbCache, thumbs: &Path, d: &db::Detail, player: &mut Player, form: &mut Form, frame_no: u64) {
    let p = widgets::pal(ui);
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, w), egui::Sense::hover());
    checkerboard(ui, rect);
    let area = rect.shrink(1.0);
    // out of sight it stands still, and so does the window
    if ui.is_rect_visible(rect) && !form.paint_sheet(ui, area, d, player) {
        if let Some(t) = player.show(ui.ctx()) {
            paint(ui, area, t);
        } else if let Some(t) = d.thumb.as_ref().and_then(|t| thumb(ui, cache, thumbs, t, w, frame_no)) {
            paint(ui, area, t);
        }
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
        (db::Kinds::Sprites, "Only 2D sprites: every PNG, GIF and APNG is its own entry, numbered frames are one animation."),
        (db::Kinds::Both, "3D models, and every PNG, GIF and APNG as a sprite, textures included."),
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
        Some(format!("No models in {}, but images: select it under Folders and choose sprites to see them", r.path))
    }

    /// The same under the selected folder's chips.
    pub fn show(&self, ui: &mut Ui, r: &db::Root) {
        if Self::wanted(r) && self.found.contains(&r.id) {
            let text = "No models here, but images. Choose sprites to see them.";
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

const SPEEDS: [(f32, &str); 5] = [(0.25, "0.25x"), (0.5, "0.5x"), (1.0, "1x"), (2.0, "2x"), (4.0, "4x")];

/// Play, step, frame, speed and clip of the selected animation.
pub fn controls(ui: &mut Ui, player: &mut Player) {
    let p = widgets::pal(ui);
    let Some(m) = player.selected() else { return };
    if let Some(e) = m.error() {
        ui.add(egui::Label::new(egui::RichText::new(format!("Can't play it: {e}")).color(p.error)).wrap());
        return;
    }
    // Up and down scroll the grid, and every key belongs to a text box while one is in use
    let typing = ui.ctx().memory(|m| m.focused().is_some());
    let key = |k| !typing && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, k));
    let (mut toggle, mut back, mut on) = (key(egui::Key::Space), key(egui::Key::ArrowLeft), key(egui::Key::ArrowRight));
    ui.add_enabled_ui(m.ready() && m.play.len() > 1, |ui| {
        ui.horizontal(|ui| {
            // both words get the same room, so that the other buttons stay where they are
            toggle |= widgets::button(ui, if m.play.playing() { "Pause" } else { "Play " }).on_hover_text("Space").clicked();
            back |= widgets::button(ui, "<").on_hover_text("Previous frame (left arrow key)").clicked();
            on |= widgets::button(ui, ">").on_hover_text("Next frame (right arrow key)").clicked();
            let n = m.play.len();
            let mut at = m.play.at() as f32 + 1.0;
            let w = ui.available_width();
            if widgets::slider_noted(ui, &mut at, 1.0..=n.max(1) as f32, "frame", |v| format!("{v:.0} / {n}"), w).changed() {
                m.play.go(at.round() as isize - 1);
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for (speed, label) in SPEEDS {
                if widgets::chip(ui, m.play.speed() == speed, false, label, "").on_hover_text("Only for looking at it: not saved").clicked() {
                    m.play.set_speed(speed);
                }
            }
        });
    });
    if toggle {
        m.play.toggle();
    }
    if back || on {
        m.play.step(if on { 1 } else { -1 });
    }
    let clips = m.clips();
    if clips.len() > 1 {
        let mut choice = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for i in std::iter::once(None).chain((0..clips.len()).map(Some)) {
                let (name, n) = i.map_or(("all".into(), clips.iter().map(|c| c.frames.len()).sum()), |i| (clips[i].label(i), clips[i].frames.len()));
                if widgets::chip(ui, m.clip() == i, false, &name, &n.to_string()).clicked() {
                    choice = Some(i);
                }
            }
        });
        if let Some(c) = choice {
            m.choose(c);
        }
    }
    if let Some(note) = &m.note {
        ui.add(egui::Label::new(egui::RichText::new(format!("Shown here: {note}")).color(p.muted)).wrap());
    }
}

/// Frames per second, without needless decimals.
fn fps(ms: f32) -> f64 {
    (100_000.0 / ms as f64).round() / 100.0
}

/// `12 fps · 83 ms`, of one clip or of all.
fn timing(a: &Anim, clip: Option<usize>) -> String {
    let clips = clip.and_then(|i| a.clips.get(i..=i)).unwrap_or(&a.clips);
    let ms = clips.iter().flat_map(|c| &c.ms);
    let (low, high) = ms.fold((f32::MAX, 0.0f32), |(l, h), m| (l.min(*m), h.max(*m)));
    if low == high {
        format!("{} fps · {low:.0} ms a frame", fps(low))
    } else if clips.iter().all(|c| c.even_ms().is_some()) {
        format!("{} to {} fps, depending on the clip", fps(high), fps(low))
    } else {
        format!("{low:.0} to {high:.0} ms, depending on the frame")
    }
}

/// Who says how fast it is.
fn timing_from(d: &db::Detail, a: &Anim) -> &'static str {
    let found = d.anim_found.as_ref().unwrap_or(a).source;
    if d.fix.as_ref().is_some_and(|s| s.fix.fps.is_some()) {
        "your correction"
    } else if matches!(found, Source::Gif | Source::Apng) {
        "the file itself"
    } else if a.even_ms() == Some(anim::DEFAULT_MS) {
        "the usual speed"
    } else {
        "a JSON file of the pack"
    }
}

/// Who says what the frames are.
fn frames_from(a: &Anim) -> &'static str {
    match a.source {
        Source::Files => "numbered files",
        Source::Gif | Source::Apng => "the file itself",
        Source::Json => "a JSON file of the pack",
        Source::Name => "the file name",
        Source::User => "your correction",
        Source::Guess | Source::Still => "",
    }
}

/// Pixel size, frames, timing and file size. `clip`: the one chosen to play.
pub fn facts(ui: &mut Ui, d: &db::Detail, clip: Option<usize>) {
    let p = widgets::pal(ui);
    let n = d.frames.unwrap_or(1);
    widgets::section(ui, "Sprite", None, |ui| {
        egui::Grid::new("sprite_stats").num_columns(2).spacing(egui::vec2(12.0, 5.0)).show(ui, |ui| {
            let mut row = |k: &str, v: String| {
                ui.label(egui::RichText::new(k).color(p.muted));
                ui.add(egui::Label::new(egui::RichText::new(v).color(p.text)).wrap());
                ui.end_row();
            };
            if let (Some(w), Some(h)) = (d.px_w, d.px_h) {
                row("size", format!("{w} × {h} px"));
            }
            if let (Some(a), true) = (&d.anim, n > 1 && d.files.len() == 1) {
                row("frame size", format!("{} × {} px", a.size.0, a.size.1));
            }
            if n > 1 {
                row("frames", n.to_string());
            }
            if let Some(a) = crate::player::animation(d) {
                row("found in", frames_from(a).into());
                row("speed", timing(a, clip));
                row("speed from", timing_from(d, a).into());
            } else if d.fix.as_ref().is_some_and(|s| s.fix.grid() == Some((1, 1))) {
                row("frames", "not an animation, says your correction".into());
            }
            row(if d.files.len() > 1 { "files" } else { "file" }, format!(".{} · {}", d.format, gui::fmt_size(d.bytes)));
        });
    });
}

// ---------------------------------------------------------------- correction form

/// The form's text boxes.
#[derive(Clone, Debug, Default, PartialEq)]
struct Input {
    cols: String,
    rows: String,
    count: String,
    fps: String,
}

fn number<T: std::str::FromStr>(text: &str, what: &str) -> Result<Option<T>> {
    let t = text.trim().replace(',', ".");
    match t.parse() {
        _ if t.is_empty() => Ok(None),
        Ok(n) => Ok(Some(n)),
        Err(_) => bail!("{what}"),
    }
}

impl Input {
    /// The stored correction, else what was detected or guessed.
    fn start(found: &Anim, fix: Option<&Fix>) -> Input {
        let text = |n: Option<u32>| n.map(|n| n.to_string()).unwrap_or_default();
        let grid = match fix.and_then(|f| Some((f.grid()?, f.count))) {
            Some(((c, r), n)) => Some((c, r, n)),
            None => found.columns_rows().filter(|_| found.one_image()).map(|(c, r, n)| (c, r, Some(n).filter(|n| *n != c * r))),
        };
        let speed = fix.and_then(|f| f.fps).map(|f| f.to_string());
        Input {
            cols: text(grid.map(|g| g.0)),
            rows: text(grid.map(|g| g.1)),
            count: text(grid.and_then(|g| g.2)),
            fps: speed.or(found.even_ms().map(|ms| fps(ms).to_string())).unwrap_or_default(),
        }
    }

    /// Exactly what the boxes say.
    fn read(&self) -> Result<Fix> {
        Ok(Fix {
            cols: number(&self.cols, "columns must be a whole number")?,
            rows: number(&self.rows, "rows must be a whole number")?,
            count: number(&self.count, "frames must be a whole number")?,
            fps: number(&self.fps, "the speed must be a number")?,
        })
    }

    /// The correction to store: only what differs from what was detected. A new speed alone must not replace the clips.
    fn fix(&self, found: &Anim, old: Option<&Fix>, px: (u32, u32)) -> Result<Fix> {
        let mut f = self.read()?;
        let detected = match (found.len(), found.columns_rows()) {
            (1, None) => Some((1, 1, 1)),
            (1, _) => None, // a guess: saving it is the point
            (_, g) => g,
        };
        if let (Some((c, r)), Some(now)) = (f.grid(), detected) {
            if (c, r) == (now.0, now.1) && f.count.unwrap_or(now.0 * now.1) == now.2 {
                (f.cols, f.rows, f.count) = (None, None, None);
            }
        }
        if old.is_none_or(|o| o.fps.is_none()) && self.fps == Input::start(found, old).fps {
            f.fps = None;
        }
        f.check(found, px)?;
        Ok(f)
    }
}

enum Whole {
    Loading(SheetTask),
    Ready(Sheet),
    Failed,
}

/// Correcting the frames of the selected sprite. Starts anew with every selection.
#[derive(Default)]
pub struct Form {
    open: bool,
    input: Input,
    sheet: Option<Whole>,
    /// number of cells in use, for these columns and rows
    used: Option<((u32, u32), u32)>,
    /// why saving failed
    pub error: Option<String>,
}

/// The size of a sprite's image, and what was detected in it.
fn detected(d: &db::Detail) -> Option<(&Anim, (u32, u32))> {
    let px = (d.px_w? as u32, d.px_h? as u32);
    Some((d.anim_found.as_ref().or(d.anim.as_ref())?, px)).filter(|_| d.error.is_none())
}

/// The parts of a sheet that no frame uses, in pixels.
fn unused((w, h): (u32, u32), (cols, rows): (u32, u32), count: u32) -> Vec<Rect> {
    let (cw, ch) = (w / cols, h / rows);
    let (full, rest) = (count / cols, count % cols);
    let part = |x: u32, y: u32, x2: u32, y2: u32| Rect::from_min_max(Pos2::new(x as f32, y as f32), Pos2::new(x2 as f32, y2 as f32));
    let end = (full + (rest > 0) as u32) * ch;
    let parts = [part(cols * cw, 0, w, full * ch), part(rest * cw, full * ch, w, end), part(0, end, w, h)];
    parts.into_iter().filter(|r| r.width() > 0.0 && r.height() > 0.0).collect()
}

impl Form {
    /// The button that opens the form; `saving` while a correction of this sprite is being stored.
    pub fn button(&mut self, ui: &mut Ui, d: &db::Detail, saving: bool) {
        let Some((found, _)) = detected(d).filter(|_| !self.open) else { return };
        if saving {
            ui.label(egui::RichText::new("Saving…").color(widgets::pal(ui).muted));
            return;
        }
        let label = if d.anim.as_ref().is_some_and(|a| a.len() > 1) { "Correct frames" } else { "Set frames" };
        let tip = if found.one_image() { "Set the columns, rows, number of frames and speed of a sprite sheet" } else { "Set the speed" };
        if widgets::button(ui, label).on_hover_text(tip).clicked() {
            *self = Form { open: true, input: Input::start(found, d.fix.as_ref().map(|s| &s.fix)), ..Default::default() };
        }
    }

    /// Under the name: what the user should look at.
    pub fn notes(&self, ui: &mut Ui, d: &db::Detail) {
        let p = widgets::pal(ui);
        let mut note = |text: String, color| ui.add(egui::Label::new(egui::RichText::new(text).color(color)).wrap());
        if let (true, Some(s)) = (d.check_frames, &d.fix) {
            note(format!("Check the frames: the image had {} × {} pixels when you corrected them.", s.px.0, s.px.1), p.warning);
        }
        if let (Some(Anim { source: Source::Guess, guess: Some((c, r)), .. }), false) = (&d.anim, self.open) {
            note(format!("Perhaps a sheet of {c} × {r} frames. That is a guess: it plays only after you save it with Set frames."), p.muted);
        }
    }

    /// The form. Returns the correction to store; an empty one goes back to what was detected.
    pub fn show(&mut self, ui: &mut Ui, d: &db::Detail, saving: bool) -> Option<Fix> {
        let (found, px) = detected(d).filter(|_| self.open)?;
        let p = widgets::pal(ui);
        let old = d.fix.as_ref().map(|s| &s.fix);
        let sheet = found.one_image();
        let tip = if sheet {
            "How the image is cut into frames, left to right, then top to bottom. Leave frames empty to use every cell except empty ones at the end of the last row."
        } else {
            "These frames are files of their own, or inside a GIF or APNG: only their speed can be changed."
        };
        widgets::section(ui, "Correct frames", Some(tip), |ui| {
            let mut enter = false;
            egui::Grid::new("fix_form").num_columns(4).spacing(egui::vec2(12.0, 5.0)).show(ui, |ui| {
                let mut field = |ui: &mut Ui, label: &str, text: &mut String, hint: &str| {
                    ui.label(egui::RichText::new(label).color(p.muted));
                    let r = widgets::field(ui, text, hint, 60.0);
                    enter |= r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if r.changed() {
                        self.error = None;
                    }
                };
                if sheet {
                    field(ui, "columns", &mut self.input.cols, "1");
                    field(ui, "rows", &mut self.input.rows, "1");
                    ui.end_row();
                    field(ui, "frames", &mut self.input.count, "auto");
                }
                field(ui, "fps", &mut self.input.fps, if found.len() > 1 { "varies" } else { "12" });
                ui.end_row();
            });
            let fix = self.input.fix(found, old, px);
            // saving the same again confirms it for the image's new size
            let new = fix.as_ref().is_ok_and(|f| d.check_frames || *f != old.cloned().unwrap_or_default());
            let mut say = |text: String, color| ui.add(egui::Label::new(egui::RichText::new(text).color(color)).wrap());
            if let (Some((c, r)), true) = (self.input.read().ok().and_then(|f| f.grid()), fix.is_ok()) {
                say(format!("frame size {} × {} px", px.0 / c, px.1 / r), p.muted);
                let rest = [(px.0 % c, "at the right"), (px.1 % r, "at the bottom")];
                let rest: Vec<String> = rest.iter().filter(|x| x.0 > 0).map(|(n, side)| format!("{n} px {side}")).collect();
                if !rest.is_empty() {
                    say(format!("Left over: {}", rest.join(", ")), p.muted);
                }
            }
            if fix.as_ref().is_ok_and(|f| f.grid().is_some_and(|g| g != (1, 1))) && found.clips.len() > 1 {
                say(format!("One clip will replace the {} there are.", found.clips.len()), p.muted);
            }
            if found.source == Source::Guess && old.is_none() {
                say("These numbers start as a guess. Nothing uses them until you save.".into(), p.muted);
            }
            if let Err(e) = &fix {
                say(format!("Can't be saved: {e}"), p.error);
            } else if let Some(e) = &self.error {
                say(format!("Not saved: {e}"), p.error);
            }
            let mut out = None;
            ui.horizontal_wrapped(|ui| {
                let why = if fix.is_ok() { "Nothing has changed" } else { "The numbers don't fit" };
                let r = ui.add_enabled_ui(new && !saving, |ui| widgets::primary(ui, if saving { "Saving…" } else { "Save" })).inner;
                if r.on_disabled_hover_text(why).clicked() || enter && new && !saving {
                    out = fix.ok();
                }
                if !saving && d.fix.is_some() && widgets::button(ui, "Reset").on_hover_text("Forget your correction and go back to what was detected").clicked() {
                    out = Some(Fix::default());
                }
                let playing = d.anim.as_ref().is_some_and(|a| a.len() > 1);
                if !saving && sheet && playing && widgets::button(ui, "Not an animation").on_hover_text("Show the whole image as one picture").clicked() {
                    out = Some(Fix { cols: Some(1), rows: Some(1), ..Default::default() });
                }
                if widgets::ghost(ui, "Close").clicked() {
                    *self = Form::default();
                }
            });
            if out.is_some() {
                self.error = None;
            }
            out
        })
    }

    /// The whole sheet is, or will be, in the place of the animation.
    pub fn shows_sheet(&self, d: &db::Detail) -> bool {
        self.open && detected(d).is_some_and(|x| x.0.one_image()) && !matches!(self.sheet, Some(Whole::Failed))
    }

    /// While the form is open: the whole sheet, with lines between the cells and the unused ones dimmed.
    fn paint_sheet(&mut self, ui: &Ui, area: Rect, d: &db::Detail, player: &Player) -> bool {
        let Some((found, _)) = detected(d).filter(|x| self.open && x.0.one_image()) else { return false };
        let ppp = ui.ctx().pixels_per_point();
        let sheet = self.sheet.get_or_insert_with(|| {
            let max = ((area.width() * ppp) as u32).next_power_of_two().clamp(crate::index::THUMB, 2048);
            Whole::Loading(player.sheet(ui.ctx(), PathBuf::from(&d.path), max))
        });
        if let Whole::Loading(t) = sheet {
            match t.poll() {
                Some(Ok(s)) => *sheet = Whole::Ready(s),
                Some(Err(_)) => *sheet = Whole::Failed,
                None => {}
            }
        }
        let Whole::Ready(s) = sheet else { return false };
        let Some(t) = s.texture(ui.ctx()) else { return false };
        paint(ui, area, t);
        let px = s.image.dimensions();
        let Ok(fix) = self.input.read() else { return true };
        let Some((cols, rows)) = fix.grid().filter(|_| Fix { fps: None, ..fix.clone() }.check(found, px).is_ok()) else { return true };
        let count = fix.count.unwrap_or_else(|| match self.used {
            Some((g, n)) if g == (cols, rows) => n,
            _ => {
                let n = anim::used_cells(Some(&s.image), px, cols, rows);
                self.used = Some(((cols, rows), n));
                n
            }
        });
        let p = widgets::pal(ui);
        let at = place(t.size, area, ppp);
        let scale = at.size() / Vec2::new(px.0 as f32, px.1 as f32);
        let to_screen = |v: Pos2| at.min + v.to_vec2() * scale;
        for r in unused(px, (cols, rows), count) {
            ui.painter().rect_filled(Rect::from_min_max(to_screen(r.min), to_screen(r.max)), 0.0, p.bg.gamma_multiply(0.75));
        }
        let cell = Vec2::new((px.0 / cols) as f32, (px.1 / rows) as f32);
        let end = to_screen(Pos2::new(cell.x * cols as f32, cell.y * rows as f32));
        let line = egui::Stroke::new(1.0, p.accent);
        // closer lines would cover the picture
        if cell.x * scale.x >= 3.0 {
            for i in 0..=cols {
                ui.painter().vline(to_screen(Pos2::new(i as f32 * cell.x, 0.0)).x, at.top()..=end.y, line);
            }
        }
        if cell.y * scale.y >= 3.0 {
            for i in 0..=rows {
                ui.painter().hline(at.left()..=end.x, to_screen(Pos2::new(0.0, i as f32 * cell.y)).y, line);
            }
        }
        true
    }
}

/// How often a correction waits for an index run that keeps the database busy; each time takes up to 10 seconds.
const TRIES: usize = 6;

/// Stores corrections on threads: it decodes the images again, and an index run may have to finish writing first.
#[derive(Default)]
pub struct Saver(Vec<(String, String, mpsc::Receiver<Result<(), String>>)>);

/// A correction that was stored, or not.
pub struct Saved {
    pub key: String,
    pub name: String,
    pub result: Result<(), String>,
}

impl Saver {
    pub fn start(&mut self, ctx: &egui::Context, lib: &Library, d: &db::Detail, fix: Fix) {
        let (tx, rx) = mpsc::channel();
        self.0.push((d.key.clone(), d.name.clone(), rx));
        let (lib, key, ctx) = (lib.clone(), d.key.clone(), ctx.clone());
        std::thread::spawn(move || {
            let mut left = TRIES;
            let result = loop {
                left -= 1;
                match sprites::set_fix(&lib, &key, &fix) {
                    Err(e) if is_busy(&e) && left > 0 => {}
                    Err(e) if is_busy(&e) => break Err("the library is busy. Try again when the current job is done".into()),
                    r => break r.map_err(|e| format!("{e:#}")),
                }
            };
            let _ = tx.send(result);
            ctx.request_repaint();
        });
    }

    pub fn saving(&self, key: &str) -> bool {
        self.0.iter().any(|s| s.0 == key)
    }

    pub fn done(&mut self) -> Vec<Saved> {
        let mut out = Vec::new();
        self.0.retain(|(key, name, rx)| {
            let result = match rx.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return true,
                Ok(r) => r,
                Err(_) => Err("saving stopped".into()),
            };
            out.push(Saved { key: key.clone(), name: name.clone(), result });
            false
        });
        out
    }
}

impl Drop for Saver {
    /// The window closes: finish what is being stored.
    fn drop(&mut self) {
        for s in &self.0 {
            let _ = s.2.recv_timeout(Duration::from_secs(10));
        }
    }
}

fn is_busy(e: &anyhow::Error) -> bool {
    use rusqlite::ErrorCode::*;
    e.downcast_ref::<rusqlite::Error>().and_then(|e| e.sqlite_error_code()).is_some_and(|c| matches!(c, DatabaseBusy | DatabaseLocked))
}

// ---------------------------------------------------------------- files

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
                // Windows draws it at full size: a big image gets the entry's thumbnail, and so does a GIF
                let small = d.format == "png" && d.px_w.max(d.px_h).is_some_and(|x| x <= crate::index::THUMB as i64);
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

// ---------------------------------------------------------------- Resonite

/// How long the pointer has to rest on a tile before its package is made, in seconds.
const REST: f64 = 0.3;
/// A drag waits this long for a package that is not finished.
const PATIENCE: Duration = Duration::from_millis(300);

/// Dragging sprites out as Resonite packages: the choice, and what is made ahead.
pub struct DragAs {
    resonite: bool,
    /// remembers the choice
    file: PathBuf,
    packer: Packer,
    /// the tile under the pointer, and since when
    hover: Option<(i64, f64)>,
    /// what was asked for last, so that the entry isn't read in every repaint
    tile: Option<i64>,
    details: Option<(String, Option<usize>)>,
}

impl DragAs {
    pub fn new(lib: &Library) -> DragAs {
        let file = lib.dir.join("drag-as.txt");
        let resonite = std::fs::read_to_string(&file).is_ok_and(|s| s.trim() == "resonite");
        DragAs { resonite, file, packer: Packer::new(packer::temp_dir()), hover: None, tile: None, details: None }
    }

    /// Sprites are dragged out as packages.
    pub fn resonite(&self) -> bool {
        self.resonite
    }

    /// `drag as: files / Resonite`. Returns why the choice couldn't be remembered.
    pub fn choice(&mut self, ui: &mut Ui) -> Result<()> {
        ui.label(egui::RichText::new("drag as:").color(widgets::pal(ui).muted));
        let mut new = None;
        for (resonite, label, tip) in [
            (false, "files", "Dragging a sprite out gives its image files."),
            (true, "Resonite", "Dragging a sprite out gives a Resonite package: drop it in Resonite and it is there as an object, playing. No mod is needed. Models are always dragged as files."),
        ] {
            if widgets::chip(ui, self.resonite == resonite, false, label, "").on_hover_text(tip).clicked() && self.resonite != resonite {
                new = Some(resonite);
            }
        }
        let Some(resonite) = new else { return Ok(()) };
        self.resonite = resonite;
        Ok(std::fs::write(&self.file, if resonite { "resonite" } else { "files" })?)
    }

    /// Entries may have changed: look at them again.
    pub fn changed(&mut self) {
        self.tile = None;
        self.details = None;
    }

    /// Call for the tile under the pointer: makes its package once the pointer rests on it or presses it.
    pub fn over(&mut self, ctx: &egui::Context, c: &rusqlite::Connection, h: &db::Hit, pressed: bool) {
        if !self.resonite || h.kind != db::Kind::Sprite {
            return;
        }
        let now = ctx.input(|i| i.time);
        let since = self.hover.filter(|x| x.0 == h.id).map_or(now, |x| x.1);
        self.hover = Some((h.id, since));
        if self.tile == Some(h.id) {
            return;
        }
        let left = REST - (now - since);
        if left > 0.0 && !pressed {
            ctx.request_repaint_after(Duration::from_secs_f64(left));
            return;
        }
        self.tile = Some(h.id);
        if let Some(d) = db::detail(c, h.id).ok().flatten().filter(|d| d.path == h.path) {
            self.packer.prepare(For::Tile, Sprite::of(&d, None), wake(ctx));
        }
    }

    /// The details panel's row. `clip`: the one chosen to play. Returns whether a drag of it started.
    pub fn row(&mut self, ui: &mut Ui, pic: Option<SizedTexture>, d: &db::Detail, clip: Option<usize>) -> bool {
        let what = (d.key.clone(), clip);
        if self.details.as_ref() != Some(&what) {
            self.details = Some(what);
            self.packer.prepare(For::Details, Sprite::of(d, clip), wake(ui.ctx()));
        }
        let tip = "Drag this into Resonite to get the sprite as an object, playing the clip that is chosen above. No mod is needed.";
        widgets::section(ui, "Resonite", Some(tip), |ui| {
            let (mut note, mut below) = ("preparing…".to_string(), None);
            match self.packer.look(For::Details) {
                Some(Ok(b)) => {
                    let speed = b.fps.map(|f| format!("{} frames · {} fps · ", b.frames, (f * 100.0).round() / 100.0));
                    note = speed.unwrap_or_default() + &gui::fmt_size(b.bytes.len() as i64);
                    below = b.note.clone().map(|n| (n, widgets::pal(ui).muted));
                }
                Some(Err(e)) => {
                    note = String::new();
                    below = Some((format!("Can't be made: {e}"), widgets::pal(ui).error));
                }
                None => {}
            }
            let r = widgets::image_row(ui, None, "Resonite package", &note);
            if let Some(t) = pic {
                paint(ui, Rect::from_min_size(r.rect.min + Vec2::splat(2.0), Vec2::splat(widgets::PREVIEW)), t);
            }
            let r = r.on_hover_text(tip);
            if let Some((text, color)) = below {
                ui.add(egui::Label::new(egui::RichText::new(text).color(color)).wrap());
            }
            r.drag_started_by(egui::PointerButton::Primary)
        })
    }

    /// The package of a sprite as a file to drag now. Err: what to say instead.
    pub fn take(&mut self, ctx: &egui::Context, s: Sprite) -> Result<(PathBuf, Option<String>), String> {
        match self.packer.take(s, PATIENCE, wake(ctx)) {
            Taken::Ready(path, b) => Ok((path, b.note.clone())),
            Taken::Later => Err("preparing for Resonite, drag again".into()),
            Taken::Failed(e) => Err(format!("error: no Resonite package: {e}")),
        }
    }

    /// For the status line, once: a package that was not ready for its drag is now.
    pub fn poll(&mut self) -> Option<String> {
        Some(match self.packer.late()? {
            Ok(name) => format!("√ {name} is ready for Resonite, drag it again"),
            Err(e) => format!("error: no Resonite package: {e}"),
        })
    }
}

fn wake(ctx: &egui::Context) -> impl FnOnce() + Send + 'static {
    let ctx = ctx.clone();
    move || ctx.request_repaint()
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

    fn input(cols: &str, rows: &str, count: &str, fps: &str) -> Input {
        Input { cols: cols.into(), rows: rows.into(), count: count.into(), fps: fps.into() }
    }

    fn fix(cols: Option<u32>, rows: Option<u32>, count: Option<u32>, fps: Option<f32>) -> Fix {
        Fix { cols, rows, count, fps }
    }

    #[test]
    fn form_starts_with_what_is_known() {
        let px = (64, 32);
        let still = Anim::still(Source::Still, px);
        assert_eq!(Input::start(&still, None), input("", "", "", ""));
        let guess = Anim { source: Source::Guess, guess: Some((4, 2)), ..still.clone() };
        assert_eq!(Input::start(&guess, None), input("4", "2", "", ""));
        let sheet = |n, ms| Anim::grid(Source::Json, px, (4, 2, n), ms, true);
        assert_eq!(Input::start(&sheet(8, 83.333), None), input("4", "2", "", "12"));
        assert_eq!(Input::start(&sheet(7, 80.0), None), input("4", "2", "7", "12.5"));
        // the user's own numbers go first
        assert_eq!(Input::start(&sheet(7, 80.0), Some(&fix(Some(8), Some(1), None, None))), input("8", "1", "", "12.5"));
        assert_eq!(Input::start(&sheet(7, 80.0), Some(&fix(None, None, None, Some(5.0)))), input("4", "2", "7", "5"));
        // frames with times of their own
        let mut gif = Anim::plain(Source::Gif, px, anim::Frames::Embedded(2), 50.0, true);
        assert_eq!(Input::start(&gif, None), input("", "", "", "20"));
        gif.clips[0].ms[1] = 70.0;
        assert_eq!(Input::start(&gif, None), input("", "", "", ""));
    }

    #[test]
    fn form_stores_only_changes() {
        let px = (64, 32);
        let sheet = Anim::grid(Source::Json, px, (4, 2, 7), 83.333, true);
        let read = |i: Input, a: &Anim, old: Option<&Fix>| i.fix(a, old, px).unwrap();
        let start = Input::start(&sheet, None);
        assert_eq!(read(start.clone(), &sheet, None), Fix::default());
        // the speed alone, with either decimal sign: the grid is not stored, so the clips stay
        assert_eq!(read(Input { fps: " 7,5 ".into(), ..start.clone() }, &sheet, None), fix(None, None, None, Some(7.5)));
        // columns alone, and all cells instead of 7
        assert_eq!(read(Input { cols: "8".into(), ..start.clone() }, &sheet, None), fix(Some(8), Some(2), Some(7), None));
        assert_eq!(read(Input { count: "".into(), ..start.clone() }, &sheet, None), fix(Some(4), Some(2), None, None));
        // a stored speed stays when only the grid changes, and the other way round
        let old = fix(None, None, None, Some(5.0));
        let i = Input { cols: "8".into(), ..Input::start(&sheet, Some(&old)) };
        assert_eq!(read(i, &sheet, Some(&old)), fix(Some(8), Some(2), Some(7), Some(5.0)));
        let old = fix(Some(2), Some(1), None, None);
        let i = Input::start(&sheet, Some(&old));
        assert_eq!(read(i.clone(), &sheet, Some(&old)), old);
        assert_eq!(read(Input { fps: "3".into(), ..i }, &sheet, Some(&old)), Fix { fps: Some(3.0), ..old });
        // a guess is stored as it is; a still that stays one is no change
        let guess = Anim { guess: Some((4, 2)), ..Anim::still(Source::Guess, px) };
        assert_eq!(read(Input::start(&guess, None), &guess, None), fix(Some(4), Some(2), None, None));
        assert_eq!(read(input("1", "1", "", ""), &Anim::still(Source::Still, px), None), Fix::default());
    }

    #[test]
    fn form_explains_mistakes() {
        let px = (64, 32);
        let still = Anim::still(Source::Still, px);
        let gif = Anim::plain(Source::Gif, px, anim::Frames::Embedded(2), 50.0, true);
        for (i, a, text) in [
            (input("x", "1", "", ""), &still, "columns must be a whole number"),
            (input("4", "1.5", "", ""), &still, "rows must be"),
            (input("4", "-1", "", ""), &still, "rows must be"),
            (input("4", "2", "99999999999", ""), &still, "frames must be"),
            (input("4", "2", "", "fast"), &still, "the speed must be a number"),
            (input("0", "2", "", ""), &still, "at least 1"),
            (input("65", "1", "", ""), &still, "smaller than a pixel"),
            (input("4", "2", "9", ""), &still, "1 to 8"),
            (input("", "", "3", ""), &still, "needs columns and rows"),
            (input("", "", "", "5"), &still, "only one frame"),
            (input("", "", "", "0"), &gif, "240"),
            (input("", "", "", "nan"), &gif, "240"),
            (input("4294967295", "4294967295", "", ""), &still, "smaller than a pixel"),
        ] {
            let e = i.fix(a, None, px).unwrap_err().to_string();
            assert!(e.contains(text), "{i:?}: {e}");
        }
        // one number means 1 of the other
        assert_eq!(input("4", "", "", "").fix(&still, None, px).unwrap().grid(), Some((4, 1)));
    }

    #[test]
    fn dims_what_no_frame_uses() {
        let r = |x: f32, y: f32, x2: f32, y2: f32| Rect::from_min_max(pos2(x, y), pos2(x2, y2));
        assert_eq!(unused((64, 32), (4, 2), 8), []);
        assert_eq!(unused((64, 32), (4, 2), 6), [r(32.0, 16.0, 64.0, 32.0)]);
        assert_eq!(unused((64, 32), (4, 2), 4), [r(0.0, 16.0, 64.0, 32.0)]);
        // pixels left over at the right and at the bottom
        assert_eq!(unused((66, 35), (4, 2), 5), [r(64.0, 0.0, 66.0, 17.0), r(16.0, 17.0, 66.0, 34.0), r(0.0, 34.0, 66.0, 35.0)]);
    }

    #[test]
    fn says_how_fast() {
        let clip = |ms: &[f32]| anim::Clip { name: String::new(), frames: (0..ms.len() as u32).collect(), ms: ms.to_vec(), loops: true };
        let a = |clips| Anim { source: Source::Json, size: (1, 1), frames: anim::Frames::Files(4), clips, guess: None };
        assert_eq!(timing(&a(vec![clip(&[83.333; 2])]), None), "12 fps · 83 ms a frame");
        let two = a(vec![clip(&[83.333; 2]), clip(&[125.0; 2])]);
        assert_eq!(timing(&two, None), "8 to 12 fps, depending on the clip");
        assert_eq!(timing(&two, Some(1)), "8 fps · 125 ms a frame");
        assert_eq!(timing(&a(vec![clip(&[20.0, 500.0])]), None), "20 to 500 ms, depending on the frame");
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
