//! The library (where the index lives), folder scanning and thumbnail rendering, run as a cancellable job
//! that reports progress through events (printed by the CLI, shown as a progress bar by the window).
use crate::{ai, db, facts, model, render::Renderer, sprites, tags, textures};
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

/// Where the index, thumbnails and AI tagger live: `--library DIR`, else `ASSETTRAY_HOME`, else `%LOCALAPPDATA%\assettray`.
#[derive(Clone)]
pub struct Library {
    pub dir: PathBuf,
}

impl Library {
    pub fn locate(over: Option<PathBuf>) -> Library {
        let dir = over
            .or_else(|| ["ASSETTRAY_HOME", OLD_HOME].iter().find_map(std::env::var_os).map(PathBuf::from))
            .or_else(|| std::env::var_os("LOCALAPPDATA").map(|d| carry_over(Path::new(&d))))
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_default().join(".assettray"));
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

/// The variable had this name when the app did.
const OLD_HOME: &str = "MODELSHELF_HOME";

/// The library in `%LOCALAPPDATA%`. The app had other names before: a library from then is renamed. While something
/// still uses it that fails, and it is used where it is until the next start.
fn carry_over(base: &Path) -> PathBuf {
    let new = base.join("assettray");
    if new.join("shelf.db").is_file() {
        return new;
    }
    match ["modelshelf", "glbshelf"].iter().map(|n| base.join(n)).find(|d| d.join("shelf.db").is_file()) {
        Some(old) if std::fs::rename(&old, &new).is_err() => old,
        _ => new,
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
        for ext in ["jpg", "s.jpg", "png"] {
            let _ = std::fs::remove_file(dir.join(format!("{n}.{ext}")));
        }
    }
}

#[derive(Clone)]
pub struct FileInfo {
    pub path: String,
    pub rel: String,
    pub ext: String,
    pub bytes: u64,
    pub mtime: i64,
}

/// One model: every file with the same name in the same folder (chair.fbx, chair.glb, chair.obj).
/// Or one sprite: an image, or the numbered frames of an animation.
#[derive(Clone)]
pub struct Todo {
    pub key: String,
    pub files: Vec<FileInfo>,
    pub sig: String,
    pub root_id: i64,
    pub root_name: String,
    pub flip: bool,
    /// set for sprites
    pub sprite: Option<sprites::Info>,
}

impl Todo {
    fn new(key: String, files: Vec<FileInfo>, sprite: Option<sprites::Info>, r: &db::Root, root_name: &str) -> Todo {
        let mut sig_src: String = files.iter().map(|f| format!("{}|{}|{};", f.path, f.bytes, f.mtime)).collect();
        // sprites have no front: the -Z switch must not process them again
        let flip = r.flip && sprite.is_none();
        if let Some(info) = &sprite {
            sig_src += &sprites::fingerprint(info);
        }
        let sig = format!("{:016x}", fnv(&sig_src));
        let sig = sprite.as_ref().map(|i| sprites::sig(&sig, i.fix.as_ref())).unwrap_or(sig);
        Todo { key, files, sig, root_id: r.id, root_name: root_name.into(), flip, sprite }
    }
}

/// "3 models", "5 sprites" or "3 models and 5 sprites"; models are named when there are no sprites either.
fn count(models: usize, sprites: usize) -> String {
    match (models, sprites) {
        (m, 0) => format!("{m} models"),
        (0, s) => format!("{s} sprites"),
        (m, s) => format!("{m} models and {s} sprites"),
    }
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
        return Ok("No folders yet. Add one with `assettray add <folder>` or in the window.".into());
    }
    let mut todo: Vec<Todo> = Vec::new();
    let mut removed = 0;
    let mut up_to_date = 0;
    let fixes = sprites::fixes(&conn)?;
    for r in &roots {
        if cancel.load(Ordering::Relaxed) {
            return Ok("Cancelled".into());
        }
        let root = PathBuf::from(&r.path);
        if !root.is_dir() {
            sink(Event::Status(format!("Folder not found, skipped: {}", r.path)));
            continue;
        }
        let what = if r.kinds == db::Kinds::Both { "models and sprites" } else { r.kinds.as_str() };
        sink(Event::Status(format!("Looking for {what} in {}", r.path)));
        let root_name = root.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        // group files by name: chair.fbx + chair.glb are one model
        let mut groups: BTreeMap<String, Vec<FileInfo>> = BTreeMap::new();
        let mut images: Vec<FileInfo> = Vec::new();
        let mut manifests: Vec<PathBuf> = Vec::new();
        // may tell the frames of sprites
        let mut jsons: Vec<PathBuf> = Vec::new();
        let hidden = |e: &walkdir::DirEntry| e.depth() > 0 && e.file_name().to_string_lossy().starts_with('.');
        for e in walkdir::WalkDir::new(&root).into_iter().filter_entry(|e| !hidden(e)).flatten() {
            let p = e.path();
            let ext = model::ext_of(p);
            if !e.file_type().is_file() {
                continue;
            }
            if r.kinds == db::Kinds::Both && textures::MANIFESTS.iter().any(|m| e.file_name().eq_ignore_ascii_case(m)) {
                manifests.push(p.to_path_buf());
            }
            if r.kinds.sprites() && ext == "json" && e.metadata().is_ok_and(|m| m.len() <= facts::MAX_BYTES) {
                jsons.push(p.to_path_buf());
            }
            let is_model = r.kinds.models() && model::EXTENSIONS.contains(&ext.as_str());
            let is_sprite = r.kinds.sprites() && sprites::EXTENSIONS.contains(&ext.as_str());
            if !is_model && !is_sprite {
                continue;
            }
            let Ok(md) = e.metadata() else { continue };
            let mtime = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
            let rel = p.strip_prefix(&root).unwrap_or(p).to_string_lossy().replace('\\', "/");
            let f = FileInfo { path: p.to_string_lossy().to_string(), rel, ext, bytes: md.len(), mtime };
            if is_sprite {
                images.push(f);
            } else {
                groups.entry(db::model_key(p)).or_default().push(f);
            }
        }
        let mut files: Vec<Todo> = groups
            .into_iter()
            .map(|(key, mut files)| {
                files.sort_by(|a, b| a.path.cmp(&b.path));
                Todo::new(key, files, None, r, &root_name)
            })
            .collect();
        if r.kinds == db::Kinds::Both {
            // the models' own textures are not sprites
            let listed = textures::listed(&root, &manifests);
            images.retain(|f| !listed.contains(&f.path.to_lowercase()));
        }
        if !images.is_empty() {
            jsons.extend(root.ancestors().skip(1).take(2).flat_map(facts::jsons_in));
            let facts = facts::Facts::read(jsons, &images);
            let found = sprites::group(images, &sprites::grouped(&conn, r.id)?, &sprites::ungrouped(&conn)?, sprites::size);
            files.extend(found.into_iter().map(|mut e| {
                e.info.facts = facts.about(&e.files, e.info.incomplete);
                e.info.fix = fixes.get(&e.key).cloned();
                Todo::new(e.key, e.files, Some(e.info), r, &root_name)
            }));
        }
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
            // the texture filter only matters for models
            let force = if f.sprite.is_some() { o.force } else { force };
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
    let (sprites_todo, todo): (Vec<Todo>, Vec<Todo>) = todo.into_iter().partition(|t| t.sprite.is_some());
    if removed > 0 {
        sink(Event::Changed);
    }
    let extra: usize = todo.iter().map(|t| t.files.len() - 1).sum();
    sink(Event::Status(format!(
        "{} to render{}, {up_to_date} up to date",
        count(todo.len(), sprites_todo.len()),
        if extra > 0 { format!(" ({extra} extra files in other formats)") } else { String::new() }
    )));
    let (mut drawn, mut rendered, mut errors) = (0, 0, 0);
    if !sprites_todo.is_empty() {
        (drawn, errors) = sprites::index_all(lib, o, &mut conn, &sprites_todo, sink, cancel)?;
    }
    if !todo.is_empty() && !cancel.load(Ordering::Relaxed) {
        let (n, e) = render_all(lib, o, &mut conn, &todo, point, sink, cancel)?;
        rendered = n;
        errors += e;
    }
    let what = if drawn > 0 { count(rendered, drawn) } else { rendered.to_string() };
    let mut summary = format!("√ {what} rendered, {up_to_date} up to date");
    if errors > 0 {
        summary += &format!(", {errors} could not be read");
    }
    if removed > 0 {
        summary += &format!(", {removed} removed");
    }
    if cancel.load(Ordering::Relaxed) {
        return Ok(format!("Cancelled after {}", count(rendered, drawn)));
    }
    // the AI tagger only looks at models
    if o.ai && roots.iter().any(|r| r.kinds.models()) && ai::installed(lib) {
        ai::classify(lib, sink, cancel)?;
        summary += ", AI tags updated";
    }
    Ok(summary)
}

/// Runs `work` for every entry on worker threads and hands the results to `save` here, in transactions of 200.
/// Returns (finished, failed).
pub fn run_jobs<R: Send>(
    conn: &mut rusqlite::Connection,
    threads: usize,
    todo: &[Todo],
    label: &str,
    work: impl Fn(&Todo) -> Result<R> + Sync,
    save: impl Fn(&rusqlite::Connection, &Todo, Result<R, String>) -> Result<()>,
    sink: &dyn Fn(Event),
    cancel: &AtomicBool,
) -> Result<(usize, usize)> {
    let (tx, rx) = std::sync::mpsc::sync_channel::<(usize, Result<R, String>)>(16);
    let total = todo.len();
    let t0 = Instant::now();
    let pool = rayon::ThreadPoolBuilder::new().num_threads(threads.max(1)).build()?;

    std::thread::scope(|s| -> Result<(usize, usize)> {
        let work = &work;
        s.spawn(move || {
            pool.install(|| {
                (0..todo.len()).into_par_iter().for_each_with(tx, |tx, i| {
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    let _ = tx.send((i, work(&todo[i]).map_err(|e| format!("{e:#}"))));
                });
            });
        });

        let (mut n, mut errors) = (0, 0);
        let mut batch = conn.transaction()?;
        for (i, result) in rx {
            n += 1;
            errors += result.is_err() as usize;
            save(&batch, &todo[i], result)?;
            if n % 25 == 0 || n == total {
                let rate = n as f32 / t0.elapsed().as_secs_f32().max(0.001);
                sink(Event::Progress { label: format!("{label} · {rate:.0}/s"), done: n, total });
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
    // -> (index of the file shown, model, thumbnail colours)
    let work = |t: &Todo| {
        let (ci, m) = load_best(t, point)?;
        let shot = renderer.render(&m, t.flip)?;
        let colors = tags::colors(&shot.rgba, 200);
        save_thumbs(&shot.rgba, shot.size, &thumbs.join(thumb_name(&t.key)))?;
        Ok((ci, m, colors))
    };
    let save = |c: &rusqlite::Connection, t: &Todo, result: Result<(usize, model::Model, Vec<&'static str>), String>| {
        let ci = result.as_ref().map(|r| r.0).unwrap_or(0);
        let f = &t.files[ci];
        let name = Path::new(&f.path).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let formats: Vec<String> = t.files.iter().map(|x| x.ext.clone()).collect();
        let file_list: Vec<(String, u64)> = t.files.iter().map(|x| (x.path.clone(), x.bytes)).collect();
        let common = db::Record {
            key: &t.key,
            path: &f.path,
            format: &f.ext,
            files: &file_list,
            root_id: t.root_id,
            rel: &f.rel,
            name: &name,
            bytes: f.bytes,
            flip: t.flip,
            ..Default::default()
        };
        match &result {
            Ok((_, m, colors)) => {
                let it = m.source_asset.as_ref().and_then(|s| items.get(&s.to_lowercase())).cloned().unwrap_or_default();
                let tg = tags::derive(&f.rel, &t.root_name, m, colors, &it, &formats);
                db::upsert(
                    c,
                    &db::Record {
                        sig: &t.sig,
                        mtime: f.mtime,
                        verts: m.vertex_count,
                        tris: m.triangle_count,
                        bones: m.bones,
                        clips: &m.clips,
                        rigged: m.rigged,
                        dims: (m.bbox_max - m.bbox_min).into(),
                        thumb: Some(&thumb_name(&t.key)),
                        source: m.source_asset.as_deref(),
                        tags: &tg.tags,
                        text: &tg.text,
                        ..common
                    },
                )
            }
            Err(e) => {
                sink(Event::Status(format!("Can't read {}: {e}", f.path)));
                let tg = tags::derive_error(&f.rel, &t.root_name, &formats);
                db::upsert(c, &db::Record { error: Some(e), tags: &tg, ..common })
            }
        }
    };
    run_jobs(conn, o.threads, todo, "Rendering", work, save, sink, cancel)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_from_before_the_new_name() {
        let base = std::env::temp_dir().join(format!("assettray-library-{}", std::process::id()));
        let (old, new) = (base.join("modelshelf"), base.join("assettray"));
        assert_eq!(carry_over(&base), new, "a fresh start");
        let lib = Library { dir: old.clone() };
        let c = lib.open().unwrap();
        c.execute("INSERT INTO user_tags VALUES('k', 'mine')", []).unwrap();
        assert_eq!(carry_over(&base), old, "a window still has it open");
        assert!(!new.exists());
        drop(c);
        assert_eq!(carry_over(&base), new);
        assert!(!old.exists());
        let c = Library { dir: new.clone() }.open().unwrap();
        assert_eq!(c.query_row("SELECT tag FROM user_tags", [], |r| r.get::<_, String>(0)).unwrap(), "mine");
        // an old one that comes back later is left alone
        lib.open().unwrap();
        assert_eq!(carry_over(&base), new);
        assert!(old.exists());
        drop(c);
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// A changed signature would render every model of every library again.
    #[test]
    fn model_signatures_never_change() {
        let file = |name: &str, bytes, mtime| FileInfo { path: format!(r"D:\m\{name}"), rel: name.into(), ext: String::new(), bytes, mtime };
        let r = db::Root { id: 1, path: r"D:\m".into(), flip: true, kinds: db::Kinds::Both, models: 0 };
        let files = vec![file("Chair.glb", 10, 9), file("Chair.fbx", 11, 8)];
        let t = Todo::new("k".into(), files.clone(), None, &r, "m");
        assert_eq!((t.sig.as_str(), t.flip), ("7fa0175348c3783a", true));
        let sprite = Todo::new("k".into(), files, Some(sprites::Info::default()), &r, "m");
        assert!(sprite.sig != t.sig && !sprite.flip);
    }
}
