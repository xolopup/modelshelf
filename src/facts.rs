//! What JSON files next to the images say about their frames: Aseprite and TexturePacker exports, and the lists that
//! asset packs bring along in their own formats. Nothing here opens an image or follows a path: a file named in a JSON
//! only counts if the folder scan found it.
use crate::anim::{Anim, Cell, Clip, DEFAULT_MS, Frames, MAX_FRAMES, Source, fps_ms, round_ms};
use crate::index::FileInfo;
use crate::sprites;
use rayon::prelude::*;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Bigger JSON files are not read.
pub const MAX_BYTES: u64 = 16 << 20;
/// Trimmed frames can claim any size; more than this is a mistake.
const MAX_SIDE: u32 = 8192;

/// What one JSON says about one image, or about a folder or list of frame files.
#[derive(Clone, Debug, PartialEq)]
pub enum Fact {
    /// frames anywhere in the image (Aseprite, TexturePacker)
    Atlas { image: Option<(u32, u32)>, size: (u32, u32), cells: Vec<Cell>, clips: Vec<Clip> },
    Sheet(Sheet),
    /// numbered files
    Files { count: Option<u32>, ms: f32, loops: bool },
}

/// A sheet of equal cells, as far as a pack's list describes it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sheet {
    w: Option<u32>,
    h: Option<u32>,
    /// `w` and `h` could also mean the whole image ("width")
    vague: bool,
    cols: Option<u32>,
    rows: Option<u32>,
    count: Option<u32>,
    /// it names frames, a speed or clips. Without, the cells may be those of a tileset
    moves: bool,
    ms: Option<f32>,
    loops: Option<bool>,
    clips: Vec<Part>,
}

/// An entry of a sheet's `animations`.
#[derive(Clone, Debug, PartialEq)]
struct Part {
    name: String,
    frames: Vec<u32>,
    ms: Option<f32>,
    loops: Option<bool>,
}

impl Fact {
    /// The animation in an image of this size. None if the fact is about something else.
    pub fn fit(&self, image: (u32, u32)) -> Option<Anim> {
        match self {
            Fact::Atlas { image: claimed, size, cells, clips } => {
                let inside = |c: &Cell| {
                    let (w, h) = if c.rotated { (c.h, c.w) } else { (c.w, c.h) };
                    c.x as u64 + w as u64 <= image.0 as u64 && c.y as u64 + h as u64 <= image.1 as u64
                };
                if claimed.is_some_and(|s| s != image) || !cells.iter().all(inside) {
                    return None;
                }
                if cells.len() < 2 {
                    return Some(Anim::still(Source::Json, image));
                }
                let frames = as_grid(image, *size, cells).unwrap_or_else(|| Frames::Cells(cells.clone()));
                Some(Anim { source: Source::Json, size: *size, frames, clips: clips.clone(), guess: None })
            }
            Fact::Sheet(s) if s.moves => s.fit(image),
            _ => None,
        }
    }

    /// Columns and rows of a sheet that doesn't say whether it is an animation.
    pub fn cells_only(&self, image: (u32, u32)) -> Option<(u32, u32)> {
        match self {
            Fact::Sheet(s) if !s.moves => s.cells(image).map(|(c, r, _)| (c, r)).filter(|(c, r)| c * r > 1),
            _ => None,
        }
    }
}

/// Frames that are simply all cells of a grid, in order.
fn as_grid(image: (u32, u32), (w, h): (u32, u32), cells: &[Cell]) -> Option<Frames> {
    if w == 0 || h == 0 || image.0 % w != 0 || image.1 % h != 0 {
        return None;
    }
    let cols = image.0 / w;
    let regular = |(i, c): (usize, &Cell)| *c == Cell { x: i as u32 % cols * w, y: i as u32 / cols * h, w, h, ..Default::default() };
    cells.iter().enumerate().all(regular).then_some(Frames::Grid { cols, rows: image.1 / h, count: cells.len() as u32 })
}

impl Sheet {
    /// Columns, rows and number of frames, if the cells fill the image exactly and hold the frames.
    fn cells(&self, image: (u32, u32)) -> Option<(u32, u32, u32)> {
        // columns from the cell width and the other way round; None = unknown, Err = doesn't fit
        let split = |len: u32, cell: Option<u32>, n: Option<u32>| -> Result<Option<u32>, ()> {
            match (cell, n) {
                (Some(c), n) if c > 0 && len % c == 0 && n.is_none_or(|n| n == len / c) => Ok(Some(len / c)),
                (None, Some(n)) if n > 0 && len % n == 0 => Ok(Some(n)),
                (None, None) => Ok(None),
                _ => Err(()),
            }
        };
        let whole = self.vague && self.count.is_some_and(|n| n > 1) && (self.w, self.h) == (Some(image.0), Some(image.1));
        let (w, h) = if whole { (None, None) } else { (self.w, self.h) };
        let (cols, rows) = (split(image.0, w, self.cols).ok()?, split(image.1, h, self.rows).ok()?);
        let (cols, rows) = match (cols, rows, self.count) {
            (Some(c), Some(r), _) => (c, r),
            (Some(c), None, n) => (c, n.map_or(1, |n| n.div_ceil(c))),
            (None, Some(r), Some(n)) => (n.div_ceil(r), r),
            // only a number of frames: squares in a row or column
            (None, None, Some(n)) if image.0 as u64 == image.1 as u64 * n as u64 => (n, 1),
            (None, None, Some(n)) if image.1 as u64 == image.0 as u64 * n as u64 => (1, n),
            _ => return None,
        };
        if cols == 0 || rows == 0 || image.0 % cols != 0 || image.1 % rows != 0 || cols as u64 * rows as u64 > MAX_FRAMES as u64 {
            return None;
        }
        let count = self.count.unwrap_or(cols * rows);
        // whole rows left over that nobody mentioned: another sheet
        let spare = self.rows.is_none() && self.cols.is_none() && count <= cols * (rows - 1);
        (count > 0 && count <= cols * rows && !spare).then_some((cols, rows, count))
    }

