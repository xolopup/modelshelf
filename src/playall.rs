//! "Play all": every animated sprite that is visible in the grid plays, cheaply. Each animation is one texture that
//! holds all its frames, so playing only changes which part of it is drawn. They share a clock with 30 ticks a second.
//! Only what is on screen, and the row after it, is loaded, within a memory limit.
use crate::anim::{self, Anim};
use crate::gui::Load;
use crate::index::{Library, THUMB};
use crate::player::{shrunk, steps, Step};
use crate::sprites_ui::SMALL;
use crate::{db, sprites};
use anyhow::Result;
use eframe::egui::{self, load::SizedTexture, Color32, ColorImage, Pos2, Rect, TextureHandle, Vec2};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::Duration;

/// All of them together may use this much graphics memory.
const LIMIT: usize = 256 << 20;
/// One animation may use this much. Longer ones leave out frames, but keep their speed.
const ONE_LIMIT: usize = 16 << 20;
/// If many are visible, each may get as little as this before some keep their thumbnail.
const LEAST: usize = 1 << 20;
/// Goes to the graphics card per repaint, but always one texture.
const UPLOAD: usize = 8 << 20;
/// Seconds between two repaints.
const TICK: f64 = 1.0 / 30.0;
/// How long the same tiles have to stay before their animations are loaded, in seconds.
const SETTLE: f64 = 0.12;
/// The clock goes on by at most this much from one repaint to the next.
const LATE: f64 = 0.25;
/// Longest side of a frame: the smallest one that fills the tile is used.
const SIDES: [u32; 6] = [96, 128, 192, 256, 384, THUMB];
/// Border around each frame: a copy of its edge, so that its neighbour doesn't shine through.
const PAD: u32 = 1;

// ---------------------------------------------------------------- how an animation is stored

/// Frame size, number of frames to keep, and where they go.
#[derive(Clone, Debug, PartialEq)]
struct Plan {
    /// the longest side was limited to this
    side: u32,
    size: (u32, u32),
    /// size of a frame in the files
    full: (u32, u32),
    /// frame numbers, in the order they are stored
    frames: Vec<usize>,
    /// what plays, with positions in `frames`
    strip: Strip,
    cols: u32,
    rows: u32,
}

/// What shows when.
#[derive(Clone, Debug, Default, PartialEq)]
struct Strip {
    at: Vec<usize>,
    /// when each of them ends, in seconds from the start
    ends: Vec<f64>,
}

impl Strip {
    /// The position in `at` for a time since the start, and the time until the next.
    fn show(&self, t: f64) -> (usize, f64) {
        let total = self.ends.last().copied().unwrap_or(0.0);
        if self.at.len() < 2 || total <= 0.0 {
            return (0, f64::INFINITY);
        }
        let t = t.max(0.0) % total;
        let i = self.ends.partition_point(|e| *e <= t + 1e-6);
        if i == self.at.len() { (0, self.ends[0] + total - t) } else { (i, self.ends[i] - t) }
    }
}

/// Every `n`th step; it also shows for the time of those left out after it.
fn thin(all: &[Step], n: usize) -> (Vec<usize>, Strip) {
    let mut frames: Vec<usize> = all.iter().step_by(n).map(|s| s.frame).collect();
    frames.sort_unstable();
    frames.dedup();
    let mut strip = Strip::default();
    let mut end = 0.0;
    for part in all.chunks(n) {
        end += part.iter().map(Step::time).sum::<f64>() / 1000.0;
        strip.at.push(frames.binary_search(&part[0].frame).unwrap_or(0));
        strip.ends.push(end);
    }
    (frames, strip)
}

