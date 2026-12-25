//! egui browser in the Avipack TUI look: search box, tag chips, thumbnail grid, details panel.
use crate::index::{Event, Library};
use crate::resonite::Sprite;
use crate::theme::{self, Palette};
use crate::{ai, db, index, playall, player, sprites, sprites_ui, textures, touch, widgets};
use std::sync::atomic::{AtomicBool, Ordering};
use anyhow::Result;
use eframe::egui;
use std::collections::{HashMap, HashSet};
use std::sync::{mpsc, Arc, Mutex};
use std::path::{Path, PathBuf};

const HELP: &str = "words: prefix match on name, tags, materials, clip and item names\n\
classifier tags: ai:chair ai:furniture material:metal form:handheld\n\
\"a phrase\"   key:value exact tag (root:models, folder:props, size:large, color:red, tag:mine)\n\
kind:sprite  kind:model   only sprites, only models\n\
-word / -key:value excludes   tag:foo* prefix\n\
numbers: clips>10 verts<5000 tris>1e5 bones>0 height>2 width<1 mb>50";

pub fn run(lib: Library) -> Result<()> {
    let conn = lib.open()?;
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1500.0, 950.0]).with_title("modelshelf"),
        ..Default::default()
    };
    eframe::run_native(
        "modelshelf",
        opts,
        Box::new(move |cc| {
            theme::apply(&cc.egui_ctx);
            let mut app = App::new(lib, conn);
            app.refresh();
            app.reload_roots();
            if !app.roots.is_empty() {
                app.start_job(JobKind::Index); // pick up new and changed files
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

struct App {
    lib: Library,
    thumbs: PathBuf,
    roots: Vec<db::Root>,
    sel_root: Option<i64>,
    confirm_remove: Option<i64>,
    show_folders: bool,
    job: Option<Job>,
    /// another scan was asked for while a job ran
    rescan: bool,
    confirm_ai: bool,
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
    touch: touch::Touch,
    f3d: Option<PathBuf>,
    /// grid scroll state from the last frame
    scroll_y: f32,
    view_h: f32,
    content_h: f32,
    grid_rect: egui::Rect,
    auto: Option<AutoScroll>,
    /// every tag in the index, and kind:model / kind:sprite, with its number of entries (for the search dropdown)
    all_tags: Vec<(String, i64)>,
    tags_dirty: bool,
    sugg: Vec<Sugg>,
    sugg_idx: usize,
    /// query text the dropdown was closed for with Esc
    sugg_closed: Option<String>,
    search_focused: bool,
    /// show every clip name in the details panel
    all_clips: bool,
    manifests: textures::Manifests,
    /// original texture files of the selected model
    textures: Vec<textures::Texture>,
    /// show every texture in the details panel
    all_textures: bool,
    /// show every frame of the selected sprite
    all_frames: bool,
    /// the group the selected sprite was split from
    split_group: Option<String>,
    image_hint: sprites_ui::ImageHint,
    player: player::Player,
    play_all: playall::PlayAll,
    drag_as: sprites_ui::DragAs,
    has_sprites: bool,
    fix_form: sprites_ui::Form,
    saver: sprites_ui::Saver,
}

/// Textures listed per group before "Show all".
const TEXTURES_SHOWN: usize = 6;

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
    fn new(lib: Library, conn: rusqlite::Connection) -> Self {
        let thumbs = lib.thumbs();
        let total: i64 = conn.query_row("SELECT count(*) FROM models", [], |r| r.get(0)).unwrap_or(0);
        let roots = db::roots(&conn).unwrap_or_default();
        let unit = sprites_ui::unit(&roots);
        let play_all = playall::PlayAll::new(&lib);
        let drag_as = sprites_ui::DragAs::new(&lib);
        Self {
            lib,
            thumbs,
            show_folders: roots.is_empty(),
            roots,
            sel_root: None,
            confirm_remove: None,
            job: None,
            rescan: false,
            confirm_ai: false,
            conn,
            query: String::new(),
            last_query: "\u{0}".into(),
            hits: vec![],
            top: vec![],
            selected: None,
            detail: None,
            new_tag: String::new(),
            status: format!("{total} {unit}"),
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
            all_clips: false,
            manifests: Default::default(),
            textures: vec![],
            all_textures: false,
            all_frames: false,
            split_group: None,
            image_hint: Default::default(),
            touch: Default::default(),
            player: player::Player::new(),
            play_all,
            drag_as,
            has_sprites: false,
            fix_form: Default::default(),
            saver: Default::default(),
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
        self.clear_selection();
        let Some(d) = db::detail(&self.conn, id).ok().flatten() else { return };
        self.selected = Some(id);
        if d.kind == db::Kind::Model {
            self.textures = self.manifests.textures(Path::new(&d.path));
        }
        self.split_group = sprites_ui::split_group(&self.conn, &d);
        self.detail = Some(d);
    }

    fn clear_selection(&mut self) {
        self.selected = None;
        self.detail = None;
        self.textures.clear();
        self.split_group = None;
        self.all_clips = false;
        self.all_textures = false;
        self.all_frames = false;
        self.fix_form = Default::default();
    }

    /// Read the selected entry again after the index changed. It may be gone, and its id given to another entry.
    fn reload_selection(&mut self) {
        let new = self.selected.and_then(|id| db::detail(&self.conn, id).ok().flatten());
        match (&self.detail, new) {
            (Some(old), Some(new)) if old.key == new.key => {
                self.split_group = sprites_ui::split_group(&self.conn, &new);
                self.detail = Some(new);
            }
            _ => self.clear_selection(),
        }
    }

    /// Take in stored corrections: the sprite may no longer be the selected one.
    fn pump_saver(&mut self) {
        for s in self.saver.done() {
            let selected = self.detail.as_ref().is_some_and(|d| d.key == s.key);
            match s.result {
                Ok(()) => {
                    self.status = format!("√ frames of {} saved", s.name);
                    self.cache.expire(Some(&index::thumb_name(&s.key)));
                    self.tags_dirty = true;
                    self.last_query.push('\u{0}');
                    self.player.changed();
                    self.play_all.changed();
                    self.drag_as.changed();
                    if selected {
                        self.fix_form = Default::default();
                        self.reload_selection();
                    }
                }
                Err(e) => {
                    self.status = format!("error: frames of {} not saved: {e}", s.name);
                    if selected {
                        self.fix_form.error = Some(e);
                    }
                }
            }
        }
    }

    /// Every file of a grid entry: all frames of an animation, else the one shown.
    fn files_of(&self, h: &db::Hit) -> Vec<String> {
        if h.files > 1 {
            if let Ok(Some(d)) = db::detail(&self.conn, h.id) {
                if d.path == h.path {
                    return d.files.into_iter().map(|f| f.0).collect();
                }
            }
        }
        vec![h.path.clone()]
    }

    /// F3D opens models only.
    fn f3d_for(&self, kind: db::Kind) -> bool {
        self.f3d.is_some() && kind == db::Kind::Model
    }

    fn reload_roots(&mut self) {
        self.roots = db::roots(&self.conn).unwrap_or_default();
        let any = "SELECT EXISTS(SELECT 1 FROM models WHERE kind='sprite')";
        self.has_sprites = self.conn.query_row(any, [], |r| r.get(0)).unwrap_or(false);
    }

    /// Run indexing / AI work on a thread; events come back through a channel.
    fn start_job(&mut self, kind: JobKind) {
        if self.job.is_some() {
            if kind == JobKind::Index {
                self.rescan = true;
            }
            return;
        }
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (lib, c2) = (self.lib.clone(), cancel.clone());
        std::thread::spawn(move || {
            let sink = |e: Event| {
                let _ = tx.send(JobMsg::Ev(e));
            };
            let r = match kind {
                JobKind::Index => index::run(&lib, &index::Opts::default(), &sink, &c2),
                JobKind::SetupAi => ai::setup(&lib, &sink, &c2).and_then(|s| ai::classify(&lib, &sink, &c2).map(|_| s)),
                JobKind::Classify => ai::classify(&lib, &sink, &c2).map(|_| "√ AI tags updated".to_string()),
            };
            let _ = tx.send(JobMsg::Finished(r.map_err(|e| format!("{e:#}"))));
        });
        let label = match kind {
            JobKind::Index => "Looking for new files",
            JobKind::SetupAi => "AI setup",
            JobKind::Classify => "AI tags",
        };
        self.job = Some(Job { rx, cancel, label: label.into(), done: 0, total: 0, line: String::new(), changed: false });
    }

    /// Take in the job's events: progress, refreshes, the final result.
    fn pump_job(&mut self, ctx: &egui::Context) {
        let Some(job) = &mut self.job else { return };
        let mut changed = false;
        let mut finished: Option<Result<String, String>> = None;
        while let Ok(m) = job.rx.try_recv() {
            match m {
                JobMsg::Ev(Event::Status(s)) => job.line = s,
                JobMsg::Ev(Event::Progress { label, done, total }) => {
                    job.label = label;
                    job.done = done;
                    job.total = total;
                }
                JobMsg::Ev(Event::Changed) => changed = true,
                JobMsg::Finished(r) => finished = Some(r),
            }
        }
        job.changed |= changed;
        let any_changed = job.changed;
        if changed {
            self.tags_dirty = true;
            self.last_query.push('\u{0}');
            self.reload_roots();
            self.reload_selection();
            self.play_all.changed();
            self.drag_as.changed();
        }
        if let Some(r) = finished {
            let done = r.as_ref().is_ok_and(|s| s.starts_with('√'));
            self.status = match r {
                Ok(s) => s,
                Err(e) => format!("error: {e}"),
            };
            self.job = None;
            self.tags_dirty = true;
            self.last_query.push('\u{0}');
            self.reload_roots();
            self.reload_selection();
            // a thumbnail may have been missing only while the job replaced it
            self.cache.failed.clear();
            if any_changed {
                self.cache.expire(None);
                self.player.changed();
            }
            if std::mem::take(&mut self.rescan) {
                self.start_job(JobKind::Index);
            } else if done {
                self.image_hint.check(&self.roots, ctx);
            }
        } else {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }

    fn add_folder(&mut self, dir: &Path) {
        match index::norm_dir(dir) {
            Ok(path) => match db::add_root(&self.conn, &path, false, db::Kinds::Models) {
                Ok(true) => {
                    self.status = format!("√ added {path}");
                    self.reload_roots();
                    self.sel_root = self.roots.iter().find(|r| r.path == path).map(|r| r.id);
                    if let Some(id) = self.sel_root {
                        self.image_hint.added(id);
                    }
                    self.start_job(JobKind::Index);
                }
                Ok(false) => self.status = format!("{path} is already in the list"),
                Err(e) => self.status = format!("error: {e}"),
            },
            Err(e) => self.status = format!("error: {e}"),
        }
    }

    fn remove_folder(&mut self, id: i64) {
        match db::remove_root(&self.conn, id) {
            Ok(thumbs) => {
                index::delete_thumbs(&self.lib, &thumbs);
                self.status = "√ folder removed from modelshelf (its files are untouched)".into();
            }
            Err(e) => self.status = format!("error: {e}"),
        }
        self.sel_root = None;
        self.clear_selection();
        self.tags_dirty = true;
        self.last_query.push('\u{0}');
        self.reload_roots();
    }

    fn pick_folder(&mut self) {
        if let Some(d) = rfd::FileDialog::new().set_title("Add a folder with 3D models or sprites").pick_folder() {
            self.add_folder(&d);
        }
    }

    /// Left panel: the folders, the AI tagger, the library location.
    fn folders_panel(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let busy = self.job.is_some();
        touch::scroll_area(ui.ctx()).show(ui, |ui| {
            widgets::section(ui, "Folders", Some("Folders with 3D models (.glb, .gltf, .vrm, .fbx, .obj, .stl, .ply) or 2D sprites (.png, .gif, .apng). A new folder is searched for models; select it to choose sprites or both. Folders are checked for new and changed files when modelshelf starts and when you add one. You can also drop a folder on the window."), |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let w = ui.available_width();
                let roots = self.roots.clone();
                for r in &roots {
                    let name = Path::new(&r.path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| r.path.clone());
                    let sel = self.sel_root == Some(r.id);
                    if widgets::menu_row(ui, sel, &name, &r.models.to_string(), w).on_hover_text(&r.path).clicked() {
                        self.sel_root = if sel { None } else { Some(r.id) };
                        self.confirm_remove = None;
                    }
                    if sel {
                        ui.add_space(4.0);
                        ui.spacing_mut().item_spacing.y = theme::SPACE_Y;
                        ui.add(egui::Label::new(egui::RichText::new(&r.path).color(p.muted)).wrap());
                        let tip = "Turn on for Unreal and other game exports whose thumbnails show the model from behind. The folder is rendered again.";
                        ui.horizontal_wrapped(|ui| {
                            if let Some(k) = sprites_ui::kind_chips(ui, r.kinds) {
                                match db::set_root_kinds(&self.conn, r.id, k) {
                                    Ok(()) => self.start_job(JobKind::Index),
                                    Err(e) => self.status = format!("error: {e}"),
                                }
                                self.reload_roots();
                            }
                            if r.kinds.models() && widgets::chip(ui, r.flip, false, "faces -Z (Unreal)", "").on_hover_text(tip).clicked() {
                                let _ = db::set_root_flip(&self.conn, r.id, !r.flip);
                                self.reload_roots();
                                self.start_job(JobKind::Index);
                            }
                        });
                        self.image_hint.show(ui, r);
                        ui.horizontal_wrapped(|ui| {
                            let tag = format!("root:{}", name.to_lowercase());
                            if widgets::button(ui, "Show").on_hover_text(format!("Search {tag}")).clicked() {
                                self.query = tag;
                            }
                            if widgets::button(ui, "Open").on_hover_text("Open the folder in Explorer").clicked() {
                                let _ = spawn(std::process::Command::new("explorer").arg(&r.path));
                            }
                            if self.confirm_remove == Some(r.id) {
                                if widgets::primary(ui, "Remove").on_hover_text("Takes it out of modelshelf. The files stay where they are.").clicked() {
                                    self.remove_folder(r.id);
                                }
                                if widgets::ghost(ui, "Keep").clicked() {
                                    self.confirm_remove = None;
                                }
                            } else if ui.add_enabled_ui(!busy, |ui| widgets::ghost(ui, "Remove…")).inner.on_disabled_hover_text("Wait for the current job to finish").clicked() {
                                self.confirm_remove = Some(r.id);
                            }
                        });
                        ui.add_space(6.0);
                        ui.spacing_mut().item_spacing.y = 0.0;
                    }
                }
                ui.spacing_mut().item_spacing.y = theme::SPACE_Y;
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    if widgets::link(ui, "+ Add folder…").clicked() {
                        self.pick_folder();
                    }
                    if !self.roots.is_empty() && ui.add_enabled_ui(!busy, |ui| widgets::button(ui, "Check again")).inner.on_hover_text("Look for new and changed files in every folder").clicked() {
                        self.start_job(JobKind::Index);
                    }
                });
            });
            widgets::section(ui, "AI tags", Some("An image model looks at every thumbnail and adds tags like ai:chair, material:wood and form:handheld. It runs on your PC."), |ui| {
                if ai::installed(&self.lib) {
                    ui.label(egui::RichText::new("√ set up").color(p.success));
                    ui.horizontal_wrapped(|ui| {
                        if ui.add_enabled_ui(!busy, |ui| widgets::button(ui, "Tag again")).inner.on_hover_text("Run after editing the word list").clicked() {
                            self.start_job(JobKind::Classify);
                        }
                        if widgets::ghost(ui, "Edit word list").on_hover_text("One label per line. Run Tag again afterwards.").clicked() {
                            let v = ai::vocab(&self.lib);
                            if !v.is_file() {
                                let _ = ai::classify_prepare(&self.lib);
                            }
                            let _ = spawn(std::process::Command::new("notepad").arg(&v));
                        }
                    });
                } else {
                    ui.label(egui::RichText::new("Not set up").color(p.muted));
                    if ui.add_enabled_ui(!busy, |ui| widgets::button(ui, "Set up AI tags…")).inner.clicked() {
                        self.confirm_ai = true;
                    }
                }
            });
            widgets::section(ui, "Library", Some("Where modelshelf keeps its index, thumbnails and AI tagger. Set MODELSHELF_HOME to move it."), |ui| {
                ui.add(egui::Label::new(egui::RichText::new(self.lib.dir.display().to_string()).color(p.muted)).wrap());
                if widgets::ghost(ui, "Open").clicked() {
                    let _ = spawn(std::process::Command::new("explorer").arg(&self.lib.dir));
                }
            });
        });
    }

    fn tex(&mut self, thumb: &str, small: bool) -> Option<egui::load::SizedTexture> {
        let name = if small { format!("{thumb}.s.jpg") } else { format!("{thumb}.jpg") };
        let path = self.thumbs.join(&name);
        self.cache.get(name, path, Load::Thumb, self.frame_no)
    }

    /// "Textures" in the details panel: the original files, grouped by how they belong to the model.
    fn textures_section(&mut self, ui: &mut egui::Ui, p: &Palette, pending: &mut Option<(Vec<String>, Action)>, drag_out: &mut Option<Drag>) {
        let list = self.textures.clone();
        if list.is_empty() {
            return;
        }
        let tip = "The original image files, also the ones that aren't embedded in the model. Drag any of them out, double-click to open, or right-click for more.";
        widgets::section(ui, &format!("Textures · {}", list.len()), Some(tip), |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            let mut hidden = false;
            for (k, (_, title, about)) in textures::ROLES.iter().enumerate() {
                let group: Vec<_> = list.iter().filter(|t| t.role == k).collect();
                if group.is_empty() {
                    continue;
                }
                ui.add_space(2.0);
                ui.label(egui::RichText::new(format!("{title} · {}", group.len())).color(p.muted)).on_hover_text(*about);
                hidden |= group.len() > TEXTURES_SHOWN;
                let shown = if self.all_textures { group.len() } else { TEXTURES_SHOWN };
                for t in group.into_iter().take(shown) {
                    let path = t.path.to_string_lossy().to_string();
                    let name = t.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                    let pic = self.cache.get(path.clone(), t.path.clone(), Load::Texture(256), self.frame_no);
                    let r = widgets::image_row(ui, pic, &name, &t.note).on_hover_ui(|ui| {
                        if let Some(pic) = pic {
                            ui.add(egui::Image::from_texture(pic));
                        }
                        ui.label(&path);
                        if !t.note.is_empty() {
                            ui.label(egui::RichText::new(&t.note).color(p.muted));
                        }
                    });
                    if r.drag_started_by(egui::PointerButton::Primary) {
                        *drag_out = Some((vec![t.path.clone()], None));
                    }
                    if r.double_clicked() {
                        *pending = Some((vec![path.clone()], Action::Open));
                    }
                    r.context_menu(|ui| {
                        if let Some(a) = file_menu(ui, false, 1) {
                            *pending = Some((vec![path.clone()], a));
                        }
                    });
                }
            }
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if widgets::button(ui, "Copy all files").on_hover_text("Then paste them in a folder").clicked() {
                    let files: Vec<String> = list.iter().map(|t| t.path.to_string_lossy().to_string()).collect();
                    self.status = match copy_files_to_clipboard(&files) {
                        Ok(()) => format!("√ {} textures copied - paste them in a folder", files.len()),
                        Err(e) => format!("error: {e}"),
                    };
                }
                if hidden {
                    let label = if self.all_textures { "Show fewer" } else { "Show all" };
                    if widgets::ghost(ui, label).clicked() {
                        self.all_textures = !self.all_textures;
                    }
                }
            });
        });
    }

    /// Suggestions for the word at the end of the query.
    fn suggestions(&mut self) -> Vec<Sugg> {
        if self.tags_dirty {
            self.tags_dirty = false;
            self.all_tags = self
                .conn
                .prepare(
                    "SELECT tag, count(*) n FROM tags GROUP BY tag
                     UNION ALL SELECT 'kind:' || kind, count(*) FROM models GROUP BY kind ORDER BY n DESC",
                )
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
        // a finished term gets a space; "root:" / "clips>" wait for the value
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
            let p = Palette::of(ctx);
            let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("autoscroll")));
            let c = a.anchor;
            painter.rect(egui::Rect::from_center_size(c, egui::vec2(18.0, 22.0)), 0.0, p.bg, egui::Stroke::new(1.0, p.accent), egui::StrokeKind::Inside);
            for dir in [-1.0f32, 1.0] {
                let tip = c + egui::vec2(0.0, 7.0 * dir);
                let base = c + egui::vec2(0.0, 2.0 * dir);
                painter.add(egui::Shape::convex_polygon(
                    vec![tip, base + egui::vec2(4.0, 0.0), base + egui::vec2(-4.0, 0.0)],
                    p.accent,
                    egui::Stroke::NONE,
                ));
            }
            ctx.request_repaint();
        }

        if let Some(j) = jump {
            return Some(j);
        }
        (delta != 0.0).then(|| (self.scroll_y + delta).clamp(0.0, max))
    }

    /// Hand files to Windows as a copy drag (drop them in Explorer, Resonite, Blender...).
    fn drag_out(&mut self, frame: &eframe::Frame, mut files: Vec<PathBuf>, img: Option<PathBuf>) {
        // the drag crate panics on a file that is gone
        files.retain(|f| f.is_file());
        if files.is_empty() {
            self.status = "error: the file is gone. Click Check again under Folders".into();
            return;
        }
        let image = match img.filter(|p| p.is_file()) {
            Some(p) => drag::Image::File(p),
            None => drag::Image::Raw(Vec::new()),
        };
        let name = match &files[..] {
            [one] => one.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
            many => format!("{} files", many.len()),
        };
        let opts = drag::Options { mode: drag::DragMode::Copy, ..Default::default() };
        self.status = match drag::start_drag(frame, drag::DragItem::Files(files), image, |_, _| {}, opts) {
            Ok(()) => format!("√ dragged {name}"),
            Err(e) => format!("drag failed: {e}"),
        };
    }

    /// Hand a sprite to Windows as a Resonite package.
    fn drag_package(&mut self, ctx: &egui::Context, frame: &eframe::Frame, s: Sprite, img: Option<PathBuf>) {
        match self.drag_as.take(ctx, s) {
            Ok(_) if !button_down() => self.status = "ready for Resonite, drag again".into(),
            Ok((path, note)) => {
                self.drag_out(frame, vec![path], img);
                if let (Some(n), true) = (note, self.status.starts_with('√')) {
                    self.status += &format!(" ({n})");
                }
            }
            Err(e) => self.status = e,
        }
    }

    /// Copying takes all files, the other actions the first.
    fn act(&mut self, files: &[String], what: Action) {
        let Some(p) = files.first().map(PathBuf::from) else { return };
        let rel = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let r: Result<String> = (|| {
            match what {
                Action::Open => {
                    spawn(std::process::Command::new("explorer").arg(&p))?;
                    Ok(format!("√ opened {rel}"))
                }
                Action::F3d => {
                    let exe = self.f3d.clone().ok_or_else(|| anyhow::anyhow!("F3D not found (winget install f3d-app.f3d)"))?;
                    spawn(std::process::Command::new(exe).arg(&p))?;
                    Ok(format!("√ opened {rel} in F3D"))
                }
                Action::Reveal => {
                    use std::os::windows::process::CommandExt;
                    spawn(std::process::Command::new("explorer").raw_arg(format!("/select,\"{}\"", p.display())))?;
                    Ok("√ shown in Explorer".into())
                }
                Action::CopyPath => {
                    clipboard_win::set_clipboard_string(&p.to_string_lossy()).map_err(|e| anyhow::anyhow!("{e}"))?;
                    Ok("√ path copied".into())
                }
                Action::CopyFile => {
                    copy_files_to_clipboard(files)?;
                    Ok(match files.len() {
                        1 => "√ file copied - paste it in Explorer or Resonite".into(),
                        n => format!("√ {n} files copied - paste them in a folder"),
                    })
                }
            }
        })();
        self.status = r.unwrap_or_else(|e| format!("error: {e}"));
    }
}