    fn fit(&self, image: (u32, u32)) -> Option<Anim> {
        let (cols, rows, count) = self.cells(image)?;
        if count == 1 {
            // one cell of many is no frame of this image
            return (cols * rows == 1).then(|| Anim::still(Source::Json, image));
        }
        let (ms, loops) = (self.ms.unwrap_or(DEFAULT_MS), self.loops.unwrap_or(true));
        let mut a = Anim::grid(Source::Json, image, (cols, rows, count), ms, loops);
        if !self.clips.is_empty() {
            if self.clips.iter().any(|p| p.frames.iter().any(|f| *f >= count)) {
                return None;
            }
            let clip = |p: &Part| Clip {
                name: p.name.clone(),
                frames: p.frames.clone(),
                ms: vec![p.ms.unwrap_or(ms); p.frames.len()],
                loops: p.loops.unwrap_or(loops),
            };
            a.clips = self.clips.iter().map(clip).collect();
        }
        Some(a)
    }
}

// ---------------------------------------------------------------- reading the files

/// The JSON files directly in a folder.
pub fn jsons_in(dir: &Path) -> Vec<PathBuf> {
    let small = |e: &std::fs::DirEntry| e.metadata().is_ok_and(|m| m.is_file() && m.len() <= MAX_BYTES);
    let hidden = |e: &std::fs::DirEntry| e.file_name().to_string_lossy().starts_with('.');
    let files = std::fs::read_dir(dir).into_iter().flatten().flatten();
    files.filter(|e| !hidden(e) && crate::model::ext_of(&e.path()) == "json" && small(e)).map(|e| e.path()).collect()
}

/// Order of preference: kind of JSON, how far it is from the image, its path and the place in it.
type Rank = (u8, usize, usize, usize);

/// Facts by the lower-case path of the image or folder they are about, the best first.
#[derive(Default)]
pub struct Facts(HashMap<String, Vec<(Rank, Fact)>>);

impl Facts {
    /// Read the JSON files in parallel. Those that are broken or about something else are left out.
    pub fn read(mut files: Vec<PathBuf>, images: &[FileInfo]) -> Facts {
        let mut known: HashSet<String> = images.iter().map(|f| f.path.to_lowercase()).collect();
        let dirs: HashSet<String> = known.iter().filter_map(|p| p.rsplit_once('\\').map(|d| d.0.to_string())).collect();
        known.extend(dirs);
        files.sort();
        let depth = |p: &str| p.matches('\\').count();
        let found: Vec<Vec<(String, u8, Fact)>> = files
            .par_iter()
            .map(|f| {
                let mut v = std::fs::read(f).map(|b| parse(&String::from_utf8_lossy(&b), f, &known)).unwrap_or_default();
                v.retain(|x| known.contains(&x.0));
                v
            })
            .collect();
        let mut map: HashMap<String, Vec<(Rank, Fact)>> = HashMap::new();
        for (file, (path, facts)) in files.iter().zip(found).enumerate() {
            for (i, (key, kind, fact)) in facts.into_iter().enumerate() {
                let far = depth(&key).abs_diff(depth(&path.to_string_lossy()));
                map.entry(key).or_default().push(((kind, far, file, i), fact));
            }
        }
        map.values_mut().for_each(|v| v.sort_by_key(|x| x.0));
        Facts(map)
    }

    /// The facts about a sprite's one image, or about its numbered files.
    pub fn about(&self, files: &[FileInfo], incomplete: bool) -> Vec<Fact> {
        let Some(first) = files.first() else { return vec![] };
        let path = first.path.to_lowercase();
        let get = |key: &str| self.0.get(key).into_iter().flatten().map(|x| &x.1);
        if files.len() == 1 {
            return get(&path).filter(|f| !matches!(f, Fact::Files { .. })).cloned().collect();
        }
        // a folder can hold several animations: the number of frames has to match
        let same = |f: &&Fact| matches!(f, Fact::Files { count, .. } if incomplete || count.is_none_or(|n| n as usize == files.len()));
        let folder = path.rsplit_once('\\').map_or("", |d| d.0);
        let listed = get(&path).filter(|f| matches!(f, Fact::Files { .. }));
        listed.chain(get(folder).filter(same)).take(1).cloned().collect()
    }
}