impl Plan {
    /// `max_texture`: the longest side a texture can have.
    fn new(a: &Anim, side: u32, max_texture: u32, limit: usize) -> Plan {
        let size = shrunk(a.size, side);
        let all = steps(a, None, a.len());
        let cell = (size.0 + 2 * PAD, size.1 + 2 * PAD);
        let mut n = 1;
        loop {
            let (frames, strip) = thin(&all, n);
            let count = frames.len().max(1) as u32;
            let most = (max_texture / cell.0).max(1);
            // about square, so that long strips fit
            let cols = ((count as f64 * cell.1 as f64 / cell.0 as f64).sqrt().ceil() as u32).clamp(1, most.min(count));
            let p = Plan { side, size, full: a.size, frames, strip, cols, rows: (max_texture / cell.1).max(1) };
            if p.bytes() <= limit || p.frames.len() < 2 || n >= all.len() {
                return p;
            }
            n = (n + 1).max(n * p.bytes() / limit);
        }
    }

    fn cell(&self) -> (u32, u32) {
        (self.size.0 + 2 * PAD, self.size.1 + 2 * PAD)
    }

    /// Sizes of the textures. More than one only if the graphics card can't hold it in one.
    fn pages(&self) -> Vec<(u32, u32)> {
        let (w, h) = self.cell();
        let per = (self.cols * self.rows) as usize;
        self.frames.chunks(per).map(|f| (self.cols * w, (f.len() as u32).div_ceil(self.cols) * h)).collect()
    }

    fn bytes(&self) -> usize {
        self.pages().iter().map(|(w, h)| *w as usize * *h as usize * 4).sum()
    }

    /// Page and top left corner of the stored frame `i`, without its border.
    fn place(&self, i: usize) -> (usize, u32, u32) {
        let (w, h) = self.cell();
        let per = (self.cols * self.rows) as usize;
        let k = (i % per) as u32;
        (i / per, k % self.cols * w + PAD, k / self.cols * h + PAD)
    }

    /// Decodes the frames into their textures. Slow, for worker threads. None if cancelled.
    fn build(&self, files: &[PathBuf], a: &Anim, cancel: &AtomicBool) -> Result<Option<Vec<ColorImage>>> {
        let sizes = self.pages();
        let mut pages: Vec<Vec<Color32>> = sizes.iter().map(|(w, h)| vec![Color32::TRANSPARENT; (w * h) as usize]).collect();
        let last = self.frames.last().copied().unwrap_or(0);
        let go = || !cancel.load(Ordering::Relaxed);
        anim::each(files, a, |i| go() && self.frames.binary_search(&i).is_ok(), |i, im| {
            let im = sprites::shrink(im, self.side);
            if let (Ok(k), true) = (self.frames.binary_search(&i), im.dimensions() == self.size) {
                let (page, x, y) = self.place(k);
                blit(&mut pages[page], sizes[page].0, &im, x, y);
            }
            i < last && go()
        })?;
        let image = |(px, (w, h)): (Vec<Color32>, &(u32, u32))| ColorImage::new([*w as usize, *h as usize], px);
        Ok(go().then(|| pages.into_iter().zip(&sizes).map(image).collect()))
    }
}

/// Copies a frame, and its edge once more around it.
fn blit(to: &mut [Color32], width: u32, im: &image::RgbaImage, x: u32, y: u32) {
    let (w, h) = (im.width() as usize, im.height() as usize);
    let (width, x, y, pad) = (width as usize, x as usize, y as usize, PAD as usize);
    for v in 0..h + 2 * pad {
        let from = v.saturating_sub(pad).min(h - 1) * w * 4;
        let start = (y - pad + v) * width + x - pad;
        let row = &im.as_raw()[from..from + w * 4];
        for (px, c) in to[start + pad..start + pad + w].iter_mut().zip(row.chunks_exact(4)) {
            *px = Color32::from_rgba_unmultiplied(c[0], c[1], c[2], c[3]);
        }
        let (first, last) = (to[start + pad], to[start + pad + w - 1]);
        to[start..start + pad].fill(first);
        to[start + pad + w..start + 2 * pad + w].fill(last);
    }
}

// ---------------------------------------------------------------- what to load

#[derive(Clone, Copy, Debug, PartialEq)]
struct Want {
    id: i64,
    bytes: usize,
    /// loaded or being loaded: its memory is taken
    held: bool,
}

