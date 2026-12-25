//! Plays sprites: which frame shows when, loading frames on worker threads, and their textures. At most two
//! animations are in memory: the one under the pointer and the selected one. The controls are in sprites_ui.rs.
use crate::anim::{self, Anim};
use crate::gui::Load;
use crate::index::THUMB;
use crate::sprites_ui::SMALL;
use crate::{db, sprites};
use anyhow::Result;
use eframe::egui::{self, load::SizedTexture, ColorImage, TextureHandle, Vec2};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

/// How long the pointer has to rest on a tile before it plays, in seconds.
const DWELL: f64 = 0.15;
/// How long a clip that doesn't loop holds its last frame before it starts over, in milliseconds.
const HOLD: f64 = 500.0;
/// Being later than this (window dragged, minimised, busy) doesn't skip frames: the next one shows.
const LATE: f64 = 250.0;
/// Tiles are small and change often: less memory for them than for the details panel.
const HOVER_MEMORY: usize = anim::MEMORY / 4;

// ---------------------------------------------------------------- timing

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Step {
    /// frame number from 0
    pub frame: usize,
    /// how long it shows at normal speed, in milliseconds
    pub ms: f64,
    /// this long more, at any speed
    pub hold: f64,
}

impl Step {
    /// How long it shows at normal speed, in milliseconds.
    pub fn time(&self) -> f64 {
        self.ms.max(1.0) + self.hold
    }
}

/// The frames to show one after the other: of one clip, or of all. Frames from `loaded` on are left out.
pub fn steps(a: &Anim, clip: Option<usize>, loaded: usize) -> Vec<Step> {
    let clips = match clip.and_then(|i| a.clips.get(i)) {
        Some(c) => std::slice::from_ref(c),
        None => &a.clips[..],
    };
    let all = clips.iter().flat_map(|c| c.frames.iter().zip(&c.ms));
    let mut out: Vec<Step> = all.map(|(f, ms)| Step { frame: *f as usize, ms: *ms as f64, hold: 0.0 }).filter(|s| s.frame < loaded).collect();
    if let (Some(s), Some(false)) = (out.last_mut(), clips.last().map(|c| c.loops)) {
        s.hold = HOLD;
    }
    out
}

/// Where a list of steps is. All times come from the caller, in seconds, so that repaints don't change the speed.
pub struct Playback {
    steps: Vec<Step>,
    at: usize,
    /// how long the current step has been showing, in milliseconds
    shown: f64,
    last: Option<f64>,
    playing: bool,
    speed: f32,
}

impl Playback {
    pub fn new(steps: Vec<Step>) -> Playback {
        Playback { steps, at: 0, shown: 0.0, last: None, playing: true, speed: 1.0 }
    }

    /// Other steps, from the first on, at the same speed.
    fn restart(&mut self, steps: Vec<Step>) {
        *self = Playback { playing: self.playing, speed: self.speed, ..Playback::new(steps) };
    }

    /// How long the current step shows, in real milliseconds.
    fn time(&self) -> f64 {
        self.steps.get(self.at).map_or(f64::MAX, |s| (s.ms / self.speed as f64).max(1.0) + s.hold)
    }

    fn next(&mut self) {
        self.at = (self.at + 1) % self.steps.len().max(1);
    }

    pub fn update(&mut self, now: f64) {
        let passed = self.last.replace(now).map_or(0.0, |l| (now - l).max(0.0) * 1000.0);
        if !self.playing || self.steps.len() < 2 {
            return;
        }
        self.shown += passed;
        if self.shown - self.time() > LATE {
            self.next();
            self.shown = 0.0;
            return;
        }
        // half a millisecond early is on time: repaints don't come exactly when asked for
        while self.shown + 0.5 >= self.time() {
            self.shown -= self.time();
            self.next();
        }
    }

    /// Time until the next step. None if nothing will change.
    pub fn wait(&self) -> Option<Duration> {
        (self.playing && self.steps.len() > 1).then(|| Duration::from_secs_f64((self.time() - self.shown).max(1.0) / 1000.0))
    }

