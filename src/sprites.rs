//! 2D sprites: which images belong together (numbered frame files), their thumbnails and tags.
//! A sprite is an entry of its own and never merges with a model of the same name: chair.png has the key
//! `sprite:<path without extension>`, the frames walk_01.png walk_02.png ... share `sprite-seq:<folder>\walk_`.
//! GIF and APNG files keep the extension in the key. What the frames of an entry are is found out in anim.rs.
use crate::index::{self, Event, FileInfo, Library, Opts, Todo, THUMB};
use crate::anim::{self, Anim, Fix, Stored};
use crate::facts::Fact;
use crate::{db, tags};
use anyhow::{Result, bail};
use rayon::prelude::*;
use rusqlite::{Connection, OptionalExtension};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::AtomicBool;

pub const EXTENSIONS: [&str; 3] = ["png", "gif", "apng"];

const SEQ: &str = "sprite-seq:";
/// Fewer numbered files than this are separate sprites (icon_1, icon_2).
const MIN_FRAMES: usize = 3;
/// Pixels fainter than this (of 255) don't count for the colour tags. Low, because effects are often see-through.
const MIN_ALPHA: u8 = 32;

/// What the index needs to know about a sprite besides its files.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Info {
    pub name: String,
    /// a known sequence that lost a frame, or whose frames no longer match
    pub incomplete: bool,
    /// what JSON files say about its frames, the best first
    pub facts: Vec<Fact>,
    pub fix: Option<Stored>,
    /// the frames detected earlier and the image size then: saves looking for JSON files when only the correction changes
    pub found: Option<(Anim, (u32, u32))>,
}

pub struct Entry {
    pub key: String,
    /// the frames in order, or the one image
    pub files: Vec<FileInfo>,
    pub info: Info,
}

/// `walk_01` -> (`walk_`, 1). None without a number at the end, or if it is too long to be a frame number.
pub fn split_number(stem: &str) -> Option<(&str, u64)> {
    let prefix = stem.trim_end_matches(|c: char| c.is_ascii_digit());
    Some((prefix, stem[prefix.len()..].parse().ok()?))
}

fn stem(path: &Path) -> String {
    path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
}

/// The key of the sequence an image would belong to, going by its name alone.
fn seq_key(path: &Path) -> Option<String> {
    let stem = stem(path);
    let (prefix, _) = split_number(&stem)?;
    // an empty prefix (01.png) leaves the folder path with a separator at the end
    Some(format!("{SEQ}{}", path.parent()?.join(prefix).to_string_lossy().to_lowercase()))
}

fn seq_name(first: &Path) -> String {
    let stem = stem(first);
    let prefix = split_number(&stem).map(|x| x.0).unwrap_or(&stem);
    match prefix.trim_end_matches(['_', '-', '.', ' ']) {
        "" => first.parent().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().to_string()).unwrap_or(stem),
        name => name.to_string(),
    }
}

/// Sorts images into animations and single sprites.
/// Files `name + number` in one folder are the frames of an animation if there are at least 3, the numbers have no gap
/// or repeat, and all images have the same size. A sequence that is already indexed (`grouped`) stays one with 2 or more
/// files whatever happens to them, so that deleting a frame doesn't lose its tags; those in `ungrouped` never are one.
/// `size` reads an image's size; it is only asked for files that could be frames.
pub fn group(
    files: Vec<FileInfo>,
    grouped: &HashSet<String>,
    ungrouped: &HashSet<String>,
    size: impl Fn(&Path) -> Option<(u32, u32)> + Sync,
) -> Vec<Entry> {
    let mut singles: Vec<FileInfo> = Vec::new();
    let mut numbered: BTreeMap<String, Vec<FileInfo>> = BTreeMap::new();
    for f in files {
        // a GIF is an animation of its own, whatever its number
        match seq_key(Path::new(&f.path)).filter(|_| f.ext == "png") {
            Some(k) if !ungrouped.contains(&k) => numbered.entry(k).or_default().push(f),
            _ => singles.push(f),
        }
    }
    let number = |f: &FileInfo| split_number(&stem(Path::new(&f.path))).map_or(0, |x| x.1);
    let judged: Vec<Result<Entry, Vec<FileInfo>>> = numbered
        .into_par_iter()
        .map(|(key, mut files)| {
            files.sort_by_cached_key(|f| (number(f), f.path.clone()));
            let same_size = || {
                let sizes: Vec<_> = files.par_iter().map(|f| size(Path::new(&f.path))).collect();
                sizes[0].is_some() && sizes.iter().all(|s| *s == sizes[0])
            };
            let whole = files.len() >= MIN_FRAMES
                && files.windows(2).all(|w| number(&w[1]).checked_sub(number(&w[0])) == Some(1))
                && same_size();
            if !whole && (files.len() < 2 || !grouped.contains(&key)) {
                return Err(files);
            }
            let name = seq_name(Path::new(&files[0].path));
            Ok(Entry { key, files, info: Info { name, incomplete: !whole, ..Default::default() } })
        })
        .collect();
    let mut out = Vec::new();
    for j in judged {
        match j {
            Ok(e) => out.push(e),
            Err(files) => singles.extend(files),
        }
    }
    out.extend(singles.into_iter().map(|f| {
        let path = Path::new(&f.path);
        let info = Info { name: stem(path), ..Default::default() };
        Entry { key: single_key(path), files: vec![f], info }
    }));
    out
}

/// The key of a sprite that is one file: walk.png, walk.gif and walk.apng are three sprites.
fn single_key(path: &Path) -> String {
    if crate::model::ext_of(path) == "png" {
        format!("sprite:{}", db::model_key(path))
    } else {
        format!("sprite:{}", path.to_string_lossy().to_lowercase())
    }
}

/// The indexed sprite a file belongs to.
pub fn find(c: &Connection, path: &Path) -> Result<Option<i64>> {
    for key in [Some(single_key(path)), seq_key(path)].into_iter().flatten() {
        let id = c.query_row("SELECT id FROM models WHERE key=?1", [key], |r| r.get(0)).optional()?;
        if id.is_some() {
            return Ok(id);
        }
    }
    Ok(None)
}

/// An image's size from its header.
pub fn size(path: &Path) -> Option<(u32, u32)> {
    image::image_dimensions(path).ok()
}