/// How much each of the visible animations may use so that all of them fit; the smaller ones leave room for the others.
/// In steps, so that scrolling by a row rarely changes it.
fn share(limit: usize, sizes: &[usize]) -> usize {
    let mut part = ONE_LIMIT;
    while part > LEAST && sizes.iter().map(|s| (*s).min(part)).sum::<usize>() > limit {
        part = part * 5 / 7;
    }
    part.max(LEAST)
}

/// Decides what fits, as (load, drop). `visible` and `ahead` are sorted by nearness, `others` are (id, bytes, last seen).
/// What is visible and held always stays, so nothing is dropped and loaded in turns; the rest keep their thumbnails.
fn choose(limit: usize, visible: &[Want], ahead: &[Want], mut others: Vec<(i64, usize, u64)>) -> (Vec<i64>, Vec<i64>) {
    let (mut load, mut drop) = (vec![], vec![]);
    let mut used: usize = visible.iter().filter(|w| w.held).map(|w| w.bytes).sum();
    for w in visible.iter().filter(|w| !w.held).chain(ahead) {
        if used + w.bytes <= limit {
            used += w.bytes;
            if !w.held {
                load.push(w.id);
            }
        } else if w.held {
            drop.push(w.id);
        }
    }
    others.sort_by_key(|o| std::cmp::Reverse(o.2));
    for (id, bytes, _) in others {
        if used + bytes <= limit {
            used += bytes;
        } else {
            drop.push(id);
        }
    }
    (load, drop)
}

/// How long until the tick at which the first of these `changes` shows, both in seconds. None if there is none.
fn next_repaint(now: f64, changes: impl Iterator<Item = f64>) -> Option<f64> {
    let first = changes.fold(f64::INFINITY, f64::min);
    first.is_finite().then(|| ((first / TICK - 1e-6).ceil() * TICK - now).max(0.001))
}

/// Knows when the same things have been on screen for a while.
#[derive(Default)]
struct Settle<T> {
    what: T,
    since: f64,
    done: bool,
}

impl<T: PartialEq> Settle<T> {
    /// The time left. Some(0.0) comes once, then None until something changes.
    fn left(&mut self, what: T, now: f64) -> Option<f64> {
        if self.what != what {
            *self = Settle { what, since: now, done: false };
        }
        if self.done {
            return None;
        }
        let left = (SETTLE - (now - self.since)).max(0.0);
        self.done = left == 0.0;
        Some(left)
    }
}

// ---------------------------------------------------------------- worker threads

struct Job {
    id: i64,
    cancel: Arc<AtomicBool>,
    work: Box<dyn FnOnce() + Send>,
}

#[derive(Default)]
struct Queue {
    jobs: VecDeque<Job>,
    closed: bool,
}

/// A few threads that take the first job of a queue that can be sorted again.
struct Pool(Arc<(Mutex<Queue>, Condvar)>);

impl Pool {
    fn new(threads: usize) -> Pool {
        let shared = Arc::new((Mutex::new(Queue::default()), Condvar::new()));
        for _ in 0..threads {
            let s = shared.clone();
            std::thread::spawn(move || loop {
                let Ok(guard) = s.0.lock() else { return };
                let Ok(mut q) = s.1.wait_while(guard, |q| q.jobs.is_empty() && !q.closed) else { return };
                if q.closed {
                    return;
                }
                let job = q.jobs.pop_front();
                drop(q);
                if let Some(j) = job.filter(|j| !j.cancel.load(Ordering::Relaxed)) {
                    // a file that breaks a decoder must not end the thread
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(j.work));
                }
            });
        }
        Pool(shared)
    }

    /// Adds jobs, forgets cancelled ones and puts the ids in this order.
    fn add(&self, new: Vec<Job>, order: &[i64]) {
        let Ok(mut q) = self.0.0.lock() else { return };
        let mut all: Vec<Job> = q.jobs.drain(..).chain(new).filter(|j| !j.cancel.load(Ordering::Relaxed)).collect();
        all.sort_by_key(|j| order.iter().position(|id| *id == j.id).unwrap_or(usize::MAX));
        q.jobs = all.into();
        self.0.1.notify_all();
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        if let Ok(mut q) = self.0.0.lock() {
            q.closed = true;
        }
        self.0.1.notify_all();
    }
}

// ---------------------------------------------------------------- the grid