    /// Pause at a step; numbers past either end start again at the other.
    pub fn go(&mut self, to: isize) {
        self.playing = false;
        self.shown = 0.0;
        self.at = to.rem_euclid(self.steps.len().max(1) as isize) as usize;
    }

    pub fn step(&mut self, by: isize) {
        self.go(self.at as isize + by);
    }

    pub fn toggle(&mut self) {
        self.playing = !self.playing;
        self.last = None;
    }

    pub fn set_speed(&mut self, speed: f32) {
        // the same part of the frame stays done
        self.shown *= (self.speed / speed) as f64;
        self.speed = speed;
    }

    pub fn playing(&self) -> bool {
        self.playing
    }
    pub fn speed(&self) -> f32 {
        self.speed
    }
    pub fn at(&self) -> usize {
        self.at
    }
    pub fn len(&self) -> usize {
        self.steps.len()
    }
    fn frame(&self) -> Option<usize> {
        self.steps.get(self.at).map(|s| s.frame)
    }
}

// ---------------------------------------------------------------- loading

type Job = Box<dyn FnOnce() + Send>;

/// One worker thread. Work that was cancelled before its turn is skipped, so sweeping over tiles doesn't pile up.
struct Loader(mpsc::Sender<Job>);

/// Something being loaded. Dropping it cancels.
struct Task<T> {
    rx: mpsc::Receiver<Result<T, String>>,
    cancel: Arc<AtomicBool>,
}

impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl<T> Task<T> {
    fn poll(&self) -> Option<Result<T, String>> {
        match self.rx.try_recv() {
            Ok(r) => Some(r),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err("loading stopped".into())),
        }
    }
}

impl Loader {
    fn new() -> Loader {
        let (tx, rx) = mpsc::channel::<Job>();
        std::thread::spawn(move || {
            for job in rx {
                // a file that breaks a decoder must not end the thread; the task's channel closes and tells
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
            }
        });
        Loader(tx)
    }

    /// `work` returns None if it noticed that it was cancelled.
    fn run<T: Send + 'static>(&self, ctx: &egui::Context, work: impl FnOnce(&AtomicBool) -> Result<Option<T>> + Send + 'static) -> Task<T> {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (stop, ctx) = (cancel.clone(), ctx.clone());
        let _ = self.0.send(Box::new(move || {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            if let Some(r) = work(&stop).map_err(|e| format!("{e:#}")).transpose() {
                let _ = tx.send(r);
                ctx.request_repaint();
            }
        }));
        Task { rx, cancel }
    }
}

fn color_image(im: image::RgbaImage) -> ColorImage {
    ColorImage::from_rgba_unmultiplied([im.width() as usize, im.height() as usize], im.as_raw())
}

/// A frame goes to the graphics card when it shows for the first time, so that a big animation doesn't stop the window.
enum Slot {
    Image(ColorImage),
    Texture(TextureHandle),
    Empty,
}

impl Slot {
    fn texture(&mut self, ctx: &egui::Context) -> Option<&TextureHandle> {
        if let Slot::Image(_) = self {
            let Slot::Image(im) = std::mem::replace(self, Slot::Empty) else { return None };
            *self = Slot::Texture(ctx.load_texture("sprite frame", im, Load::Sprite(None).options()));
        }
        if let Slot::Texture(t) = self { Some(t) } else { None }
    }
}

enum State {
    Loading(Task<(Vec<ColorImage>, Option<String>)>),
    Ready(Vec<Slot>),
    Failed(String),
}

/// An animation that plays.
pub struct Movie {
    anim: Anim,
    files: Vec<PathBuf>,
    /// the size it is drawn as; the frames can be smaller to save memory
    size: Vec2,
    state: State,
    pub play: Playback,
    /// None = all clips, one after the other
    clip: Option<usize>,
    /// what had to be shrunk or left out
    pub note: Option<String>,
}