#[derive(Clone, Copy, PartialEq)]
enum JobKind {
    Index,
    SetupAi,
    Classify,
}

enum JobMsg {
    Ev(Event),
    Finished(Result<String, String>),
}

struct Job {
    rx: mpsc::Receiver<JobMsg>,
    cancel: Arc<AtomicBool>,
    label: String,
    done: usize,
    total: usize,
    line: String,
    /// entries were added, changed or removed
    changed: bool,
}

/// Files to drag out of the window, and the picture shown while dragging.
type Drag = (Vec<PathBuf>, Option<PathBuf>);

#[derive(Clone, Copy)]
pub enum Action {
    Open,
    F3d,
    Reveal,
    CopyPath,
    CopyFile,
}

/// The rows of a right-click menu for a model, sprite or file. `files`: how many Copy takes.
pub fn file_menu(ui: &mut egui::Ui, f3d: bool, files: usize) -> Option<Action> {
    ui.spacing_mut().item_spacing.y = 0.0;
    let mut chosen = None;
    for (label, a) in [
        ("Open", Action::Open),
        ("Open in F3D", Action::F3d),
        ("Show in Explorer", Action::Reveal),
        ("Copy path", Action::CopyPath),
        (copy_label(files), Action::CopyFile),
    ] {
        if matches!(a, Action::F3d) && !f3d {
            continue;
        }
        if widgets::menu_row(ui, false, label, "", 170.0).clicked() {
            chosen = Some(a);
            ui.close();
        }
    }
    chosen
}