type Built = Result<Option<Vec<ColorImage>>, String>;

/// An animation being loaded. Dropping it cancels.
struct Loading {
    plan: Plan,
    rx: mpsc::Receiver<Built>,
    cancel: Arc<AtomicBool>,
    images: VecDeque<ColorImage>,
    pages: Vec<TextureHandle>,
}

impl Drop for Loading {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

struct Playing {
    plan: Plan,
    pages: Vec<TextureHandle>,
}

struct Entry {
    /// changes when the entry is processed again, or its id goes to another one
    stamp: String,
    now: Option<Playing>,
    /// the first version, or a sharper one
    next: Option<Loading>,
    /// clock time it started at
    start: f64,
    seen: u64,
}

impl Entry {
    fn bytes(&self) -> usize {
        self.now.as_ref().map_or(0, |p| p.plan.bytes()) + self.next.as_ref().map_or(0, |l| l.plan.bytes())
    }
}

/// What the database knows about a sprite in the grid.
pub struct Row {
    pub id: i64,
    pub stamp: String,
    pub files: Vec<PathBuf>,
    pub anim: Option<Anim>,
}

pub struct PlayAll {
    on: bool,
    /// remembers the choice
    file: PathBuf,
    entries: HashMap<i64, Entry>,
    pool: Option<Pool>,
    /// tiles of this repaint: on screen, and loaded ahead
    visible: Vec<i64>,
    ahead: Vec<i64>,
    settle: Settle<(Vec<i64>, u32)>,
    side: u32,
    /// the longest side of the thumbnails these tiles show
    thumb: u32,
    clock: f64,
    last: f64,
    running: bool,
}

impl PlayAll {
    pub fn new(lib: &Library) -> PlayAll {
        let file = lib.dir.join("play-all.txt");
        PlayAll {
            on: std::fs::read_to_string(&file).is_ok_and(|s| s.trim() == "on"),
            file,
            entries: HashMap::new(),
            pool: None,
            visible: vec![],
            ahead: vec![],
            settle: Settle::default(),
            side: SIDES[0],
            thumb: SMALL,
            clock: 0.0,
            last: 0.0,
            running: false,
        }
    }

    pub fn on(&self) -> bool {
        self.on
    }

    pub fn set(&mut self, on: bool) -> Result<()> {
        self.on = on;
        self.changed();
        if !on {
            self.entries.clear();
            self.pool = None;
        }
        Ok(std::fs::write(&self.file, if on { "on" } else { "off" })?)
    }

    /// Entries may have changed: look at them again. Those that are the same go on playing.
    pub fn changed(&mut self) {
        self.settle = Settle::default();
    }

    /// Call before the grid; `room` is the width of a tile in screen pixels.
    pub fn begin(&mut self, ctx: &egui::Context, room: f32) {
        self.visible.clear();
        self.ahead.clear();
        self.side = SIDES.into_iter().find(|s| *s as f32 >= room).unwrap_or(THUMB);
        self.thumb = if room <= SMALL as f32 { SMALL } else { THUMB };
        let (now, seen) = ctx.input(|i| (i.time, i.focused && i.viewport().minimized != Some(true)));
        self.running = self.on && seen;
        if self.running {
            self.clock += (now - self.last).clamp(0.0, LATE);
        }
        self.last = now;
    }

    /// The tiles move. They stand still while another window is in use, to leave it the processor.
    pub fn running(&self) -> bool {
        self.running
    }

    /// The time whose pictures are shown: the last tick.
    fn shown(&self) -> f64 {
        (self.clock / TICK + 1e-6).floor() * TICK
    }

