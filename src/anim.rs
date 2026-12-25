//! The frames, timing and clips of a sprite: finding them (GIF, APNG, `_stripN`, numbered files; facts.rs reads JSON),
//! the user's corrections, and cutting the frames out for thumbnails and for playing.
use crate::facts::Fact;
use crate::sprites;
use anyhow::{Result, bail};
use image::{AnimationDecoder, ImageDecoder, Rgba, RgbaImage};
use serde_json::{Value, json};
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

/// Speed when nothing tells it: 12 frames a second.
pub const DEFAULT_MS: f32 = 83.333;
/// More cells than this are no animation. Keeps wrong numbers from filling the memory.
pub const MAX_FRAMES: u32 = 10_000;
/// How much memory `load` may fill with decoded frames.
pub const MEMORY: usize = 256 << 20;
/// `load` leaves out frames before it shrinks them below this.
const MIN_SIDE: u32 = 128;

/// Where the frames were found.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Source {
    /// numbered files
    Files,
    Gif,
    Apng,
    /// a JSON file next to the image
    Json,
    /// `_stripN` in the file name
    Name,
    /// the user's rows and columns
    User,
    /// nothing says so, but the image looks like a sheet: it counts as a still, see `Anim::guess`
    Guess,
    /// one picture
    Still,
}

const SOURCES: [(Source, &str); 8] = [
    (Source::Files, "files"),
    (Source::Gif, "gif"),
    (Source::Apng, "apng"),
    (Source::Json, "json"),
    (Source::Name, "name"),
    (Source::User, "user"),
    (Source::Guess, "guess"),
    (Source::Still, "still"),
];

impl Source {
    pub fn as_str(self) -> &'static str {
        SOURCES.iter().find(|s| s.0 == self).map_or("", |s| s.1)
    }
}

