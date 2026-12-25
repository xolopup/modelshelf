//! Builds a `.resonitepackage` from a sprite: a flat object with the frames as one sheet, playing. Resonite shows one
//! cell of the sheet after the other at a steady speed, so frames that stay longer take several cells.
//! The file is a zip with a record (JSON), the object (Brotli-compressed BSON) and the sheet (PNG).
use crate::anim::{self, Anim};
use crate::player::{Step, shrunk, steps};
use crate::{db, sprites};
use anyhow::{Context, Result, bail};
use image::RgbaImage;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

/// Longest side of a sheet.
const MAX_SIDE: u32 = 4096;
/// Most cells of a sheet, however small they are.
const MAX_CELLS: usize = 1024;
/// Cells that only make the timing better may fill a sheet up to this many pixels.
const CHEAP: usize = 8 << 20;
/// A frame that changes this much early or late is not noticed, in milliseconds.
const UNSEEN: f64 = 8.0;
/// The length of the whole animation may be off by this part.
const LENGTH: f64 = 0.02;
/// Size of the object in metres.
const METRES: f64 = 0.5;
/// The version whose files these are like.
const VERSION: &str = "2026.11.26.1331";

/// What to make a package of.
#[derive(Clone, Debug, PartialEq)]
pub struct Sprite {
    pub name: String,
    pub files: Vec<PathBuf>,
    pub anim: Option<Anim>,
    /// None = all clips, one after the other
    pub clip: Option<usize>,
}

impl Sprite {
    pub fn of(d: &db::Detail, clip: Option<usize>) -> Sprite {
        let files = if d.files.is_empty() { vec![d.path.clone().into()] } else { d.files.iter().map(|f| PathBuf::from(&f.0)).collect() };
        // the only clip is the whole sprite
        let clip = clip.filter(|i| d.anim.as_ref().is_some_and(|a| a.clips.len() > 1 && *i < a.clips.len()));
        Sprite { name: d.name.clone(), files, anim: d.anim.clone(), clip }
    }

    /// The name of the object.
    pub fn title(&self) -> String {
        let clip = self.clip.and_then(|i| Some(self.anim.as_ref()?.clips.get(i)?.label(i)));
        clip.map_or_else(|| self.name.clone(), |c| format!("{} - {c}", self.name))
    }
}

/// A finished package.
pub struct Built {
    pub bytes: Vec<u8>,
    /// the name of the object
    pub title: String,
    /// different frames in it
    pub frames: usize,
    /// cells that play, and columns and rows of the sheet
    pub cells: usize,
    pub grid: (u32, u32),
    /// size of the sheet in pixels
    pub sheet: (u32, u32),
    /// cells a second; None for a still
    pub fps: Option<f64>,
    /// the image is the original file
    pub original: bool,
    /// for the user: what is not as in the sprite
    pub note: Option<String>,
}

// ---------------------------------------------------------------- timing

/// The frames to show at a steady speed.
#[derive(Debug, PartialEq)]
struct Timing {
    /// the frame of each cell
    cells: Vec<usize>,
    /// how long each cell shows, in milliseconds
    tick: f64,
    /// steps that got no cell
    dropped: usize,
    /// the most that a frame changes early or late, in milliseconds
    off: f64,
}

/// Steps that show the same frame are one.
pub fn merge(all: Vec<Step>) -> Vec<Step> {
    let mut out: Vec<Step> = Vec::new();
    for s in all {
        match out.last_mut().filter(|l| l.frame == s.frame) {
            Some(l) => (l.ms, l.hold) = (l.ms + s.ms, l.hold + s.hold),
            None => out.push(s),
        }
    }
    out
}

impl Timing {
    /// Every step gets the cells whose times are nearest to its own.
    fn new(steps: &[Step], tick: f64) -> Timing {
        let (mut end, mut t) = (0.0, Timing { cells: vec![], tick, dropped: 0, off: 0.0 });
        for (i, s) in steps.iter().enumerate() {
            end += s.time();
            let until = (end / tick).round() as usize;
            t.dropped += (until <= t.cells.len()) as usize;
            t.cells.resize(until.max(t.cells.len()), s.frame);
            // how long the last one is held doesn't have to be exact
            if i + 1 < steps.len() {
                t.off = t.off.max((until as f64 * tick - end).abs());
            }
        }
        t
    }

    /// At most `limit` cells, but not more than `cheap` only for better timing.
    fn plan(steps: &[Step], cheap: usize, limit: usize) -> Timing {
        let total: f64 = steps.iter().map(Step::time).sum();
        let count = steps.len();
        if count < 2 {
            return Timing { cells: steps.iter().map(|s| s.frame).collect(), tick: total, dropped: 0, off: 0.0 };
        }
        if count > limit {
            return Timing::new(steps, total / limit as f64);
        }
        let cheap = cheap.max(count * 2).min(limit);
        // a time that all others are multiples of; only the hold at the end is rounded to it
        let least = steps.iter().map(|s| s.ms.max(1.0)).fold(f64::MAX, f64::min);
        for tick in (1..=8).map(|k| least / k as f64) {
            let even = steps.iter().all(|s| {
                let ms = s.ms.max(1.0);
                ((ms / tick).round() * tick - ms).abs() <= 0.5
            });
            let t = Timing::new(steps, tick);
            let length = t.cells.len() as f64 * tick;
            if even && t.dropped == 0 && t.cells.len() <= cheap && t.off <= 1.0 && (length - total).abs() <= total * LENGTH {
                return t;
            }
        }
        // else the fewest cells that are good enough, with the exact length
        let mut best = None;
        for budget in [cheap, limit] {
            let all: Vec<Timing> = (count..=budget).map(|n| Timing::new(steps, total / n as f64)).collect();
            for (off, most) in [(1.0, (count * 4).max(64)), (UNSEEN, budget), (UNSEEN * 2.0, budget)] {
                if let Some(i) = all.iter().position(|t| t.dropped == 0 && t.off <= off && t.cells.len() <= most) {
                    return all.into_iter().nth(i).unwrap();
                }
            }
            best = all.into_iter().min_by_key(|t| (t.dropped, (t.off * 100.0) as u64, t.cells.len()));
            // a very short frame among long ones needs many cells
            if best.as_ref().is_some_and(|t| t.dropped == 0) {
                break;
            }
        }
        best.unwrap_or_else(|| Timing::new(steps, total / limit as f64))
    }

    /// Leaves out cells that only repeat those before.
    fn once(mut self) -> Timing {
        let n = self.cells.len();
        let part = (1..n).find(|p| n % p == 0 && self.cells.iter().enumerate().all(|(i, f)| *f == self.cells[i % p]));
        self.cells.truncate(part.unwrap_or(n));
        self
    }
}