fn copy_label(files: usize) -> &'static str {
    if files > 1 { "Copy all frames" } else { "Copy file" }
}

/// Start a program without handing it our std handles: the window-mode exe has freed its
/// console, and passing those dead handles makes CreateProcess fail with os error 50.
fn spawn(cmd: &mut std::process::Command) -> std::io::Result<()> {
    use std::process::Stdio;
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map(|_| ())
}

pub fn fmt_size(b: i64) -> String {
    if b >= 1 << 20 {
        format!("{:.1} MB", b as f64 / 1048576.0)
    } else {
        format!("{} KB", (b + 1023) / 1024)
    }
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

/// Whether a mouse button is held right now. egui only knows it as of the start of the repaint.
fn button_down() -> bool {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetAsyncKeyState(key: i32) -> i16;
    }
    // left or right: they may be swapped
    unsafe { GetAsyncKeyState(1) < 0 || GetAsyncKeyState(2) < 0 }
}

fn copy_files_to_clipboard(files: &[String]) -> Result<()> {
    use clipboard_win::{formats, Clipboard, Setter};
    let _clip = Clipboard::new_attempts(10).map_err(|e| anyhow::anyhow!("clipboard: {e}"))?;
    formats::FileList.write_clipboard(files).map_err(|e| anyhow::anyhow!("clipboard: {e}"))?;
    Ok(())
}