/// Whether a folder holds any images. Stops at the first one.
pub fn any_in(dir: &Path) -> bool {
    let hidden = |e: &walkdir::DirEntry| e.depth() > 0 && e.file_name().to_string_lossy().starts_with('.');
    let mut files = walkdir::WalkDir::new(dir).into_iter().filter_entry(|e| !hidden(e)).flatten();
    files.any(|e| e.file_type().is_file() && EXTENSIONS.contains(&crate::model::ext_of(e.path()).as_str()))
}

// ---------------------------------------------------------------- groups the user split

/// Keys of the sequences already indexed for a folder.
pub fn grouped(c: &Connection, root_id: i64) -> Result<HashSet<String>> {
    let mut st = c.prepare("SELECT key FROM models WHERE root_id=?1 AND kind='sprite'")?;
    let keys = st.query_map([root_id], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
    Ok(keys.into_iter().filter(|k| k.starts_with(SEQ)).collect())
}

pub fn ungrouped(c: &Connection) -> Result<HashSet<String>> {
    let mut st = c.prepare("SELECT key FROM sprite_ungrouped")?;
    Ok(st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
}

/// Show a sequence's frames as single sprites, from the next index run on. Its own tags are kept for `regroup`.
pub fn ungroup(c: &Connection, seq_key: &str) -> Result<()> {
    if !seq_key.starts_with(SEQ) {
        anyhow::bail!("not a group of frames");
    }
    c.execute("INSERT OR IGNORE INTO sprite_ungrouped(key) VALUES(?1)", [seq_key])?;
    Ok(())
}

/// Undo `ungroup`, from the next index run on.
pub fn regroup(c: &Connection, seq_key: &str) -> Result<()> {
    c.execute("DELETE FROM sprite_ungrouped WHERE key=?1", [seq_key])?;
    Ok(())
}

/// The key of the split group a single sprite's file belongs to, if any.
pub fn ungrouped_key(c: &Connection, path: &str) -> Result<Option<String>> {
    let Some(key) = seq_key(Path::new(path)) else { return Ok(None) };
    Ok(c.query_row("SELECT key FROM sprite_ungrouped WHERE key=?1", [key], |r| r.get(0)).optional()?)
}

// ---------------------------------------------------------------- corrections

const FIX: &str = "SELECT key, cols, rows, count, fps, px_w, px_h FROM sprite_fix";

fn read_fix(r: &rusqlite::Row) -> rusqlite::Result<(String, Stored)> {
    let fix = Fix { cols: r.get(1)?, rows: r.get(2)?, count: r.get(3)?, fps: r.get(4)? };
    Ok((r.get(0)?, Stored { fix, px: (r.get(5)?, r.get(6)?) }))
}

pub fn fixes(c: &Connection) -> Result<HashMap<String, Stored>> {
    Ok(c.prepare(FIX)?.query_map([], read_fix)?.collect::<Result<_, _>>()?)
}

pub fn fix(c: &Connection, key: &str) -> Result<Option<Stored>> {
    let mut st = c.prepare_cached(&format!("{FIX} WHERE key=?1"))?;
    Ok(st.query_row([key], read_fix).optional()?.map(|x| x.1))
}

/// What else than the files decides how a sprite is processed. Raise the number to process all sprites again.
pub fn fingerprint(info: &Info) -> String {
    format!("sprite 2;{:?}", info.facts)
}

/// An entry's signature with its correction at the end, so that one can change without the other.
pub fn sig(sig: &str, fix: Option<&Stored>) -> String {
    let files = sig.split('+').next().unwrap_or(sig);
    match fix {
        Some(f) => format!("{files}+{:?}", f.fix),
        None => files.to_string(),
    }
}

/// Correct the frames of one indexed sprite, for good. Replaces an earlier correction as a whole; an empty one removes
/// it. Updates the entry and its thumbnail at once. Decodes the sprite's images, so better on a worker thread.
pub fn set_fix(lib: &Library, key: &str, new: &Fix) -> Result<()> {
    let mut c = lib.open()?;
    let Some(mut t) = load_entry(&c, key)? else { bail!("this sprite is not in the index") };
    let drawn = examine(&t)?;
    let (found, px) = (&drawn.0.found, drawn.0.px);
    new.check(found, px)?;
    let stored = (!new.is_empty()).then(|| Stored { fix: new.clone(), px });
    t.correct(stored.clone());
    // an index run may be writing: wait for it before the thumbnail changes
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let drawn = finish(&t, drawn, &lib.thumbs())?;
    tx.execute("DELETE FROM sprite_fix WHERE key=?1", [key])?;
    if let Some(s) = &stored {
        let f = &s.fix;
        tx.execute(
            "INSERT INTO sprite_fix(key, cols, rows, count, fps, px_w, px_h) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![key, f.cols, f.rows, f.count, f.fps, s.px.0, s.px.1],
        )?;
    }
    store(&tx, &t, &Ok(drawn), &|_| {})?;
    tx.commit()?;
    Ok(())
}

/// Back to the detected frames.
pub fn clear_fix(lib: &Library, key: &str) -> Result<()> {
    set_fix(lib, key, &Fix::default())
}

/// An indexed sprite as the folder scan would give it.
fn load_entry(c: &Connection, key: &str) -> Result<Option<Todo>> {
    let id: Option<i64> = c.query_row("SELECT id FROM models WHERE key=?1 AND kind='sprite'", [key], |r| r.get(0)).optional()?;
    let Some((id, d)) = id.and_then(|id| Some((id, db::detail(c, id).transpose()?))) else { return Ok(None) };
    let d = d?;
    let (root_id, root, rel, sig, mtime): (i64, String, String, Option<String>, i64) = c.query_row(
        "SELECT m.root_id, r.path, m.rel, m.sig, coalesce(m.mtime, 0) FROM models m JOIN roots r ON r.id=m.root_id WHERE m.id=?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )?;
    let file = |(path, bytes): &(String, i64)| {
        let ext = crate::model::ext_of(Path::new(path));
        FileInfo { path: path.clone(), rel: rel.clone(), ext, bytes: *bytes as u64, mtime }
    };
    let px = (d.px_w.unwrap_or(0) as u32, d.px_h.unwrap_or(0) as u32);
    let info = Info {
        name: d.name,
        incomplete: d.tags.iter().any(|(t, s)| t == "incomplete" && s == "auto"),
        facts: vec![],
        fix: d.fix,
        found: d.anim_found.or(d.anim).map(|a| (a, px)),
    };
    Ok(Some(Todo {
        key: key.to_string(),
        files: d.files.iter().map(file).collect(),
        sig: sig.unwrap_or_default(),
        root_id,
        root_name: Path::new(&root).file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default(),
        flip: false,
        sprite: Some(info),
    }))
}

impl Todo {
    fn correct(&mut self, fix: Option<Stored>) {
        self.sig = sig(&self.sig, fix.as_ref());
        if let Some(i) = &mut self.sprite {
            i.fix = fix;
        }
    }
}

// ---------------------------------------------------------------- thumbnails and records

struct Drawn {
    /// size of the image file
    px: (u32, u32),
    colors: Vec<&'static str>,
    /// as detected, and with the correction
    found: Anim,
    anim: Anim,
}

/// Keeps the picture with the most visible pixels, because effects often start and end nearly empty.
/// If they are equal, as in GIFs with a background, the one with the most colour changes from pixel to pixel.
#[derive(Default)]
struct Pick(Option<((usize, usize), image::RgbaImage)>);

impl Pick {
    fn see(&mut self, im: image::RgbaImage) {
        let visible = im.pixels().filter(|p| p[3] >= MIN_ALPHA).count();
        let changes = im.as_raw().chunks_exact(4).zip(im.as_raw().chunks_exact(4).skip(1)).filter(|(a, b)| a != b).count();
        if self.0.as_ref().is_none_or(|(n, _)| (visible, changes) > *n) {
            self.0 = Some(((visible, changes), im));
        }
    }
}

/// Shrinks an image to fit `max` pixels. Works on colours multiplied by alpha: the hidden colour of fully
/// transparent pixels would otherwise bleed into the edges.
pub fn shrink(im: image::RgbaImage, max: u32) -> image::RgbaImage {
    let (w, h) = im.dimensions();
    if w.max(h) <= max {
        return im;
    }
    let fit = |a: u32| ((a as f64 * max as f64 / w.max(h) as f64).round() as u32).max(1);
    let pre = image::Rgba32FImage::from_fn(w, h, |x, y| {
        let p = im.get_pixel(x, y).0.map(|c| c as f32 / 255.0);
        image::Rgba([p[0] * p[3], p[1] * p[3], p[2] * p[3], p[3]])
    });
    let small = image::imageops::resize(&pre, fit(w), fit(h), image::imageops::FilterType::Triangle);
    image::RgbaImage::from_fn(small.width(), small.height(), |x, y| {
        let p = small.get_pixel(x, y).0;
        let c = |v: f32| if p[3] > 0.0 { (v / p[3] * 255.0).round().clamp(0.0, 255.0) as u8 } else { 0 };
        image::Rgba([c(p[0]), c(p[1]), c(p[2]), (p[3] * 255.0).round() as u8])
    })
}

/// Reads a sprite's files and finds its frames. Gives the best frame so far, or the image that is still to be cut.
fn examine(t: &Todo) -> Result<(Drawn, Pick, Option<image::RgbaImage>)> {
    let Some(info) = &t.sprite else { bail!("not a sprite") };
    let mut pick = Pick::default();
    let drawn = |px, found: Anim| Drawn { px, colors: vec![], anim: found.clone(), found };
    if t.files.len() > 1 {
        let mut sizes = Vec::new();
        let mut err = None;
        for f in &t.files {
            match image::open(&f.path) {
                Ok(im) => {
                    sizes.push((im.width(), im.height()));
                    pick.see(im.to_rgba8());
                }
                Err(e) => {
                    err.get_or_insert(e);
                }
            }
        }
        let Some(px) = sizes.first().copied() else {
            return Err(err.map_or_else(|| anyhow::anyhow!("no files"), Into::into));
        };
        let size = sizes.iter().fold((0, 0), |m, s| (m.0.max(s.0), m.1.max(s.1)));
        let (ms, loops) = match info.facts.first() {
            Some(Fact::Files { ms, loops, .. }) => (*ms, *loops),
            _ => (anim::DEFAULT_MS, true),
        };
        let frames = anim::Frames::Files(t.files.len() as u32);
        let known = info.found.as_ref().map(|f| &f.0).filter(|a| a.frames == frames && a.size == size);
        let found = known.cloned().unwrap_or_else(|| Anim::plain(anim::Source::Files, size, frames, ms, loops));
        return Ok((drawn(px, found), pick, None));
    }
    let Some(f) = t.files.first() else { bail!("no files") };
    let data = std::fs::read(&f.path)?;
    if let Some(kind) = anim::embedded_in(&data) {
        match anim::embedded(&data, kind, |im| pick.see(im)) {
            Ok(a) => return Ok((drawn(a.size, a), pick, None)),
            Err(e) if kind == anim::Source::Gif => return Err(e),
            // a kind of APNG that can't be played still has a normal image
            Err(_) => pick = Pick::default(),
        }
    }
    let im = image::ImageReader::with_format(std::io::Cursor::new(data), image::ImageFormat::Png).decode()?.to_rgba8();
    let px = im.dimensions();
    let known = info.found.as_ref().filter(|x| x.1 == px).map(|x| x.0.clone());
    let found = known.unwrap_or_else(|| anim::detect(&im, &stem(Path::new(&f.path)), &info.facts));
    Ok((drawn(px, found), pick, Some(im)))
}

/// Applies the correction and saves the thumbnail: the best frame as it is (at most 512 pixels), with its transparency.
fn finish(t: &Todo, (mut d, mut pick, im): (Drawn, Pick, Option<image::RgbaImage>), thumbs: &Path) -> Result<Drawn> {
    if let Some(f) = t.sprite.as_ref().and_then(|i| i.fix.as_ref()) {
        d.anim = f.apply(&d.found, d.px, im.as_ref());
    }
    if let Some(im) = &im {
        anim::cut_all(im, &d.anim).for_each(|f| pick.see(f));
    }
    let Some((_, im)) = pick.0 else { bail!("no frames") };
    // from the full image: thin rain or dust is too faint once it is shrunk
    d.colors = tags::colors(&im, MIN_ALPHA);
    shrink(im, THUMB).save(thumbs.join(index::thumb_name(&t.key)).with_extension("png"))?;
    Ok(d)
}

fn draw(t: &Todo, thumbs: &Path) -> Result<Drawn> {
    finish(t, examine(t)?, thumbs)
}

/// Writes a sprite's index entry.
fn store(c: &Connection, t: &Todo, result: &Result<Drawn, String>, sink: &dyn Fn(Event)) -> Result<()> {
    let Some(info) = &t.sprite else { return Ok(()) };
    let f = &t.files[0];
    let formats = [f.ext.clone()];
    let files: Vec<(String, u64)> = t.files.iter().map(|x| (x.path.clone(), x.bytes)).collect();
    let common = db::Record {
        key: &t.key,
        kind: db::Kind::Sprite,
        path: &f.path,
        format: &f.ext,
        files: &files,
        root_id: t.root_id,
        rel: &f.rel,
        name: &info.name,
        bytes: t.files.iter().map(|x| x.bytes).sum(),
        frames: Some(t.files.len()),
        ..Default::default()
    };
    match result {
        Ok(d) => {
            let mut set = tags::base(&f.rel, &t.root_name, &info.name, &formats);
            set.add(if d.anim.len() > 1 { "animated" } else { "static" }, "auto");
            if info.incomplete {
                set.add("incomplete", "auto");
            }
            if info.fix.as_ref().is_some_and(|f| f.outdated(d.px)) {
                set.add("check-frames", "auto");
            }
            set.add_colors(&d.colors);
            let mut text = String::new();
            for clip in &d.anim.clips {
                for w in std::iter::once(clip.name.clone()).chain(tags::words(&clip.name)) {
                    text += &w;
                    text.push(' ');
                }
            }
            db::upsert(
                c,
                &db::Record {
                    sig: &t.sig,
                    mtime: t.files.iter().map(|x| x.mtime).max().unwrap_or(0),
                    px: Some(d.px),
                    frames: Some(d.anim.len()),
                    anim: Some(&d.anim.to_text()),
                    anim_found: (d.anim != d.found).then(|| d.found.to_text()).as_deref(),
                    thumb: Some(&index::thumb_name(&t.key)),
                    tags: &set.tags,
                    text: text.trim(),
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
}

/// Make thumbnails and index entries for new and changed sprites. Returns (finished, failed).
pub fn index_all(
    lib: &Library,
    o: &Opts,
    conn: &mut Connection,
    todo: &[Todo],
    sink: &dyn Fn(Event),
    cancel: &AtomicBool,
) -> Result<(usize, usize)> {
    let thumbs = lib.thumbs();
    let save = |c: &Connection, t: &Todo, result: Result<Drawn, String>| {
        let now = fix(c, &t.key)?;
        if t.sprite.as_ref().is_some_and(|i| i.fix != now) {
            // corrected while this run was going on
            let mut t = t.clone();
            t.correct(now);
            let result = draw(&t, &thumbs).map_err(|e| format!("{e:#}"));
            return store(c, &t, &result, sink);
        }
        store(c, t, &result, sink)
    };
    index::run_jobs(conn, o.threads, todo, "Sprites", |t| draw(t, &thumbs), save, sink, cancel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn set(keys: &[&str]) -> HashSet<String> {
        keys.iter().map(|s| s.to_string()).collect()
    }

    fn file(name: &str) -> FileInfo {
        let ext = name.rsplit('.').next().unwrap().to_lowercase();
        FileInfo { path: format!(r"D:\Art\Hero\{name}"), rel: format!("Hero/{name}"), ext, bytes: 1, mtime: 0 }
    }

    /// (name, animated, incomplete, files) of each entry; every image is 16x16 but the ones named in `odd`.
    fn run(names: &[&str], grouped: &[&str], ungrouped: &[&str], odd: &[&str]) -> Vec<(String, bool, bool, Vec<String>)> {
        let base = |p: &str| p.rsplit('\\').next().unwrap().to_string();
        let size = |p: &Path| Some(if odd.contains(&base(&p.to_string_lossy()).as_str()) { (8, 8) } else { (16, 16) });
        let mut v: Vec<_> = group(names.iter().map(|n| file(n)).collect(), &set(grouped), &set(ungrouped), size)
            .into_iter()
            .map(|e| (e.info.name, e.files.len() > 1, e.info.incomplete, e.files.iter().map(|f| base(&f.path)).collect()))
            .collect();
        v.sort();
        v
    }

    fn singles(names: &[&str]) -> Vec<(String, bool, bool, Vec<String>)> {
        names.iter().map(|n| (n.trim_end_matches(".png").to_string(), false, false, vec![n.to_string()])).collect()
    }

    fn seq(name: &str, incomplete: bool, files: &[&str]) -> Vec<(String, bool, bool, Vec<String>)> {
        vec![(name.to_string(), true, incomplete, files.iter().map(|s| s.to_string()).collect())]
    }

    const WALK: &str = r"sprite-seq:d:\art\hero\walk_";

    #[test]
    fn orders_by_number() {
        assert_eq!(run(&["walk_10.png", "Walk_8.png", "walk_9.png"], &[], &[], &[]), seq("Walk", false, &["Walk_8.png", "walk_9.png", "walk_10.png"]));
        assert_eq!(run(&["walk_010.png", "walk_009.png", "walk_008.png"], &[], &[], &[]).len(), 1);
    }

    #[test]
    fn not_a_sequence() {
        for names in [
            &["walk_1.png", "walk_2.png", "walk_4.png"][..],
            &["walk_1.png", "walk_2.png"],
            // the same number twice
            &["walk_01.png", "walk_1.png", "walk_2.png", "walk_3.png"],
            // other prefixes
            &["walk01.png", "walk_02.png", "walk_03.png"],
            // too long for a frame number
            &["a99999999999999999999997.png", "a99999999999999999999998.png", "a99999999999999999999999.png"],
            &["bg_1280x720.png", "bg_1920x1080.png", "bg_640x360.png"],
            &["fire_strip4.png", "ice_strip4.png", "mud_strip4.png"],
        ] {
            assert_eq!(run(names, &[], &[], &[]), singles(names));
        }
        let names = ["walk_1.png", "walk_2.png", "walk_3.png"];
        assert_eq!(run(&names, &[], &[], &["walk_2.png"]), singles(&names));
        assert_eq!(run(&names, &[WALK], &[WALK], &[]), singles(&names));
    }

    #[test]
    fn known_sequence_stays_together() {
        assert_eq!(run(&["walk_1.png", "walk_3.png"], &[WALK], &[], &[]), seq("walk", true, &["walk_1.png", "walk_3.png"]));
        let names = ["walk_1.png", "walk_2.png", "walk_3.png"];
        assert_eq!(run(&names, &[WALK], &[], &["walk_2.png"]), seq("walk", true, &names));
        assert_eq!(run(&names, &[WALK], &[], &[]), seq("walk", false, &names));
        assert_eq!(run(&["walk_1.png"], &[WALK], &[], &[]), singles(&["walk_1.png"]));
    }

    #[test]
    fn digits_only_take_the_folder_name() {
        let names = ["1.png", "2.png", "3.png"];
        assert_eq!(run(&names, &[], &[], &[]), seq("Hero", false, &names));
        let e = group(names.iter().map(|n| file(n)).collect(), &set(&[]), &set(&[]), |_| Some((1, 1)));
        assert_eq!(e[0].key, r"sprite-seq:d:\art\hero\");
    }

    #[test]
    fn shrinks_without_fringes() {
        // left half opaque red, right half transparent with green underneath
        let im = image::RgbaImage::from_fn(1001, 100, |x, _| image::Rgba(if x < 500 { [255, 0, 0, 255] } else { [0, 255, 0, 0] }));
        let s = shrink(im.clone(), 512);
        assert_eq!(s.dimensions(), (512, 51));
        assert!(s.pixels().all(|p| p[1] == 0 && (p[3] == 0 || p[0] >= 254)));
        assert_eq!(shrink(im.clone(), 1001), im);
    }

    struct Temp(PathBuf);
    impl Temp {
        fn new(name: &str) -> Temp {
            let d = std::env::temp_dir().join(format!("assettray-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            Temp(dunce::canonicalize(d).unwrap())
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn png(p: &Path, w: u32, h: u32, color: [u8; 4]) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        image::RgbaImage::from_pixel(w, h, image::Rgba(color)).save(p).unwrap();
    }

    #[test]
    fn index_folder() {
        let tmp = Temp::new("sprites");
        let art = tmp.0.join("Art");
        const RED: [u8; 4] = [255, 0, 0, 255];
        png(&art.join("Hero/walk_1.png"), 16, 8, [0, 255, 0, 0]); // empty first frame
        for i in 2..=4 {
            png(&art.join(format!("Hero/walk_{i}.png")), 16, 8, RED);
        }
        png(&art.join("chair.png"), 1024, 256, RED);
        png(&art.join("tex/wood.png"), 4, 4, RED);
        std::fs::write(art.join("chair.obj"), "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n").unwrap();
        std::fs::write(art.join("broken.png"), b"no image").unwrap();
        std::fs::write(art.join(crate::textures::MANIFESTS[0]), r#"{"base":"tex","models":{"chair":[["wood.png","used",""]]}}"#).unwrap();

        let lib = Library { dir: tmp.0.join("lib") };
        let run = || index::run(&lib, &Opts { ai: false, ..Default::default() }, &|_| {}, &AtomicBool::new(false)).unwrap();
        let c = lib.open().unwrap();
        let path = art.to_string_lossy().to_string();
        assert!(db::add_root(&c, &path, false, db::Kinds::Sprites).unwrap());
        let root = db::roots(&c).unwrap()[0].id;
        let names = |q: &str| db::search(&c, q, 100).unwrap().into_iter().map(|h| h.name).collect::<Vec<_>>();
        let one = |q: &str| {
            let h = db::search(&c, q, 100).unwrap();
            assert_eq!(h.len(), 1, "{q}");
            (h[0].id, db::detail(&c, h[0].id).unwrap().unwrap())
        };

        assert_eq!(run(), "√ 4 sprites rendered, 0 up to date, 1 could not be read");
        // only the unreadable file is tried again, as with models
        assert_eq!(run(), "√ 1 sprites rendered, 3 up to date, 1 could not be read");
        assert_eq!(names("error"), ["broken"]);
        // (the "removed" count only knows entries with a thumbnail)
        std::fs::remove_file(art.join("broken.png")).unwrap();
        assert_eq!(run(), "√ 0 rendered, 3 up to date");
        db::set_root_flip(&c, root, true).unwrap();
        assert_eq!(run(), "√ 0 rendered, 3 up to date");

        assert_eq!(names("kind:sprite"), ["chair", "walk", "wood"]);
        assert_eq!(db::search(&c, "", 9).unwrap().iter().map(|h| h.frames).collect::<Vec<_>>(), [1, 4, 1]);
        assert!(any_in(&art) && !any_in(&lib.dir.join("thumbs").join("none")));
        assert_eq!(names("-kind:model").len(), 3);
        assert!(names("kind:model").is_empty() && names("verts<5000").is_empty() && names("width<1").is_empty());
        let (id, d) = one("animated color:red folder:hero format:png");
        assert_eq!((d.kind, d.px_w, d.px_h, d.frames, d.files.len()), (db::Kind::Sprite, Some(16), Some(8), Some(4), 4));
        assert_eq!(d.path, art.join(r"Hero\walk_1.png").to_string_lossy());
        assert_eq!(d.bytes, d.files.iter().map(|f| f.1).sum::<i64>());
        let thumb = |d: &db::Detail| lib.thumbs().join(format!("{}.png", d.thumb.as_ref().unwrap()));
        assert_eq!(image::open(thumb(&d)).unwrap().to_rgba8().get_pixel(0, 0).0, RED);
        let (_, chair) = one("chair static");
        assert_eq!((chair.px_w, chair.px_h, chair.frames), (Some(1024), Some(256), Some(1)));
        assert_eq!(size(&thumb(&chair)), Some((512, 128)));

        // the group's tags survive a lost frame, and being split and put together again
        db::add_user_tag(&c, id, "mine").unwrap();
        std::fs::remove_file(art.join("Hero/walk_2.png")).unwrap();
        assert_eq!(run(), "√ 1 sprites rendered, 2 up to date");
        assert_eq!(one("mine incomplete").1.frames, Some(3));
        png(&art.join("Hero/walk_2.png"), 16, 8, RED);
        run();
        assert!(names("incomplete").is_empty());
        ungroup(&c, &d.key).unwrap();
        run();
        assert_eq!(names("walk"), ["walk_1", "walk_2", "walk_3", "walk_4"]);
        assert!(names("mine").is_empty() && !thumb(&d).exists());
        let frame = art.join("Hero/walk_3.png").to_string_lossy().to_string();
        assert_eq!(ungrouped_key(&c, &frame).unwrap().as_ref(), Some(&d.key));
        assert_eq!(ungrouped_key(&c, &chair.path).unwrap(), None);
        regroup(&c, &d.key).unwrap();
        run();
        assert_eq!(names("mine"), ["walk"]);

        // back to models only: nothing of the sprites is left
        std::fs::remove_file(art.join("chair.obj")).unwrap();
        db::set_root_kinds(&c, root, db::Kinds::Models).unwrap();
        run();
        assert!(names("").is_empty());
        assert_eq!(std::fs::read_dir(lib.thumbs()).unwrap().count(), 0);
    }

    /// A library with one folder of sprites.
    struct Shelf {
        tmp: Temp,
        lib: Library,
        c: Connection,
    }

    impl Shelf {
        fn new(name: &str) -> Shelf {
            let tmp = Temp::new(name);
            let lib = Library { dir: tmp.0.join("lib") };
            let c = lib.open().unwrap();
            std::fs::create_dir_all(tmp.0.join("a/art")).unwrap();
            let s = Shelf { tmp, lib, c };
            s.add();
            s
        }
        fn add(&self) {
            db::add_root(&self.c, &self.art().to_string_lossy(), false, db::Kinds::Sprites).unwrap();
        }
        fn art(&self) -> PathBuf {
            self.tmp.0.join("a").join("art")
        }
        fn run(&self) -> String {
            index::run(&self.lib, &Opts { ai: false, ..Default::default() }, &|_| {}, &AtomicBool::new(false)).unwrap()
        }
        fn write(&self, name: &str, text: &str) {
            std::fs::write(self.art().join(name), text).unwrap();
        }
        fn get(&self, file: &str) -> db::Detail {
            let id = find(&self.c, &self.art().join(file)).unwrap().unwrap_or_else(|| panic!("{file}"));
            db::detail(&self.c, id).unwrap().unwrap()
        }
        fn has(&self, file: &str, tag: &str) -> bool {
            self.get(file).tags.iter().any(|t| t.0 == tag)
        }
        fn sig(&self, file: &str) -> String {
            self.c.query_row("SELECT sig FROM models WHERE key=?1", [self.get(file).key], |r| r.get(0)).unwrap()
        }
        fn thumb(&self, file: &str) -> image::RgbaImage {
            image::open(self.lib.thumbs().join(self.get(file).thumb.unwrap() + ".png")).unwrap().to_rgba8()
        }
        fn fix(&self, file: &str, cols: u32, rows: u32, fps: f32) -> Result<()> {
            let some = |n: u32| (n > 0).then_some(n);
            set_fix(&self.lib, &self.get(file).key, &Fix { cols: some(cols), rows: some(rows), count: None, fps: (fps > 0.0).then_some(fps) })
        }
    }

    const GREEN: image::Rgba<u8> = image::Rgba([0, 255, 0, 255]);

    /// Cells of 16 pixels in a row; the second is filled, the others hold one dot.
    fn strip(p: &Path, n: u32) {
        let px = |x: u32, y| if x / 16 == 1 || (x % 16, y) == (8, 8) { GREEN } else { image::Rgba([0; 4]) };
        image::RgbaImage::from_fn(n * 16, 16, px).save(p).unwrap();
    }

    fn gif(p: &Path, colors: &[[u8; 4]]) {
        let mut e = image::codecs::gif::GifEncoder::new(std::fs::File::create(p).unwrap());
        for c in colors {
            let im = image::RgbaImage::from_pixel(8, 8, image::Rgba(*c));
            e.encode_frame(image::Frame::from_parts(im, 0, 0, image::Delay::from_numer_denom_ms(50, 1))).unwrap();
        }
    }

    #[test]
    fn picks_the_fullest() {
        let im = |bg: [u8; 4], dots: u32| image::RgbaImage::from_fn(16, 16, |x, y| if x % 2 == 1 && y < dots { GREEN } else { image::Rgba(bg) });
        for bg in [[0; 4], [9, 9, 9, 255]] {
            let mut p = Pick::default();
            [0, 3, 7, 2, 0].into_iter().for_each(|n| p.see(im(bg, n)));
            assert_eq!(p.0.unwrap().1, im(bg, 7));
        }
    }

    #[test]
    fn index_frames() {
        let s = Shelf::new("frames");
        let art = s.art();
        for name in ["run.png", "fall.png", "jump_strip4.png", "tiles.png"] {
            strip(&art.join(name), 4);
        }
        png(&art.join("walk.png"), 8, 8, [255, 0, 0, 255]);
        gif(&art.join("walk.gif"), &[[0, 0, 255, 255], [255, 0, 0, 255]]);
        gif(&art.join("one.gif"), &[[0, 0, 255, 255]]);
        for i in 1..=3 {
            gif(&art.join(format!("num_{i}.gif")), &[[0, 0, 255, 255]]);
            png(&art.join(format!("seq_{i}.png")), 8, 8, [255, 0, 0, 255]);
        }
        std::fs::write(art.join("bad.gif"), "GIF89a").unwrap();
        let json = |ms: u32, clip: &str| {
            format!(r#"{{"list":[{{"image":"run.png","frameWidth":16,"frameHeight":16,"ms":{ms},"animations":[{{"name":"{clip}","start":0,"end":3}}]}},
                {{"image":"fall.png","w":16,"h":16,"frames":4}}, {{"ms":40,"pngs":["seq_1.png","seq_2.png","seq_3.png"]}}]}}"#)
        };
        s.write("pack.json", &json(70, "sprintFast"));
        assert_eq!(s.run(), "√ 12 sprites rendered, 0 up to date, 1 could not be read");
        assert_eq!(s.run(), "√ 1 sprites rendered, 11 up to date, 1 could not be read");
        std::fs::remove_file(art.join("bad.gif")).unwrap();

        // png and gif of one name are two entries
        assert_ne!(s.get("walk.png").key, s.get("walk.gif").key);
        assert!(s.get("walk.png").key.ends_with(r"art\walk") && s.get("walk.gif").key.ends_with(r"art\walk.gif"));
        let facts = |f: &str| {
            let d = s.get(f);
            let a = d.anim.unwrap();
            (a.source.as_str(), d.frames.unwrap(), a.even_ms(), d.tags.iter().any(|t| t.0 == "animated"), d.files.len())
        };
        assert_eq!(facts("run.png"), ("json", 4, Some(70.0), true, 1));
        assert_eq!(facts("jump_strip4.png"), ("name", 4, Some(anim::DEFAULT_MS), true, 1));
        assert_eq!(facts("walk.gif"), ("gif", 2, Some(50.0), true, 1));
        assert_eq!(facts("one.gif"), ("gif", 1, None, false, 1));
        assert_eq!(facts("num_1.gif"), ("gif", 1, None, false, 1));
        assert_eq!(facts("seq_1.png"), ("files", 3, Some(40.0), true, 3));
        assert_eq!(facts("walk.png"), ("still", 1, None, false, 1));
        assert_eq!(facts("tiles.png").1, 1);
        let d = s.get("run.png");
        assert_eq!((d.px_w, d.px_h, d.anim.unwrap().size), (Some(64), Some(16), (16, 16)));
        // the fullest frame; of a mere picture all of it
        assert_eq!(s.thumb("run.png"), image::RgbaImage::from_pixel(16, 16, GREEN));
        assert_eq!(s.thumb("tiles.png").width(), 64);
        assert!(s.has("walk.gif", "format:gif"));
        let find = |q: &str| db::search(&s.c, q, 9).unwrap().iter().map(|h| (h.name.clone(), h.frames, h.files)).collect::<Vec<_>>();
        assert_eq!(find("sprint fast"), [("run".to_string(), 4, 1)]);

        // only what the JSON says differently is processed again
        let run = s.sig("run.png");
        s.write("pack.json", &json(90, "sprint").replace("list", "all"));
        assert_eq!(s.run(), "√ 1 sprites rendered, 10 up to date");
        assert_ne!(s.sig("run.png"), run);
        assert_eq!(facts("run.png").2, Some(90.0));
        std::fs::remove_file(art.join("pack.json")).unwrap();
        assert_eq!(s.run(), "√ 3 sprites rendered, 8 up to date");
        assert_eq!((facts("run.png").1, facts("seq_1.png").2), (1, Some(anim::DEFAULT_MS)));
        // a JSON above the added folder
        std::fs::write(s.tmp.0.join("a/pack.json"), r#"{"image":"art/run.png","frames":4,"w":16,"h":16}"#).unwrap();
        assert_eq!(s.run(), "√ 1 sprites rendered, 10 up to date");
        assert_eq!(facts("run.png").0, "json");
    }

    #[test]
    fn corrections_stay() {
        let s = Shelf::new("fixes");
        let art = s.art();
        strip(&art.join("run.png"), 4);
        strip(&art.join("jump_strip4.png"), 4);
        gif(&art.join("walk.gif"), &[[0, 0, 255, 255], [255, 0, 0, 255]]);
        for i in 1..=3 {
            png(&art.join(format!("seq_{i}.png")), 8, 8, [255, 0, 0, 255]);
        }
        s.write("run.json", r#"{"image":"run.png","frameWidth":16,"frameHeight":16,"animations":[{"name":"gallop","start":0,"end":1},{"name":"stop","start":2,"end":3}]}"#);
        s.run();
        let id = find(&s.c, &art.join("run.png")).unwrap().unwrap();
        db::add_user_tag(&s.c, id, "mine").unwrap();
        let fresh = s.get("run.png");
        assert_eq!((fresh.anim.as_ref().unwrap().clips.len(), &fresh.anim_found, &fresh.fix), (2, &None, &None));
        let search = |q: &str| db::search(&s.c, q, 9).unwrap().len();

        // at once, without an index run, and the next run agrees
        s.fix("run.png", 2, 1, 0.0).unwrap();
        let d = s.get("run.png");
        let a = d.anim.unwrap();
        assert_eq!((a.source.as_str(), a.len(), a.size, a.clips.len()), ("user", 2, (32, 16), 1));
        assert_eq!((d.anim_found, d.frames, d.fix.unwrap().px, d.check_frames), (fresh.anim.clone(), Some(2), (64, 16), false));
        assert_eq!((s.thumb("run.png").dimensions(), s.has("run.png", "mine"), search("gallop")), ((32, 16), true, 0));
        assert_eq!(s.run(), "√ 0 rendered, 4 up to date");
        // the speed alone keeps the clips
        s.fix("run.png", 0, 0, 5.0).unwrap();
        let a = s.get("run.png").anim.unwrap();
        assert_eq!((a.clips.len(), a.even_ms(), search("gallop")), (2, Some(200.0), 1));
        // not an animation, whatever the JSON or name says
        for f in ["run.png", "jump_strip4.png"] {
            s.fix(f, 1, 1, 0.0).unwrap();
            assert!(s.has(f, "static") && !s.has(f, "animated"));
            assert_eq!((s.get(f).frames, s.thumb(f).width()), (Some(1), 64));
        }
        // a rejected one changes nothing
        let before = s.sig("run.png");
        assert!(s.fix("run.png", 65, 1, 0.0).unwrap_err().to_string().contains("smaller than a pixel"));
        assert!(set_fix(&s.lib, "sprite:none", &Fix::default()).is_err());
        assert_eq!((s.sig("run.png"), s.get("run.png").frames), (before, Some(1)));
        clear_fix(&s.lib, &fresh.key).unwrap();
        let d = s.get("run.png");
        assert_eq!((&d.anim, d.anim_found, d.fix, d.tags), (&fresh.anim, None, None, fresh.tags));
        assert_eq!(s.run(), "√ 0 rendered, 4 up to date");

        // files and GIFs: only the speed
        for f in ["seq_2.png", "walk.gif"] {
            assert!(s.fix(f, 2, 1, 0.0).is_err());
            s.fix(f, 0, 0, 20.0).unwrap();
            assert_eq!(s.get(f).anim.unwrap().even_ms(), Some(50.0));
        }
        s.fix("run.png", 2, 1, 10.0).unwrap();
        let all = || ["run.png", "jump_strip4.png", "seq_1.png", "walk.gif"].map(|f| s.get(f).anim.unwrap());
        let now = all();
        index::run(&s.lib, &Opts { ai: false, force: true, ..Default::default() }, &|_| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!(all(), now);
        // split and put together again
        let seq = s.get("seq_1.png").key;
        ungroup(&s.c, &seq).unwrap();
        s.run();
        assert_eq!(s.get("seq_1.png").fix, None);
        regroup(&s.c, &seq).unwrap();
        s.run();
        assert_eq!(all(), now);
        // the folder removed and added again
        index::delete_thumbs(&s.lib, &db::remove_root(&s.c, db::roots(&s.c).unwrap()[0].id).unwrap());
        assert!(find(&s.c, &art.join("run.png")).unwrap().is_none());
        s.add();
        assert_eq!(s.run(), "√ 4 sprites rendered, 0 up to date");
        assert_eq!(all(), now);

        // another image size: kept, to be checked
        strip(&art.join("run.png"), 6);
        s.run();
        let d = s.get("run.png");
        assert_eq!((d.check_frames, d.frames, d.anim.unwrap().size, s.has("run.png", "check-frames")), (true, Some(2), (48, 16), true));
        s.fix("run.png", 6, 1, 0.0).unwrap();
        assert!(!s.get("run.png").check_frames && !s.has("run.png", "check-frames"));
        assert_eq!(s.run(), "√ 0 rendered, 4 up to date");
    }

    /// A correction made while an index run is under way is not overwritten by what the run knew at its start.
    #[test]
    fn corrected_during_a_run() {
        let s = Shelf::new("race");
        strip(&s.art().join("run.png"), 4);
        s.run();
        let mut t = load_entry(&s.c, &s.get("run.png").key).unwrap().unwrap();
        t.sig = "old".into();
        s.fix("run.png", 4, 1, 0.0).unwrap();
        let mut c = s.lib.open().unwrap();
        index_all(&s.lib, &Opts::default(), &mut c, &[t], &|_| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!(s.get("run.png").frames, Some(4));
        assert!(s.sig("run.png").starts_with("old+"));
    }

    /// A library as the version before made it: sprites are processed again once, everything of the user stays.
    #[test]
    fn upgrade_from_step_1() {
        let s = Shelf::new("step1");
        let art = s.art();
        strip(&art.join("jump_strip4.png"), 4);
        for i in 1..=3 {
            png(&art.join(format!("seq_{i}.png")), 8, 8, [255, 0, 0, 255]);
        }
        s.run();
        let seq = s.get("seq_1.png").key;
        ungroup(&s.c, &seq).unwrap();
        s.run();
        db::add_user_tag(&s.c, find(&s.c, &art.join("jump_strip4.png")).unwrap().unwrap(), "mine").unwrap();
        s.c.execute_batch(
            r"DROP TABLE sprite_fix; ALTER TABLE models DROP COLUMN anim; ALTER TABLE models DROP COLUMN anim_found;
            UPDATE models SET sig='0123456789abcdef', frames=1;
            INSERT INTO roots(id, path, flip, added) VALUES(50, 'D:\none', 1, 1);
            INSERT INTO models(id, key, path, root_id, name, sig, flip, verts, thumb, files) VALUES(70, 'd:\none\chair', 'D:\none\chair.glb', 50, 'chair', 'abc', 1, 3, 'f0', '');
            INSERT INTO ai_tags VALUES('d:\none\chair', 'ai:chair', 0.5);",
        )
        .unwrap();
        let c = s.lib.open().unwrap();
        assert_eq!(c.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
        let d = s.get("jump_strip4.png");
        assert_eq!((d.anim, d.fix, d.frames), (None, None, Some(1)));
        // correcting works before the next index run, too
        s.fix("jump_strip4.png", 2, 1, 0.0).unwrap();
        assert_eq!(s.get("jump_strip4.png").frames, Some(2));
        clear_fix(&s.lib, &d.key).unwrap();
        assert_eq!(s.run(), "√ 4 sprites rendered, 0 up to date");
        assert_eq!(s.run(), "√ 0 rendered, 4 up to date");
        assert!(s.has("jump_strip4.png", "mine") && s.has("jump_strip4.png", "animated"));
        assert_eq!(ungrouped(&c).unwrap(), set(&[&seq]));
        assert_eq!(db::known(&c, 50).unwrap()[r"d:\none\chair"], ("abc".to_string(), true));
        assert_eq!(c.query_row("SELECT count(*) FROM ai_tags", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    }

    /// chair.png and chair.obj are two entries; the model's listed texture is none. Needs a GPU.
    #[test]
    fn index_both() {
        let tmp = Temp::new("both");
        let art = tmp.0.join("art");
        for f in ["chair.png", "tex/wood.png", "tex/other.png"] {
            png(&art.join(f), 4, 4, [0, 0, 255, 255]);
        }
        std::fs::write(art.join("chair.obj"), "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n").unwrap();
        std::fs::write(art.join(crate::textures::MANIFESTS[0]), r#"{"base":"tex","models":{"chair":[["wood.png","used",""]]}}"#).unwrap();
        let lib = Library { dir: tmp.0.join("lib") };
        let run = || index::run(&lib, &Opts { ai: false, ..Default::default() }, &|_| {}, &AtomicBool::new(false)).unwrap();
        let c = lib.open().unwrap();
        db::add_root(&c, &art.to_string_lossy(), true, db::Kinds::Both).unwrap();
        assert_eq!(run(), "√ 1 models and 2 sprites rendered, 0 up to date");
        assert_eq!(run(), "√ 0 rendered, 3 up to date");
        let hits = db::search(&c, "chair", 10).unwrap();
        assert_eq!(hits.len(), 2);
        assert_ne!(hits[0].thumb, hits[1].thumb);
        assert_eq!(db::search(&c, "kind:model verts<5000", 10).unwrap().len(), 1);
        let n = |ext: &str| std::fs::read_dir(lib.thumbs()).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().ends_with(ext)).count();
        assert_eq!((n(".jpg"), n(".png")), (2, 2));
    }
}
