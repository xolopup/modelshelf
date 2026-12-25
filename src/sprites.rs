//! 2D sprites: which images belong together (numbered frame files), their thumbnails and tags.
//! A sprite is an entry of its own and never merges with a model of the same name: chair.png has the key
//! `sprite:<path without extension>`, the frames walk_01.png walk_02.png ... share `sprite-seq:<folder>\walk_`.
use crate::index::{self, Event, FileInfo, Library, Opts, Todo, THUMB};
use crate::{db, tags};
use anyhow::Result;
use rayon::prelude::*;
use rusqlite::{Connection, OptionalExtension};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::atomic::AtomicBool;

pub const EXTENSIONS: [&str; 1] = ["png"];

const SEQ: &str = "sprite-seq:";
/// Fewer numbered files than this are separate sprites (icon_1, icon_2).
const MIN_FRAMES: usize = 3;
/// Pixels fainter than this (of 255) don't count for the colour tags. Low, because effects are often see-through.
const MIN_ALPHA: u8 = 32;

/// What the index needs to know about a sprite besides its files.
#[derive(Clone, Debug, PartialEq)]
pub struct Info {
    pub name: String,
    /// made of numbered frame files
    pub animated: bool,
    /// a known sequence that lost a frame, or whose frames no longer match
    pub incomplete: bool,
}

pub struct Entry {
    pub key: String,
    /// the frames in order, or the one image
    pub files: Vec<FileInfo>,
    pub info: Info,
}

/// `walk_01` -> (`walk_`, 1). None without a number at the end, or if it is too long to be a frame number.
fn split_number(stem: &str) -> Option<(&str, u64)> {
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
        match seq_key(Path::new(&f.path)) {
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
            Ok(Entry { key, files, info: Info { name, animated: true, incomplete: !whole } })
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
        let info = Info { name: stem(path), animated: false, incomplete: false };
        Entry { key: format!("sprite:{}", db::model_key(path)), files: vec![f], info }
    }));
    out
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

// ---------------------------------------------------------------- thumbnails and records

struct Drawn {
    size: (u32, u32),
    colors: Vec<&'static str>,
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

/// Saves the thumbnail: the image as it is (at most 512 pixels), with its transparency.
/// Of an animation the frame with the most visible pixels, because effects often start and end nearly empty.
fn draw(t: &Todo, thumbs: &Path) -> Result<Drawn> {
    let mut first = None;
    let mut shown: Option<(usize, image::RgbaImage)> = None;
    let mut err = None;
    for f in &t.files {
        match image::open(&f.path) {
            Ok(im) => {
                let im = im.to_rgba8();
                first.get_or_insert(im.dimensions());
                let visible = im.pixels().filter(|p| p[3] >= MIN_ALPHA).count();
                if shown.as_ref().is_none_or(|(n, _)| visible > *n) {
                    shown = Some((visible, im));
                }
            }
            Err(e) => {
                err.get_or_insert(e);
            }
        }
    }
    let (Some(size), Some((_, im))) = (first, shown) else {
        return Err(err.map_or_else(|| anyhow::anyhow!("no files"), Into::into));
    };
    // from the full image: thin rain or dust is too faint once it is shrunk
    let colors = tags::colors(&im, MIN_ALPHA);
    shrink(im, THUMB).save(thumbs.join(index::thumb_name(&t.key)).with_extension("png"))?;
    Ok(Drawn { size, colors })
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
        match &result {
            Ok(d) => {
                let mut set = tags::base(&f.rel, &t.root_name, &info.name, &formats);
                set.add(if info.animated { "animated" } else { "static" }, "auto");
                if info.incomplete {
                    set.add("incomplete", "auto");
                }
                set.add_colors(&d.colors);
                db::upsert(
                    c,
                    &db::Record {
                        sig: &t.sig,
                        mtime: t.files.iter().map(|x| x.mtime).max().unwrap_or(0),
                        px: Some(d.size),
                        thumb: Some(&index::thumb_name(&t.key)),
                        tags: &set.tags,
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
            .map(|e| (e.info.name, e.info.animated, e.info.incomplete, e.files.iter().map(|f| base(&f.path)).collect()))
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
            let d = std::env::temp_dir().join(format!("modelshelf-{name}-{}", std::process::id()));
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
        std::fs::write(art.join(crate::textures::MANIFEST), r#"{"base":"tex","models":{"chair":[["wood.png","used",""]]}}"#).unwrap();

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

    /// chair.png and chair.obj are two entries; the model's listed texture is none. Needs a GPU.
    #[test]
    fn index_both() {
        let tmp = Temp::new("both");
        let art = tmp.0.join("art");
        for f in ["chair.png", "tex/wood.png", "tex/other.png"] {
            png(&art.join(f), 4, 4, [0, 0, 255, 255]);
        }
        std::fs::write(art.join("chair.obj"), "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n").unwrap();
        std::fs::write(art.join(crate::textures::MANIFEST), r#"{"base":"tex","models":{"chair":[["wood.png","used",""]]}}"#).unwrap();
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