/// What a tag's source means, in words (hover text on tags).
fn source_word(s: &str) -> &'static str {
    match s {
        "user" => "your tag",
        "ai" => "guessed by the image classifier",
        "color" => "main colour of the thumbnail",
        "item" => "game item name",
        "path" => "from the folder path",
        "name" => "from the file name",
        _ => "from the file itself",
    }
}

impl App {
    /// Add a filter term, or take it out again if it is already there (also drops its opposite).
    fn toggle_filter(&mut self, term: &str) {
        let opposite = term.strip_prefix('-').map(String::from).unwrap_or_else(|| format!("-{term}"));
        let had = self.query.split_whitespace().any(|t| t == term);
        let kept: Vec<&str> = self.query.split_whitespace().filter(|t| *t != term && *t != opposite).collect();
        self.query = kept.join(" ");
        if !had {
            self.add_filter(term);
        }
    }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        self.touch.filter(ctx, raw);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.frame_no += 1;
        let ctx = ui.ctx().clone();
        let p = Palette::of(&ctx);
        if self.touch.waiting() {
            ctx.request_repaint();
        }
        let mut pending: Option<(Vec<String>, Action)> = None;
        let mut drag_out: Option<Drag> = None;
        let mut drag_package: Option<(Sprite, Option<PathBuf>)> = None;
        let pad = |x: i8, y: i8| egui::Frame::NONE.fill(p.bg).inner_margin(egui::Margin::symmetric(x, y));

