//! The library (where the index lives), folder scanning and thumbnail rendering, run as a cancellable job
//! that reports progress through events (printed by the CLI, shown as a progress bar by the window).
use crate::{ai, db, model, render::Renderer, tags};
use anyhow::Result;
use rayon::prelude::*;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// Thumbnail background (close to the window's dark background).
pub const BG: [u8; 3] = [30, 30, 30];
pub const THUMB: u32 = 512;
pub const SMALL: u32 = 192;

/// Where the index, thumbnails and AI tagger live: `--library DIR`, else `MODELSHELF_HOME`, else `%LOCALAPPDATA%\modelshelf`.
#[derive(Clone)]
pub struct Library {
    pub dir: PathBuf,
}

impl Library {
    pub fn locate(over: Option<PathBuf>) -> Library {
        let dir = over
            .or_else(|| std::env::var_os("MODELSHELF_HOME").map(PathBuf::from))
            .or_else(|| {
                std::env::var_os("LOCALAPPDATA").map(|d| {
                    let new = PathBuf::from(&d).join("modelshelf");
                    // the app used to be called glbshelf: take its library along
                    let old = PathBuf::from(&d).join("glbshelf");
                    if !new.exists() && old.join("shelf.db").is_file() {
                        let _ = std::fs::rename(&old, &new);
                    }
                    new
                })
            })
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_default().join(".modelshelf"));
        Library { dir }
    }
    pub fn db(&self) -> PathBuf {
        self.dir.join("shelf.db")
    }
    pub fn thumbs(&self) -> PathBuf {
        self.dir.join("thumbs")
    }
    pub fn ai_dir(&self) -> PathBuf {
        self.dir.join("ai")
    }
    pub fn open(&self) -> Result<rusqlite::Connection> {
        std::fs::create_dir_all(self.thumbs())?;
        db::open(&self.db())
    }
}

/// Absolute, clean form of a folder path as stored in the index.
pub fn norm_dir(p: &Path) -> Result<String> {
    let p = dunce::canonicalize(p).map_err(|e| anyhow::anyhow!("{}: {e}", p.display()))?;
    if !p.is_dir() {
        anyhow::bail!("{} is not a folder", p.display());
    }
    Ok(p.to_string_lossy().to_string())
}

pub enum Event {
    /// a line of news ("Scanning D:\models", "pip: Downloading torch...")
    Status(String),
    /// progress of the current step
    Progress { label: String, done: usize, total: usize },
    /// the index changed: the window re-runs its search
    Changed,
}

pub struct Opts {
    pub force: bool,
    pub only: Option<String>,
    pub limit: Option<usize>,
    pub threads: usize,
    /// None = keep the filter used last time (default point)
    pub filter: Option<String>,
    /// run the AI tagger afterwards (if it is set up)
    pub ai: bool,
}

impl Default for Opts {
    fn default() -> Self {
        Opts { force: false, only: None, limit: None, threads: 6, filter: None, ai: true }
    }
}

