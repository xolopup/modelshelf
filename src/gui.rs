//! egui browser: search box, tag chips, thumbnail grid, details panel with actions and user tags.
use crate::{db, index};
use anyhow::Result;
use eframe::egui;
use std::collections::{HashMap, HashSet};
use std::sync::{mpsc, Arc, Mutex};
use std::path::{Path, PathBuf};

const HELP: &str = "words: prefix match on name, tags, materials, clip and item names\n\
classifier tags: ai:chair ai:furniture material:metal form:handheld\n\
\"a phrase\"   key:value exact tag (game:votv, size:large, color:red, tag:mine)\n\
-word / -key:value excludes   tag:foo* prefix\n\
numbers: clips>10 verts<5000 tris>1e5 bones>0 height>2 width<1 mb>50";

pub fn run(root: PathBuf) -> Result<()> {
    let dbp = index::data_dir(&root).join("shelf.db");
    if !dbp.exists() {
        anyhow::bail!("no index at {} - run `glbshelf index` first", dbp.display());
    }
    let conn = db::open(&dbp)?;
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1500.0, 950.0]).with_title("glbshelf"),
        ..Default::default()
    };
    eframe::run_native(
        "glbshelf",
        opts,
        Box::new(move |cc| {
            let _ = &cc.egui_ctx;
            let mut app = App::new(root, conn);
            app.refresh();
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

struct App {
    root: PathBuf,
    thumbs: PathBuf,
    conn: rusqlite::Connection,
    query: String,
    last_query: String,
    hits: Vec<db::Hit>,
    top: Vec<(String, i64)>,
    selected: Option<i64>,
    detail: Option<db::Detail>,
    new_tag: String,
    status: String,
    tile: f32,
    frame_no: u64,
    cache: ThumbCache,
    f3d: Option<PathBuf>,
    /// grid scroll state from the last frame
    scroll_y: f32,
    view_h: f32,
    content_h: f32,
    grid_rect: egui::Rect,
    auto: Option<AutoScroll>,
    /// every tag in the index with its model count (for the search dropdown)
    all_tags: Vec<(String, i64)>,
    tags_dirty: bool,
    sugg: Vec<Sugg>,
    sugg_idx: usize,
    /// query text the dropdown was closed for with Esc
    sugg_closed: Option<String>,
    search_focused: bool,
}

#[derive(Clone)]
struct Sugg {
    /// text that replaces the word being typed
    insert: String,
    note: String,
}

const NUMERIC: [(&str, &str); 8] = [
    ("clips>", "number of animations"),
    ("verts<", "vertex count"),
    ("tris<", "triangle count"),
    ("bones>", "bone count (bones>0 = rigged)"),
    ("height>", "metres"),
    ("width<", "metres"),
    ("depth<", "metres"),
    ("mb>", "file size in MB"),
];

/// Browser-style middle-mouse autoscroll: speed follows the pointer's distance from the anchor.
struct AutoScroll {
    anchor: egui::Pos2,
    /// the middle button was held and moved: stop on release (else stop on the next click)
    dragged: bool,
    started: u64,
}

impl App {
    fn new(root: PathBuf, conn: rusqlite::Connection) -> Self {
        let thumbs = index::data_dir(&root).join("thumbs");
        let total: i64 = conn.query_row("SELECT count(*) FROM models", [], |r| r.get(0)).unwrap_or(0);
        Self {
            root,
            thumbs,
            conn,
            query: String::new(),
            last_query: "\u{0}".into(),
            hits: vec![],
            top: vec![],
            selected: None,
            detail: None,
            new_tag: String::new(),
            status: format!("{total} models indexed"),
            tile: 168.0,
            frame_no: 0,
            cache: ThumbCache::new(),
            f3d: find_f3d(),
            scroll_y: 0.0,
            view_h: 0.0,
            content_h: 0.0,
            grid_rect: egui::Rect::NOTHING,
            auto: None,
            all_tags: vec![],
            tags_dirty: true,
            sugg: vec![],
            sugg_idx: 0,
            sugg_closed: None,
            search_focused: false,
        }
    }

    fn refresh(&mut self) {
        if self.query == self.last_query {
            return;
        }
        self.last_query = self.query.clone();
        match db::search(&self.conn, &self.query, 100_000) {
            Ok(h) => {
                self.hits = h;
                let ids: Vec<i64> = self.hits.iter().map(|h| h.id).collect();
                self.top = db::top_tags(&self.conn, &ids, 40).unwrap_or_default();
            }
            Err(e) => self.status = format!("search error: {e}"),
        }
    }

    fn select(&mut self, id: i64) {
        self.selected = Some(id);
        self.detail = db::detail(&self.conn, id).ok().flatten();
    }

    fn abs(&self, rel: &str) -> PathBuf {
        self.root.join(rel.replace('/', "\\"))
    }

    fn tex(&mut self, thumb: &str, small: bool) -> Option<egui::load::SizedTexture> {
        let name = if small { format!("{thumb}.s.jpg") } else { format!("{thumb}.jpg") };
        let path = self.thumbs.join(&name);
        self.cache.get(name, path, self.frame_no)
    }

    /// Suggestions for the word at the end of the query.
    fn suggestions(&mut self) -> Vec<Sugg> {
        if self.tags_dirty {
            self.tags_dirty = false;
            self.all_tags = self
                .conn
                .prepare("SELECT tag, count(*) n FROM tags GROUP BY tag ORDER BY n DESC")
                .and_then(|mut st| st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect())
                .unwrap_or_default();
        }
        let word = if self.query.ends_with(char::is_whitespace) { "" } else { self.query.split_whitespace().last().unwrap_or("") };
        let (neg, w) = match word.strip_prefix('-') {
            Some(r) => ("-", r),
            None => ("", word),
        };
        let w = w.to_lowercase();
        let mut out: Vec<Sugg> = Vec::new();
        if w.starts_with('"') || w.contains(['>', '<', '=']) {
            return out;
        }
        if w.is_empty() {
            // tag groups, then number filters
            let mut groups: Vec<(String, i64)> = Vec::new();
            for (t, _) in &self.all_tags {
                if let Some((k, _)) = t.split_once(':') {
                    match groups.iter_mut().find(|g| g.0 == k) {
                        Some(g) => g.1 += 1,
                        None => groups.push((k.to_string(), 1)),
                    }
                }
            }
            groups.sort_by(|a, b| a.0.cmp(&b.0));
            out.extend(groups.into_iter().map(|(k, n)| Sugg { insert: format!("{neg}{k}:"), note: format!("{n} values") }));
            out.push(Sugg { insert: format!("{neg}tag:"), note: "any tag, exact (tag:foo* = prefix)".into() });
            out.extend(NUMERIC.iter().map(|(k, d)| Sugg { insert: format!("{neg}{k}"), note: d.to_string() }));
            return out;
        }
        let w = w.strip_prefix("tag:").unwrap_or(&w).to_string();
        let mut starts: Vec<&(String, i64)> = Vec::new();
        let mut inner: Vec<&(String, i64)> = Vec::new();
        for t in &self.all_tags {
            let tag = t.0.as_str();
            if tag.starts_with(&w) {
                starts.push(t);
            } else if !w.contains(':') && tag.split(':').nth(1).is_some_and(|v| v.starts_with(&w)) {
                inner.push(t);
            }
        }
        for (t, n) in starts.into_iter().chain(inner).take(14) {
            let insert = if t.contains(':') { format!("{neg}{t}") } else { format!("{neg}tag:{t}") };
            out.push(Sugg { insert, note: format!("{n}") });
        }
        if !w.contains(':') {
            for (k, d) in NUMERIC {
                if k.starts_with(&w) && out.len() < 16 {
                    out.push(Sugg { insert: format!("{neg}{k}"), note: d.to_string() });
                }
            }
        }
        out
    }

    /// Replace the word being typed with a suggestion.
    fn accept(&mut self, sg: &Sugg) {
        if !self.query.ends_with(char::is_whitespace) {
            let cut = self.query.rfind(char::is_whitespace).map_or(0, |i| i + 1);
            self.query.truncate(cut);
        }
        self.query.push_str(&sg.insert);
        // a finished term gets a space; "game:" / "clips>" wait for the value
        if !sg.insert.ends_with([':', '>', '<']) {
            self.query.push(' ');
        }
    }

    fn add_filter(&mut self, term: &str) {
        if !self.query.split_whitespace().any(|t| t == term) {
            if !self.query.trim().is_empty() {
                self.query.push(' ');
            }
            self.query.push_str(term);
        }
    }

    /// Where the grid should scroll to this frame (keys, middle-mouse autoscroll), if anywhere.
    fn scroll_target(&mut self, ctx: &egui::Context, row_h: f32) -> Option<f32> {
        let max = (self.content_h - self.view_h).max(0.0);
        let page = (self.view_h - row_h).max(row_h);
        let typing = ctx.memory(|m| m.focused().is_some());
        let mut delta = 0.0f32;
        let mut jump: Option<f32> = None;
        ctx.input(|i| {
            let ctrl = i.modifiers.ctrl;
            if i.key_pressed(egui::Key::ArrowDown) {
                delta += row_h;
            }
            if i.key_pressed(egui::Key::ArrowUp) {
                delta -= row_h;
            }
            if i.key_pressed(egui::Key::PageDown) {
                delta += page;
            }
            if i.key_pressed(egui::Key::PageUp) {
                delta -= page;
            }
            // Home/End belong to the text box while typing, unless Ctrl is held
            if i.key_pressed(egui::Key::Home) && (!typing || ctrl) {
                jump = Some(0.0);
            }
            if i.key_pressed(egui::Key::End) && (!typing || ctrl) {
                jump = Some(max);
            }
        });

        // middle-mouse autoscroll
        let (pos, mid_down, mid_pressed, mid_released, other_pressed, dt) = ctx.input(|i| {
            (
                i.pointer.hover_pos(),
                i.pointer.button_down(egui::PointerButton::Middle),
                i.pointer.button_pressed(egui::PointerButton::Middle),
                i.pointer.button_released(egui::PointerButton::Middle),
                i.pointer.button_pressed(egui::PointerButton::Primary) || i.pointer.button_pressed(egui::PointerButton::Secondary),
                i.stable_dt.min(0.1),
            )
        });
        let frame = self.frame_no;
        if let Some(a) = &mut self.auto {
            if let Some(p) = pos {
                if mid_down && (p - a.anchor).length() > 12.0 {
                    a.dragged = true;
                }
            }
            if (a.started != frame && (mid_pressed || other_pressed)) || (mid_released && a.dragged) {
                self.auto = None;
            }
        } else if let Some(p) = pos.filter(|p| mid_pressed && self.grid_rect.contains(*p)) {
            self.auto = Some(AutoScroll { anchor: p, dragged: false, started: frame });
        }
        if let Some(a) = &self.auto {
            let dy = pos.map_or(0.0, |p| p.y - a.anchor.y);
            let d = (dy.abs() - 10.0).max(0.0);
            delta += dy.signum() * (d * 6.0 + d * d * 0.04) * dt;
            ctx.set_cursor_icon(if d == 0.0 {
                egui::CursorIcon::AllScroll
            } else if dy > 0.0 {
                egui::CursorIcon::ResizeSouth
            } else {
                egui::CursorIcon::ResizeNorth
            });
            let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("autoscroll")));
            painter.circle(a.anchor, 11.0, egui::Color32::from_black_alpha(160), egui::Stroke::new(1.5, egui::Color32::WHITE));
            painter.circle_filled(a.anchor, 2.5, egui::Color32::WHITE);
            ctx.request_repaint();
        }

        if let Some(j) = jump {
            return Some(j);
        }
        (delta != 0.0).then(|| (self.scroll_y + delta).clamp(0.0, max))
    }

    /// Hand the file to Windows as a copy drag (drop it in Explorer, Resonite, Blender...).
    fn drag_out(&mut self, frame: &eframe::Frame, path: PathBuf, img: Option<PathBuf>) {
        let image = match img.filter(|p| p.is_file()) {
            Some(p) => drag::Image::File(p),
            None => drag::Image::Raw(Vec::new()),
        };
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let opts = drag::Options { mode: drag::DragMode::Copy, ..Default::default() };
        self.status = match drag::start_drag(frame, drag::DragItem::Files(vec![path]), image, |_, _| {}, opts) {
            Ok(()) => format!("dragged {name}"),
            Err(e) => format!("drag failed: {e}"),
        };
    }

    fn act(&mut self, rel: &str, what: Action) {
        let p = self.abs(rel);
        let r: Result<String> = (|| {
            match what {
                Action::Open => {
                    spawn(std::process::Command::new("explorer").arg(&p))?;
                    Ok(format!("opened {rel}"))
                }
                Action::F3d => {
                    let exe = self.f3d.clone().ok_or_else(|| anyhow::anyhow!("F3D not found (winget install f3d-app.f3d)"))?;
                    spawn(std::process::Command::new(exe).arg(&p))?;
                    Ok(format!("opened {rel} in F3D"))
                }
                Action::Reveal => {
                    use std::os::windows::process::CommandExt;
                    spawn(std::process::Command::new("explorer").raw_arg(format!("/select,\"{}\"", p.display())))?;
                    Ok("shown in Explorer".into())
                }
                Action::CopyPath => {
                    clipboard_win::set_clipboard_string(&p.to_string_lossy()).map_err(|e| anyhow::anyhow!("{e}"))?;
                    Ok("path copied".into())
                }
                Action::CopyFile => {
                    copy_file_to_clipboard(&p)?;
                    Ok("file copied - paste it in Explorer or Resonite".into())
                }
            }
        })();
        self.status = r.unwrap_or_else(|e| format!("error: {e}"));
    }
}

#[derive(Clone, Copy)]
enum Action {
    Open,
    F3d,
    Reveal,
    CopyPath,
    CopyFile,
}

/// Start a program without handing it our std handles: the window-mode exe has freed its
/// console, and passing those dead handles makes CreateProcess fail with os error 50.
fn spawn(cmd: &mut std::process::Command) -> std::io::Result<()> {
    use std::process::Stdio;
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map(|_| ())
}

fn cursor_to_end(ctx: &egui::Context, id: egui::Id, text: &str) {
    if let Some(mut st) = egui::text_edit::TextEditState::load(ctx, id) {
        let c = egui::text::CCursor::new(text.chars().count());
        st.cursor.set_char_range(Some(egui::text::CCursorRange::one(c)));
        st.store(ctx, id);
    }
}

fn find_f3d() -> Option<PathBuf> {
    let mut c: Vec<PathBuf> = vec![
        r"C:\Program Files\F3D\bin\f3d.exe".into(),
        r"C:\Program Files (x86)\F3D\bin\f3d.exe".into(),
    ];
    if let Some(la) = std::env::var_os("LOCALAPPDATA") {
        c.push(Path::new(&la).join(r"Programs\F3D\bin\f3d.exe"));
    }
    if let Some(path) = std::env::var_os("PATH") {
        c.extend(std::env::split_paths(&path).map(|d| d.join("f3d.exe")));
    }
    c.into_iter().find(|p| p.is_file())
}

fn copy_file_to_clipboard(p: &Path) -> Result<()> {
    use clipboard_win::{formats, Clipboard, Setter};
    let _clip = Clipboard::new_attempts(10).map_err(|e| anyhow::anyhow!("clipboard: {e}"))?;
    formats::FileList.write_clipboard(&[p.to_string_lossy().to_string()]).map_err(|e| anyhow::anyhow!("clipboard: {e}"))?;
    Ok(())
}

fn chip(ui: &mut egui::Ui, text: &str, source: &str) -> egui::Response {
    let color = match source {
        "user" => egui::Color32::from_rgb(70, 110, 170),
        "item" => egui::Color32::from_rgb(150, 105, 40),
        "auto" => egui::Color32::from_rgb(70, 75, 85),
        "color" => egui::Color32::from_rgb(85, 70, 95),
        "ai" => egui::Color32::from_rgb(40, 105, 95),
        _ => egui::Color32::from_rgb(55, 58, 64),
    };
    ui.add(egui::Button::new(egui::RichText::new(text).size(12.0).color(egui::Color32::WHITE)).fill(color).corner_radius(8.0).small())
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.frame_no += 1;
        let ctx = ui.ctx().clone();
        let mut pending: Option<(String, Action)> = None;
        let mut drag_out: Option<(PathBuf, Option<PathBuf>)> = None;

        egui::Panel::top("search").show(ui, |ui| {
            ui.add_space(6.0);
            // dropdown keys, taken before the text box sees them (Tab would move focus)
            let open = self.search_focused && !self.sugg.is_empty() && self.sugg_closed.as_deref() != Some(&self.query);
            let mut take: Option<Sugg> = None;
            if open {
                ui.input_mut(|i| {
                    let n = self.sugg.len();
                    if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) {
                        self.sugg_idx = (self.sugg_idx + 1) % n;
                    }
                    if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp) {
                        self.sugg_idx = (self.sugg_idx + n - 1) % n;
                    }
                    if i.consume_key(egui::Modifiers::NONE, egui::Key::Tab) || i.consume_key(egui::Modifiers::NONE, egui::Key::Enter) {
                        take = self.sugg.get(self.sugg_idx.min(n - 1)).cloned();
                    }
                    if i.consume_key(egui::Modifiers::NONE, egui::Key::Escape) {
                        self.sugg_closed = Some(self.query.clone());
                    }
                });
            }
            ui.horizontal(|ui| {
                let r = ui.add(
                    egui::TextEdit::singleline(&mut self.query)
                        .hint_text("search: kerfur animated  game:abiotic size:large -cutout  clips>10")
                        .desired_width(ui.available_width() - 330.0),
                );
                if self.frame_no == 2 {
                    r.request_focus();
                }
                if r.changed() {
                    self.sugg_idx = 0;
                }
                if let Some(sg) = take.take() {
                    self.accept(&sg);
                    self.sugg_idx = 0;
                    cursor_to_end(ui.ctx(), r.id, &self.query);
                    r.request_focus();
                }
                self.search_focused = r.has_focus();
                self.sugg = if self.search_focused { self.suggestions() } else { vec![] };
                let open = self.search_focused && !self.sugg.is_empty() && self.sugg_closed.as_deref() != Some(&self.query);
                if open {
                    let mut clicked: Option<Sugg> = None;
                    egui::Area::new(egui::Id::unique("search_sugg"))
                        .order(egui::Order::Foreground)
                        .fixed_pos(r.rect.left_bottom() + egui::vec2(0.0, 2.0))
                        .show(ui.ctx(), |ui| {
                            egui::Frame::popup(ui.style()).show(ui, |ui| {
                                ui.set_min_width(r.rect.width().min(420.0));
                                for (k, sg) in self.sugg.iter().enumerate() {
                                    let sel = k == self.sugg_idx;
                                    let resp = ui
                                        .horizontal(|ui| {
                                            let t = ui.selectable_label(sel, egui::RichText::new(&sg.insert).monospace());
                                            ui.weak(&sg.note);
                                            t
                                        })
                                        .inner;
                                    if resp.clicked() {
                                        clicked = Some(sg.clone());
                                    }
                                }
                                ui.weak("↑↓ choose   Tab/Enter insert   Esc close");
                            });
                        });
                    if let Some(sg) = clicked {
                        self.accept(&sg);
                        self.sugg_idx = 0;
                        cursor_to_end(ui.ctx(), r.id, &self.query);
                        r.request_focus();
                    }
                }
                if ui.button("✖").on_hover_text("clear").clicked() {
                    self.query.clear();
                }
                ui.label("ⓘ").on_hover_text(HELP);
                ui.label(format!("{} results", self.hits.len()));
                ui.add(egui::Slider::new(&mut self.tile, 96.0..=320.0).show_value(false).text("size"));
            });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                let top = self.top.clone();
                for (t, n) in &top {
                    let src = if t.starts_with("color:") {
                        "color"
                    } else if ["ai:", "material:", "form:"].iter().any(|p| t.starts_with(p)) {
                        "ai"
                    } else {
                        "auto"
                    };
                    let r = chip(ui, &format!("{t} {n}"), src).on_hover_text("click: filter, right-click: exclude");
                    if r.clicked() {
                        self.add_filter(t);
                    }
                    if r.secondary_clicked() {
                        self.add_filter(&format!("-{t}"));
                    }
                }
            });
            ui.add_space(4.0);
        });
        self.refresh();

        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(&self.status);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.weak(self.root.display().to_string());
                });
            });
        });

        egui::Panel::right("detail").resizable(true).default_size(380.0).min_size(280.0).show(ui, |ui| {
            let Some(d) = self.detail.take() else {
                ui.weak("Select a model.");
                return;
            };
            let id = self.selected.unwrap_or_default();
            egui::ScrollArea::vertical().show(ui, |ui| {
                if let Some(t) = &d.thumb {
                    let w = ui.available_width();
                    match self.tex(t, false) {
                        Some(st) => {
                            ui.add(egui::Image::from_texture(st).fit_to_exact_size(egui::vec2(w, w)));
                        }
                        None => {
                            ui.allocate_space(egui::vec2(w, w));
                        }
                    }
                }
                ui.heading(&d.name);
                ui.add(egui::Label::new(egui::RichText::new(&d.rel).weak().size(11.0)).wrap());
                if let Some(e) = &d.error {
                    ui.colored_label(egui::Color32::LIGHT_RED, e);
                }
                ui.add_space(4.0);
                egui::Grid::new("stats").num_columns(2).show(ui, |ui| {
                    ui.weak("size");
                    ui.label(format!("{:.2} × {:.2} × {:.2} m", d.dims[0], d.dims[1], d.dims[2]));
                    ui.end_row();
                    ui.weak("mesh");
                    ui.label(format!("{} verts, {} tris", d.verts, d.tris));
                    ui.end_row();
                    if d.bones > 0 {
                        ui.weak("bones");
                        ui.label(d.bones.to_string());
                        ui.end_row();
                    }
                    ui.weak("file");
                    ui.label(format!("{:.1} MB", d.bytes as f64 / 1048576.0));
                    ui.end_row();
                    if let Some(s) = &d.source {
                        ui.weak("source");
                        ui.add(egui::Label::new(egui::RichText::new(s).size(11.0)).wrap());
                        ui.end_row();
                    }
                });
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    for (label, a) in [("Open", Action::Open), ("F3D", Action::F3d), ("Show in Explorer", Action::Reveal), ("Copy path", Action::CopyPath), ("Copy file", Action::CopyFile)] {
                        if matches!(a, Action::F3d) && self.f3d.is_none() {
                            continue;
                        }
                        if ui.button(label).clicked() {
                            pending = Some((d.rel.clone(), a));
                        }
                    }
                });
                ui.separator();
                ui.label("Tags");
                let mut remove: Option<String> = None;
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                    for (t, s) in &d.tags {
                        let label = if s == "user" { format!("{t}  ✖") } else { t.clone() };
                        let r = chip(ui, &label, s).on_hover_text(format!("source: {s}\nclick: search for it"));
                        if r.clicked() {
                            if s == "user" && r.interact_pointer_pos().is_some_and(|p| p.x > r.rect.right() - 18.0) {
                                remove = Some(t.clone());
                            } else {
                                let term = if t.contains(':') { t.clone() } else { format!("tag:{t}") };
                                self.add_filter(&term);
                            }
                        }
                    }
                });
                ui.horizontal(|ui| {
                    let r = ui.add(egui::TextEdit::singleline(&mut self.new_tag).hint_text("add your own tag").desired_width(180.0));
                    if (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))) || ui.button("Add").clicked() {
                        let tags: Vec<String> = self.new_tag.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
                        for t in tags {
                            if let Err(e) = db::add_user_tag(&self.conn, id, &t) {
                                self.status = format!("error: {e}");
                            }
                        }
                        self.new_tag.clear();
                        self.tags_dirty = true;
                        self.last_query.push('\u{0}'); // re-run search: tag counts changed
                        r.request_focus();
                    }
                });
                if let Some(t) = remove {
                    let _ = db::remove_user_tag(&self.conn, id, &t);
                    self.tags_dirty = true;
                    self.last_query.push('\u{0}');
                }
                if !d.clip_names.is_empty() {
                    ui.separator();
                    egui::CollapsingHeader::new(format!("{} animations", d.clip_names.len())).show(ui, |ui| {
                        for c in &d.clip_names {
                            ui.label(egui::RichText::new(c).size(12.0));
                        }
                    });
                }
            });
            // reload after tag edits, else keep
            if self.last_query.ends_with('\u{0}') {
                self.detail = db::detail(&self.conn, id).ok().flatten();
            } else {
                self.detail = Some(d);
            }
        });
        self.refresh();

        egui::CentralPanel::default().show(ui, |ui| {
            let gap = 8.0;
            let tile = self.tile;
            let label_h = 18.0;
            let cols = ((ui.available_width() + gap) / (tile + gap)).floor().max(1.0) as usize;
            let rows = self.hits.len().div_ceil(cols);
            let mut clicked: Option<(i64, bool)> = None;
            let row_h = tile + label_h + gap;
            let target = self.scroll_target(&ctx, row_h);
            let mut area = egui::ScrollArea::vertical().auto_shrink(false);
            if let Some(y) = target {
                area = area.vertical_scroll_offset(y);
            }
            let out = area.show_rows(ui, row_h, rows, |ui, range| {
                for r in range {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        for c in 0..cols {
                            let Some(h) = self.hits.get(r * cols + c).cloned() else { break };
                            let (rect, resp) = ui.allocate_exact_size(egui::vec2(tile, tile + label_h), egui::Sense::click_and_drag());
                            let img_rect = egui::Rect::from_min_size(rect.min, egui::vec2(tile, tile));
                            let sel = self.selected == Some(h.id);
                            let bg = if sel { egui::Color32::from_rgb(60, 90, 140) } else if resp.hovered() { egui::Color32::from_gray(70) } else { egui::Color32::from_gray(40) };
                            ui.painter().rect_filled(rect.expand(2.0), 4.0, bg);
                            if let Some(t) = &h.thumb {
                                if let Some(st) = self.tex(t, tile <= 200.0) {
                                    egui::Image::from_texture(st).paint_at(ui, img_rect);
                                }
                            } else {
                                ui.painter().text(img_rect.center(), egui::Align2::CENTER_CENTER, "no preview", egui::FontId::proportional(12.0), egui::Color32::GRAY);
                            }
                            let font = egui::FontId::proportional(12.0);
                            let galley = ui.painter().layout(h.name.clone(), font, egui::Color32::LIGHT_GRAY, tile);
                            let clip = egui::Rect::from_min_size(egui::pos2(rect.min.x, rect.min.y + tile + 2.0), egui::vec2(tile, label_h - 2.0));
                            ui.painter().with_clip_rect(clip).galley(clip.min, galley, egui::Color32::LIGHT_GRAY);
                            let resp = resp.on_hover_text(&h.rel);
                            if resp.clicked() {
                                clicked = Some((h.id, false));
                            }
                            if resp.double_clicked() {
                                clicked = Some((h.id, true));
                            }
                            if resp.drag_started_by(egui::PointerButton::Primary) {
                                let small = h.thumb.as_ref().map(|t| self.thumbs.join(format!("{t}.s.jpg")));
                                drag_out = Some((self.abs(&h.rel), small));
                            }
                            resp.context_menu(|ui| {
                                for (label, a) in [("Open", Action::Open), ("Open in F3D", Action::F3d), ("Show in Explorer", Action::Reveal), ("Copy path", Action::CopyPath), ("Copy file", Action::CopyFile)] {
                                    if ui.button(label).clicked() {
                                        pending = Some((h.rel.clone(), a));
                                        ui.close();
                                    }
                                }
                            });
                        }
                    });
                    ui.add_space(gap);
                }
            });
            self.scroll_y = out.state.clamped_offset().y;
            self.view_h = out.inner_rect.height();
            self.content_h = out.content_size.y;
            self.grid_rect = out.inner_rect;
            if let Some((id, open)) = clicked {
                self.select(id);
                if open {
                    let rel = self.hits.iter().find(|h| h.id == id).map(|h| h.rel.clone()).unwrap_or_default();
                    let a = if self.f3d.is_some() { Action::F3d } else { Action::Open };
                    pending = Some((rel, a));
                }
            }
        });

        if let Some((rel, a)) = pending {
            self.act(&rel, a);
        }
        if let Some((path, img)) = drag_out {
            self.drag_out(frame, path, img);
        }
        self.cache.pump(&ctx, self.frame_no);
    }
}