        egui::Panel::top("search").frame(pad(12, 8)).show(ui, |ui| {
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
                ui.label(egui::RichText::new("modelshelf").font(theme::heading()).color(p.text).strong());
                let fl = if self.show_folders { "Hide folders" } else { "Folders" };
                if widgets::ghost(ui, fl).on_hover_text("Folders, AI tags and where the library is").clicked() {
                    self.show_folders = !self.show_folders;
                }
                ui.add_space(8.0);
                let w = (ui.available_width() - if self.has_sprites { 620.0 } else { 290.0 }).max(200.0);
                let r = widgets::field(ui, &mut self.query, "search  chair wood  ai:furniture -cutout  tris<5000", w);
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
                    let menu_w = r.rect.width().min(460.0);
                    egui::Area::new(egui::Id::unique("search_sugg"))
                        .order(egui::Order::Foreground)
                        .fixed_pos(r.rect.left_bottom() + egui::vec2(0.0, 2.0))
                        .show(ui.ctx(), |ui| {
                            widgets::menu_frame(ui).show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 0.0;
                                for (k, sg) in self.sugg.iter().enumerate() {
                                    if widgets::menu_row(ui, k == self.sugg_idx, &sg.insert, &sg.note, menu_w).clicked() {
                                        clicked = Some(sg.clone());
                                    }
                                }
                                ui.add_space(4.0);
                                ui.label(egui::RichText::new("↑↓ choose · Tab insert · Esc close").color(p.muted));
                            });
                        });
                    if let Some(sg) = clicked {
                        self.accept(&sg);
                        self.sugg_idx = 0;
                        cursor_to_end(ui.ctx(), r.id, &self.query);
                        r.request_focus();
                    }
                }
                if !self.query.is_empty() && widgets::close_button(ui).on_hover_text("Clear the search").clicked() {
                    self.query.clear();
                }
                widgets::tip(ui, HELP);
                ui.label(egui::RichText::new(format!("{} {}", self.hits.len(), sprites_ui::unit(&self.roots))).color(p.muted));
                widgets::slider(ui, &mut self.tile, 96.0..=320.0, "size", 120.0).on_hover_text("Thumbnail size");
                if self.has_sprites {
                    let tip = "Play every animated sprite in view, not only the one under the pointer. It uses more memory and processor time: turn it off if the window gets slow.";
                    if widgets::chip(ui, self.play_all.on(), false, "play all", "").on_hover_text(tip).clicked() {
                        if let Err(e) = self.play_all.set(!self.play_all.on()) {
                            self.status = format!("error: {e}");
                        }
                    }
                    if let Err(e) = self.drag_as.choice(ui) {
                        self.status = format!("error: {e}");
                    }
                }
            });
            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(14.0, 0.0);
                let top = self.top.clone();
                for (t, n) in &top {
                    let on = self.query.split_whitespace().any(|q| q == t);
                    let ex = self.query.split_whitespace().any(|q| q.strip_prefix('-') == Some(t.as_str()));
                    let r = widgets::chip(ui, on, ex, t, &n.to_string()).on_hover_text("Click: show only these. Right-click: hide these. Click again to undo.");
                    if r.clicked() {
                        let term = if ex { format!("-{t}") } else { t.clone() };
                        self.toggle_filter(&term);
                    }
                    if r.secondary_clicked() {
                        self.toggle_filter(&format!("-{t}"));
                    }
                }
            });
        });
        self.refresh();

        if self.job.is_some() {
            egui::Panel::bottom("job").frame(pad(12, 4)).show(ui, |ui| {
                let job = self.job.as_ref().unwrap();
                let (label, done, total, line) = (job.label.clone(), job.done, job.total, job.line.clone());
                let mut cancel = false;
                ui.horizontal(|ui| {
                    let w = (ui.available_width() - 90.0).max(100.0);
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, theme::ROW), egui::Sense::hover());
                    let t = if total > 0 { done as f32 / total as f32 } else { 0.0 };
                    let fill = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width() * t, rect.height()));
                    ui.painter().rect_filled(rect, 0.0, p.field);
                    ui.painter().rect_filled(fill, 0.0, p.accent);
                    let text = if total > 0 { format!("{label}  {done}/{total}") } else { label.clone() };
                    let draw = |pt: &egui::Painter, c: egui::Color32| {
                        pt.text(egui::pos2(rect.left() + 6.0, rect.center().y), egui::Align2::LEFT_CENTER, &text, theme::body(), c);
                    };
                    draw(ui.painter(), p.text);
                    draw(&ui.painter().with_clip_rect(fill), p.on_accent);
                    if widgets::button(ui, "Cancel").clicked() {
                        cancel = true;
                    }
                });
                if !line.is_empty() {
                    ui.add(egui::Label::new(egui::RichText::new(line).color(p.muted)).truncate());
                }
                if cancel {
                    if let Some(j) = &self.job {
                        j.cancel.store(true, Ordering::Relaxed);
                        self.status = "Cancelling…".into();
                    }
                }
            });
        }

        egui::Panel::bottom("status").frame(pad(12, 3)).show(ui, |ui| {
            ui.horizontal(|ui| {
                let col = if self.status.starts_with('√') {
                    p.success
                } else if self.status.starts_with("error") || self.status.contains("failed") {
                    p.error
                } else {
                    p.muted
                };
                ui.label(egui::RichText::new(&self.status).color(col));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let total: i64 = self.roots.iter().map(|r| r.models).sum();
                    ui.label(egui::RichText::new(format!("{} folders · {total} {}", self.roots.len(), sprites_ui::unit(&self.roots))).color(p.muted));
                });
            });
        });

        if self.show_folders {
            egui::Panel::left("folders").resizable(true).default_size(270.0).min_size(220.0).frame(pad(12, 12)).show(ui, |ui| {
                self.folders_panel(ui, &p);
            });
        }

        egui::Panel::right("detail").resizable(true).default_size(380.0).min_size(300.0).frame(pad(12, 12)).show(ui, |ui| {
            let Some(d) = self.detail.take() else {
                ui.label(egui::RichText::new("Select a model or sprite to see it here.").color(p.muted));
                return;
            };
            let id = self.selected.unwrap_or_default();
            let sprite = d.kind == db::Kind::Sprite;
            touch::scroll_area(ui.ctx()).show(ui, |ui| {
                if sprite && d.thumb.is_some() {
                    sprites_ui::preview(ui, &mut self.cache, &self.thumbs, &d, &mut self.player, &mut self.fix_form, self.frame_no);
                    if !self.fix_form.shows_sheet(&d) {
                        sprites_ui::controls(ui, &mut self.player);
                    }
                } else if let Some(t) = &d.thumb {
                    let w = ui.available_width();
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, w), egui::Sense::hover());
                    if let Some(st) = self.tex(t, false) {
                        egui::Image::from_texture(st).paint_at(ui, rect);
                    }
                    ui.painter().rect_stroke(rect, 0.0, egui::Stroke::new(1.0, p.line), egui::StrokeKind::Inside);
                }
                ui.add_space(4.0);
                ui.label(egui::RichText::new(&d.name).font(theme::heading()).color(p.text).strong());
                ui.add(egui::Label::new(egui::RichText::new(&d.path).color(p.muted)).wrap());
                if let Some(e) = &d.error {
                    ui.add(egui::Label::new(egui::RichText::new(format!("Can't read this file: {e}")).color(p.error)).wrap());
                }
                if sprite {
                    sprites_ui::incomplete_note(ui, &d);
                    self.fix_form.notes(ui, &d);
                }
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    let f3d = self.f3d_for(d.kind);
                    // Copy takes all frames of an animation, but only the shown file of a model
                    let files: Vec<String> = if sprite { d.files.iter().map(|f| f.0.clone()).collect() } else { vec![d.path.clone()] };
                    let main = if f3d { ("Open in F3D", Action::F3d) } else { ("Open", Action::Open) };
                    if widgets::primary(ui, main.0).on_hover_text("Double-clicking a thumbnail does the same").clicked() {
                        pending = Some((files.clone(), main.1));
                    }
                    let mut acts = vec![("Show in Explorer", Action::Reveal), ("Copy path", Action::CopyPath), (copy_label(files.len()), Action::CopyFile)];
                    if f3d {
                        acts.insert(0, ("Open", Action::Open));
                    }
                    for (label, a) in acts {
                        if widgets::button(ui, label).clicked() {
                            pending = Some((files.clone(), a));
                        }
                    }
                    if sprite {
                        match sprites_ui::group_button(ui, &self.conn, &d, self.split_group.as_deref()) {
                            Some(Ok(())) => self.start_job(JobKind::Index),
                            Some(Err(e)) => self.status = format!("error: {e}"),
                            None => {}
                        }
                        self.fix_form.button(ui, &d, self.saver.saving(&d.key));
                    }
                });
                ui.add_space(theme::SECTION);
                if sprite {
                    if let Some(fix) = self.fix_form.show(ui, &d, self.saver.saving(&d.key)) {
                        self.saver.start(&ctx, &self.lib, &d, fix);
                    }
                    let clip = self.player.selected().and_then(|m| m.clip());
                    let pic = d.thumb.as_ref().and_then(|t| sprites_ui::thumb(ui, &mut self.cache, &self.thumbs, t, widgets::PREVIEW, self.frame_no));
                    if self.drag_as.row(ui, pic, &d, clip) {
                        let img = d.thumb.as_ref().map(|t| self.thumbs.join(format!("{t}.png")));
                        drag_package = Some((Sprite::of(&d, clip), img));
                    }
                    sprites_ui::facts(ui, &d, clip);
                    match sprites_ui::frames(ui, &mut self.cache, &self.thumbs, &d, &mut self.all_frames, self.frame_no) {
                        Some(sprites_ui::FrameEvent::Act(path, a)) => pending = Some((vec![path], a)),
                        Some(sprites_ui::FrameEvent::Drag(path, img)) => drag_out = Some((vec![path], img)),
                        None => {}
                    }
                } else {
                    let files_tip = "Every file of this model: same name, different format. The one marked shown is the richest (animations, skeleton, textures). Drag any of them out, or right-click for more.";
                    widgets::section(ui, "Files", Some(files_tip), |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        let w = ui.available_width();
                        let small = d.thumb.as_ref().map(|t| self.thumbs.join(format!("{t}.s.jpg")));
                        let mut files = d.files.clone();
                        if files.is_empty() {
                            files.push((d.path.clone(), d.bytes));
                        }
                        for (fp, bytes) in &files {
                            let ext = Path::new(fp).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
                            let shown = fp == &d.path;
                            let note = format!("{}{}", fmt_size(*bytes), if shown { " · shown" } else { "" });
                            let r = widgets::list_row(ui, false, &format!(".{ext}"), &note, w, touch::drag_out(ui.ctx()))
                                .on_hover_text(format!("{fp}\nDrag it out, or right-click for more"));
                            if r.drag_started_by(egui::PointerButton::Primary) {
                                drag_out = Some((vec![PathBuf::from(fp)], small.clone()));
                            }
                            if r.double_clicked() {
                                pending = Some((vec![fp.clone()], Action::Open));
                            }
                            r.context_menu(|ui| {
                                if let Some(a) = file_menu(ui, self.f3d.is_some(), 1) {
                                    pending = Some((vec![fp.clone()], a));
                                }
                            });
                        }
                    });
                    self.textures_section(ui, &p, &mut pending, &mut drag_out);
                    widgets::section(ui, "Model", None, |ui| {
                        egui::Grid::new("stats").num_columns(2).spacing(egui::vec2(12.0, 5.0)).show(ui, |ui| {
                            let row = |ui: &mut egui::Ui, k: &str, v: String| {
                                ui.label(egui::RichText::new(k).color(p.muted));
                                ui.add(egui::Label::new(egui::RichText::new(v).color(p.text)).wrap());
                                ui.end_row();
                            };
                            row(ui, "size", format!("{:.2} × {:.2} × {:.2} m", d.dims[0], d.dims[1], d.dims[2]));
                            row(ui, "mesh", format!("{} verts · {} tris", d.verts, d.tris));
                            if d.bones > 0 {
                                row(ui, "bones", d.bones.to_string());
                            }
                            row(ui, "file", format!(".{} · {}", d.format, fmt_size(d.bytes)));
                            if let Some(s) = &d.source {
                                row(ui, "source", s.clone());
                            }
                        });
                    });
                }
                let mut remove: Option<String> = None;
                widgets::section(
                    ui,
                    "Tags",
                    Some("Click a tag to search for it. Your own tags have a purple frame and an × to remove them. ai:, material: and form: tags are guesses by the image classifier."),
                    |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(5.0, 5.0);
                            for (t, s) in &d.tags {
                                let mine = s == "user";
                                let (r, removed) = widgets::tag(ui, t, mine, mine);
                                let r = r.on_hover_text(source_word(s));
                                if removed {
                                    remove = Some(t.clone());
                                } else if r.clicked() {
                                    let term = if t.contains(':') { t.clone() } else { format!("tag:{t}") };
                                    self.add_filter(&term);
                                }
                            }
                        });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            let r = widgets::field(ui, &mut self.new_tag, "your own tag, e.g. cozy", 180.0);
                            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                            if widgets::link(ui, "+ Add tag").clicked() || enter {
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
                    },
                );
                if let Some(t) = remove {
                    let _ = db::remove_user_tag(&self.conn, id, &t);
                    self.tags_dirty = true;
                    self.last_query.push('\u{0}');
                }
                if !d.clip_names.is_empty() {
                    let n = d.clip_names.len();
                    widgets::section(ui, &format!("Animations · {n}"), None, |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        let shown = if self.all_clips { n } else { n.min(12) };
                        for c in d.clip_names.iter().take(shown) {
                            ui.label(egui::RichText::new(c).color(p.text));
                        }
                        if n > 12 {
                            let label = if self.all_clips { "Show fewer".to_string() } else { format!("Show all {n}") };
                            if widgets::ghost(ui, &label).clicked() {
                                self.all_clips = !self.all_clips;
                            }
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
        self.player.select(&ctx, self.detail.as_ref());

        egui::CentralPanel::default().frame(pad(12, 12)).show(ui, |ui| {
            let gap = 8.0;
            let tile = self.tile;
            let label_h = theme::ROW;
            let cols = ((ui.available_width() + gap) / (tile + gap)).floor().max(1.0) as usize;
            let rows = self.hits.len().div_ceil(cols);
            let mut clicked: Option<(i64, bool)> = None;
            let row_h = tile + label_h + gap;
            let target = self.scroll_target(&ctx, row_h);
            let mut area = touch::scroll_area(&ctx);
            if let Some(y) = target {
                area = area.vertical_scroll_offset(y);
            }
            if self.roots.is_empty() {
                ui.add_space(40.0);
                ui.vertical_centered(|ui| {
                    ui.label(egui::RichText::new("No folders yet.").font(theme::heading()).color(p.text));
                    ui.add_space(6.0);
                    if widgets::primary(ui, "Add folder…").clicked() {
                        self.pick_folder();
                    }
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new("or drop a folder with 3D models or sprites on this window").color(p.muted));
                });
            } else if self.hits.is_empty() && self.job.is_none() && self.query.trim().is_empty() {
                ui.label(egui::RichText::new("Nothing found in your folders. Select one under Folders to choose whether it holds models, sprites or both.").color(p.muted));
            } else if self.hits.is_empty() && self.job.is_none() {
                ui.label(egui::RichText::new("Nothing matches. Remove a filter or check the spelling.").color(p.muted));
            }
            self.play_all.begin(&ctx, tile * ctx.pixels_per_point());
            let out = area.show_rows(ui, row_h, rows, |ui, range| {
                for r in range {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        for c in 0..cols {
                            let Some(h) = self.hits.get(r * cols + c).cloned() else { break };
                            let (rect, resp) = ui.allocate_exact_size(egui::vec2(tile, tile + label_h), touch::drag_out(&ctx));
                            let img_rect = egui::Rect::from_min_size(rect.min, egui::vec2(tile, tile));
                            let label_rect = egui::Rect::from_min_size(egui::pos2(rect.min.x, rect.min.y + tile), egui::vec2(tile, label_h));
                            let sel = self.selected == Some(h.id);
                            let hov = resp.hovered();
                            if let (db::Kind::Sprite, Some(t)) = (h.kind, &h.thumb) {
                                let room = tile * ctx.pixels_per_point();
                                let playing = self.play_all.tile(&h, ui.is_rect_visible(rect));
                                let alone = hov && !(playing.is_some() && self.play_all.running());
                                let moving = if alone { self.player.hover(&ctx, &self.conn, &h, room, self.frame_no) } else { None };
                                if let (Some((st, part)), None) = (playing, moving) {
                                    sprites_ui::paint_part(ui, img_rect.shrink(1.0), st, part);
                                } else if let Some(st) = moving.or_else(|| sprites_ui::thumb(ui, &mut self.cache, &self.thumbs, t, tile, self.frame_no)) {
                                    sprites_ui::paint(ui, img_rect.shrink(1.0), st);
                                }
                            } else if let Some(t) = &h.thumb {
                                if let Some(st) = self.tex(t, tile <= 200.0) {
                                    egui::Image::from_texture(st).paint_at(ui, img_rect);
                                }
                            } else {
                                ui.painter().text(img_rect.center(), egui::Align2::CENTER_CENTER, "no preview", theme::body(), p.muted);
                            }
                            if h.frames > 1 {
                                sprites_ui::badge(ui, img_rect, h.frames);
                            }
                            let (fg, frame_col) = if sel {
                                ui.painter().rect_filled(label_rect, 0.0, p.accent);
                                (p.on_accent, p.accent)
                            } else if hov {
                                ui.painter().rect_filled(label_rect, 0.0, p.field);
                                (p.text, p.muted)
                            } else {
                                (p.text, p.line)
                            };
                            ui.painter().rect_stroke(rect, 0.0, egui::Stroke::new(1.0, frame_col), egui::StrokeKind::Inside);
                            let name = if sel { format!("▸ {}", h.name) } else { h.name.clone() };
                            ui.painter().with_clip_rect(label_rect.shrink2(egui::vec2(5.0, 0.0))).text(
                                egui::pos2(label_rect.left() + 5.0, label_rect.center().y),
                                egui::Align2::LEFT_CENTER,
                                name,
                                theme::body(),
                                fg,
                            );
                            let resp = resp.on_hover_text(&h.path);
                            let pressed = resp.is_pointer_button_down_on();
                            if (hov || pressed) && !touch::on(&ctx) {
                                self.drag_as.over(&ctx, &self.conn, &h, pressed);
                            }
                            if resp.clicked() {
                                clicked = Some((h.id, false));
                            }
                            if resp.double_clicked() {
                                clicked = Some((h.id, true));
                            }
                            if resp.drag_started_by(egui::PointerButton::Primary) {
                                let ext = if h.kind == db::Kind::Sprite { "png" } else { "s.jpg" };
                                let small = h.thumb.as_ref().map(|t| self.thumbs.join(format!("{t}.{ext}")));
                                if h.kind == db::Kind::Sprite && self.drag_as.resonite() {
                                    match db::detail(&self.conn, h.id).ok().flatten().filter(|d| d.path == h.path) {
                                        Some(d) => drag_package = Some((Sprite::of(&d, None), small)),
                                        None => self.status = "error: the sprite is gone. Click Check again under Folders".into(),
                                    }
                                } else {
                                    drag_out = Some((self.files_of(&h).into_iter().map(PathBuf::from).collect(), small));
                                }
                            }
                            resp.context_menu(|ui| {
                                if let Some(a) = file_menu(ui, self.f3d_for(h.kind), h.files.max(1) as usize) {
                                    pending = Some((self.files_of(&h), a));
                                }
                            });
                        }
                    });
                    ui.add_space(gap);
                }
            });
            self.player.end(self.frame_no);
            self.play_all.end(&ctx, &self.conn, self.frame_no);
            self.scroll_y = out.state.clamped_offset().y;
            self.view_h = out.inner_rect.height();
            self.content_h = out.content_size.y;
            self.grid_rect = out.inner_rect;
            if let Some((id, open)) = clicked {
                self.select(id);
                if open {
                    if let Some(h) = self.hits.iter().find(|h| h.id == id) {
                        let a = if self.f3d_for(h.kind) { Action::F3d } else { Action::Open };
                        pending = Some((vec![h.path.clone()], a));
                    }
                }
            }
        });

        if let Some((files, a)) = pending {
            self.act(&files, a);
        }

        // folders dropped on the window
        let (hovering, dropped) = ctx.input(|i| (!i.raw.hovered_files.is_empty(), i.raw.dropped_files.clone()));
        if hovering {
            let screen = ctx.content_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("drop")));
            let shade = if ctx.theme() == egui::Theme::Dark { egui::Color32::from_black_alpha(200) } else { egui::Color32::from_white_alpha(210) };
            painter.rect_filled(screen, 0.0, shade);
            painter.text(screen.center(), egui::Align2::CENTER_CENTER, "Drop a folder to add it", theme::heading(), p.text);
        }
        for f in dropped {
            let path = f.path().to_path_buf();
            if path.is_dir() {
                self.add_folder(&path);
            } else if !path.as_os_str().is_empty() {
                self.status = "Drop a folder, not a file.".into();
            }
        }

        if self.confirm_ai {
            let mut open = true;
            let mut go = false;
            egui::Window::new("Set up AI tags")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .open(&mut open)
                .show(&ctx, |ui| {
                    ui.set_max_width(460.0);
                    ui.label(format!(
                        "This downloads PyTorch and an image model, {}, into {}. It needs Python 3.10 or newer.",
                        ai::DOWNLOAD,
                        self.lib.ai_dir().display()
                    ));
                    ui.label(egui::RichText::new("With an NVIDIA graphics card, 10,000 models take a few minutes. Without one it is much slower.").color(p.muted));
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if widgets::primary(ui, "Set up").clicked() {
                            go = true;
                        }
                        if widgets::button(ui, "Cancel").clicked() {
                            self.confirm_ai = false;
                        }
                    });
                });
            if go {
                self.confirm_ai = false;
                self.start_job(JobKind::SetupAi);
            }
            if !open {
                self.confirm_ai = false;
            }
        }
        self.pump_job(&ctx);
        self.pump_saver();
        if let Some(s) = self.image_hint.poll(&self.roots) {
            self.status = s;
        }
        if let Some(s) = self.drag_as.poll() {
            self.status = s;
        }
        if let Some((files, img)) = drag_out {
            self.drag_out(frame, files, img);
        }
        if let Some((s, img)) = drag_package {
            self.drag_package(&ctx, frame, s, img);
        }
        self.cache.pump(&ctx, self.frame_no);
    }
}