/// How many cells of this size a sheet can have.
fn room((w, h): (u32, u32)) -> usize {
    ((MAX_SIDE / w) as usize * (MAX_SIDE / h) as usize).min(MAX_CELLS)
}

/// The cells, and the size of each. Shrinks frames, but not to less than half, before it leaves some out.
fn fit(steps: &[Step], size: (u32, u32)) -> (Timing, (u32, u32)) {
    let full = size.0.max(size.1).min(MAX_SIDE);
    let half = (size.0.max(size.1) / 2).clamp(1, full);
    let need = steps.len().min(MAX_CELLS);
    let plan = |size: (u32, u32)| Timing::plan(steps, CHEAP / (size.0 as usize * size.1 as usize), room(size));
    let (mut last, mut best) = (0, None);
    for small in (half..=full).rev().map(|side| shrunk(size, side)) {
        // only another number of cells changes anything
        let cells = room(small);
        if cells < need || cells == last {
            continue;
        }
        last = cells;
        let t = plan(small);
        if t.dropped == 0 && t.off <= UNSEEN * 4.0 {
            return (t, small);
        }
        best = best.or(Some((t, small)));
    }
    best.unwrap_or_else(|| {
        let small = shrunk(size, half);
        (plan(small), small)
    })
}

/// Columns and rows for `n` cells: about square, with few empty cells.
fn arrange(n: usize, (w, h): (u32, u32)) -> (u32, u32) {
    let grids = (1..=(MAX_SIDE / w).min(n as u32)).map(|c| (c, (n as u32).div_ceil(c)));
    let fits = grids.filter(|(_, r)| r * h <= MAX_SIDE);
    fits.min_by_key(|(c, r)| ((c * w).max(r * h), c * r)).unwrap_or((1, 1))
}

// ---------------------------------------------------------------- the image

/// The image of a package.
struct Sheet {
    png: Vec<u8>,
    size: (u32, u32),
    /// columns and rows
    grid: (u32, u32),
    original: bool,
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

fn png(im: &RgbaImage) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    im.write_with_encoder(PngEncoder::new_with_quality(&mut out, CompressionType::Default, FilterType::Adaptive))?;
    Ok(out)
}

/// The whole image of a sprite without animation.
fn whole(file: &Path) -> Result<Sheet> {
    let data = std::fs::read(file)?;
    let im = image::load_from_memory(&data)?;
    let original = data.starts_with(PNG) && anim::embedded_in(&data).is_none();
    let bytes = if original { data } else { png(&im.to_rgba8())? };
    Ok(Sheet { png: bytes, size: (im.width(), im.height()), grid: (1, 1), original })
}

/// The original file, if it already is a grid of exactly these cells in this order.
fn untouched(file: &Path, a: &Anim, cells: &[usize]) -> Option<Sheet> {
    let places = a.cells();
    let (w, h) = a.size;
    let n = cells.len() as u32;
    // the cells tell the columns: those before the first one of the second row
    let list: Vec<_> = cells.iter().map(|f| places.get(*f)).collect::<Option<_>>()?;
    let cols = list.iter().take_while(|c| c.y == 0).count() as u32;
    let is = |i: u32, c: &anim::Cell| *c == anim::Cell { x: i % cols * w, y: i / cols * h, w, h, ..Default::default() };
    if cols == 0 || !(0..n).zip(&list).all(|(i, c)| is(i, c)) {
        return None;
    }
    let grid = (cols, n.div_ceil(cols));
    let size = (cols * w, grid.1 * h);
    // cheap look at the header first
    if size.0.max(size.1) > MAX_SIDE || sprites::size(file) != Some(size) {
        return None;
    }
    whole(file).ok().filter(|s| s.original && s.size == size).map(|s| Sheet { grid, ..s })
}

/// A new sheet of these cells. Also tells how many frames could not be read. None if cancelled.
fn pack(s: &Sprite, a: &Anim, cells: &[usize], size: (u32, u32), cancel: &AtomicBool) -> Result<Option<(Sheet, usize)>> {
    let mut places: Vec<(usize, usize)> = cells.iter().enumerate().map(|(i, f)| (*f, i)).collect();
    places.sort_unstable();
    let of = |f: usize| {
        let from = places.partition_point(|p| p.0 < f);
        places[from..].iter().take_while(move |p| p.0 == f).map(|p| p.1 as u32)
    };
    let grid = arrange(cells.len(), size);
    let mut sheet = RgbaImage::new(grid.0 * size.0, grid.1 * size.1);
    let last = places.last().map_or(0, |p| p.0);
    let frames = places.chunk_by(|a, b| a.0 == b.0).count();
    let go = || !cancel.load(Ordering::Relaxed);
    let mut seen = 0;
    let lost = anim::each(&s.files, a, |i| go() && of(i).next().is_some(), |i, im| {
        let im = sprites::shrink(im, size.0.max(size.1));
        seen += 1;
        for k in of(i) {
            copy(&im, &mut sheet, k % grid.0 * size.0, k / grid.0 * size.1);
        }
        i < last && go()
    })?;
    if !go() {
        return Ok(None);
    }
    let lost = lost + frames - seen;
    if lost >= frames {
        bail!("its frames can't be read");
    }
    let bytes = png(&sheet)?;
    Ok(Some((Sheet { png: bytes, size: sheet.dimensions(), grid, original: false }, lost)))
}

/// Copies whole rows, hidden colours included.
fn copy(from: &RgbaImage, to: &mut RgbaImage, x: u32, y: u32) {
    let (w, width) = (from.width() as usize * 4, to.width() as usize * 4);
    for (v, row) in from.as_raw().chunks_exact(w).enumerate() {
        let start = (y as usize + v) * width + x as usize * 4;
        to.as_mut()[start..start + w].copy_from_slice(row);
    }
}

// ---------------------------------------------------------------- the object

/// A value as Resonite stores it: the type of every number matters.
enum V {
    F(f64),
    I(i32),
    Long(i64),
    B(bool),
    S(String),
    Null,
    List(Vec<V>),
    Map(Vec<(String, V)>),
}

impl From<&str> for V {
    fn from(s: &str) -> V {
        V::S(s.into())
    }
}

fn map<const N: usize>(items: [(&str, V); N]) -> V {
    V::Map(items.into_iter().map(|(k, v)| (k.into(), v)).collect())
}

fn floats<const N: usize>(v: [f64; N]) -> V {
    V::List(v.into_iter().map(V::F).collect())
}