    /// Call for every tile. The picture to show instead of its thumbnail, and the part of it, if it is ready.
    pub fn tile(&mut self, h: &db::Hit, on_screen: bool) -> Option<(SizedTexture, Rect)> {
        if !self.on || h.kind != db::Kind::Sprite || h.frames < 2 {
            return None;
        }
        if !on_screen {
            self.ahead.push(h.id);
            return None;
        }
        self.visible.push(h.id);
        let shown = self.shown();
        let e = self.entries.get(&h.id)?;
        let p = e.now.as_ref()?;
        let (page, x, y) = p.plan.place(p.plan.strip.at[p.plan.strip.show(shown - e.start).0]);
        let t = p.pages.get(page)?;
        let [w, h] = t.resolution();
        let of = |x: u32, y: u32| Pos2::new(x as f32 / w as f32, y as f32 / h as f32);
        let size = p.plan.size;
        // as large as the thumbnail, whatever the size it is stored in
        let place = shrunk(shrunk(p.plan.full, THUMB), self.thumb);
        Some((SizedTexture::new(t.id(), Vec2::new(place.0 as f32, place.1 as f32)), Rect::from_min_max(of(x, y), of(x + size.0, y + size.1))))
    }

    /// Call after the grid: loads, drops, and asks for the next repaint.
    pub fn end(&mut self, ctx: &egui::Context, c: &rusqlite::Connection, frame_no: u64) {
        if !self.on {
            return;
        }
        let near: HashSet<i64> = self.visible.iter().chain(&self.ahead).copied().collect();
        for (id, e) in &mut self.entries {
            if near.contains(id) {
                e.seen = frame_no;
            } else {
                e.next = None;
            }
        }
        self.entries.retain(|_, e| e.now.is_some() || e.seen == frame_no);

        let what = (self.visible.iter().chain(&self.ahead).copied().collect(), self.side);
        match self.settle.left(what, ctx.input(|i| i.time)) {
            Some(left) if left > 0.0 => ctx.request_repaint_after(Duration::from_secs_f64(left)),
            Some(_) => self.plan(ctx, c),
            None => {}
        }
        self.upload(ctx);

        if self.running {
            let (clock, shown) = (self.clock, self.shown());
            let playing = self.visible.iter().filter_map(|id| self.entries.get(id));
            let changes = playing.filter_map(|e| Some(shown + e.now.as_ref()?.plan.strip.show(shown - e.start).1));
            if let Some(t) = next_repaint(clock, changes) {
                ctx.request_repaint_after(Duration::from_secs_f64(t));
            }
        }
    }