/// What a picture is, which decides how it is decoded and drawn. The number: shrink it to this many pixels.
#[derive(Clone, Copy)]
pub enum Load {
    /// a model's thumbnail
    Thumb,
    /// a model's texture file
    Texture(u32),
    /// keeps its transparency, and its pixels stay sharp when it is enlarged
    Sprite(Option<u32>),
}

impl Load {
    pub fn options(self) -> egui::TextureOptions {
        match self {
            Load::Sprite(_) => egui::TextureOptions { magnification: egui::TextureFilter::Nearest, ..egui::TextureOptions::LINEAR },
            _ => egui::TextureOptions::LINEAR,
        }
    }
}

/// Decodes thumbnails, sprites and texture previews on worker threads and keeps a bounded set of GPU textures.
pub struct ThumbCache {
    tex: HashMap<String, (egui::TextureHandle, u64)>,
    /// in `tex`, but the file has changed: shown until it is loaded again
    old: HashSet<String>,
    /// being loaded. True: the file has changed since
    pending: HashMap<String, bool>,
    failed: HashSet<String>,
    req: mpsc::Sender<(String, PathBuf, Load)>,
    done: mpsc::Receiver<(String, Load, Option<egui::ColorImage>)>,
}

impl ThumbCache {
    fn new() -> Self {
        let (req, req_rx) = mpsc::channel::<(String, PathBuf, Load)>();
        let (done_tx, done) = mpsc::channel();
        let req_rx = Arc::new(Mutex::new(req_rx));
        for _ in 0..4 {
            let (rx, tx) = (req_rx.clone(), done_tx.clone());
            std::thread::spawn(move || loop {
                let job = rx.lock().unwrap().recv();
                let Ok((key, path, load)) = job else { return };
                let img = image::open(&path).ok().map(|im| {
                    let im = match load {
                        // a texture: shrink it, and ignore its alpha, which often holds a mask
                        Load::Texture(m) if im.width().max(im.height()) > m => image::DynamicImage::from(im.to_rgb8()).thumbnail(m, m).to_rgba8(),
                        Load::Texture(_) => image::DynamicImage::from(im.to_rgb8()).to_rgba8(),
                        Load::Sprite(Some(m)) => sprites::shrink(im.to_rgba8(), m),
                        Load::Thumb | Load::Sprite(None) => im.to_rgba8(),
                    };
                    egui::ColorImage::from_rgba_unmultiplied([im.width() as usize, im.height() as usize], im.as_raw())
                });
                if tx.send((key, load, img)).is_err() {
                    return;
                }
            });
        }
        Self { tex: HashMap::new(), old: HashSet::new(), pending: HashMap::new(), failed: HashSet::new(), req, done }
    }