/// The size `sprites::shrink` gives.
pub fn shrunk((w, h): (u32, u32), max: u32) -> (u32, u32) {
    let side = w.max(h);
    let fit = |a: u32| ((a as f64 * max as f64 / side as f64).round() as u32).max(1);
    if side <= max { (w, h) } else { (fit(w), fit(h)) }
}

impl Movie {
    /// `max`: the longest side, as for the thumbnail that it takes the place of.
    fn new(loader: &Loader, ctx: &egui::Context, d: &db::Detail, a: &Anim, max: u32, memory: usize) -> Movie {
        let files = files(d);
        let (paths, anim) = (files.clone(), a.clone());
        let task = loader.run(ctx, move |stop| {
            let Some(l) = anim::load(&paths, &anim, Some(max), memory, stop)? else { return Ok(None) };
            Ok(Some((l.frames.into_iter().map(color_image).collect(), l.note)))
        });
        // the thumbnail was shrunk twice, too
        let (w, h) = shrunk(shrunk(a.size, THUMB), max);
        let play = Playback::new(steps(a, None, a.len()));
        Movie { anim: a.clone(), files, size: Vec2::new(w as f32, h as f32), state: State::Loading(task), play, clip: None, note: None }
    }

    /// The picture to show now, and the time of the next one. None while loading.
    fn show(&mut self, ctx: &egui::Context) -> Option<SizedTexture> {
        if let State::Loading(t) = &self.state {
            match t.poll()? {
                Ok((frames, note)) => {
                    self.note = note;
                    self.state = State::Ready(frames.into_iter().map(Slot::Image).collect());
                    self.choose(self.clip);
                }
                Err(e) => self.state = State::Failed(e),
            }
        }
        let State::Ready(slots) = &mut self.state else { return None };
        let (now, minimized) = ctx.input(|i| (i.time, i.viewport().minimized == Some(true)));
        self.play.update(now);
        if let (Some(t), false) = (self.play.wait(), minimized) {
            ctx.request_repaint_after(t);
        }
        let t = slots.get_mut(self.play.frame()?)?.texture(ctx)?;
        Some(SizedTexture::new(t.id(), self.size))
    }

    pub fn choose(&mut self, clip: Option<usize>) {
        let loaded = if let State::Ready(s) = &self.state { s.len() } else { self.anim.len() };
        self.clip = clip;
        self.play.restart(steps(&self.anim, clip, loaded));
    }

    pub fn clips(&self) -> Vec<anim::Clip> {
        self.anim.clips.clone()
    }
    pub fn clip(&self) -> Option<usize> {
        self.clip
    }
    pub fn ready(&self) -> bool {
        matches!(self.state, State::Ready(_))
    }
    pub fn error(&self) -> Option<&str> {
        if let State::Failed(e) = &self.state { Some(e) } else { None }
    }
}

fn files(d: &db::Detail) -> Vec<PathBuf> {
    d.files.iter().map(|f| PathBuf::from(&f.0)).collect()
}

/// The animation of an entry, if it has one that is confirmed.
pub fn animation(d: &db::Detail) -> Option<&Anim> {
    d.anim.as_ref().filter(|a| d.kind == db::Kind::Sprite && a.len() > 1 && !a.clips.is_empty())
}

// ---------------------------------------------------------------- a whole sheet

/// A sheet for the correction form, uncut.
pub struct Sheet {
    /// full size, to find empty cells
    pub image: image::RgbaImage,
    slot: Slot,
    size: Vec2,
}

impl Sheet {
    pub fn texture(&mut self, ctx: &egui::Context) -> Option<SizedTexture> {
        let size = self.size;
        self.slot.texture(ctx).map(|t| SizedTexture::new(t.id(), size))
    }
}

pub struct SheetTask(Task<Sheet>);

impl SheetTask {
    pub fn poll(&self) -> Option<Result<Sheet, String>> {
        self.0.poll()
    }
}

// ---------------------------------------------------------------- the two that play