/// A frame's place in an image. TexturePacker cuts empty borders off and may store a frame turned by 90° clockwise.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Cell {
    pub x: u32,
    pub y: u32,
    /// size of the frame's picture, upright (a rotated one covers h x w pixels of the image)
    pub w: u32,
    pub h: u32,
    /// where the picture goes on the untrimmed frame
    pub dx: i32,
    pub dy: i32,
    pub rotated: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Frames {
    /// every file is one frame; a still is one file
    Files(u32),
    /// frames inside a GIF or APNG
    Embedded(u32),
    /// equal cells, left to right, then top to bottom
    Grid { cols: u32, rows: u32, count: u32 },
    /// anywhere in one image
    Cells(Vec<Cell>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Clip {
    /// empty if it has none
    pub name: String,
    /// frame numbers from 0, in play order
    pub frames: Vec<u32>,
    /// how long each of them shows, in milliseconds
    pub ms: Vec<f32>,
    /// starts again at the end
    pub loops: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Anim {
    pub source: Source,
    /// untrimmed size of one frame (of the biggest, if they differ)
    pub size: (u32, u32),
    pub frames: Frames,
    /// at least one if there is more than one frame, none for a still
    pub clips: Vec<Clip>,
    /// columns and rows a still may have, to fill in the correction form
    pub guess: Option<(u32, u32)>,
}

/// Milliseconds with 3 decimals, as they are stored.
pub fn round_ms(ms: f64) -> f32 {
    ((ms * 1000.0).round() / 1000.0) as f32
}

pub fn fps_ms(fps: f32) -> f32 {
    round_ms(1000.0 / fps as f64)
}

impl Clip {
    /// `count` frames from 0 on, all shown for the same time.
    pub fn whole(count: u32, ms: f32, loops: bool) -> Clip {
        Clip { name: String::new(), frames: (0..count).collect(), ms: vec![ms; count as usize], loops }
    }

    /// Its name for the user; `i`: its place among the clips.
    pub fn label(&self, i: usize) -> String {
        if self.name.is_empty() { format!("clip {}", i + 1) } else { self.name.clone() }
    }

    /// The time of every frame, if it is the same.
    pub fn even_ms(&self) -> Option<f32> {
        self.ms.first().copied().filter(|a| self.ms.iter().all(|b| b == a))
    }

    fn to_json(&self) -> Value {
        let run = self.frames.windows(2).all(|w| w[1] == w[0] + 1);
        let frames = match (run, self.frames.first(), self.frames.last()) {
            (true, Some(a), Some(b)) => json!(format!("{a}-{b}")),
            _ => json!(self.frames),
        };
        let ms = |v: f32| (v as f64 * 1000.0).round() / 1000.0;
        let times = self.even_ms().map_or_else(|| json!(self.ms.iter().map(|v| ms(*v)).collect::<Vec<_>>()), |v| json!(ms(v)));
        json!([self.name, frames, times, self.loops])
    }

    fn from_json(v: &Value) -> Option<Clip> {
        let frames: Vec<u32> = match v.get(1)? {
            Value::String(s) => {
                let (a, b) = s.split_once('-')?;
                let (a, b) = (a.parse::<u32>().ok()?, b.parse::<u32>().ok()?);
                (a..=b).collect()
            }
            list => ints(list)?,
        };
        let ms = match v.get(2)? {
            Value::Array(a) => a.iter().map(|x| x.as_f64().map(round_ms)).collect::<Option<Vec<_>>>()?,
            one => vec![round_ms(one.as_f64()?); frames.len()],
        };
        (ms.len() == frames.len()).then_some(())?;
        Some(Clip { name: v.get(0)?.as_str()?.to_string(), frames, ms, loops: v.get(3)?.as_bool()? })
    }
}

fn ints(v: &Value) -> Option<Vec<u32>> {
    v.as_array()?.iter().map(|x| x.as_u64().and_then(|n| n.try_into().ok())).collect()
}

impl Anim {
    pub fn still(source: Source, size: (u32, u32)) -> Anim {
        Anim { source, size, frames: Frames::Files(1), clips: vec![], guess: None }
    }

    /// Frames that all play in one clip.
    pub fn plain(source: Source, size: (u32, u32), frames: Frames, ms: f32, loops: bool) -> Anim {
        let mut a = Anim { source, size, frames, clips: vec![], guess: None };
        if a.len() > 1 {
            a.clips.push(Clip::whole(a.len() as u32, ms, loops));
        }
        a
    }

    /// An image cut into equal cells; one cell is a still.
    pub fn grid(source: Source, image: (u32, u32), (cols, rows, count): (u32, u32, u32), ms: f32, loops: bool) -> Anim {
        if cols * rows == 1 {
            return Anim::still(source, image);
        }
        Anim::plain(source, (image.0 / cols, image.1 / rows), Frames::Grid { cols, rows, count }, ms, loops)
    }

    /// Number of frames.
    pub fn len(&self) -> usize {
        match &self.frames {
            Frames::Files(n) | Frames::Embedded(n) | Frames::Grid { count: n, .. } => *n as usize,
            Frames::Cells(v) => v.len(),
        }
    }

    /// The file is one plain image, whose rows and columns can be corrected. Of others only the speed can.
    pub fn one_image(&self) -> bool {
        matches!(self.frames, Frames::Files(1) | Frames::Grid { .. } | Frames::Cells(_))
    }

    /// Columns, rows and number of frames to start the correction form with: those in use, else guessed ones.
    pub fn columns_rows(&self) -> Option<(u32, u32, u32)> {
        match self.frames {
            Frames::Grid { cols, rows, count } => Some((cols, rows, count)),
            _ => self.guess.map(|(c, r)| (c, r, c * r)),
        }
    }

    /// The time of every frame, if it is the same in all clips.
    pub fn even_ms(&self) -> Option<f32> {
        let first = self.clips.first()?.even_ms();
        first.filter(|_| self.clips.iter().all(|c| c.even_ms() == first))
    }

    /// Where the frames are in the image; empty if every frame is an image of its own.
    pub fn cells(&self) -> Vec<Cell> {
        let (w, h) = self.size;
        match &self.frames {
            Frames::Grid { cols, count, .. } => (0..*count).map(|i| Cell { x: i % cols * w, y: i / cols * h, w, h, ..Default::default() }).collect(),
            Frames::Cells(v) => v.clone(),
            _ => vec![],
        }
    }

    /// Compact JSON, for the database.
    pub fn to_text(&self) -> String {
        let mut v = json!({"source": self.source.as_str(), "size": [self.size.0, self.size.1]});
        match &self.frames {
            Frames::Files(n) => v["files"] = json!(n),
            Frames::Embedded(n) => v["embedded"] = json!(n),
            Frames::Grid { cols, rows, count } => v["grid"] = json!([cols, rows, count]),
            Frames::Cells(c) => {
                let cell = |c: &Cell| match c {
                    Cell { dx: 0, dy: 0, rotated: false, .. } => json!([c.x, c.y, c.w, c.h]),
                    _ => json!([c.x, c.y, c.w, c.h, c.dx, c.dy, c.rotated as u8]),
                };
                v["cells"] = c.iter().map(cell).collect();
            }
        }
        if !self.clips.is_empty() {
            v["clips"] = self.clips.iter().map(Clip::to_json).collect();
        }
        if let Some((c, r)) = self.guess {
            v["guess"] = json!([c, r]);
        }
        v.to_string()
    }

    pub fn from_text(s: &str) -> Option<Anim> {
        let v: Value = serde_json::from_str(s).ok()?;
        let source = SOURCES.iter().find(|x| v["source"] == x.1)?.0;
        let size = ints(&v["size"])?;
        let one = |k: &str| v[k].as_u64().and_then(|n| u32::try_from(n).ok());
        let cell = |c: &Value| -> Option<Cell> {
            let n = |i: usize| c.get(i).map_or(Some(0), Value::as_i64);
            let u = |i: usize| n(i).and_then(|n| u32::try_from(n).ok());
            Some(Cell { x: u(0)?, y: u(1)?, w: u(2)?, h: u(3)?, dx: n(4)? as i32, dy: n(5)? as i32, rotated: n(6)? != 0 })
        };
        let frames = if let Some(n) = one("files") {
            Frames::Files(n)
        } else if let Some(n) = one("embedded") {
            Frames::Embedded(n)
        } else if let Some(g) = ints(&v["grid"]) {
            Frames::Grid { cols: *g.first().filter(|n| **n > 0)?, rows: *g.get(1)?, count: *g.get(2)? }
        } else {
            Frames::Cells(v["cells"].as_array()?.iter().map(cell).collect::<Option<_>>()?)
        };
        let clips = v["clips"].as_array().map_or(Some(vec![]), |a| a.iter().map(Clip::from_json).collect())?;
        let guess = ints(&v["guess"]).and_then(|g| Some((*g.first()?, *g.get(1)?)));
        Some(Anim { source, size: (*size.first()?, *size.get(1)?), frames, clips, guess })
    }
}

// ---------------------------------------------------------------- finding the frames

/// What a plain image holds: the first fact that fits it, else `_stripN` in its name, else a still with perhaps a guess.
pub fn detect(im: &RgbaImage, stem: &str, facts: &[Fact]) -> Anim {
    let size = im.dimensions();
    if let Some(a) = facts.iter().find_map(|f| f.fit(size)) {
        return a;
    }
    if let Some(n) = strip_count(stem).filter(|n| size.0 % n == 0) {
        return Anim::grid(Source::Name, size, (n, 1, n), DEFAULT_MS, true);
    }
    let mut a = Anim::still(Source::Still, size);
    a.guess = facts.iter().find_map(|f| f.cells_only(size)).or_else(|| guess(im));
    if a.guess.is_some() {
        a.source = Source::Guess;
    }
    a
}

/// `Sun_strip4` -> 4
fn strip_count(stem: &str) -> Option<u32> {
    let (prefix, n) = sprites::split_number(stem)?;
    let n = u32::try_from(n).ok().filter(|n| (2..=MAX_FRAMES).contains(n))?;
    prefix.to_lowercase().ends_with("_strip").then_some(n)
}

/// Columns and rows, if the pictures of the image rarely go across the lines between at least 3 equal cells: far less
/// often than across the other lines. Nearly all cells must hold something. Images without transparency get no guess:
/// nothing tells a sheet from a tileset or a picture there.
fn guess(im: &RgbaImage) -> Option<(u32, u32)> {
    const MIN_CELL: u32 = 8;
    let (w, h) = im.dimensions();
    let (px, row) = (im.as_raw(), w as usize);
    let seen = |i: usize| px[i * 4 + 3] >= 32;
    // how often visible pixels touch across the line left of a column and above a row
    let (mut left, mut above) = (vec![0u32; w as usize], vec![0u32; h as usize]);
    let mut visible = 0;
    for i in (0..row * h as usize).filter(|i| seen(*i)) {
        visible += 1;
        left[i % row] += (i % row > 0 && seen(i - 1)) as u32;
        above[i / row] += (i >= row && seen(i - row)) as u32;
    }
    if visible == row * h as usize {
        return None;
    }
    let splits = |lines: &[u32]| -> Vec<u32> {
        let len = lines.len() as u32;
        let mean = lines.iter().map(|n| *n as u64).sum::<u64>() as f64 / len as f64;
        let good = |n: &u32| {
            let touching: u64 = (1..*n).map(|i| lines[(i * (len / n)) as usize] as u64).sum();
            let expected = mean * (n - 1) as f64;
            // few touches say nothing where few were to be expected
            len % n == 0 && (*n == 1 || expected >= 10.0 && touching as f64 <= expected * 0.1)
        };
        (1..=(len / MIN_CELL).min(64)).filter(good).collect()
    };
    let (cols, rows) = (splits(&left), splits(&above));
    let mut best: Option<((bool, u32), (u32, u32))> = None;
    for (c, r) in rows.iter().flat_map(|r| cols.iter().map(move |c| (*c, *r))).filter(|(c, r)| c * r >= 3) {
        let (cw, ch) = (w / c, h / r);
        // square cells first, then the smallest
        let rank = (cw == ch, c * r);
        // other shapes were mostly wrong in tests with real sheets, except in a single row of small frames
        let likely = cw == ch || r == 1 && cw.max(ch) <= 256 && cw.max(ch) <= cw.min(ch) * 2;
        if !likely || best.is_some_and(|b| b.0 >= rank) {
            continue;
        }
        let mut used = vec![false; (c * r) as usize];
        for i in (0..row * h as usize).filter(|i| seen(*i)) {
            used[((i / row) as u32 / ch * c + (i % row) as u32 / cw) as usize] = true;
        }
        let full = used.iter().filter(|u| **u).count();
        if full * 10 >= used.len() * 6 && used.chunks(c as usize).all(|r| r.contains(&true)) {
            best = Some((rank, (c, r)));
        }
    }
    best.map(|b| b.1)
}

/// GIF or APNG, if the file is one.
pub fn embedded_in(data: &[u8]) -> Option<Source> {
    if data.starts_with(b"GIF8") {
        return Some(Source::Gif);
    }
    let mut rest = data.strip_prefix(b"\x89PNG\r\n\x1a\n")?;
    // chunks: length, type, data, checksum. acTL comes before the image data
    loop {
        let len = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?) as usize;
        match rest.get(4..8)? {
            b"acTL" => return Some(Source::Apng),
            b"IDAT" | b"IEND" => return None,
            _ => rest = rest.get(len.checked_add(12)?..)?,
        }
    }
}

/// Decodes the frames of a GIF or APNG one by one, put together to whole pictures. `see` gets the picture and its
/// time in milliseconds, and returns false to stop. A damaged file gives the frames before the damage.
fn decode_embedded(data: &[u8], kind: Source, mut see: impl FnMut(RgbaImage, f32) -> bool) -> Result<()> {
    let limits = image::Limits::default();
    let frames = if kind == Source::Gif {
        let mut d = image::codecs::gif::GifDecoder::new(Cursor::new(data))?;
        d.set_limits(limits)?;
        d.into_frames()
    } else {
        image::codecs::png::PngDecoder::with_limits(Cursor::new(data), limits)?.apng()?.into_frames()
    };
    let mut any = false;
    for f in frames {
        let f = match f {
            Ok(f) => f,
            Err(_) if any => break,
            Err(e) => return Err(e.into()),
        };
        any = true;
        let (n, d) = f.delay().numer_denom_ms();
        let ms = round_ms(n as f64 / d.max(1) as f64);
        // as browsers do: many GIFs have no usable time
        if !see(f.into_buffer(), if ms <= 10.0 { 100.0 } else { ms }) {
            break;
        }
    }
    if !any {
        bail!("no frames");
    }
    Ok(())
}

/// The frames and times of a GIF or APNG. `see` gets every picture on the way.
pub fn embedded(data: &[u8], kind: Source, mut see: impl FnMut(RgbaImage)) -> Result<Anim> {
    let mut size = (0, 0);
    let mut ms = Vec::new();
    decode_embedded(data, kind, |im, t| {
        size = im.dimensions();
        ms.push(t);
        see(im);
        true
    })?;
    let n = ms.len() as u32;
    let mut a = Anim::plain(kind, size, Frames::Embedded(n), DEFAULT_MS, endless(data, kind));
    if let Some(c) = a.clips.first_mut() {
        c.ms = ms;
    }
    Ok(a)
}

/// Whether a GIF or APNG says to repeat for ever. A GIF without the repeat block plays once.
fn endless(data: &[u8], kind: Source) -> bool {
    // the number of repeats follows, 0 = for ever: after `NETSCAPE2.0 3 1` in 2 bytes, after `acTL <frames>` in 4
    let (tag, skip, len): (&[u8], _, _) = if kind == Source::Gif { (b"NETSCAPE2.0", 2, 2) } else { (b"acTL", 4, 4) };
    let at = data.windows(tag.len()).position(|w| w == tag);
    let count = at.and_then(|i| data.get(i + tag.len() + skip..)?.get(..len));
    count.is_some_and(|c| c.iter().all(|b| *b == 0))
}

// ---------------------------------------------------------------- corrections

/// What the user corrected. None = as detected.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fix {
    /// columns and rows of a sheet; 1 x 1 = not an animation
    pub cols: Option<u32>,
    pub rows: Option<u32>,
    /// number of frames, if not every cell is one
    pub count: Option<u32>,
    pub fps: Option<f32>,
}

/// A stored correction, with the image size it was made for.
#[derive(Clone, Debug, PartialEq)]
pub struct Stored {
    pub fix: Fix,
    pub px: (u32, u32),
}

impl Fix {
    pub fn is_empty(&self) -> bool {
        *self == Fix::default()
    }

    /// The corrected columns and rows. One without the other means 1 of the other.
    pub fn grid(&self) -> Option<(u32, u32)> {
        (self.cols.is_some() || self.rows.is_some()).then_some((self.cols.unwrap_or(1), self.rows.unwrap_or(1)))
    }

    /// Whether the correction makes sense for a sprite of `px` pixels that was detected as `found`.
    pub fn check(&self, found: &Anim, px: (u32, u32)) -> Result<()> {
        if self.fps.is_some_and(|f| !(f > 0.0 && f <= 240.0)) {
            bail!("the speed must be more than 0 and at most 240 frames a second");
        }
        let Some((cols, rows)) = self.grid() else {
            if self.count.is_some() {
                bail!("a number of frames needs columns and rows");
            }
            if self.fps.is_some() && found.len() < 2 {
                bail!("this sprite has only one frame: set columns and rows too");
            }
            return Ok(());
        };
        if !found.one_image() {
            bail!("only the speed of numbered files, GIF and APNG can be corrected");
        }
        if cols == 0 || rows == 0 {
            bail!("columns and rows must be at least 1");
        }
        if cols > px.0 || rows > px.1 {
            bail!("{cols} x {rows} cells would be smaller than a pixel: the image has {} x {} pixels", px.0, px.1);
        }
        let cells = cols as u64 * rows as u64;
        if let Some(n) = self.count.filter(|n| *n == 0 || *n as u64 > cells) {
            bail!("{n} frames don't fit: {cols} x {rows} cells hold 1 to {cells}");
        }
        if self.count.map_or(cells, |n| n as u64) > MAX_FRAMES as u64 {
            bail!("more than {MAX_FRAMES} frames");
        }
        Ok(())
    }
}

impl Stored {
    /// The columns and rows were made for another image size.
    pub fn outdated(&self, px: (u32, u32)) -> bool {
        self.fix.grid().is_some() && self.px != px
    }

    /// The detected frames with the correction. `im` is the image of a sprite that has one.
    pub fn apply(&self, found: &Anim, px: (u32, u32), im: Option<&RgbaImage>) -> Anim {
        let mut a = found.clone();
        // no longer possible, e.g. the image is smaller now: `outdated` tells the user
        if self.fix.check(found, px).is_err() {
            return a;
        }
        let ms = self.fix.fps.map(fps_ms);
        if let Some((cols, rows)) = self.fix.grid() {
            let count = self.fix.count.unwrap_or_else(|| used_cells(im, px, cols, rows));
            // the speed and end of the detected clips still hold if they agree
            let ms = ms.or(found.even_ms()).unwrap_or(DEFAULT_MS);
            let loops = found.clips.iter().any(|c| c.loops) || found.clips.is_empty();
            a = Anim::grid(Source::User, px, (cols, rows, count), ms, loops);
        } else if let Some(ms) = ms {
            a.clips.iter_mut().for_each(|c| c.ms.fill(ms));
        }
        a
    }
}

/// All cells, less the empty ones at the end of the last row. A single row counts whole: effects often end empty.
pub fn used_cells(im: Option<&RgbaImage>, px: (u32, u32), cols: u32, rows: u32) -> u32 {
    let (Some(im), true) = (im, rows > 1) else { return cols * rows };
    let (w, h) = (px.0 / cols, px.1 / rows);
    let empty = |c: u32| (0..h).all(|y| (0..w).all(|x| im.get_pixel(c * w + x, (rows - 1) * h + y)[3] == 0));
    let blank = (0..cols).rev().take_while(|c| empty(*c)).count() as u32;
    // an empty last row says nothing
    if blank == cols { cols * rows } else { cols * rows - blank }
}

// ---------------------------------------------------------------- pictures

/// Cuts a frame out of its image, upright and on the untrimmed canvas. What lies outside of either stays empty.
fn cut(im: &RgbaImage, c: &Cell, size: (u32, u32)) -> RgbaImage {
    let mut out = RgbaImage::new(size.0, size.1);
    for v in 0..c.h {
        for u in 0..c.w {
            let (x, y) = if c.rotated { (c.x + c.h - 1 - v, c.y + u) } else { (c.x + u, c.y + v) };
            let (tx, ty) = (u as i64 + c.dx as i64, v as i64 + c.dy as i64);
            if x < im.width() && y < im.height() && (0..size.0 as i64).contains(&tx) && (0..size.1 as i64).contains(&ty) {
                out.put_pixel(tx as u32, ty as u32, *im.get_pixel(x, y));
            }
        }
    }
    out
}

/// The frames of an image, one after the other; the image itself if it is a still.
pub fn cut_all<'a>(im: &'a RgbaImage, a: &Anim) -> Box<dyn Iterator<Item = RgbaImage> + 'a> {
    if a.len() < 2 {
        return Box::new(std::iter::once_with(|| im.clone()));
    }
    let size = a.size;
    Box::new(a.cells().into_iter().map(move |c| cut(im, &c, size)))
}