    pub fn get(&mut self, key: String, path: PathBuf, load: Load, frame: u64) -> Option<egui::load::SizedTexture> {
        let known = self.tex.get_mut(&key).map(|(h, f)| {
            *f = frame;
            egui::load::SizedTexture::from_handle(h)
        });
        if (known.is_none() || self.old.contains(&key)) && !self.pending.contains_key(&key) && !self.failed.contains(&key) {
            self.old.remove(&key);
            self.pending.insert(key.clone(), false);
            let _ = self.req.send((key, path, load));
        }
        known
    }

    /// The files of pictures whose key starts with `prefix` have changed (None: any file): load them again when they
    /// are shown.
    fn expire(&mut self, prefix: Option<&str>) {
        let hit = |k: &String| prefix.is_none_or(|p| k.starts_with(p));
        self.old.extend(self.tex.keys().filter(|k| hit(k)).cloned());
        self.pending.iter_mut().filter(|(k, _)| hit(k)).for_each(|(_, again)| *again = true);
        self.failed.retain(|k| !hit(k));
    }

    /// Upload finished decodes, drop textures unused for a while, keep repainting while loading.
    fn pump(&mut self, ctx: &egui::Context, frame: u64) {
        for _ in 0..64 {
            let Ok((key, load, img)) = self.done.try_recv() else { break };
            let again = self.pending.remove(&key).unwrap_or_default();
            match img {
                Some(img) => {
                    if again {
                        self.old.insert(key.clone());
                    }
                    let h = ctx.load_texture(&key, img, load.options());
                    self.tex.insert(key, (h, frame));
                }
                None if again => {}
                None => {
                    self.failed.insert(key);
                }
            }
        }
        if self.tex.len() > 700 {
            self.tex.retain(|_, (_, f)| frame - *f < 120);
            self.old.retain(|k| self.tex.contains_key(k));
        }
        if !self.pending.is_empty() {
            ctx.request_repaint();
        }
    }
}