/// A path written in a JSON, as the scan would write it (lower case). `..` and absolute paths are only spelled out:
/// the caller looks the result up among the scanned files.
fn resolve(dir: &str, rel: &str) -> String {
    let full = if Path::new(rel).is_absolute() { rel.to_string() } else { format!("{dir}\\{rel}") };
    let mut out: Vec<&str> = Vec::new();
    for part in full.split(['/', '\\']) {
        match part {
            "." => {}
            // the start of \\server\share
            "" if out.iter().any(|p| !p.is_empty()) => {}
            ".." => {
                out.pop();
            }
            p => out.push(p),
        }
    }
    out.join("\\").to_lowercase()
}

/// (image or folder, kind of JSON, fact) for everything a JSON file describes.
fn parse(text: &str, file: &Path, known: &HashSet<String>) -> Vec<(String, u8, Fact)> {
    // most JSON files in a game's folders are about something else
    if !["frame", "Frame", ".png", ".PNG", ".apng"].iter().any(|s| text.contains(s)) {
        return vec![];
    }
    let Ok(v) = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) else { return vec![] };
    let dir = file.parent().unwrap_or(file).to_string_lossy().to_string();
    let stem = file.file_stem().unwrap_or_default().to_string_lossy();
    let target = |image: Option<&str>| {
        // exporters often write the path of the machine they ran on
        let name = |i: &str| i.rsplit(['/', '\\']).next().unwrap_or(i).to_string();
        let tries = match image.filter(|i| !i.is_empty()) {
            Some(i) => vec![i.to_string(), name(i)],
            None => vec![format!("{stem}.png")],
        };
        tries.iter().map(|t| resolve(&dir, t)).find(|p| known.contains(p))
    };
    // Phaser 3: several images in one file
    if let Some(textures) = v["textures"].as_array().filter(|t| t.iter().any(|t| frame_list(&t["frames"]).is_some())) {
        let one = |t: &Value| Some((target(t["image"].as_str())?, 1, packer(&frame_list(&t["frames"])?, pair(&t["size"], "w", "h"))));
        return textures.iter().filter_map(one).collect();
    }
    if let Some(list) = frame_list(&v["frames"]) {
        let meta = &v["meta"];
        let size = pair(&meta["size"], "w", "h");
        let timed = list.iter().all(|f| f.ms.is_some());
        let (kind, fact) = if timed { (0, aseprite(&list, size, &meta["frameTags"])) } else { (1, packer(&list, size)) };
        return target(meta["image"].as_str()).map(|t| (t, kind, fact)).into_iter().collect();
    }
    let mut out = Vec::new();
    walk(&v, &dir, &mut out);
    out
}

/// A whole number that makes sense as a size or count.
fn whole(v: &Value) -> Option<u32> {
    let n = v.as_f64()?;
    (n.fract() == 0.0 && (0.0..=u32::MAX as f64).contains(&n)).then_some(n as u32)
}

fn pair(v: &Value, a: &str, b: &str) -> Option<(u32, u32)> {
    Some((whole(&v[a])?, whole(&v[b])?))
}

// ---------------------------------------------------------------- Aseprite and TexturePacker

struct Named {
    name: String,
    cell: Cell,
    size: (u32, u32),
    ms: Option<f32>,
}

/// `frames` as a list or by name. None if it is something else.
fn frame_list(v: &Value) -> Option<Vec<Named>> {
    let one = |name: &str, f: &Value| -> Option<Named> {
        let r = if f["frame"].is_object() { &f["frame"] } else { f };
        let ((x, y), (w, h)) = (pair(r, "x", "y")?, pair(r, "w", "h")?);
        let size = pair(&f["sourceSize"], "w", "h").unwrap_or((w, h));
        let at = |k: &str| f["spriteSourceSize"][k].as_i64().and_then(|n| i32::try_from(n).ok()).unwrap_or(0);
        let ok = |s: u32| (1..=MAX_SIDE).contains(&s);
        (ok(size.0) && ok(size.1) && w <= MAX_SIDE && h <= MAX_SIDE).then_some(())?;
        let cell = Cell { x, y, w, h, dx: at("x"), dy: at("y"), rotated: f["rotated"].as_bool().unwrap_or(false) };
        let ms = f["duration"].as_f64().filter(|m| *m > 0.0).map(round_ms);
        Some(Named { name: name.to_string(), cell, size, ms })
    };
    let list: Option<Vec<Named>> = match v {
        Value::Array(a) => a.iter().map(|f| one(f["filename"].as_str().unwrap_or(""), f)).collect(),
        Value::Object(m) => m.iter().map(|(k, f)| one(k, f)).collect(),
        _ => None,
    };
    list.filter(|l| !l.is_empty() && l.len() <= MAX_FRAMES as usize)
}

fn largest(list: &[Named]) -> (u32, u32) {
    list.iter().fold((0, 0), |m, f| (m.0.max(f.size.0), m.1.max(f.size.1)))
}