fn bson(items: Vec<(String, &V)>) -> Vec<u8> {
    let mut out = vec![0; 4];
    for (name, v) in items {
        let (kind, data) = match v {
            V::F(n) => (1, n.to_le_bytes().to_vec()),
            V::S(s) => (2, [&(s.len() as i32 + 1).to_le_bytes(), s.as_bytes(), &[0]].concat()),
            V::Map(m) => (3, document(m)),
            V::List(l) => (4, bson(l.iter().enumerate().map(|(i, v)| (i.to_string(), v)).collect())),
            V::B(b) => (8, vec![*b as u8]),
            V::Null => (10, vec![]),
            V::I(n) => (16, n.to_le_bytes().to_vec()),
            V::Long(n) => (18, n.to_le_bytes().to_vec()),
        };
        out.push(kind);
        out.extend(name.as_bytes());
        out.push(0);
        out.extend(data);
    }
    out.push(0);
    let len = out.len() as i32;
    out[..4].copy_from_slice(&len.to_le_bytes());
    out
}

fn document(m: &[(String, V)]) -> Vec<u8> {
    bson(m.iter().map(|(k, v)| (k.clone(), v)).collect())
}

/// Hands out ids and collects the components.
#[derive(Default)]
struct Object {
    ids: u32,
    types: Vec<String>,
    components: Vec<V>,
}

const COMPONENT: &str = "[FrooxEngine]FrooxEngine.";

impl Object {
    fn id(&mut self) -> String {
        self.ids += 1;
        format!("{:08x}-0000-0000-0000-000000000000", self.ids - 1)
    }

    /// A value with an id of its own.
    fn member(&mut self, v: V) -> (String, V) {
        let id = self.id();
        (id.clone(), map([("ID", V::S(id)), ("Data", v)]))
    }

    /// Returns the ids of the component and of its fields.
    fn add<const N: usize>(&mut self, kind: &str, order: i32, fields: [(&str, V); N]) -> (String, [String; N]) {
        let id = self.id();
        let mut data = vec![("ID".to_string(), V::S(id.clone())), ("persistent-ID".into(), V::S(self.id()))];
        data.push(("UpdateOrder".into(), self.member(V::I(order)).1));
        data.push(("Enabled".into(), self.member(V::B(true)).1));
        let ids = fields.map(|(name, v)| {
            let (id, v) = self.member(v);
            data.push((name.into(), v));
            id
        });
        let kind = format!("{COMPONENT}{kind}");
        let index = self.types.iter().position(|t| *t == kind).unwrap_or_else(|| {
            self.types.push(kind);
            self.types.len() - 1
        });
        self.components.push(map([("Type", V::I(index as i32)), ("Data", V::Map(data))]));
        (id, ids)
    }
}

/// The object as BSON. `sheet`: hash of the image; `frame`: size of one frame; `play`: cells and cells a second.
fn object(title: &str, sheet: &str, frame: (u32, u32), (cols, rows): (u32, u32), play: Option<(usize, f64)>) -> Vec<u8> {
    let mut o = Object::default();
    let (slot, list) = (o.id(), o.id());
    let texture = o.add("StaticTexture2D", 0, [
        ("URL", V::S(format!("@packdb:///{sheet}"))),
        ("FilterMode", "Point".into()),
        ("Uncompressed", V::B(true)),
        ("PreferredProfile", "sRGB".into()),
        ("WrapModeU", "Clamp".into()),
        ("WrapModeV", "Clamp".into()),
        ("PowerOfTwoAlignThreshold", V::F(0.0)),
        ("MipMaps", V::B(false)),
    ]);
    let tint = V::List(vec![V::F(1.0), V::F(1.0), V::F(1.0), V::F(1.0), "sRGB".into()]);
    let part = (1.0 / cols as f64, 1.0 / rows as f64);
    let (material, [_, _, scale, offset, ..]) = o.add("UnlitMaterial", 0, [
        ("TintColor", tint),
        ("Texture", V::S(texture.0)),
        ("TextureScale", floats([part.0, part.1])),
        // the first cell is at the top, 0 is the bottom
        ("TextureOffset", floats([0.0, 1.0 - part.1])),
        ("BlendMode", "Alpha".into()),
        ("ZWrite", "On".into()),
        ("Sidedness", "Double".into()),
    ]);
    let long = frame.0.max(frame.1) as f64;
    let (w, h) = (frame.0 as f64 / long, frame.1 as f64 / long);
    let quad = o.add("QuadMesh", 0, [("Size", floats([w, h]))]);
    let material = o.member(V::S(material)).1;
    o.add("MeshRenderer", 0, [("Mesh", V::S(quad.0)), ("Materials", V::List(vec![material]))]);
    if let Some((cells, fps)) = play {
        let size = V::List(vec![V::I(cols as i32), V::I(rows as i32)]);
        let atlas = o.add("AtlasInfo", 0, [("GridSize", size), ("GridFrames", V::I(cells as i32))]);
        let (_, [.., at]) = o.add("UVAtlasAnimator", 0, [
            ("ScaleField", V::S(scale)),
            ("OffsetField", V::S(offset)),
            ("AtlasInfo", V::S(atlas.0)),
            ("Frame", V::I(0)),
        ]);
        o.add("TimeIntDriver", 0, [
            ("Scale", V::F(fps)),
            ("Repeat", V::I(cells as i32)),
            ("PingPong", V::B(false)),
            ("Target", V::S(at)),
        ]);
    }
    o.add("BoxCollider", 1_000_000, [("Type", "NoCollision".into()), ("Size", floats([w, h, 0.0]))]);
    o.add("Grabbable", 0, [("Scalable", V::B(true))]);
    o.add("ObjectRoot", 0, []);

    let components = V::List(std::mem::take(&mut o.components));
    let object = map([
        ("ID", V::S(slot)),
        ("Components", map([("ID", V::S(list)), ("Data", components)])),
        ("Name", o.member(title.into()).1),
        ("Tag", o.member(V::Null).1),
        ("Active", o.member(V::B(true)).1),
        ("Persistent-ID", V::S(o.id())),
        ("Position", o.member(floats([0.0; 3])).1),
        ("Rotation", o.member(floats([0.0, 0.0, 0.0, 1.0])).1),
        ("Scale", o.member(floats([METRES; 3])).1),
        ("OrderOffset", o.member(V::Long(0)).1),
        ("ParentReference", V::S(o.id())),
        ("Children", V::List(vec![])),
    ]);
    // without these Resonite would convert the object from an older version
    let flags = [
        "ColorManagement", "ResetGUID", "ProtoFlux", "TEXTURE_QUALITY", "TypeManagement", "ALIGNER_FILTERING", "PhotonDust", "Awwdio", "NetCore",
        "RESONITE_LINK",
    ];
    let versions = [("QuadMesh", 1), ("BoxCollider", 1), ("Grabbable", 2)];
    let root = [
        ("VersionNumber", VERSION.into()),
        ("FeatureFlags", V::Map(flags.map(|f| (f.to_string(), V::I(0))).into())),
        ("Types", V::List(o.types.iter().map(|t| t.as_str().into()).collect())),
        ("TypeVersions", V::Map(versions.map(|(t, v)| (format!("{COMPONENT}{t}"), V::I(v))).into())),
        ("Object", object),
        ("Assets", V::List(vec![])),
    ];
    document(&root.map(|(k, v)| (k.to_string(), v)))
}