struct Hover {
    id: i64,
    path: String,
    since: f64,
    /// the last repaint the pointer was on the tile
    seen: u64,
    /// the entry was read, whatever came of it
    read: bool,
    movie: Option<Movie>,
}

pub struct Player {
    tiles: Loader,
    details: Loader,
    hover: Option<Hover>,
    selected: Option<Movie>,
}

impl Player {
    pub fn new() -> Player {
        Player { tiles: Loader::new(), details: Loader::new(), hover: None, selected: None }
    }

    /// Call for the tile under the pointer, `room` pixels wide. The picture to show instead of its thumbnail, if any.
    pub fn hover(&mut self, ctx: &egui::Context, c: &rusqlite::Connection, h: &db::Hit, room: f32, frame_no: u64) -> Option<SizedTexture> {
        if h.kind != db::Kind::Sprite || h.frames < 2 {
            return None;
        }
        let now = ctx.input(|i| i.time);
        if self.hover.as_ref().is_none_or(|x| x.id != h.id || x.path != h.path) {
            self.hover = Some(Hover { id: h.id, path: h.path.clone(), since: now, seen: frame_no, read: false, movie: None });
        }
        let x = self.hover.as_mut()?;
        x.seen = frame_no;
        if !x.read {
            let left = DWELL - (now - x.since);
            if left > 0.0 {
                ctx.request_repaint_after(Duration::from_secs_f64(left));
                return None;
            }
            x.read = true;
            let d = db::detail(c, h.id).ok().flatten().filter(|d| d.path == h.path)?;
            let max = if room <= SMALL as f32 { SMALL } else { THUMB };
            x.movie = animation(&d).map(|a| Movie::new(&self.tiles, ctx, &d, a, max, HOVER_MEMORY));
        }
        x.movie.as_mut()?.show(ctx)
    }

    /// Call after the grid: stops the tile that the pointer has left.
    pub fn end(&mut self, frame_no: u64) {
        if self.hover.as_ref().is_some_and(|h| h.seen != frame_no) {
            self.hover = None;
        }
    }

    /// The files of entries may have changed: load the tile again.
    pub fn changed(&mut self) {
        self.hover = None;
    }

    /// Play another entry in the details panel. The same one goes on.
    pub fn select(&mut self, ctx: &egui::Context, d: Option<&db::Detail>) {
        let new = d.and_then(|d| Some((d, animation(d)?)));
        let same = |m: &Movie| new.is_some_and(|(d, a)| m.anim == *a && m.files == files(d));
        if !self.selected.as_ref().is_some_and(same) {
            self.selected = None; // cancel first
            self.selected = new.map(|(d, a)| Movie::new(&self.details, ctx, d, a, THUMB, anim::MEMORY));
        }
    }

    pub fn selected(&mut self) -> Option<&mut Movie> {
        self.selected.as_mut()
    }

    /// The picture for the details panel now. Only call it when it can be seen.
    pub fn show(&mut self, ctx: &egui::Context) -> Option<SizedTexture> {
        self.selected.as_mut()?.show(ctx)
    }