fn fnv(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Thumbnail file names are a hash of the model key, so nothing collides.
pub fn thumb_name(key: &str) -> String {
    format!("{:016x}", fnv(&key.to_lowercase()))
}

pub fn delete_thumbs(lib: &Library, names: &[String]) {
    let dir = lib.thumbs();
    for n in names {
        let _ = std::fs::remove_file(dir.join(format!("{n}.jpg")));
        let _ = std::fs::remove_file(dir.join(format!("{n}.s.jpg")));
    }
}

struct FileInfo {
    path: String,
    rel: String,
    ext: String,
    bytes: u64,
    mtime: i64,
}

/// One model: every file with the same name in the same folder (chair.fbx, chair.glb, chair.obj).
struct Todo {
    key: String,
    files: Vec<FileInfo>,
    sig: String,
    root_id: i64,
    root_name: String,
    flip: bool,
}

struct Done {
    todo: usize,
    /// (index of the file shown, model, thumbnail colours)
    result: Result<(usize, model::Model, Vec<&'static str>), String>,
}

/// Load a model's files and keep the one that tells the most (see `Model::richness`, then format, then size).
fn load_best(t: &Todo, point: bool) -> Result<(usize, model::Model)> {
    let mut order: Vec<usize> = (0..t.files.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(model::format_rank(&t.files[i].ext)));
    let mut best: Option<(usize, model::Model)> = None;
    let mut first_err = None;
    for i in order {
        match model::load(Path::new(&t.files[i].path), 512, point) {
            Ok(m) => {
                let better = match &best {
                    None => true,
                    Some((bi, bm)) => {
                        let a = (m.richness(), model::format_rank(&t.files[i].ext), t.files[i].bytes);
                        let b = (bm.richness(), model::format_rank(&t.files[*bi].ext), t.files[*bi].bytes);
                        a > b
                    }
                };
                if better {
                    best = Some((i, m));
                }
            }
            Err(e) => {
                first_err.get_or_insert(e.context(format!(".{}", t.files[i].ext)));
            }
        }
    }
    best.ok_or_else(|| first_err.unwrap_or_else(|| anyhow::anyhow!("no files")))
}

/// Scan every folder, render what is new or changed, then run the AI tagger. Returns a one-line summary.
pub fn run(lib: &Library, o: &Opts, sink: &dyn Fn(Event), cancel: &AtomicBool) -> Result<String> {
    let mut conn = lib.open()?;
    // Texture filtering used for the thumbnails; changing it re-renders everything.
    let filter_file = lib.dir.join("filter.txt");
    let last = std::fs::read_to_string(&filter_file).ok().map(|s| s.trim().to_string());
    let filter = o.filter.clone().or(last.clone()).unwrap_or_else(|| "point".into());
    if filter != "point" && filter != "linear" {
        anyhow::bail!("--filter must be point or linear");
    }
    let point = filter == "point";
    let full = o.only.is_none() && o.limit.is_none();
    let force = o.force || last.as_ref().is_some_and(|l| *l != filter);
    if full {
        // only a full run makes every thumbnail use this filter
        std::fs::write(&filter_file, &filter)?;
    }

    let roots = db::roots(&conn)?;
    if roots.is_empty() {
        return Ok("No folders yet. Add one with `modelshelf add <folder>` or in the window.".into());
    }
    let mut todo: Vec<Todo> = Vec::new();
    let mut removed = 0;
    let mut up_to_date = 0;
    for r in &roots {
        if cancel.load(Ordering::Relaxed) {
            return Ok("Cancelled".into());
        }
        let root = PathBuf::from(&r.path);
        if !root.is_dir() {
            sink(Event::Status(format!("Folder not found, skipped: {}", r.path)));
            continue;
        }
        sink(Event::Status(format!("Looking for models in {}", r.path)));
        let root_name = root.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        // group files by name: chair.fbx + chair.glb are one model
        let mut groups: BTreeMap<String, Vec<FileInfo>> = BTreeMap::new();
        let hidden = |e: &walkdir::DirEntry| e.depth() > 0 && e.file_name().to_string_lossy().starts_with('.');
        for e in walkdir::WalkDir::new(&root).into_iter().filter_entry(|e| !hidden(e)).flatten() {
            let p = e.path();
            let ext = model::ext_of(p);
            if !e.file_type().is_file() || !model::EXTENSIONS.contains(&ext.as_str()) {
                continue;
            }
            let Ok(md) = e.metadata() else { continue };
            let mtime = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
            let rel = p.strip_prefix(&root).unwrap_or(p).to_string_lossy().replace('\\', "/");
            groups.entry(db::model_key(p)).or_default().push(FileInfo { path: p.to_string_lossy().to_string(), rel, ext, bytes: md.len(), mtime });
        }
        let files: Vec<Todo> = groups
            .into_iter()
            .map(|(key, mut files)| {
                files.sort_by(|a, b| a.path.cmp(&b.path));
                let sig_src: String = files.iter().map(|f| format!("{}|{}|{};", f.path, f.bytes, f.mtime)).collect();
                Todo { key, files, sig: format!("{:016x}", fnv(&sig_src)), root_id: r.id, root_name: root_name.clone(), flip: r.flip }
            })
            .collect();
        if full {
            let present: HashSet<String> = files.iter().map(|f| f.key.clone()).collect();
            let gone = db::remove_missing(&conn, r.id, &present)?;
            removed += gone.len();
            delete_thumbs(lib, &gone);
        }
        let known = db::known(&conn, r.id)?;
        for f in files {
            if o.only.as_ref().is_some_and(|s| !f.files.iter().any(|x| x.rel.to_lowercase().contains(&s.to_lowercase()))) {
                continue;
            }
            if !force && known.get(&f.key) == Some(&(f.sig.clone(), f.flip)) {
                up_to_date += 1;
                continue;
            }
            todo.push(f);
        }
    }
    todo.sort_by(|a, b| a.key.cmp(&b.key));
    if let Some(l) = o.limit {
        todo.truncate(l);
    }
    if removed > 0 {
        sink(Event::Changed);
    }
    let extra: usize = todo.iter().map(|t| t.files.len() - 1).sum();
    sink(Event::Status(format!(
        "{} models to render{}, {up_to_date} up to date",
        todo.len(),
        if extra > 0 { format!(" ({extra} extra files in other formats)") } else { String::new() }
    )));
    let (mut rendered, mut errors) = (0, 0);
    if !todo.is_empty() {
        (rendered, errors) = render_all(lib, o, &mut conn, &todo, point, sink, cancel)?;
    }
    let mut summary = format!("√ {rendered} rendered, {up_to_date} up to date");
    if errors > 0 {
        summary += &format!(", {errors} could not be read");
    }
    if removed > 0 {
        summary += &format!(", {removed} removed");
    }
    if cancel.load(Ordering::Relaxed) {
        return Ok(format!("Cancelled after {rendered} models"));
    }
    if o.ai && ai::installed(lib) {
        ai::classify(lib, sink, cancel)?;
        summary += ", AI tags updated";
    }
    Ok(summary)
}

fn render_all(
    lib: &Library,
    o: &Opts,
    conn: &mut rusqlite::Connection,
    todo: &[Todo],
    point: bool,
    sink: &dyn Fn(Event),
    cancel: &AtomicBool,
) -> Result<(usize, usize)> {
    let items = crate::items::load(&lib.dir);
    let renderer = Renderer::new(THUMB, point)?;
    sink(Event::Status(format!("Rendering on {}", renderer.adapter_name)));
    let thumbs = lib.thumbs();
    let (tx, rx) = std::sync::mpsc::sync_channel::<Done>(16);
    let total = todo.len();
    let t0 = Instant::now();
    let pool = rayon::ThreadPoolBuilder::new().num_threads(o.threads.max(1)).build()?;

    std::thread::scope(|s| -> Result<(usize, usize)> {
        let thumbs = &thumbs;
        let renderer = &renderer;
        s.spawn(move || {
            pool.install(|| {
                (0..todo.len()).into_par_iter().for_each_with(tx, |tx, i| {
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    let t = &todo[i];
                    let result = (|| -> Result<_> {
                        let (ci, m) = load_best(t, point)?;
                        let shot = renderer.render(&m, t.flip)?;
                        let colors = tags::colors(&shot.rgba);
                        save_thumbs(&shot.rgba, shot.size, &thumbs.join(thumb_name(&t.key)))?;
                        Ok((ci, m, colors))
                    })()
                    .map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Done { todo: i, result });
                });
            });
        });

        let (mut n, mut errors) = (0, 0);
        let mut batch = conn.transaction()?;
        for d in rx {
            n += 1;
            let t = &todo[d.todo];
            let ci = d.result.as_ref().map(|r| r.0).unwrap_or(0);
            let f = &t.files[ci];
            let name = Path::new(&f.path).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            let formats: Vec<String> = t.files.iter().map(|x| x.ext.clone()).collect();
            let file_list: Vec<(String, u64)> = t.files.iter().map(|x| (x.path.clone(), x.bytes)).collect();
            match &d.result {
                Ok((_, m, colors)) => {
                    let it = m.source_asset.as_ref().and_then(|s| items.get(&s.to_lowercase())).cloned().unwrap_or_default();
                    let tg = tags::derive(&f.rel, &t.root_name, m, colors, &it, &formats);
                    let dims = m.bbox_max - m.bbox_min;
                    let thumb = thumb_name(&t.key);
                    db::upsert(
                        &batch,
                        &db::Record {
                            key: &t.key,
                            path: &f.path,
                            format: &f.ext,
                            files: &file_list,
                            sig: &t.sig,
                            root_id: t.root_id,
                            rel: &f.rel,
                            name: &name,
                            bytes: f.bytes,
                            mtime: f.mtime,
                            flip: t.flip,
                            verts: m.vertex_count,
                            tris: m.triangle_count,
                            bones: m.bones,
                            clips: &m.clips,
                            rigged: m.rigged,
                            dims: dims.into(),
                            thumb: Some(&thumb),
                            error: None,
                            source: m.source_asset.as_deref(),
                            tags: &tg.tags,
                            text: &tg.text,
                        },
                    )?;
                }
                Err(e) => {
                    errors += 1;
                    sink(Event::Status(format!("Can't read {}: {e}", f.path)));
                    let tg = tags::derive_error(&f.rel, &t.root_name, &formats);
                    db::upsert(
                        &batch,
                        &db::Record {
                            key: &t.key, path: &f.path, format: &f.ext, files: &file_list, sig: "", root_id: t.root_id,
                            rel: &f.rel, name: &name, bytes: f.bytes, mtime: 0, flip: t.flip,
                            verts: 0, tris: 0, bones: 0, clips: &[], rigged: false, dims: [0.0; 3], thumb: None, error: Some(e),
                            source: None, tags: &tg, text: "",
                        },
                    )?;
                }
            }
            if n % 25 == 0 || n == total {
                let rate = n as f32 / t0.elapsed().as_secs_f32().max(0.001);
                sink(Event::Progress { label: format!("Rendering · {rate:.0}/s"), done: n, total });
            }
            if n % 200 == 0 {
                batch.commit()?;
                batch = conn.transaction()?;
                sink(Event::Changed);
            }
        }
        batch.commit()?;
        sink(Event::Changed);
        Ok((n, errors))
    })
}

fn save_thumbs(rgba: &[u8], size: u32, base: &Path) -> Result<()> {
    // Composite on the background colour; JPEG keeps thousands of thumbnails small.
    let mut rgb = image::RgbImage::new(size, size);
    for (i, px) in rgba.chunks_exact(4).enumerate() {
        let a = px[3] as u32;
        let mix = |c: u8, b: u8| ((c as u32 * a + b as u32 * (255 - a)) / 255) as u8;
        rgb.put_pixel(i as u32 % size, i as u32 / size, image::Rgb([mix(px[0], BG[0]), mix(px[1], BG[1]), mix(px[2], BG[2])]));
    }
    let save = |img: &image::RgbImage, p: PathBuf| -> Result<()> {
        let f = std::io::BufWriter::new(std::fs::File::create(p)?);
        image::codecs::jpeg::JpegEncoder::new_with_quality(f, 86).encode_image(img)?;
        Ok(())
    };
    save(&rgb, base.with_extension("jpg"))?;
    let small = image::imageops::resize(&rgb, SMALL, SMALL, image::imageops::FilterType::Triangle);
    save(&small, base.with_extension("s.jpg"))?;
    Ok(())
}