/// Frames ready to play.
pub struct Loaded {
    /// all of one size: `Anim::size`, or smaller to fit. Can be fewer than `Anim::len`: skip a clip's frames beyond.
    pub frames: Vec<RgbaImage>,
    /// for the user: what had to be shrunk or left out
    pub note: Option<String>,
}

/// Decodes the frames of a sprite: `files` in order as in the index, sides of at most `max` pixels, in at most `memory`
/// bytes (usually `MEMORY`; less makes them smaller, or fewer). Slow, for worker threads. None if `cancel` was set.
pub fn load(files: &[PathBuf], a: &Anim, max: Option<u32>, memory: usize, cancel: &AtomicBool) -> Result<Option<Loaded>> {
    let (w, h) = (a.size.0.max(1), a.size.1.max(1));
    let full = w.max(h);
    let bytes = |side: u32| {
        let part = |a: u32| (a as u64 * side as u64).div_ceil(full as u64).max(1);
        (part(w) * part(h) * 4) as usize
    };
    let count = a.len().max(1);
    let wanted = max.unwrap_or(full).clamp(1, full);
    let mut side = wanted;
    if bytes(side).saturating_mul(count) > memory {
        side = ((memory as f64 / count as f64 / bytes(full) as f64).sqrt() * full as f64) as u32;
        side = side.clamp(MIN_SIDE.min(wanted), wanted);
    }
    let keep = (memory / bytes(side)).clamp(1, count);
    let mut notes = Vec::new();
    if side < wanted {
        notes.push(format!("shrunk to {side} pixels to save memory"));
    }
    if keep < count {
        notes.push(format!("only the first {keep} of {count} frames, the rest needs too much memory"));
    }

    let go = || !cancel.load(Ordering::Relaxed);
    let mut frames: Vec<RgbaImage> = Vec::new();
    let lost = each(files, a, |i| i < keep, |_, im| {
        frames.push(sprites::shrink(im, side));
        frames.len() < keep && go()
    })?;
    if lost > 0 {
        notes.push(format!("{lost} frames could not be read"));
    }
    if !go() {
        return Ok(None);
    }
    Ok(Some(Loaded { frames, note: (!notes.is_empty()).then(|| notes.join("; ")) }))
}