/// Decodes thumbnail JPEGs on worker threads and keeps a bounded set of GPU textures.
struct ThumbCache {
    tex: HashMap<String, (egui::TextureHandle, u64)>,
    pending: HashSet<String>,
    failed: HashSet<String>,
    req: mpsc::Sender<(String, PathBuf)>,
    done: mpsc::Receiver<(String, Option<egui::ColorImage>)>,
}

impl ThumbCache {
    fn new() -> Self {
        let (req, req_rx) = mpsc::channel::<(String, PathBuf)>();
        let (done_tx, done) = mpsc::channel();
        let req_rx = Arc::new(Mutex::new(req_rx));
        for _ in 0..4 {
            let (rx, tx) = (req_rx.clone(), done_tx.clone());
            std::thread::spawn(move || loop {
                let job = rx.lock().unwrap().recv();
                let Ok((key, path)) = job else { return };
                let img = image::open(&path).ok().map(|im| {
                    let im = im.to_rgba8();
                    egui::ColorImage::from_rgba_unmultiplied([im.width() as usize, im.height() as usize], im.as_raw())
                });
                if tx.send((key, img)).is_err() {
                    return;
                }
            });
        }
        Self { tex: HashMap::new(), pending: HashSet::new(), failed: HashSet::new(), req, done }
    }

    fn get(&mut self, key: String, path: PathBuf, frame: u64) -> Option<egui::load::SizedTexture> {
        if let Some((h, f)) = self.tex.get_mut(&key) {
            *f = frame;
            return Some(egui::load::SizedTexture::from_handle(h));
        }
        if !self.pending.contains(&key) && !self.failed.contains(&key) {
            self.pending.insert(key.clone());
            let _ = self.req.send((key, path));
        }
        None
    }

    /// Upload finished decodes, drop textures unused for a while, keep repainting while loading.
    fn pump(&mut self, ctx: &egui::Context, frame: u64) {
        for _ in 0..64 {
            let Ok((key, img)) = self.done.try_recv() else { break };
            self.pending.remove(&key);
            match img {
                Some(img) => {
                    let h = ctx.load_texture(&key, img, egui::TextureOptions::LINEAR);
                    self.tex.insert(key, (h, frame));
                }
                None => {
                    self.failed.insert(key);
                }
            }
        }
        if self.tex.len() > 700 {
            self.tex.retain(|_, (_, f)| frame - *f < 120);
        }
        if !self.pending.is_empty() {
            ctx.request_repaint();
        }
    }
}