    /// Reads the entries on screen, and starts and drops animations.
    fn plan(&mut self, ctx: &egui::Context, c: &rusqlite::Connection) {
        let order: Vec<i64> = self.visible.iter().chain(&self.ahead).copied().collect();
        let mut rows: HashMap<i64, Row> = db::play_rows(c, &order).unwrap_or_default().into_iter().map(|r| (r.id, r)).collect();
        rows.retain(|_, r| r.anim.as_ref().is_some_and(|a| a.len() > 1 && !a.clips.is_empty()));
        self.entries.retain(|id, e| !order.contains(id) || rows.get(id).is_some_and(|r| r.stamp == e.stamp));
        let max_texture = ctx.input(|i| i.max_texture_side) as u32;
        let mut plans: HashMap<i64, Plan> =
            rows.iter().filter_map(|(id, r)| Some((*id, Plan::new(r.anim.as_ref()?, self.side, max_texture, ONE_LIMIT)))).collect();
        let sizes: Vec<usize> = self.visible.iter().filter_map(|id| Some(plans.get(id)?.bytes())).collect();
        let part = share(LIMIT, &sizes);
        for (id, p) in &mut plans {
            if let (true, Some(a)) = (p.bytes() > part, rows.get(id).and_then(|r| r.anim.as_ref())) {
                *p = Plan::new(a, self.side, max_texture, part);
            }
        }

        // loaded when there was more room for each: smaller again, but only as many as needed
        let held = |e: &HashMap<i64, Entry>, id: &i64| e.get(id).map(Entry::bytes);
        let mut total: usize = self.visible.iter().map(|id| held(&self.entries, id).unwrap_or(plans.get(id).map_or(0, Plan::bytes))).sum();
        for id in self.visible.iter().rev() {
            let (Some(old), Some(new)) = (held(&self.entries, id), plans.get(id).map(Plan::bytes)) else { continue };
            if total > LIMIT && old > new {
                self.entries.remove(id);
                total -= old - new;
            }
        }

        let wants = |ids: &[i64]| -> Vec<Want> {
            let want = |id: &i64| match self.entries.get(id) {
                Some(e) => Some(Want { id: *id, bytes: e.bytes(), held: true }),
                None => plans.get(id).map(|p| Want { id: *id, bytes: p.bytes(), held: false }),
            };
            ids.iter().filter_map(want).collect()
        };
        let others = self.entries.iter().filter(|(id, _)| !order.contains(id)).map(|(id, e)| (*id, e.bytes(), e.seen)).collect();
        let (mut load, drop) = choose(LIMIT, &wants(&self.visible), &wants(&self.ahead), others);
        drop.iter().for_each(|id| _ = self.entries.remove(id));

        // sharper versions for bigger tiles, as long as both fit
        let mut used: usize = self.entries.values().map(Entry::bytes).sum::<usize>() + load.iter().map(|id| plans[id].bytes()).sum::<usize>();
        for id in &self.visible {
            let (Some(e), Some(p)) = (self.entries.get_mut(id), plans.get(id)) else { continue };
            let blurred = |old: &Plan| old.size.0 < p.size.0 || old.size.1 < p.size.1;
            let late = e.next.as_ref().is_some_and(|l| blurred(&l.plan));
            if late {
                used -= e.next.take().map_or(0, |l| l.plan.bytes());
            }
            // without either it could not be read
            let small = e.now.as_ref().map_or(late, |n| blurred(&n.plan));
            if small && e.next.is_none() && used + p.bytes() <= LIMIT {
                used += p.bytes();
                load.push(*id);
            }
        }

        let mut jobs = Vec::new();
        for id in load {
            let (Some(plan), Some(row)) = (plans.get(&id), rows.remove(&id)) else { continue };
            let Some(a) = row.anim else { continue };
            let (tx, rx) = mpsc::channel();
            let cancel = Arc::new(AtomicBool::new(false));
            let (plan2, stop, ctx) = (plan.clone(), cancel.clone(), ctx.clone());
            let work = Box::new(move || {
                let _ = tx.send(plan2.build(&row.files, &a, &stop).map_err(|e| format!("{e:#}")));
                ctx.request_repaint_after(Duration::from_secs_f64(TICK));
            });
            jobs.push(Job { id, cancel: cancel.clone(), work });
            let loading = Loading { plan: plan.clone(), rx, cancel, images: VecDeque::new(), pages: vec![] };
            let new = Entry { stamp: row.stamp, now: None, next: None, start: 0.0, seen: u64::MAX };
            self.entries.entry(id).or_insert(new).next = Some(loading);
        }
        // others keep working: the window, and other programs
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get() / 4).clamp(1, 4);
        self.pool.get_or_insert_with(|| Pool::new(threads)).add(jobs, &order);
    }