/// Decodes a sprite's frames one after the other and gives those that are wanted, with their numbers, to `see`, which
/// returns false to stop. All have the size `Anim::size`. Returns how many files could not be read: their frames are empty.
pub fn each(files: &[PathBuf], a: &Anim, want: impl Fn(usize) -> bool, mut see: impl FnMut(usize, RgbaImage) -> bool) -> Result<usize> {
    let Some(first) = files.first() else { bail!("no files") };
    let size = (a.size.0.max(1), a.size.1.max(1));
    // the file may have changed since it was indexed: every frame gets the known size
    let mut add = |i: usize, im: RgbaImage| {
        let im = if im.dimensions() == size { im } else { cut(&im, &Cell { w: im.width(), h: im.height(), ..Default::default() }, size) };
        see(i, im)
    };
    let mut lost = 0;
    match &a.frames {
        Frames::Embedded(_) => {
            let data = std::fs::read(first)?;
            let Some(kind) = embedded_in(&data) else { bail!("{} is no GIF or APNG any more", first.display()) };
            let mut i = 0;
            decode_embedded(&data, kind, |im, _| {
                i += 1;
                !want(i - 1) || add(i - 1, im)
            })?;
        }
        Frames::Files(n) if *n > 1 => {
            for (i, f) in files.iter().enumerate().filter(|x| want(x.0)) {
                let im = image::open(f).map(|im| im.to_rgba8()).unwrap_or_else(|_| {
                    lost += 1;
                    RgbaImage::from_pixel(1, 1, Rgba([0; 4]))
                });
                if !add(i, im) {
                    break;
                }
            }
        }
        _ => {
            let im = image::open(first)?.to_rgba8();
            if a.len() < 2 {
                add(0, im);
            } else {
                for (i, c) in a.cells().iter().enumerate().filter(|x| want(x.0)) {
                    if !add(i, cut(&im, c, a.size)) {
                        break;
                    }
                }
            }
        }
    }
    Ok(lost)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    const RED: Rgba<u8> = Rgba([255, 0, 0, 255]);
    const BLUE: Rgba<u8> = Rgba([0, 0, 255, 255]);
    const NONE: Rgba<u8> = Rgba([0; 4]);

    /// `cells` pictures of a filled box in the middle of a transparent cell.
    fn sheet(cols: u32, rows: u32, cell: u32, cells: u32) -> RgbaImage {
        let edge = cell / 4;
        RgbaImage::from_fn(cols * cell, rows * cell, |x, y| {
            let inside = |v: u32| (edge..cell - edge).contains(&(v % cell));
            if inside(x) && inside(y) && y / cell * cols + x / cell < cells { RED } else { NONE }
        })
    }

    fn still(w: u32, h: u32) -> Anim {
        Anim::still(Source::Still, (w, h))
    }

    #[test]
    fn keeps_everything_as_text() {
        let clip = |frames: Vec<u32>, ms: Vec<f32>| Clip { name: "a \"b\"".into(), frames, ms, loops: false };
        let cells = vec![Cell { x: 1, y: 2, w: 3, h: 4, dx: -5, dy: 6, rotated: true }, Cell { w: 1, h: 1, ..Default::default() }];
        let mut list = vec![
            still(3, 4),
            Anim::plain(Source::Files, (8, 8), Frames::Files(3), 70.0, true),
            Anim::grid(Source::User, (64, 32), (4, 2, 7), fps_ms(12.0), true),
        ];
        for frames in [Frames::Embedded(3), Frames::Cells(cells)] {
            let clips = vec![clip(vec![0, 1, 2], vec![100.0, 33.333, 16.667]), clip(vec![2, 1], vec![4.167; 2]), clip(vec![1], vec![5.0])];
            list.push(Anim { source: Source::Gif, size: (9, 9), frames, clips, guess: None });
        }
        list.push(Anim { guess: Some((8, 1)), source: Source::Guess, ..still(1, 1) });
        for a in list {
            assert_eq!(Anim::from_text(&a.to_text()), Some(a));
        }
        assert_eq!(Anim::from_text(r#"{"source":"still"}"#), None);
        assert_eq!(Anim::from_text(r#"{"source":"json","size":[1,1],"grid":[0,1,2]}"#), None);
        assert_eq!(DEFAULT_MS, fps_ms(12.0));
    }

    #[test]
    fn strips_by_name() {
        for (name, n) in [("Sun_strip4", Some(4)), ("a_STRIP12", Some(12)), ("x_strip1", None), ("strip4", None), ("sun_strip", None), ("sun_strip4b", None), ("sun_4", None)] {
            assert_eq!(strip_count(name), n, "{name}");
        }
        let im = RgbaImage::from_pixel(32, 8, RED);
        let a = detect(&im, "sun_strip4", &[]);
        assert_eq!((a.source, a.size, a.len(), a.even_ms()), (Source::Name, (8, 8), 4, Some(DEFAULT_MS)));
        // the width can't be divided
        assert_eq!(detect(&im, "sun_strip5", &[]), still(32, 8));
        // JSON wins
        let fact = crate::facts::Facts::one(r#"{"image":"a.png","frames":8,"w":4,"h":8}"#);
        assert_eq!((detect(&im, "a_strip4", &fact).len(), detect(&im, "a_strip4", &fact).source), (8, Source::Json));
    }

    #[test]
    fn guesses() {
        assert_eq!(guess(&sheet(6, 1, 16, 6)), Some((6, 1)));
        assert_eq!(guess(&sheet(4, 3, 32, 10)), Some((4, 3)));
        // a guess doesn't make it an animation
        let a = detect(&sheet(6, 1, 16, 6), "x", &[]);
        assert_eq!((a.source, a.len(), a.clips.len(), a.columns_rows()), (Source::Guess, 1, 0, Some((6, 1, 6))));
        // no transparency, one picture, two pictures, nothing, mostly empty, tiny
        let gradient = RgbaImage::from_fn(128, 16, |x, _| Rgba([x as u8, 0, 0, 255]));
        let ball = RgbaImage::from_fn(96, 32, |x, y| if (x as i32 - 48).pow(2) / 9 + (y as i32 - 16).pow(2) < 200 { RED } else { NONE });
        let rain = RgbaImage::from_fn(96, 32, |x, y| if (x * 7 + y * 13) % 97 == 0 { RED } else { NONE });
        for im in [gradient, ball, rain, sheet(2, 1, 16, 2), sheet(6, 1, 16, 0), sheet(8, 1, 16, 2), sheet(6, 1, 4, 6)] {
            assert_eq!(guess(&im), None, "{:?}", im.dimensions());
        }
    }

    #[test]
    fn cuts_trimmed_and_rotated() {
        // upright picture: 3 x 2, a = first row, b = second row
        let up = |x: u32, y: u32| Rgba([10 * x as u8 + 1, y as u8 * 100, 0, 255]);
        let mut im = RgbaImage::new(20, 20);
        for (x, y) in (0..3).flat_map(|x| (0..2).map(move |y| (x, y))) {
            im.put_pixel(5 + x, 5 + y, up(x, y));
            // turned clockwise: the top row becomes the right column
            im.put_pixel(10 + 1 - y, 10 + x, up(x, y));
        }
        let cell = |x, y, rotated| Cell { x, y, w: 3, h: 2, dx: 4, dy: 1, rotated };
        let a = Anim { source: Source::Json, size: (8, 4), frames: Frames::Cells(vec![cell(5, 5, false), cell(10, 10, true)]), clips: vec![], guess: None };
        let f: Vec<RgbaImage> = cut_all(&im, &a).collect();
        assert_eq!(f[0], f[1]);
        let want = RgbaImage::from_fn(8, 4, |x, y| if (4..7).contains(&x) && (1..3).contains(&y) { up(x - 4, y - 1) } else { NONE });
        assert_eq!(f[0], want);
        // outside of the image and of the canvas
        assert_eq!(cut(&im, &Cell { x: 19, y: 19, w: 9, h: 9, dx: -3, ..Default::default() }, (2, 2)), RgbaImage::new(2, 2));
    }

    /// Pixels of one frame: left, top, width, pixels as 0 = red, 1 = blue, 2 = nothing; then disposal and time.
    type Part<'a> = (u16, u16, u16, &'a [u8], gif::DisposalMethod, u16);

    fn gif_file(w: u16, h: u16, repeat: Option<gif::Repeat>, frames: &[Part]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut e = gif::Encoder::new(&mut out, w, h, &[255, 0, 0, 0, 0, 255, 0, 255, 0]).unwrap();
        if let Some(r) = repeat {
            e.set_repeat(r).unwrap();
        }
        for (left, top, width, px, dispose, delay) in frames {
            let mut f = gif::Frame::from_indexed_pixels(*width, px.len() as u16 / width, px.to_vec(), Some(2));
            (f.left, f.top, f.dispose, f.delay) = (*left, *top, *dispose, *delay);
            e.write_frame(&f).unwrap();
        }
        drop(e);
        out
    }

    #[test]
    fn gif_frames() {
        use gif::DisposalMethod::*;
        let parts: [Part; 5] = [
            (0, 0, 3, &[0, 0, 2], Keep, 0),
            (1, 0, 1, &[1], Previous, 1), // red blue -, then back
            (2, 0, 1, &[1], Background, 2), // red red blue, then the blue one is cleared
            (0, 0, 1, &[2], Keep, 7),
            (0, 0, 3, &[2, 1, 2], Keep, 50),
        ];
        let data = gif_file(3, 1, Some(gif::Repeat::Infinite), &parts);
        assert_eq!(embedded_in(&data), Some(Source::Gif));
        let mut seen: Vec<Vec<Rgba<u8>>> = Vec::new();
        let a = embedded(&data, Source::Gif, |im| seen.push(im.pixels().copied().collect())).unwrap();
        assert_eq!(seen, [[RED, RED, NONE], [RED, BLUE, NONE], [RED, RED, BLUE], [RED, RED, NONE], [RED, BLUE, NONE]]);
        assert_eq!((a.size, &a.frames, a.clips.len(), a.even_ms()), ((3, 1), &Frames::Embedded(5), 1, None));
        // 0 and 10 ms are too fast to be meant
        assert_eq!(a.clips[0].ms, [100.0, 100.0, 20.0, 70.0, 500.0]);
        assert!(a.clips[0].loops);
        for r in [None, Some(gif::Repeat::Finite(3))] {
            assert!(!embedded(&gif_file(3, 1, r, &parts), Source::Gif, |_| {}).unwrap().clips[0].loops);
        }
        // one frame is a still; a damaged file gives what is left
        assert_eq!(embedded(&gif_file(3, 1, None, &parts[..1]), Source::Gif, |_| {}).unwrap().clips, []);
        assert_eq!(embedded(&data[..data.len() - 12], Source::Gif, |_| {}).unwrap().len(), 4);
        assert!(embedded(b"GIF89a", Source::Gif, |_| {}).is_err());
    }

    /// Two frames; the first is the normal image only if `first` says so.
    fn apng(first: bool) -> Vec<u8> {
        let mut out = Vec::new();
        let mut e = png::Encoder::new(&mut out, 2, 1);
        e.set_color(png::ColorType::Rgba);
        e.set_animated(2, 0).unwrap();
        e.set_sep_def_img(!first).unwrap();
        e.set_frame_delay(1, 20).unwrap();
        let mut w = e.write_header().unwrap();
        if !first {
            w.write_image_data(&[9; 8]).unwrap();
        }
        w.write_image_data(&[255, 0, 0, 255, 0, 0, 0, 0]).unwrap();
        w.set_frame_delay(0, 100).unwrap();
        w.write_image_data(&[0, 0, 255, 255, 0, 0, 0, 0]).unwrap();
        w.finish().unwrap();
        out
    }

    #[test]
    fn apng_frames() {
        for first in [true, false] {
            let data = apng(first);
            assert_eq!(embedded_in(&data), Some(Source::Apng));
            let mut seen = Vec::new();
            let a = embedded(&data, Source::Apng, |im| seen.push(*im.get_pixel(0, 0))).unwrap();
            assert_eq!((a.len(), &a.clips[0].ms[..], a.clips[0].loops), (2, &[50.0, 100.0][..], true));
            assert_eq!(seen, [RED, BLUE]);
        }
        let mut plain = Cursor::new(Vec::new());
        sheet(1, 1, 8, 1).write_to(&mut plain, image::ImageFormat::Png).unwrap();
        assert_eq!(embedded_in(plain.get_ref()), None);
        assert_eq!(embedded_in(b"\x89PNG\r\n\x1a\n\xff\xff\xff\xffabcd"), None);
    }

    #[test]
    fn corrections() {
        let px = (70, 48);
        let fix = |cols, rows, count, fps| Fix { cols, rows, count, fps };
        let apply = |f: Fix, found: &Anim, im: &RgbaImage| {
            f.check(found, px).unwrap();
            Stored { fix: f, px }.apply(found, px, Some(im))
        };
        // 4 x 3 cells of 16, the last two empty, and 6 columns too many
        let mut im = sheet(4, 3, 16, 10);
        im = RgbaImage::from_fn(70, 48, |x, y| if x < 64 { *im.get_pixel(x, y) } else { NONE });
        let one = still(70, 48);
        let a = apply(fix(Some(4), Some(3), None, None), &one, &im);
        assert_eq!((a.source, a.size, &a.frames), (Source::User, (17, 16), &Frames::Grid { cols: 4, rows: 3, count: 10 }));
        assert_eq!(a.even_ms(), Some(DEFAULT_MS));
        let a = apply(fix(Some(4), Some(3), Some(12), Some(10.0)), &one, &im);
        assert_eq!((a.len(), a.even_ms()), (12, Some(100.0)));
        // an effect may end with an empty frame
        assert_eq!(apply(fix(Some(7), None, None, None), &one, &RgbaImage::new(70, 48)).len(), 7);

        let mut clips = Anim::grid(Source::Json, px, (4, 3, 12), 50.0, false);
        clips.clips = vec![Clip { name: "a".into(), ..Clip::whole(4, 50.0, false) }, Clip { name: "b".into(), ..Clip::whole(2, 50.0, false) }];
        // the speed alone keeps frames and clips
        let a = apply(fix(None, None, None, Some(4.0)), &clips, &im);
        assert_eq!((a.source, a.len(), a.even_ms(), a.clips.len()), (Source::Json, 12, Some(250.0), 2));
        // a new grid makes one clip, and 1 x 1 a still
        let a = apply(fix(Some(2), Some(2), None, None), &clips, &im);
        assert_eq!((a.len(), a.clips.len(), a.even_ms(), a.clips[0].loops), (4, 1, Some(50.0), false));
        let a = apply(fix(Some(1), Some(1), None, None), &clips, &im);
        assert_eq!(a, Anim { source: Source::User, ..one.clone() });

        for (f, found, text) in [
            (fix(Some(71), Some(1), None, None), &one, "smaller than a pixel"),
            (fix(Some(1), Some(49), None, None), &one, "smaller than a pixel"),
            (fix(Some(0), Some(1), None, None), &one, "at least 1"),
            (fix(Some(2), Some(2), Some(5), None), &one, "1 to 4"),
            (fix(Some(2), Some(2), Some(0), None), &one, "1 to 4"),
            (fix(None, None, Some(2), None), &one, "needs columns"),
            (fix(None, None, None, Some(5.0)), &one, "only one frame"),
            (fix(None, None, None, Some(0.0)), &clips, "240"),
            (fix(None, None, None, Some(241.0)), &clips, "240"),
            (fix(None, None, None, Some(f32::NAN)), &clips, "240"),
            (fix(Some(2), Some(1), None, None), &Anim::plain(Source::Files, px, Frames::Files(3), 1.0, true), "only the speed"),
            (fix(Some(2), Some(1), None, None), &Anim::plain(Source::Gif, px, Frames::Embedded(3), 1.0, true), "only the speed"),
        ] {
            let e = f.check(found, px).unwrap_err().to_string();
            assert!(e.contains(text), "{e}");
        }
        fix(None, None, None, Some(240.0)).check(&clips, px).unwrap();

        // the image changed: kept if it still fits, and reported either way
        let s = Stored { fix: fix(Some(60), Some(1), None, None), px };
        assert!(!s.outdated(px) && s.outdated((60, 10)));
        assert_eq!(s.apply(&still(60, 10), (60, 10), None).len(), 60);
        assert_eq!(s.apply(&still(30, 10), (30, 10), None), still(30, 10));
        assert!(!Stored { fix: fix(None, None, None, Some(5.0)), px }.outdated((1, 1)));
    }

    #[test]
    fn loads_for_playing() {
        let dir = std::env::temp_dir().join(format!("modelshelf-load-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let save = |name: &str, im: &RgbaImage| {
            im.save(dir.join(name)).unwrap();
            dir.join(name)
        };
        let run = |files: &[PathBuf], a: &Anim, max, memory| load(files, a, max, memory, &AtomicBool::new(false)).unwrap().unwrap();
        let sizes = |l: &Loaded| l.frames.iter().map(|f| f.dimensions()).collect::<Vec<_>>();

        let file = save("sheet.png", &sheet(4, 2, 16, 8));
        let a = Anim::grid(Source::User, (64, 32), (4, 2, 7), 50.0, true);
        let l = run(&[file.clone()], &a, None, MEMORY);
        assert_eq!((sizes(&l), l.note), (vec![(16, 16); 7], None));
        assert!(l.frames.iter().all(|f| *f == sheet(1, 1, 16, 1)));
        assert_eq!(sizes(&run(&[file.clone()], &a, Some(8), MEMORY)), vec![(8, 8); 7]);
        // too much for the memory: small frames are left out, big ones shrunk first
        let l = run(&[file.clone()], &a, None, 3 * 16 * 16 * 4);
        assert_eq!(l.frames.len(), 3);
        assert!(l.note.unwrap().contains("first 3 of 7"));
        let big = save("big.png", &RgbaImage::from_pixel(1024, 256, RED));
        let l = run(&[big], &Anim::grid(Source::User, (1024, 256), (4, 1, 4), 50.0, true), None, 4 * 130 * 130 * 4);
        assert_eq!((sizes(&l), l.note.unwrap().contains("shrunk to 130")), (vec![(130, 130); 4], true));

        // numbered files of different sizes, one unreadable
        std::fs::write(dir.join("bad.png"), "x").unwrap();
        let files = [save("a.png", &sheet(1, 1, 8, 1)), dir.join("bad.png"), save("b.png", &sheet(1, 1, 12, 1))];
        let l = run(&files, &Anim::plain(Source::Files, (12, 12), Frames::Files(3), 50.0, true), None, MEMORY);
        assert_eq!((sizes(&l), l.note.unwrap()), (vec![(12, 12); 3], "1 frames could not be read".to_string()));
        assert_eq!(l.frames[1], RgbaImage::new(12, 12));
        assert_eq!(l.frames[0].get_pixel(4, 4), &RED);

        std::fs::write(dir.join("a.gif"), gif_file(1, 1, None, &[(0, 0, 1, &[0], gif::DisposalMethod::Keep, 5), (0, 0, 1, &[1], gif::DisposalMethod::Keep, 5)])).unwrap();
        let l = run(&[dir.join("a.gif")], &Anim::plain(Source::Gif, (1, 1), Frames::Embedded(2), 50.0, true), None, MEMORY);
        assert_eq!(l.frames.iter().map(|f| *f.get_pixel(0, 0)).collect::<Vec<_>>(), [RED, BLUE]);

        let cancel = Arc::new(AtomicBool::new(true));
        assert!(load(&[file], &a, None, MEMORY, &cancel).unwrap().is_none());
        assert!(load(&[dir.join("none.png")], &a, None, MEMORY, &AtomicBool::new(false)).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