// ---------------------------------------------------------------- the file

fn sha(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// `2026-12-25T03:04:05.678Z`
fn iso(t: SystemTime) -> String {
    let ms = t.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
    let (days, ms) = (ms / 86_400_000, ms % 86_400_000);
    // the calendar repeats every 400 years = 146097 days; years start in March, so that the leap day is the last
    let z = days + 719_468;
    let (era, day) = (z / 146_097, z % 146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let m = (5 * day + 2) / 153;
    let month = if m < 10 { m + 3 } else { m - 9 };
    let year = year + era * 400 + (month <= 2) as i64;
    let s = ms / 1000;
    format!("{year:04}-{month:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z", day - (153 * m + 2) / 5 + 1, s / 3600, s / 60 % 60, s % 60, ms % 1000)
}

/// A zip without compression: the image and the object are compressed already.
fn zip(files: &[(String, &[u8])]) -> Vec<u8> {
    let (mut out, mut list) = (Vec::new(), Vec::new());
    for (name, data) in files {
        let start = out.len() as u32;
        // version, flags, method, time, date (1980-01-01), checksum, both sizes, length of the name, no extra field
        let mut head: Vec<u8> = [20u16, 0, 0, 0, 0x21].iter().flat_map(|n| n.to_le_bytes()).collect();
        let len = data.len() as u32;
        head.extend([crc32fast::hash(data), len, len, name.len() as u32].iter().flat_map(|n| n.to_le_bytes()));
        out.extend([b"PK\x03\x04", &head[..], name.as_bytes(), data].concat());
        // made by; then the same; no comment, disk 0, no attributes
        list.extend([b"PK\x01\x02\x14\0", &head[..], &[0; 10], &start.to_le_bytes(), name.as_bytes()].concat());
    }
    let (start, n) = (out.len() as u32, (files.len() as u16).to_le_bytes());
    out.extend(&list);
    out.extend([b"PK\x05\x06\0\0\0\0", &n[..], &n, &(list.len() as u32).to_le_bytes(), &start.to_le_bytes(), &[0, 0]].concat());
    out
}

/// Puts the object and its image into a file.
fn package(title: &str, object: &[u8], sheet: &[u8], now: SystemTime) -> Result<Vec<u8>> {
    let mut main = b"FrDT\0\0\0\0\x03".to_vec();
    let params = brotli::enc::BrotliEncoderParams { quality: 9, ..Default::default() };
    brotli::BrotliCompress(&mut &object[..], &mut main, &params)?;
    let (image, main_hash, now) = (sha(sheet), sha(&main), iso(now));
    let record = json!({
        "id": "R-Main", "ownerId": "U-modelshelf", "assetUri": format!("packdb:///{main_hash}"),
        "version": {"globalVersion": 0, "localVersion": 0, "lastModifyingUserId": null, "lastModifyingMachineId": null},
        "name": title, "description": null, "recordType": "object", "ownerName": null, "tags": null, "path": null, "thumbnailUri": null,
        "lastModificationTime": now, "creationTime": now, "firstPublishTime": null,
        "isDeleted": false, "isPublic": false, "isForPatrons": false, "isListed": false, "isReadOnly": false,
        "visits": 0, "rating": 0, "randomOrder": 0, "submissions": null,
        "assetManifest": [{"hash": image, "bytes": sheet.len()}], "migrationMetadata": null,
    });
    let record = record.to_string();
    Ok(zip(&[(format!("Assets/{image}"), sheet), (format!("Assets/{main_hash}"), &main), ("R-Main.record".into(), record.as_bytes())]))
}

/// Builds the package of a sprite. Slow, for worker threads. None if `cancel` was set.
pub fn build(s: &Sprite, cancel: &AtomicBool) -> Result<Option<Built>> {
    let Some(first) = s.files.first() else { bail!("no files") };
    let mut notes = Vec::new();
    let mut fps = None;
    let mut cells = vec![0];
    let playing = s.anim.as_ref().filter(|a| a.len() > 1 && !a.clips.is_empty());
    let (sheet, frame) = if let Some(a) = playing {
        let steps = merge(steps(a, s.clip, a.len()));
        if steps.is_empty() {
            bail!("it has no frames");
        }
        let full = (a.size.0.max(1), a.size.1.max(1));
        let (t, size) = fit(&steps, full);
        let t = t.once();
        if t.dropped > 0 {
            notes.push(format!("{} of {} frames left out, it is too long for one image", t.dropped, steps.len()));
        } else if t.off > UNSEEN {
            notes.push(format!("timing rounded, frames change up to {:.0} ms early or late", t.off));
        }
        if size != full {
            notes.push(format!("frames shrunk from {} x {} to {} x {} pixels to fit in one image", full.0, full.1, size.0, size.1));
        }
        let kept = if size == full { untouched(first, a, &t.cells) } else { None };
        let sheet = match kept {
            Some(sheet) => sheet,
            None => {
                let Some((sheet, lost)) = pack(s, a, &t.cells, size, cancel)? else { return Ok(None) };
                if lost > 0 {
                    notes.push(format!("{lost} frames could not be read"));
                }
                sheet
            }
        };
        fps = (t.cells.len() > 1).then_some(1000.0 / t.tick);
        cells = t.cells;
        (sheet, size)
    } else {
        let sheet = whole(first).with_context(|| first.display().to_string())?;
        let size = sheet.size;
        (sheet, size)
    };
    if cancel.load(Ordering::Relaxed) {
        return Ok(None);
    }
    let title = s.title();
    let object = object(&title, &sha(&sheet.png), frame, sheet.grid, fps.map(|f| (cells.len(), f)));
    let bytes = package(&title, &object, &sheet.png, SystemTime::now())?;
    let n = cells.len();
    cells.sort_unstable();
    cells.dedup();
    let note = (!notes.is_empty()).then(|| notes.join("; "));
    Ok(Some(Built { bytes, title, frames: cells.len(), cells: n, grid: sheet.grid, sheet: sheet.size, fps, original: sheet.original, note }))
}

/// A name that Windows takes, with this ending.
pub fn file_name(title: &str, ending: &str) -> String {
    let safe: String = title.chars().map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c }).take(100).collect();
    let mut safe = safe.trim().trim_end_matches(['.', ' ']).to_string();
    let device = safe.split('.').next().unwrap_or_default().trim_end().to_uppercase();
    let numbered = |d: &str| device.strip_prefix(d).is_some_and(|n| n.chars().count() == 1 && n.chars().all(|c| "123456789¹²³".contains(c)));
    if ["CON", "PRN", "AUX", "NUL"].contains(&device.as_str()) || numbered("COM") || numbered("LPT") {
        safe.insert(0, '_');
    }
    if safe.is_empty() {
        safe.push_str("sprite");
    }
    safe + "." + ending
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anim::{Clip, Frames, Source};
    use std::collections::HashSet;

    // -------- reading what was written

    fn int(b: &[u8], at: usize) -> i32 {
        i32::from_le_bytes(b[at..at + 4].try_into().unwrap())
    }

    /// The files of a zip, found through its list at the end.
    fn unzip(b: &[u8]) -> Vec<(String, Vec<u8>)> {
        let end = b.len() - 22;
        assert_eq!(&b[end..end + 4], b"PK\x05\x06");
        let short = |at: usize| u16::from_le_bytes(b[at..at + 2].try_into().unwrap()) as usize;
        let mut at = int(b, end + 16) as usize;
        assert_eq!(at + int(b, end + 12) as usize, end);
        let mut out = Vec::new();
        for _ in 0..short(end + 10) {
            assert_eq!(&b[at..at + 4], b"PK\x01\x02");
            let (len, name, start) = (int(b, at + 20) as usize, short(at + 28), int(b, at + 42) as usize);
            assert_eq!(&b[start..start + 4], b"PK\x03\x04");
            // checksum, sizes and the length of the name are the same in both places
            assert_eq!(b[at + 16..at + 30], b[start + 14..start + 28]);
            assert_eq!((short(at + 10), int(b, at + 24) as usize), (0, len));
            let data = b[start + 30 + name..start + 30 + name + len].to_vec();
            assert_eq!(crc32fast::hash(&data), int(b, at + 16) as u32);
            out.push((String::from_utf8(b[at + 46..at + 46 + name].to_vec()).unwrap(), data));
            at += 46 + name;
        }
        assert_eq!(at, end);
        out
    }

    /// Reads BSON. Numbers keep their type: doubles become floats, whole ones too.
    fn read(b: &[u8], list: bool) -> serde_json::Value {
        assert_eq!((int(b, 0) as usize, b[b.len() - 1]), (b.len(), 0));
        let (mut at, mut items) = (4, Vec::new());
        while b[at] != 0 {
            let kind = b[at];
            let end = at + 1 + b[at + 1..].iter().position(|c| *c == 0).unwrap();
            let name = String::from_utf8(b[at + 1..end].to_vec()).unwrap();
            let d = &b[end + 1..];
            let (v, len) = match kind {
                1 => (json!(f64::from_le_bytes(d[..8].try_into().unwrap())), 8),
                2 => {
                    let n = int(d, 0) as usize;
                    assert_eq!(d[3 + n], 0);
                    (json!(std::str::from_utf8(&d[4..3 + n]).unwrap()), 4 + n)
                }
                3 | 4 => (read(&d[..int(d, 0) as usize], kind == 4), int(d, 0) as usize),
                8 => (json!(d[0] == 1), 1),
                10 => (json!(null), 0),
                16 => (json!(int(d, 0)), 4),
                18 => (json!({"long": i64::from_le_bytes(d[..8].try_into().unwrap())}), 8),
                _ => panic!("type {kind}"),
            };
            items.push((name, v));
            at = end + 1 + len;
        }
        assert_eq!(at + 1, b.len());
        if list {
            assert!(items.iter().enumerate().all(|(i, x)| x.0 == i.to_string()));
            items.into_iter().map(|x| x.1).collect()
        } else {
            serde_json::Value::Object(items.into_iter().collect())
        }
    }

    /// A package taken apart: components by name, the whole object, the image file.
    struct Open {
        parts: serde_json::Map<String, serde_json::Value>,
        root: serde_json::Value,
        image: Vec<u8>,
    }

    impl Open {
        fn new(b: &Built) -> Open {
            let files = unzip(&b.bytes);
            assert_eq!((files.len(), files[2].0.as_str()), (3, "R-Main.record"));
            for (name, data) in &files[..2] {
                assert_eq!(*name, format!("Assets/{}", sha(data)));
            }
            let record: serde_json::Value = serde_json::from_slice(&files[2].1).unwrap();
            let (image, main) = (&files[0], &files[1]);
            assert_eq!(record["assetUri"], main.0.replace("Assets/", "packdb:///"));
            assert_eq!(record["assetManifest"], json!([{"hash": &image.0[7..], "bytes": image.1.len()}]));
            assert_eq!(record["name"], b.title);
            assert_eq!(&main.1[..9], b"FrDT\0\0\0\0\x03");
            let mut raw = Vec::new();
            brotli::BrotliDecompress(&mut &main.1[9..], &mut raw).unwrap();
            let root = read(&raw, false);
            assert_eq!(root["Object"]["Name"]["Data"], b.title);

            let mut parts = serde_json::Map::new();
            for c in root["Object"]["Components"]["Data"].as_array().unwrap() {
                let kind = root["Types"][c["Type"].as_u64().unwrap() as usize].as_str().unwrap();
                parts.insert(kind.strip_prefix(COMPONENT).unwrap().into(), c["Data"].clone());
            }
            let o = Open { parts, root, image: image.1.clone() };
            assert_eq!(*o.get("StaticTexture2D", "URL"), format!("@packdb:///{}", &image.0[7..]));
            o.check_ids();
            o
        }

        fn get(&self, part: &str, field: &str) -> &serde_json::Value {
            &self.parts[part][field]["Data"]
        }

        /// Every id is there once, and what refers to one finds the right kind of thing.
        fn check_ids(&self) {
            fn ids(v: &serde_json::Value, out: &mut Vec<String>) {
                match v {
                    serde_json::Value::Object(m) => {
                        for (k, v) in m {
                            if ["ID", "persistent-ID", "Persistent-ID", "ParentReference"].contains(&k.as_str()) {
                                out.push(v.as_str().unwrap().into());
                            }
                            ids(v, out);
                        }
                    }
                    serde_json::Value::Array(a) => a.iter().for_each(|v| ids(v, out)),
                    _ => {}
                }
            }
            let mut all = Vec::new();
            ids(&self.root, &mut all);
            assert_eq!(all.iter().collect::<HashSet<_>>().len(), all.len());
            let whole = |p: &str| self.parts[p]["ID"].clone();
            let field = |p: &str, f: &str| self.parts[p][f]["ID"].clone();
            assert_eq!(*self.get("UnlitMaterial", "Texture"), whole("StaticTexture2D"));
            assert_eq!(*self.get("MeshRenderer", "Mesh"), whole("QuadMesh"));
            assert_eq!(self.get("MeshRenderer", "Materials")[0]["Data"], whole("UnlitMaterial"));
            if self.parts.contains_key("AtlasInfo") {
                assert_eq!(*self.get("UVAtlasAnimator", "ScaleField"), field("UnlitMaterial", "TextureScale"));
                assert_eq!(*self.get("UVAtlasAnimator", "OffsetField"), field("UnlitMaterial", "TextureOffset"));
                assert_eq!(*self.get("UVAtlasAnimator", "AtlasInfo"), whole("AtlasInfo"));
                assert_eq!(*self.get("TimeIntDriver", "Target"), field("UVAtlasAnimator", "Frame"));
            }
        }

        /// The first pixel of what Resonite shows at each of these times, in milliseconds.
        fn shown(&self, times: &[f64]) -> Vec<u8> {
            let im = image::load_from_memory(&self.image).unwrap().to_rgba8();
            let int = |p, f, i: usize| self.get(p, f)[i].as_u64().unwrap() as u32;
            let (cols, rows) = (int("AtlasInfo", "GridSize", 0), int("AtlasInfo", "GridSize", 1));
            let (w, h) = (im.width() / cols, im.height() / rows);
            let scale = self.get("TimeIntDriver", "Scale").as_f64().unwrap();
            let n = self.get("TimeIntDriver", "Repeat").as_u64().unwrap();
            assert_eq!(*self.get("AtlasInfo", "GridFrames"), n);
            let cell = |t: &f64| ((t / 1000.0 * scale) as u64 % n) as u32;
            times.iter().map(cell).map(|i| im.get_pixel(i % cols * w, i / cols * h)[0]).collect()
        }
    }

    // -------- sprites to build

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Dir {
            let d = std::env::temp_dir().join(format!("modelshelf-resonite-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&d).unwrap();
            Dir(d)
        }
        fn save(&self, name: &str, im: &RgbaImage) -> PathBuf {
            let p = self.0.join(name);
            im.save(&p).unwrap();
            p
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Frame i is filled with the grey 10 * i + 5.
    fn grid(cols: u32, rows: u32, (w, h): (u32, u32)) -> RgbaImage {
        RgbaImage::from_fn(cols * w, rows * h, |x, y| {
            let c = ((y / h * cols + x / w) * 10 + 5) as u8;
            image::Rgba([c, c, c, 255])
        })
    }

    fn clip(name: &str, frames: &[u32], ms: &[f32], loops: bool) -> Clip {
        let ms = if ms.len() == 1 { vec![ms[0]; frames.len()] } else { ms.to_vec() };
        Clip { name: name.into(), frames: frames.to_vec(), ms, loops }
    }

    fn sprite(file: PathBuf, a: Anim, clips: Vec<Clip>) -> Sprite {
        Sprite { name: "hero".into(), files: vec![file], anim: Some(Anim { clips, ..a }), clip: None }
    }

    fn make(s: &Sprite) -> Built {
        build(s, &AtomicBool::new(false)).unwrap().unwrap()
    }

    fn all(c: &Clip) -> Vec<Step> {
        let a = Anim { source: Source::Json, size: (1, 1), frames: Frames::Files(1000), clips: vec![c.clone()], guess: None };
        merge(steps(&a, None, a.len()))
    }

    fn plan(c: &Clip, cheap: usize, limit: usize) -> Timing {
        Timing::plan(&all(c), cheap, limit)
    }

    // -------- tests

    #[test]
    fn steady_times() {
        let t = plan(&clip("", &[0, 1, 2], &[80.0], true), 100, 100);
        assert_eq!((t.cells, t.tick), (vec![0, 1, 2], 80.0));
        // the last frame is held for half a second
        let t = plan(&clip("", &[0, 1, 2], &[100.0], false), 100, 100);
        assert_eq!((t.cells, t.tick), (vec![0, 1, 2, 2, 2, 2, 2, 2], 100.0));
        let t = plan(&clip("", &[0, 1, 2, 3], &[83.333], false), 100, 100);
        assert_eq!(t.cells.len(), 10);
        // 5 x 200 + 500 is no multiple of 200: a cell for every 100
        let t = plan(&clip("", &[0, 1, 2, 3, 4], &[200.0], false), 100, 100);
        assert_eq!((t.cells.len(), t.tick), (15, 100.0));
        // there and back again; the same frame twice in a row is one that stays longer
        let t = plan(&clip("", &[0, 1, 2, 1], &[50.0], true), 100, 100);
        assert_eq!(t.cells, [0, 1, 2, 1]);
        let t = plan(&clip("", &[0, 0, 1, 1], &[50.0], true), 100, 100);
        assert_eq!((t.cells, t.tick), (vec![0, 1], 100.0));
        // what repeats as a whole is stored once
        let t = plan(&clip("", &[0, 1, 0, 1], &[50.0], true), 100, 100).once();
        assert_eq!((t.cells, t.tick), (vec![0, 1], 50.0));
    }

    #[test]
    fn uneven_times() {
        let t = plan(&clip("", &[0, 1, 2], &[70.0, 350.0, 70.0], true), 100, 100);
        assert_eq!((t.cells, t.tick), (vec![0, 1, 1, 1, 1, 1, 2], 70.0));
        // half of the shortest divides all
        let t = plan(&clip("", &[0, 1, 2], &[40.0, 220.0, 40.0], true), 100, 100);
        assert_eq!((t.cells.len(), t.tick), (15, 20.0));
        // 1 ms would be exact, but some rounding is not seen
        let ms = [33.0, 71.0, 97.0, 103.0, 41.0];
        let t = plan(&clip("", &[0, 1, 2, 3, 4], &ms, true), 200, 1000);
        assert!(t.cells.len() < 60 && t.off <= UNSEEN && t.dropped == 0, "{t:?}");
        assert!((t.cells.len() as f64 * t.tick - 345.0).abs() < 0.01);
        // a short frame among long ones gets its cell although it takes many
        let t = plan(&clip("", &[0, 1, 2], &[3000.0, 20.0, 3000.0], true), 10, 1000);
        assert_eq!((t.dropped, t.cells.iter().any(|f| *f == 1)), (0, true));
    }

    #[test]
    fn too_many_cells() {
        let frames: Vec<u32> = (0..100).collect();
        let t = plan(&clip("", &frames, &[50.0], true), 10, 40);
        assert_eq!((t.cells.len(), t.dropped), (40, 60));
        assert!((t.cells.len() as f64 * t.tick - 5000.0).abs() < 0.01);
        assert!(t.cells.is_sorted() && t.off <= t.tick);

        let of = |n: u32, size| {
            let frames: Vec<u32> = (0..n).collect();
            fit(&all(&clip("", &frames, &[50.0], true)), size)
        };
        // 16 frames of 1000 pixels fit, 17 only if they are smaller, 100 don't fit at half the size
        assert_eq!((of(16, (1000, 1000)).1, of(16, (1000, 1000)).0.dropped), ((1000, 1000), 0));
        let (t, size) = of(17, (1000, 1000));
        assert_eq!((t.dropped, size, room(size)), (0, (819, 819), 25));
        let (t, size) = of(100, (1000, 1000));
        assert_eq!((t.cells.len(), t.dropped, size), (64, 36, (500, 500)));
        // more frames than any sheet may have: making them smaller would not help
        let (t, size) = of(1000, (16, 16));
        assert_eq!((t.cells.len(), size), (1000, (16, 16)));
        let long: Vec<Step> = (0..3000).map(|frame| Step { frame, ms: 10.0, hold: 0.0 }).collect();
        let (t, size) = fit(&long, (16, 16));
        assert_eq!((t.cells.len(), size), (MAX_CELLS, (16, 16)));
        // one frame bigger than a sheet
        assert_eq!(of(2, (8192, 100)).1, (4096, 50));
    }

    #[test]
    fn about_square() {
        assert_eq!(arrange(16, (64, 64)), (4, 4));
        assert_eq!(arrange(5, (64, 64)), (2, 3));
        assert_eq!(arrange(90, (320, 180)), (7, 13));
        assert_eq!(arrange(1, (9, 9)), (1, 1));
        for (n, size) in [(3, (4096, 100)), (40, (100, 4096)), (1024, (128, 128)), (7, (1300, 1300))] {
            let (c, r) = arrange(n, size);
            assert!((c * r) as usize >= n && c * size.0 <= MAX_SIDE && r * size.1 <= MAX_SIDE, "{n} {size:?}: {c} x {r}");
        }
    }

    #[test]
    fn keeps_the_original_sheet() {
        let d = Dir::new("original");
        let file = d.save("a.png", &grid(4, 2, (8, 6)));
        let a = Anim::grid(Source::Json, (32, 12), (4, 2, 7), 100.0, true);
        let whole = clip("", &[0, 1, 2, 3, 4, 5, 6], &[100.0], true);
        let s = sprite(file.clone(), a.clone(), vec![whole.clone()]);
        let b = make(&s);
        let o = Open::new(&b);
        assert!(b.original && o.image == std::fs::read(&file).unwrap());
        assert_eq!((b.frames, b.cells, b.grid, b.sheet, b.fps, &b.note), (7, 7, (4, 2), (32, 12), Some(10.0), &None));
        assert_eq!(o.shown(&[10.0, 90.0, 110.0, 450.0, 650.0, 750.0]), [5, 5, 15, 45, 65, 5]);
        // top left cell first: 0 is the bottom
        assert_eq!(*o.get("UnlitMaterial", "TextureScale"), json!([0.25, 0.5]));
        assert_eq!(*o.get("UnlitMaterial", "TextureOffset"), json!([0.0, 0.5]));
        // other orders, parts, holds and sheets with something at the edge are packed again
        for c in [clip("", &[1, 0, 2, 3, 4, 5, 6], &[100.0], true), clip("", &[0, 1, 2], &[100.0], true), Clip { loops: false, ..whole.clone() }] {
            let b = make(&sprite(file.clone(), a.clone(), vec![c.clone()]));
            assert!(!b.original, "{c:?}");
            let frames: Vec<u8> = c.frames.iter().map(|f| *f as u8 * 10 + 5).collect();
            let times: Vec<f64> = (0..frames.len()).map(|i| i as f64 * 100.0 + 50.0).collect();
            assert_eq!(Open::new(&b).shown(&times), frames);
        }
        let im = grid(4, 2, (8, 6));
        let wide = d.save("b.png", &RgbaImage::from_fn(35, 12, |x, y| *im.get_pixel(x.min(31), y)));
        assert!(!make(&sprite(wide, a, vec![whole])).original);
    }

    #[test]
    fn packs_every_kind_of_frames() {
        let d = Dir::new("kinds");
        // a trimmed frame, and one that is stored turned
        let sheet = d.save("atlas.png", &RgbaImage::from_fn(20, 10, |x, _| image::Rgba([if x < 10 { 50 } else { 60 }, 0, 0, 255])));
        let cells = vec![
            anim::Cell { x: 0, y: 0, w: 2, h: 3, dx: 1, dy: 1, rotated: false },
            anim::Cell { x: 12, y: 0, w: 4, h: 5, dx: 0, dy: 0, rotated: true },
        ];
        let a = Anim { source: Source::Json, size: (4, 5), frames: Frames::Cells(cells), clips: vec![], guess: None };
        let o = Open::new(&make(&sprite(sheet, a, vec![clip("", &[1, 0], &[100.0], true)])));
        let im = image::load_from_memory(&o.image).unwrap().to_rgba8();
        assert_eq!(im.dimensions(), (8, 5));
        assert_eq!((im.get_pixel(3, 4)[0], im.get_pixel(4, 0)[3], im.get_pixel(5, 1)[0], im.get_pixel(7, 1)[3]), (60, 0, 50, 0));

        // files, one of them gone, there and back again; the colour of hidden pixels stays
        let mut files: Vec<PathBuf> = (0..3).map(|i| d.save(&format!("f{i}.png"), &RgbaImage::from_pixel(3, 2, image::Rgba([i * 10 + 5, 1, 2, i])))).collect();
        let a = Anim::plain(Source::Files, (3, 2), Frames::Files(3), 100.0, true);
        let there = clip("", &[0, 1, 2, 1], &[100.0], true);
        let mut s = Sprite { files: files.clone(), ..sprite(files[0].clone(), a, vec![there]) };
        let b = make(&s);
        assert_eq!((b.frames, b.cells, &b.note), (3, 4, &None));
        assert_eq!(Open::new(&b).shown(&[50.0, 150.0, 250.0, 350.0, 450.0]), [5, 15, 25, 15, 5]);
        files[1] = d.0.join("gone.png");
        s.files = files;
        assert_eq!(make(&s).note.as_deref(), Some("1 frames could not be read"));
        s.files = vec![d.0.join("gone.png"); 3];
        assert!(build(&s, &AtomicBool::new(false)).is_err());

        // a GIF with times of its own
        let path = d.0.join("a.gif");
        let mut e = image::codecs::gif::GifEncoder::new(std::fs::File::create(&path).unwrap());
        for (c, ms) in [(100u8, 50u32), (200, 150)] {
            let im = RgbaImage::from_pixel(4, 4, image::Rgba([c, c, c, 255]));
            e.encode_frame(image::Frame::from_parts(im, 0, 0, image::Delay::from_numer_denom_ms(ms, 1))).unwrap();
        }
        drop(e);
        let a = anim::embedded(&std::fs::read(&path).unwrap(), Source::Gif, |_| {}).unwrap();
        let clips = vec![Clip { loops: true, ..a.clips[0].clone() }];
        let b = make(&sprite(path, a, clips));
        assert_eq!((b.frames, b.cells, b.fps), (2, 4, Some(20.0)));
        assert_eq!(Open::new(&b).shown(&[25.0, 60.0, 190.0, 210.0]), [100, 200, 200, 100]);
    }

    #[test]
    fn one_clip_or_all() {
        let d = Dir::new("clips");
        let file = d.save("a.png", &grid(4, 1, (4, 8)));
        let a = Anim::grid(Source::Json, (16, 8), (4, 1, 4), 100.0, true);
        let mut s = sprite(file, a, vec![clip("run", &[0, 1], &[100.0], true), clip("", &[3, 2], &[200.0], true)]);
        let b = make(&s);
        assert_eq!((b.title.as_str(), b.cells), ("hero", 6));
        assert_eq!(Open::new(&b).shown(&[50.0, 150.0, 250.0, 350.0, 450.0, 550.0]), [5, 15, 35, 35, 25, 25]);
        s.clip = Some(1);
        let b = make(&s);
        let o = Open::new(&b);
        assert_eq!((b.title.as_str(), b.cells, b.fps), ("hero - clip 2", 2, Some(5.0)));
        assert_eq!(o.shown(&[50.0, 250.0]), [35, 25]);
        // half a metre high, a quarter wide, and so is what can be grabbed
        assert_eq!(*o.get("QuadMesh", "Size"), json!([0.5, 1.0]));
        assert_eq!(*o.get("BoxCollider", "Size"), json!([0.5, 1.0, 0.0]));
        assert_eq!(o.root["Object"]["Scale"]["Data"], json!([0.5, 0.5, 0.5]));
        assert_eq!((o.get("Grabbable", "Scalable"), o.get("UnlitMaterial", "ZWrite")), (&json!(true), &json!("On")));
        assert_eq!(o.root["Object"]["OrderOffset"]["Data"], json!({"long": 0}));
        // cancelled
        assert!(build(&s, &AtomicBool::new(true)).unwrap().is_none());
    }

    #[test]
    fn stills() {
        let d = Dir::new("stills");
        let file = d.save("a.png", &grid(4, 1, (4, 4)));
        let s = |file: &Path, anim| Sprite { name: "still".into(), files: vec![file.into()], anim, clip: None };
        for a in [None, Some(Anim::still(Source::Still, (16, 4))), Some(Anim { guess: Some((4, 1)), ..Anim::still(Source::Guess, (16, 4)) })] {
            let b = make(&s(&file, a));
            let o = Open::new(&b);
            assert!(b.original && o.image == std::fs::read(&file).unwrap());
            assert_eq!((b.fps, b.cells, b.sheet), (None, 1, (16, 4)));
            assert!(["AtlasInfo", "UVAtlasAnimator", "TimeIntDriver"].iter().all(|p| !o.parts.contains_key(*p)));
            assert_eq!(*o.get("UnlitMaterial", "TextureScale"), json!([1.0, 1.0]));
            assert_eq!(*o.get("QuadMesh", "Size"), json!([1.0, 0.25]));
        }
        // a clip of one frame shows only that
        let a = Anim::grid(Source::Json, (16, 4), (4, 1, 4), 100.0, true);
        let b = make(&sprite(file, a, vec![clip("", &[2], &[100.0], false)]));
        let o = Open::new(&b);
        assert_eq!((b.fps, b.sheet, o.parts.contains_key("AtlasInfo")), (None, (4, 4), false));
        assert_eq!(image::load_from_memory(&o.image).unwrap().to_rgba8().get_pixel(0, 0)[0], 25);
        // Resonite gets a PNG whatever the file is
        let gif = d.save("a.gif", &grid(1, 1, (4, 4)));
        let b = make(&s(&gif, None));
        assert!(!b.original && Open::new(&b).image.starts_with(PNG));
        std::fs::write(&gif, "no image").unwrap();
        assert!(build(&s(&gif, None), &AtomicBool::new(false)).is_err());
    }

    #[test]
    fn same_again() {
        let image = png(&grid(2, 1, (4, 4))).unwrap();
        let make = |now| package("a", &object("a", &sha(&image), (4, 4), (2, 1), Some((2, 5.0))), &image, now).unwrap();
        let t = SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(1_798_166_645_678);
        assert_eq!(make(t), make(t));
        assert_eq!(iso(t), "2026-12-25T02:44:05.678Z");
        for (s, text) in [(0, "1970-01-01"), (951_782_400, "2000-02-29"), (1_709_164_800, "2024-02-29"), (1_735_603_200, "2024-12-31"), (4_107_542_400, "2100-03-01")] {
            assert_eq!(iso(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(s))[..10], *text);
        }
        assert_eq!(sha(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn safe_names() {
        let f = |s: &str| file_name(s, "gif").strip_suffix(".gif").unwrap().to_string();
        assert_eq!(f("Campfire_Cozy"), "Campfire_Cozy");
        assert_eq!(f("hero - run/left: \"a\"?\n"), "hero - run_left_ _a___");
        assert_eq!((f(" a. . "), f("..."), f(""), f("***")), ("a".into(), "sprite".into(), "sprite".into(), "___".into()));
        assert_eq!((f("con"), f("LPT1.x"), f("com12"), f("console")), ("_con".into(), "_LPT1.x".into(), "com12".into(), "console".into()));
        assert_eq!(f(&"ä".repeat(300)).chars().count(), 100);
    }
}