    /// Takes in what the threads have finished, and sends some of it to the graphics card.
    fn upload(&mut self, ctx: &egui::Context) {
        let mut sent = 0;
        let shown = self.shown();
        for id in self.visible.iter().chain(&self.ahead) {
            let Some(e) = self.entries.get_mut(id) else { continue };
            let Some(l) = &mut e.next else { continue };
            if l.pages.is_empty() && l.images.is_empty() {
                match l.rx.try_recv() {
                    Ok(Ok(Some(images))) => l.images = images.into(),
                    Err(mpsc::TryRecvError::Empty) => continue,
                    // it keeps its thumbnail; the details panel tells what is wrong
                    _ => {
                        e.next = None;
                        continue;
                    }
                }
            }
            while let Some(im) = l.images.front() {
                let bytes = im.width() * im.height() * 4;
                if sent > 0 && sent + bytes > UPLOAD {
                    ctx.request_repaint();
                    return;
                }
                sent += bytes;
                l.pages.extend(l.images.pop_front().map(|im| ctx.load_texture("play all", im, Load::Sprite(None).options())));
            }
            let Some(mut l) = e.next.take() else { continue };
            if e.now.is_none() {
                e.start = shown;
            }
            e.now = Some(Playing { plan: l.plan.clone(), pages: std::mem::take(&mut l.pages) });
        }
        if sent > 0 {
            ctx.request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anim::{Frames, Source};

    fn sheet(size: (u32, u32), n: u32, ms: f32) -> Anim {
        Anim::plain(Source::User, size, Frames::Files(n), ms, true)
    }

    fn want(id: i64, bytes: usize, held: bool) -> Want {
        Want { id, bytes, held }
    }

    fn hit(id: i64, frames: i64) -> db::Hit {
        db::Hit { id, frames, kind: db::Kind::Sprite, ..Default::default() }
    }

    fn player() -> PlayAll {
        let dir = std::env::temp_dir().join(format!("modelshelf-playall-{}-{:?}", std::process::id(), std::thread::current().id()));
        std::fs::create_dir_all(&dir).unwrap();
        PlayAll::new(&Library { dir })
    }

    #[test]
    fn only_animated_tiles_count() {
        let mut p = player();
        assert!(!p.on());
        p.tile(&hit(1, 8), true);
        assert!(p.visible.is_empty(), "off");
        p.set(true).unwrap();
        for (h, on_screen) in [(hit(1, 8), true), (hit(2, 1), true), (hit(3, 8), false), (db::Hit { kind: db::Kind::Model, ..hit(4, 8) }, true)] {
            assert!(p.tile(&h, on_screen).is_none());
        }
        assert_eq!((p.visible.clone(), p.ahead.clone()), (vec![1], vec![3]));
        // it is remembered
        let dir = p.file.parent().unwrap().to_path_buf();
        assert!(PlayAll::new(&Library { dir: dir.clone() }).on());
        p.set(false).unwrap();
        assert!(!PlayAll::new(&Library { dir: dir.clone() }).on());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn never_drops_and_reloads_what_is_visible() {
        // 5 visible of 40 each, room for 2: the first two load, the others keep their thumbnails
        let mut held = HashSet::new();
        for round in 0..5 {
            let visible: Vec<Want> = (0..5).map(|id| want(id, 40, held.contains(&id))).collect();
            let (load, drop) = choose(100, &visible, &[], vec![]);
            assert_eq!(load, if round == 0 { vec![0, 1] } else { vec![] });
            assert!(drop.is_empty());
            held.extend(load);
        }
        // also when the ones that play are not the nearest
        let visible = [want(0, 40, false), want(1, 40, false), want(2, 40, true), want(3, 40, true)];
        assert_eq!(choose(100, &visible, &[], vec![]), (vec![], vec![]));
    }

    #[test]
    fn drops_the_least_recently_seen_first() {
        let others = vec![(7, 30, 1), (8, 30, 3), (9, 30, 2)];
        assert_eq!(choose(100, &[want(1, 20, false)], &[want(2, 20, false)], others.clone()), (vec![1, 2], vec![7]));
        assert_eq!(choose(200, &[want(1, 20, false)], &[want(2, 20, false)], others.clone()), (vec![1, 2], vec![]));
        // what is on screen comes before what is ahead, and that before what was seen earlier
        assert_eq!(choose(50, &[want(1, 40, false)], &[want(2, 40, true)], others), (vec![1], vec![2, 8, 9, 7]));
    }

    #[test]
    fn many_share_the_memory() {
        assert_eq!(share(LIMIT, &[ONE_LIMIT; 4]), ONE_LIMIT);
        let sizes: Vec<usize> = (0..84).map(|i| if i % 4 == 0 { 100_000 } else { 6 << 20 }).collect();
        let part = share(LIMIT, &sizes);
        assert!(sizes.iter().map(|s| (*s).min(part)).sum::<usize>() <= LIMIT && part > 2 << 20, "{part}");
        assert_eq!(share(LIMIT, &[ONE_LIMIT; 1000]), LEAST);
    }

    #[test]
    fn repaints_at_the_first_change() {
        let close = |a: Option<f64>, b: f64| assert!((a.unwrap() - b).abs() < 1e-3, "{a:?} {b}");
        assert_eq!(next_repaint(5.0, [].into_iter()), None);
        assert_eq!(next_repaint(5.0, [f64::INFINITY].into_iter()), None);
        close(next_repaint(1.0, [1.5, 1.1, 2.0].into_iter()), 0.1);
        // later changes within a tick wait for it: at most 30 repaints a second
        close(next_repaint(1.0, [1.001, 1.02].into_iter()), TICK);
        close(next_repaint(1.0, [0.5].into_iter()), 0.001);
        // 100 animations with different speeds, 10 seconds
        let ends: Vec<f64> = (0..100).map(|i| 0.02 + i as f64 * 0.003).collect();
        let (mut t, mut n) = (0.0, 0);
        while t < 10.0 {
            t += next_repaint(t, ends.iter().map(|d| ((t + 1e-6) / d).floor() * d + d)).unwrap();
            n += 1;
        }
        assert!((290..=305).contains(&n), "{n}");
    }

    #[test]
    fn waits_until_the_grid_stands_still() {
        let mut s = Settle::default();
        assert_eq!(s.left(1, 10.0), Some(SETTLE));
        assert!(s.left(1, 10.05).unwrap() > 0.0);
        assert_eq!(s.left(2, 10.1), Some(SETTLE));
        assert!(s.left(2, 10.15).unwrap() > 0.0);
        assert_eq!(s.left(2, 10.3), Some(0.0));
        assert_eq!(s.left(2, 10.4), None);
        assert_eq!(s.left(1, 10.5), Some(SETTLE));
    }

    #[test]
    fn long_animations_keep_their_speed() {
        let a = sheet((256, 256), 200, 50.0);
        let all = Plan::new(&a, 256, 16384, usize::MAX);
        let few = Plan::new(&a, 256, 16384, ONE_LIMIT);
        assert_eq!(all.frames.len(), 200);
        assert!(few.frames.len() > 20 && few.frames.len() < 100 && few.bytes() <= ONE_LIMIT, "{} {}", few.frames.len(), few.bytes());
        assert!((all.strip.ends.last().unwrap() - few.strip.ends.last().unwrap()).abs() < 1e-6);
        // half way it shows a frame from about the middle
        let mid = few.frames[few.strip.at[few.strip.show(5.0).0]];
        assert!((90..=100).contains(&mid), "{mid}");
        let (i, left) = all.strip.show(0.12);
        assert!(i == 2 && (left - 0.03).abs() < 1e-6);
        assert_eq!(all.strip.show(10.01).0, 0);
    }

    #[test]
    fn frames_fit_and_dont_overlap() {
        for (size, n, max_texture) in [((64, 64), 16, 8192), ((10, 300), 7, 2048), ((500, 20), 48, 1024), ((512, 512), 9, 1024)] {
            let p = Plan::new(&sheet(size, n, 80.0), 512, max_texture, usize::MAX);
            let pages = p.pages();
            assert!(pages.iter().all(|(w, h)| *w <= max_texture && *h <= max_texture), "{size:?} {pages:?}");
            let mut seen = HashSet::new();
            for i in 0..n as usize {
                let (page, x, y) = p.place(i);
                assert!(x >= PAD && y >= PAD && x + p.size.0 + PAD <= pages[page].0 && y + p.size.1 + PAD <= pages[page].1);
                assert!(seen.insert((page, x / p.cell().0, y / p.cell().1)));
            }
        }
        assert_eq!(Plan::new(&sheet((512, 512), 9, 80.0), 512, 1024, usize::MAX).pages().len(), 9);
    }

    #[test]
    fn copies_the_edge_around_a_frame() {
        let mut im = image::RgbaImage::from_pixel(2, 2, image::Rgba([255, 0, 0, 255]));
        im.put_pixel(1, 1, image::Rgba([0, 0, 255, 255]));
        let mut to = vec![Color32::TRANSPARENT; 6 * 6];
        blit(&mut to, 6, &im, 2, 2);
        let at = |x: usize, y: usize| to[y * 6 + x];
        assert_eq!([at(1, 1), at(4, 4), at(2, 2), at(4, 3)], [Color32::RED, Color32::BLUE, Color32::RED, Color32::BLUE]);
        assert_eq!([at(0, 0), at(5, 5), at(1, 5)], [Color32::TRANSPARENT; 3]);
    }
}