    /// Load a whole image, to draw it at most `max` pixels wide and high.
    pub fn sheet(&self, ctx: &egui::Context, path: PathBuf, max: u32) -> SheetTask {
        SheetTask(self.details.run(ctx, move |_| {
            let image = image::open(&path)?.to_rgba8();
            let small = color_image(sprites::shrink(image.clone(), max));
            let size = Vec2::new(small.width() as f32, small.height() as f32);
            Ok(Some(Sheet { image, slot: Slot::Image(small), size }))
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anim::{Clip, Frames, Source};

    fn clip(frames: &[u32], ms: &[f32], loops: bool) -> Clip {
        Clip { name: String::new(), frames: frames.to_vec(), ms: ms.to_vec(), loops }
    }

    fn movie(clips: Vec<Clip>) -> Anim {
        Anim { source: Source::Json, size: (8, 8), frames: Frames::Files(8), clips, guess: None }
    }

    /// The frames shown at these milliseconds.
    fn at(p: &mut Playback, times: &[f64]) -> Vec<usize> {
        times
            .iter()
            .map(|t| {
                p.update(100.0 + t / 1000.0);
                p.frame().unwrap()
            })
            .collect()
    }

    fn play(clips: Vec<Clip>, clip: Option<usize>) -> Playback {
        Playback::new(steps(&movie(clips), clip, 8))
    }

    #[test]
    fn every_frame_has_its_time() {
        let mut p = play(vec![clip(&[0, 1, 2], &[100.0, 30.0, 200.0], true)], None);
        assert_eq!(at(&mut p, &[0.0, 99.0, 100.0, 129.0, 131.0, 329.0, 331.0, 431.0]), [0, 0, 1, 1, 2, 2, 0, 1]);
        // how often it is repainted doesn't matter
        let mut p = play(vec![clip(&[0, 1, 2], &[100.0, 30.0, 200.0], true)], None);
        for t in 0..=4310 {
            p.update(t as f64 / 10_000.0);
        }
        assert_eq!(p.frame(), Some(1));
        // the time asked for is the time of the next frame
        let mut p = play(vec![clip(&[0, 1], &[100.0, 30.0], true)], None);
        at(&mut p, &[0.0, 40.0]);
        assert!((p.wait().unwrap().as_secs_f64() - 0.06).abs() < 1e-6);
        // repaints that are always late by some milliseconds don't slow it down
        let mut p = play(vec![clip(&[0, 1, 2, 3], &[50.0; 4], true)], None);
        let mut now = 0.0;
        let mut seen = 0;
        p.update(0.0);
        while now < 10.0 {
            now += p.wait().unwrap().as_secs_f64() + 0.007;
            let before = p.at();
            p.update(now);
            seen += (p.at() + 4 - before) % 4;
        }
        assert!((199..=201).contains(&seen), "{seen}");
    }

    #[test]
    fn clips_follow_each_other() {
        let clips = vec![clip(&[0, 1], &[100.0; 2], false), clip(&[2, 3], &[50.0; 2], true), clip(&[4, 3], &[100.0; 2], false)];
        // all: each at its own speed, held only at the very end
        let mut p = play(clips.clone(), None);
        assert_eq!(at(&mut p, &[0.0, 110.0, 210.0, 260.0, 310.0, 410.0, 900.0, 990.0, 1010.0]), [0, 1, 2, 3, 4, 3, 3, 3, 0]);
        // one of them
        let mut p = play(clips.clone(), Some(1));
        assert_eq!(at(&mut p, &[0.0, 60.0, 110.0]), [2, 3, 2]);
        let mut p = play(clips.clone(), Some(0));
        assert_eq!(at(&mut p, &[0.0, 110.0, 400.0, 690.0, 710.0]), [0, 1, 1, 1, 0]);
        // unknown = all
        assert_eq!(play(clips, Some(9)).len(), 6);
    }

    #[test]
    fn speeds() {
        let clips = || vec![clip(&[0, 1, 2], &[100.0; 3], false)];
        let mut p = play(clips(), None);
        p.set_speed(4.0);
        // the hold at the end stays half a second
        assert_eq!(at(&mut p, &[0.0, 24.0, 26.0, 51.0, 570.0, 576.0]), [0, 0, 1, 2, 2, 0]);
        let mut p = play(clips(), None);
        assert_eq!(at(&mut p, &[0.0, 50.0]), [0, 0]);
        // half of the frame is left: 200 of 400 ms
        p.set_speed(0.25);
        assert_eq!(at(&mut p, &[240.0, 251.0, 640.0, 652.0]), [0, 1, 1, 2]);
        // faster than the screen: frames are left out
        let mut p = play(vec![clip(&[0, 1, 2, 3], &[4.0; 4], true)], None);
        assert_eq!(at(&mut p, &[0.0, 8.0, 20.0]), [0, 2, 1]);
        let mut p = play(vec![clip(&[0, 1], &[0.0; 2], true)], None);
        at(&mut p, &[0.0, 50.0]);
    }

    #[test]
    fn long_gaps_do_not_skip() {
        let mut p = play(vec![clip(&[0, 1, 2, 3], &[50.0; 4], true)], None);
        assert_eq!(at(&mut p, &[0.0, 60.0, 60_000.0, 60_049.0, 60_051.0]), [0, 1, 2, 2, 3]);
        // a frame that is long itself is not a gap
        let mut p = play(vec![clip(&[0, 1], &[3000.0, 50.0], true)], None);
        assert_eq!(at(&mut p, &[0.0, 2990.0, 3001.0, 3051.0]), [0, 0, 1, 0]);
        // a clock that goes back
        assert_eq!(at(&mut p, &[10.0]), [0]);
    }

    #[test]
    fn pausing_and_stepping() {
        let mut p = play(vec![clip(&[0, 1, 2], &[50.0; 3], true)], None);
        at(&mut p, &[0.0, 60.0]);
        p.toggle();
        assert_eq!((at(&mut p, &[500.0, 900.0]), p.wait()), (vec![1, 1], None));
        // the pause doesn't count
        p.toggle();
        assert_eq!(at(&mut p, &[990.0, 1020.0, 1031.0]), [1, 1, 2]);
        p.step(1);
        assert_eq!((p.at(), p.playing()), (0, false));
        p.step(-1);
        assert_eq!(p.at(), 2);
        p.go(1);
        assert_eq!(p.at(), 1);
    }

    #[test]
    fn little_to_play() {
        let one = vec![clip(&[5], &[50.0], false), clip(&[1, 7], &[50.0; 2], true)];
        let mut p = play(one.clone(), Some(0));
        assert_eq!((at(&mut p, &[0.0, 5000.0]), p.wait()), (vec![5, 5], None));
        // among others it shows for its time
        assert_eq!(at(&mut play(one.clone(), None), &[0.0, 40.0, 51.0, 101.0, 151.0]), [5, 5, 1, 7, 5]);
        // frames that were not loaded
        let of = |clip, loaded| steps(&movie(one.clone()), clip, loaded).iter().map(|s| s.frame).collect::<Vec<_>>();
        assert_eq!((of(None, 6), of(None, 2), of(Some(0), 2)), (vec![5, 1], vec![1], vec![]));
        let mut p = Playback::new(vec![]);
        p.update(1.0);
        p.step(1);
        p.toggle();
        p.update(2.0);
        assert_eq!((p.frame(), p.wait(), p.at()), (None, None, 0));
    }

    #[test]
    fn same_size_as_the_thumbnail() {
        for (w, h) in [(9, 9), (1000, 500), (2128, 2352), (3000, 1), (513, 511)] {
            for max in [SMALL, THUMB] {
                let im = sprites::shrink(sprites::shrink(image::RgbaImage::new(w, h), THUMB), max);
                assert_eq!(shrunk(shrunk((w, h), THUMB), max), im.dimensions());
            }
        }
    }

    #[test]
    fn dropped_work_is_cancelled() {
        let (ctx, loader) = (egui::Context::default(), Loader::new());
        let (tx, rx) = mpsc::channel::<()>();
        let first = loader.run(&ctx, move |stop| {
            let _ = rx.recv();
            Ok(stop.load(Ordering::Relaxed).then_some(1))
        });
        let ran = Arc::new(AtomicBool::new(false));
        let r = ran.clone();
        let second = loader.run(&ctx, move |_| {
            r.store(true, Ordering::Relaxed);
            Ok(Some(2))
        });
        let panics = loader.run::<i32>(&ctx, |_| panic!("bad file"));
        let last = loader.run(&ctx, |_| Ok(Some(3)));
        drop(second);
        assert!(first.poll().is_none());
        tx.send(()).unwrap();
        assert_eq!(last.rx.recv().unwrap(), Ok(3));
        assert!(!ran.load(Ordering::Relaxed));
        assert!(panics.poll().unwrap().is_err());
        assert!(first.poll().unwrap().is_err()); // it returned None: nothing cancelled it
    }
}