/// All frames in order; the tags are the clips.
fn aseprite(list: &[Named], image: Option<(u32, u32)>, tags: &Value) -> Fact {
    let ms = |i: u32| list[i as usize].ms.unwrap_or(DEFAULT_MS);
    let clip = |name: &str, frames: Vec<u32>, loops| Clip { name: name.into(), ms: frames.iter().map(|i| ms(*i)).collect(), frames, loops };
    let tag = |t: &Value| -> Option<Clip> {
        let (a, b) = pair(t, "from", "to").filter(|(a, b)| a <= b && (*b as usize) < list.len())?;
        // there and back without showing the turning points twice
        let there = |f: &mut Vec<u32>| f.extend((a + 1..b).rev());
        let mut frames: Vec<u32> = (a..=b).collect();
        match t["direction"].as_str().unwrap_or("forward") {
            "reverse" => frames.reverse(),
            "pingpong" => there(&mut frames),
            "pingpong_reverse" => {
                there(&mut frames);
                // the same circle, starting at the last frame
                frames.rotate_left((b - a) as usize);
            }
            _ => {}
        }
        // Aseprite writes `repeat` only if the tag doesn't play for ever
        let repeat = t["repeat"].as_u64().or_else(|| t["repeat"].as_str()?.parse().ok()).unwrap_or(0);
        Some(clip(t["name"].as_str().unwrap_or(""), frames, repeat == 0))
    };
    let mut clips: Vec<Clip> = tags.as_array().into_iter().flatten().filter_map(tag).collect();
    if clips.is_empty() {
        clips.push(clip("", (0..list.len() as u32).collect(), true));
    }
    Fact::Atlas { image, size: largest(list), cells: list.iter().map(|f| f.cell).collect(), clips }
}

/// Names like `walk_01.png`, `walk/2` and `walk (3)` with the same start are a clip. Other pictures are no frames.
fn packer(list: &[Named], image: Option<(u32, u32)>) -> Fact {
    let mut groups: BTreeMap<&str, Vec<(u64, usize)>> = BTreeMap::new();
    for (i, f) in list.iter().enumerate() {
        let stem = match f.name.rsplit_once('.') {
            Some((s, e)) if !e.is_empty() && e.len() <= 8 && !e.starts_with(|c: char| c.is_ascii_digit()) => s,
            _ => &f.name,
        };
        if let Some((prefix, n)) = sprites::split_number(stem.trim_end_matches(')')) {
            groups.entry(prefix).or_default().push((n, i));
        }
    }
    let mut groups: Vec<(&str, Vec<(u64, usize)>)> = groups.into_iter().filter(|g| g.1.len() > 1).collect();
    groups.iter_mut().for_each(|g| g.1.sort());
    // as in the file, not by name
    groups.sort_by_key(|g| g.1.iter().map(|m| m.1).min());
    let mut cells = Vec::new();
    let mut clips = Vec::new();
    for (prefix, members) in &groups {
        let start = cells.len() as u32;
        cells.extend(members.iter().map(|(_, i)| list[*i].cell));
        let mut c = Clip::whole(members.len() as u32, DEFAULT_MS, true);
        c.frames.iter_mut().for_each(|f| *f += start);
        c.name = prefix.trim_end_matches(['_', '-', '.', ' ', '/', '\\', '(']).to_string();
        clips.push(c);
    }
    Fact::Atlas { image, size: largest(list), cells, clips }
}

// ---------------------------------------------------------------- lists that packs bring along

/// Looks at every object of a JSON for one that has facts about frames and names images.
fn walk(v: &Value, dir: &str, out: &mut Vec<(String, u8, Fact)>) {
    match v {
        Value::Array(a) => a.iter().for_each(|x| walk(x, dir, out)),
        Value::Object(m) => {
            describe(m, dir, out);
            m.values().for_each(|x| walk(x, dir, out));
        }
        _ => {}
    }
}

/// Field names without case, `_`, `-` and spaces.
fn plain(k: &str) -> String {
    k.chars().filter(|c| !matches!(c, '_' | '-' | ' ')).flat_map(char::to_lowercase).collect()
}

/// An object's fields by plain name.
struct Fields<'a>(HashMap<String, &'a Value>);

impl<'a> Fields<'a> {
    fn new(m: &'a Map<String, Value>) -> Fields<'a> {
        Fields(m.iter().map(|(k, v)| (plain(k), v)).collect())
    }
    /// The first of the names that has a usable value.
    fn get<T>(&self, names: &[&str], read: impl Fn(&Value) -> Option<T>) -> Option<T> {
        names.iter().find_map(|n| read(self.0.get(*n)?))
    }
    fn number(&self, names: &[&str]) -> Option<u32> {
        self.get(names, |v| whole(v).filter(|n| *n > 0))
    }
    /// Milliseconds per frame.
    fn ms(&self) -> Option<f32> {
        let ms = ["ms", "framems", "msperframe", "frameduration", "framedurationms", "durationms", "duration", "delay", "frametime"];
        // nobody shows a frame for less than a millisecond: those are seconds
        let ms = self.get(&ms, |v| v.as_f64().filter(|n| *n > 0.0).map(|n| if n < 1.0 { n * 1000.0 } else { n }));
        let fps = || self.get(&["fps", "framerate", "framespersecond"], |v| v.as_f64().filter(|n| *n > 0.0 && *n <= 1000.0));
        ms.map(|n| round_ms(n.min(600_000.0))).or_else(|| fps().map(|n| fps_ms(n as f32)))
    }
    fn loops(&self) -> Option<bool> {
        let yes = self.get(&["loop", "loops", "looping", "looped"], Value::as_bool);
        // Phaser: -1 = for ever
        yes.or_else(|| self.get(&["repeat"], |v| v.as_bool().or_else(|| v.as_i64().map(|n| n < 0))))
    }
    fn parts(&self) -> Vec<Part> {
        let part = |name: Option<&str>, v: &Value| -> Option<Part> {
            let f = Fields::new(v.as_object()?);
            let frames = f.get(&["frames"], |v| v.as_array()?.iter().map(whole).collect::<Option<Vec<u32>>>());
            let edge = |names: &[&str]| f.get(names, whole);
            let frames = frames.or_else(|| {
                let a = edge(&["start", "from", "startframe", "first", "firstframe"])?;
                let len = || edge(&["frames", "framecount", "count", "length"])?.checked_sub(1);
                let b = edge(&["end", "to", "endframe", "last", "lastframe"]).or_else(|| a.checked_add(len()?))?;
                (a.abs_diff(b) < MAX_FRAMES).then(|| if a <= b { (a..=b).collect() } else { (b..=a).rev().collect() })
            })?;
            let own = f.get(&["name", "key", "id", "tag"], |v| v.as_str().map(String::from));
            let name = own.or(name.map(String::from)).unwrap_or_default();
            (!frames.is_empty()).then(|| Part { name, frames, ms: f.ms(), loops: f.loops() })
        };
        self.get(&["animations", "anims", "clips"], |v| match v {
            Value::Array(a) => Some(a.iter().filter_map(|x| part(None, x)).collect()),
            Value::Object(m) => Some(m.iter().filter_map(|(k, x)| part(Some(k), x)).collect()),
            _ => None,
        })
        .unwrap_or_default()
    }
}

const WIDTH: [&str; 8] = ["framewidth", "framew", "cellwidth", "cellw", "spritewidth", "tilewidth", "tilew", "w"];
const HEIGHT: [&str; 8] = ["frameheight", "frameh", "cellheight", "cellh", "spriteheight", "tileheight", "tileh", "h"];

fn is_image(s: &str) -> bool {
    let ext = s.rsplit_once('.').map_or("", |x| x.1);
    sprites::EXTENSIONS.iter().any(|e| e.eq_ignore_ascii_case(ext))
}

fn describe(m: &Map<String, Value>, dir: &str, out: &mut Vec<(String, u8, Fact)>) {
    // the images it names: in its own fields, or one level down in a list or object like "files"
    let mut single: Vec<&str> = Vec::new();
    let mut lists: Vec<Vec<&str>> = Vec::new();
    let mut folders: Vec<&str> = Vec::new();
    for (k, v) in m {
        match v {
            Value::String(s) if is_image(s) => single.push(s),
            Value::String(s) if ["folder", "dir", "path"].iter().any(|x| plain(k).contains(x)) => folders.push(s),
            Value::Array(a) => lists.push(a.iter().filter_map(Value::as_str).filter(|s| is_image(s)).collect()),
            Value::Object(o) => {
                for (k, v) in o {
                    match v {
                        Value::String(s) if is_image(s) => single.push(s),
                        Value::String(s) if ["folder", "dir", "path"].iter().any(|x| plain(k).contains(x)) => folders.push(s),
                        // {"files": {"strip": "a.png", "pngs": ["a_1.png", "a_2.png"]}}
                        Value::Array(a) => lists.push(a.iter().filter_map(Value::as_str).filter(|s| is_image(s)).collect()),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    lists.retain(|l| !l.is_empty());
    if single.is_empty() && lists.is_empty() && folders.is_empty() {
        return;
    }
    let f = Fields::new(m);
    let count = f.number(&["frames", "framecount", "framescount", "numframes", "nframes", "totalframes"]);
    let (ms, loops, clips) = (f.ms(), f.loops(), f.parts());
    if count.is_some() || ms.is_some() {
        let fact = Fact::Files { count, ms: ms.unwrap_or(DEFAULT_MS), loops: loops.unwrap_or(true) };
        out.extend(folders.iter().map(|d| (resolve(dir, d), 2, fact.clone())));
        for p in lists.iter().filter(|l| l.len() > 1).flatten() {
            out.push((resolve(dir, p), 2, fact.clone()));
        }
    }
    let (w, h) = (f.number(&WIDTH), f.number(&HEIGHT));
    let vague = w.is_none() && h.is_none();
    let (w, h) = if vague { (f.number(&["width"]), f.number(&["height"])) } else { (w, h) };
    let (cols, rows) = (f.number(&["cols", "columns", "hframes", "framesperrow"]), f.number(&["rows", "vframes"]));
    if [w, h, cols, rows, count].iter().all(Option::is_none) {
        return;
    }
    let named = f.number(&["framewidth"]).is_some() && f.number(&["frameheight"]).is_some();
    let moves = named || count.is_some() || ms.is_some() || !clips.is_empty();
    let fact = Fact::Sheet(Sheet { w, h, vague, cols, rows, count, moves, ms, loops, clips });
    // a list with one file per frame has no sheets
    let sheets = lists.iter().filter(|l| l.len() < 2 || Some(l.len() as u32) != count).flatten();
    out.extend(single.iter().chain(sheets).map(|p| (resolve(dir, p), 2, fact.clone())));
}

#[cfg(test)]
impl Facts {
    /// The facts a JSON gives about the image `a.png` next to it.
    pub fn one(json: &str) -> Vec<Fact> {
        let known = HashSet::from([r"d:\p\a.png".to_string()]);
        parse(json, Path::new(r"D:\P\a.json"), &known).into_iter().filter(|x| known.contains(&x.0)).map(|x| x.2).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fit(json: &str, w: u32, h: u32) -> Option<Anim> {
        Facts::one(json).iter().find_map(|f| f.fit((w, h)))
    }

    /// (columns, rows, count) of the sheet found.
    fn grid(json: &str, w: u32, h: u32) -> Option<(u32, u32, u32)> {
        fit(json, w, h)?.columns_rows()
    }

    fn clips(a: &Anim) -> Vec<(&str, &[u32], bool)> {
        a.clips.iter().map(|c| (c.name.as_str(), &c.frames[..], c.loops)).collect()
    }

    /// Frames of 10 x 10 pixels in a row, as Aseprite writes them.
    fn ase(n: u32, list: bool, tags: &str) -> String {
        let one = |i: u32| {
            let head = if list { format!(r#"{{"filename":"a {i}.aseprite","#) } else { format!(r#""a {i}.aseprite":{{"#) };
            let at = format!(r#"{{"x":{},"y":0,"w":10,"h":10}}"#, i * 10);
            format!(r#"{head}"frame":{at},"rotated":false,"trimmed":false,"spriteSourceSize":{{"x":0,"y":0,"w":10,"h":10}},"sourceSize":{{"w":10,"h":10}},"duration":{}}}"#, 100 + i)
        };
        let frames = (0..n).map(one).collect::<Vec<_>>().join(",");
        let (open, close) = if list { ('[', ']') } else { ('{', '}') };
        let w = n * 10;
        format!(r#"{{"frames":{open}{frames}{close},"meta":{{"app":"https://www.aseprite.org/","image":"a.png","size":{{"w":{w},"h":10}},"frameTags":[{tags}]}}}}"#)
    }

    #[test]
    fn aseprite_files() {
        for list in [true, false] {
            // by name, frame 10 must not come before frame 2
            let a = fit(&ase(12, list, ""), 120, 10).unwrap();
            assert_eq!((a.source, a.size, a.columns_rows()), (Source::Json, (10, 10), Some((12, 1, 12))));
            assert_eq!(a.clips[0].ms, (100..112).map(|m| m as f32).collect::<Vec<_>>());
            let tags = r#"{"name":"run","from":1,"to":3,"direction":"forward"},{"name":"back","from":1,"to":3,"direction":"reverse"},
                {"name":"pp","from":0,"to":3,"direction":"pingpong"},{"name":"rp","from":0,"to":3,"direction":"pingpong_reverse"},
                {"name":"two","from":4,"to":5,"direction":"pingpong"},{"name":"one","from":4,"to":4,"direction":"pingpong","repeat":"1"},
                {"name":"bad","from":9,"to":12,"direction":"forward"}"#;
            let a = fit(&ase(12, list, tags), 120, 10).unwrap();
            assert_eq!(clips(&a), [
                ("run", &[1, 2, 3][..], true),
                ("back", &[3, 2, 1], true),
                ("pp", &[0, 1, 2, 3, 2, 1], true),
                ("rp", &[3, 2, 1, 0, 1, 2], true),
                ("two", &[4, 5], true),
                ("one", &[4], false),
            ]);
            assert_eq!(a.clips[1].ms, [103.0, 102.0, 101.0]);
        }
        // one frame is a still; the image was exported again in another size
        assert_eq!(fit(&ase(1, true, ""), 10, 10), Some(Anim::still(Source::Json, (10, 10))));
        assert_eq!(fit(&ase(4, true, ""), 80, 20), None);
        assert_eq!(fit(&ase(4, true, "").replace(r#""size":{"w":40,"h":10}"#, r#""size":0"#), 30, 10), None);
    }

    #[test]
    fn texture_packer_files() {
        let f = |name: &str, x: u32, more: &str| format!(r#""{name}":{{"frame":{{"x":{x},"y":0,"w":4,"h":6}}{more}}}"#);
        let trim = r#","rotated":true,"trimmed":true,"spriteSourceSize":{"x":2,"y":1,"w":4,"h":6},"sourceSize":{"w":16,"h":12}"#;
        let frames = [f("run/2.png", 0, ""), f("run/10.png", 10, trim), f("logo.png", 20, ""), f("Idle (1).png", 30, ""), f("run/1.png", 40, ""), f("Idle (2).png", 50, ""), f("hit_1", 60, "")];
        let json = format!(r#"{{"frames":{{{}}},"meta":{{"image":"a.png"}}}}"#, frames.join(","));
        let a = fit(&json, 100, 20).unwrap();
        assert_eq!(clips(&a), [("run", &[0, 1, 2][..], true), ("Idle", &[3, 4], true)]);
        assert_eq!((a.size, a.even_ms()), ((16, 12), Some(DEFAULT_MS)));
        let Frames::Cells(c) = &a.frames else { panic!() };
        assert_eq!(c.iter().map(|c| c.x).collect::<Vec<_>>(), [40, 0, 10, 30, 50]);
        assert_eq!(c[2], Cell { x: 10, y: 0, w: 4, h: 6, dx: 2, dy: 1, rotated: true });
        // a rotated frame lies on its side: 6 wide, 4 high
        assert!(fit(&json, 54, 6).is_some() && fit(&json, 53, 6).is_none());
        // without an image name: the one named like the JSON; with a foreign path: the same name next to it
        for meta in [r#"{}"#, r#"{"image":""}"#, r#"{"image":"C:\\Users\\x\\a.png"}"#, r#"{"image":"../build/a.png"}"#] {
            assert!(fit(&json.replace(r#"{"image":"a.png"}"#, meta), 100, 20).is_some(), "{meta}");
        }
        assert!(Facts::one(&json.replace("a.png", "other.png")).is_empty());
        // an atlas of single pictures
        let icons = format!(r#"{{"frames":{{{},{},{}}}}}"#, f("sword", 0, ""), f("axe", 4, ""), f("bow_1", 8, ""));
        assert_eq!(fit(&icons, 12, 6), Some(Anim::still(Source::Json, (12, 6))));
    }

    #[test]
    fn phaser_multi_atlas() {
        let t = |image: &str, name: &str| format!(r#"{{"image":"{image}","size":{{"w":8,"h":4}},"frames":[
            {{"filename":"{name}1","frame":{{"x":0,"y":0,"w":4,"h":4}}}},{{"filename":"{name}2","frame":{{"x":4,"y":0,"w":4,"h":4}}}}]}}"#);
        let a = fit(&format!(r#"{{"textures":[{},{}]}}"#, t("b.png", "x"), t("a.png", "walk")), 8, 4).unwrap();
        assert_eq!((clips(&a), a.columns_rows()), (vec![("walk", &[0, 1][..], true)], Some((2, 1, 2))));
    }

    #[test]
    fn manifests() {
        // names in any style, images in the object or one level down
        for json in [
            r#"{"x":[{"frame_width":8,"frame_height":4,"frames":4,"ms":70,"loop":false,"strip":"a.png"}]}"#,
            r#"{"x":{"y":{"FrameWidth":8,"FRAME-HEIGHT":4,"frameCount":4,"duration":0.07,"repeat":0,"files":{"sheet":"./a.png"}}}}"#,
            r#"{"cols":2,"rows":2,"frames":4,"duration":70,"loop":false,"files":["a.png"]}"#,
            r#"{"cellWidth":8,"cellHeight":4,"columns":2,"fps":14.285714,"loop":false,"image":"a.png"}"#,
        ] {
            let a = fit(json, 16, 8).unwrap_or_else(|| panic!("{json}"));
            assert_eq!((a.columns_rows(), a.even_ms(), a.clips[0].loops), (Some((2, 2, 4)), Some(70.0), false), "{json}");
        }
        let a = fit(
            r#"{"file":"a.png","frameWidth":4,"frameHeight":4,"animations":[{"name":"in","start":0,"end":1,"frameRate":10,"loop":false},
                {"key":"on","from":3,"to":2,"ms":50},{"name":"x","frames":[0,2]}]}"#,
            16,
            4,
        )
        .unwrap();
        assert_eq!(clips(&a), [("in", &[0, 1][..], false), ("on", &[3, 2], true), ("x", &[0, 2], true)]);
        assert_eq!(a.clips.iter().map(|c| c.ms[0]).collect::<Vec<_>>(), [100.0, 50.0, DEFAULT_MS]);
        let named = r#"{"file":"a.png","frameWidth":4,"animations":{"walk":{"start":0,"end":3}}}"#;
        assert_eq!(fit(named, 16, 4).unwrap().clips[0].name, "walk");
    }

    #[test]
    fn claims_have_to_fit() {
        let sheet = r#"{"frames":16,"cols":4,"rows":4,"w":320,"h":180,"files":{"black":"a.png"}}"#;
        assert_eq!(grid(sheet, 1280, 720), Some((4, 4, 16)));
        // the same claim about the single picture listed next to the sheets, and a bigger copy
        assert_eq!(fit(sheet, 320, 180), None);
        assert_eq!(fit(sheet, 2560, 1440), None);
        let strip = r#"{"frames":10,"w":32,"h":32,"image":"a.png"}"#;
        assert_eq!(grid(strip, 320, 32), Some((10, 1, 10)));
        assert_eq!(grid(strip, 128, 96), Some((4, 3, 10)));
        // too few cells, a remainder, rows of other animations
        for (w, h) in [(288, 32), (330, 32), (320, 40), (320, 640)] {
            assert_eq!(fit(strip, w, h), None, "{w}x{h}");
        }
        // width and height of the whole image
        assert_eq!(grid(r#"{"frames":4,"cols":4,"width":64,"height":16,"image":"a.png"}"#, 64, 16), Some((4, 1, 4)));
        // only a number: squares
        assert_eq!(grid(r#"{"frames":4,"image":"a.png"}"#, 64, 16), Some((4, 1, 4)));
        assert_eq!(grid(r#"{"frames":4,"image":"a.png"}"#, 64, 64), None);
        // one frame: a still if it is the whole image
        let one = r#"{"frames":1,"w":16,"h":16,"image":"a.png"}"#;
        assert_eq!(fit(one, 16, 16), Some(Anim::still(Source::Json, (16, 16))));
        assert_eq!(fit(one, 32, 32), None);
        // a clip beyond the last frame
        assert_eq!(fit(r#"{"frameWidth":4,"frameHeight":4,"image":"a.png","animations":[{"start":0,"end":4}]}"#, 16, 4), None);
        for n in ["0", "-1", "1e300", "2.5", "\"4\"", "null", "99999999999"] {
            assert_eq!(fit(&format!(r#"{{"frames":{n},"w":4,"h":4,"cols":{n},"image":"a.png"}}"#), 16, 4), None, "{n}");
        }
        // a tileset has cells but no frames: only a guess
        let tiles = Facts::one(r#"{"tilewidth":16,"tileheight":16,"columns":4,"tilecount":8,"image":"a.png","imagewidth":64,"imageheight":32}"#);
        assert!(tiles[0].fit((64, 32)).is_none());
        assert_eq!(tiles[0].cells_only((64, 32)), Some((4, 2)));
    }

    #[test]
    fn unrelated_files() {
        for json in ["", "{", "[]", "null", r#""a.png""#, r#"{"name":"a","image":"a.png"}"#, r#"{"frames":[1,2],"image":"a.png"}"#, r#"{"frames":{},"meta":{"image":"a.png"}}"#, r#"{"image":"a.png","ms":50}"#] {
            assert_eq!(Facts::one(json), [], "{json}");
        }
        let deep = "[".repeat(100_000) + "\".png\"";
        assert_eq!(Facts::one(&deep), []);
        // a byte order mark is fine
        assert_eq!(Facts::one("\u{feff}{\"frames\":4,\"image\":\"a.png\"}").len(), 1);
    }

    #[test]
    fn paths() {
        assert_eq!(resolve(r"D:\Art\Hero", "./x//Walk.PNG"), r"d:\art\hero\x\walk.png");
        assert_eq!(resolve(r"D:\Art\Hero", r"..\b/../c.png"), r"d:\art\c.png");
        assert_eq!(resolve(r"D:\Art", r"C:\x\c.png"), r"c:\x\c.png");
        assert_eq!(resolve(r"\\srv\share\a", "../c.png"), r"\\srv\share\c.png");
        assert_eq!(resolve(r"D:\a", "../../../../c.png"), "c.png");
    }

    #[test]
    fn timing_of_files() {
        let tmp = std::env::temp_dir().join(format!("modelshelf-facts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("sub")).unwrap();
        let info = |dir: &str, i: u32| FileInfo { path: tmp.join(dir).join(format!("W_{i}.png")).to_string_lossy().to_string(), rel: String::new(), ext: "png".into(), bytes: 1, mtime: 0 };
        let (one, two): (Vec<_>, Vec<_>) = ((0..3).map(|i| info("Fire", i)).collect(), (0..3).map(|i| info("Ice", i)).collect());
        let files = [
            ("a.json", r#"[{"frames":3,"ms":70,"loop":false,"frames_folder":"Fire","strip":"none.png"}, {"frames":4,"ms":9,"frames_folder":"Ice"}]"#),
            ("sub/b.json", r#"{"ms":60,"pngs":["../Ice/w_0.png","../Ice/w_1.png","../Ice/w_2.png"]}"#),
            ("sub/broken.json", "{"),
        ];
        for (name, text) in files {
            std::fs::write(tmp.join(name), text).unwrap();
        }
        let paths = files.iter().map(|f| tmp.join(f.0)).collect();
        let images: Vec<FileInfo> = one.iter().chain(&two).cloned().collect();
        let facts = Facts::read(paths, &images);
        std::fs::remove_dir_all(&tmp).unwrap();
        assert_eq!(facts.about(&one, false), [Fact::Files { count: Some(3), ms: 70.0, loops: false }]);
        assert_eq!(facts.about(&two, false), [Fact::Files { count: None, ms: 60.0, loops: true }]);
        // the folder has another number of frames
        assert_eq!(facts.about(&one[..2], false), []);
        assert_eq!(facts.about(&one[..2], true).len(), 1);
        assert_eq!(facts.about(&one[..1], false), []);
    }
}
