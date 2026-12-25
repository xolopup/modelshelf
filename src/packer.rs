//! Makes Resonite packages ahead of time on worker threads, so that a drag starts at once, keeps the last ones in
//! memory, and writes a package to a temporary file when it is dragged out.
use crate::resonite::{self, Built, Sprite};
use anyhow::Result;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, SystemTime};

/// Finished packages kept in memory, in bytes.
const MEMORY: usize = 64 << 20;
/// Temporary files are deleted after this time: the app they were dropped on may read them late.
const KEEP: Duration = Duration::from_secs(24 * 60 * 60);

/// Who wants a package. Each wants one at a time.
#[derive(Clone, Copy)]
pub enum For {
    Tile,
    Details,
    /// was not ready in time for its drag
    Drag,
}

/// A sprite and its files as they are now: size and time of change of each.
#[derive(Clone, PartialEq)]
struct Key(Sprite, Vec<Option<(u64, SystemTime)>>);

impl Key {
    fn new(s: Sprite) -> Key {
        let stamp = |p: &PathBuf| std::fs::metadata(p).ok().and_then(|m| Some((m.len(), m.modified().ok()?)));
        let stamps = s.files.iter().map(stamp).collect();
        Key(s, stamps)
    }
}

type Outcome = Result<Arc<Built>, String>;

enum State {
    Building(mpsc::Receiver<Outcome>, Arc<AtomicBool>),
    Done(Outcome),
}

struct Entry {
    key: Key,
    state: State,
}

impl Drop for Entry {
    fn drop(&mut self) {
        if let State::Building(_, cancel) = &self.state {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl Entry {
    /// Takes in the result, waiting for it at most this long.
    fn done(&mut self, wait: Duration) -> Option<&Outcome> {
        if let State::Building(rx, _) = &self.state {
            let r = match rx.recv_timeout(wait) {
                Ok(r) => r,
                Err(mpsc::RecvTimeoutError::Timeout) => return None,
                Err(_) => Err("building it stopped".into()),
            };
            self.state = State::Done(r);
        }
        if let State::Done(r) = &self.state { Some(r) } else { None }
    }

    fn bytes(&self) -> usize {
        if let State::Done(Ok(b)) = &self.state { b.bytes.len() } else { 0 }
    }
}

/// What came of asking for a file.
pub enum Taken {
    Ready(PathBuf, Arc<Built>),
    /// still being built
    Later,
    Failed(String),
}

pub struct Packer {
    /// the temporary folder
    dir: PathBuf,
    /// the last used at the end
    entries: Vec<Entry>,
    wanted: [Option<Key>; 3],
}

/// Not directly in the system's folder: Resonite has one of its own there.
pub fn temp_dir() -> PathBuf {
    std::env::temp_dir().join("modelshelf").join("resonite")
}

impl Packer {
    pub fn new(dir: PathBuf) -> Packer {
        let d = dir.clone();
        std::thread::spawn(move || clean(&d, KEEP));
        Packer { dir, entries: vec![], wanted: [None, None, None] }
    }

    /// Build this in the background unless it is there already. `wake` is called when it is done.
    pub fn prepare(&mut self, who: For, s: Sprite, wake: impl FnOnce() + Send + 'static) {
        self.start(who, Key::new(s), wake);
    }

    fn start(&mut self, who: For, key: Key, wake: impl FnOnce() + Send + 'static) {
        // what failed gets another try
        let there = |e: &Entry| e.key == key && !matches!(e.state, State::Done(Err(_)));
        let entry = match self.entries.iter().position(there) {
            Some(i) => self.entries.remove(i),
            None => {
                let (tx, rx) = mpsc::channel();
                let cancel = Arc::new(AtomicBool::new(false));
                let (stop, s) = (cancel.clone(), key.0.clone());
                std::thread::spawn(move || {
                    // a file that breaks a decoder closes the channel, which tells
                    let r = std::panic::catch_unwind(|| resonite::build(&s, &stop).map_err(|e| format!("{e:#}")).transpose());
                    if let Ok(Some(r)) = r {
                        let _ = tx.send(r.map(Arc::new));
                    }
                    drop(tx);
                    wake();
                });
                Entry { key: key.clone(), state: State::Building(rx, cancel) }
            }
        };
        self.entries.push(entry);
        self.wanted[who as usize] = Some(key);
        self.tidy();
    }

    /// Stops what nobody waits for any more, and forgets the oldest packages.
    fn tidy(&mut self) {
        let mut free = MEMORY;
        let mut keep: Vec<bool> = self.entries.iter().rev().map(|e| {
            let wanted = self.wanted.iter().flatten().any(|k| *k == e.key);
            let fits = matches!(e.state, State::Done(Ok(_))) && e.bytes() <= free;
            free = free.saturating_sub(e.bytes());
            wanted || fits
        }).collect();
        self.entries.retain(|_| keep.pop().unwrap_or(false));
    }

    fn find(&mut self, who: For) -> Option<&mut Entry> {
        let key = self.wanted[who as usize].as_ref()?;
        self.entries.iter_mut().find(|e| e.key == *key)
    }

    /// The finished package, or None while it is being built.
    pub fn look(&mut self, who: For) -> Option<&Outcome> {
        self.find(who)?.done(Duration::ZERO)
    }

    /// The package as a file, to be dragged now: waits for it at most this long.
    pub fn take(&mut self, s: Sprite, wait: Duration, wake: impl FnOnce() + Send + 'static) -> Taken {
        self.start(For::Drag, Key::new(s), wake);
        let Some(done) = self.find(For::Drag).and_then(|e| e.done(wait)).cloned() else { return Taken::Later };
        self.wanted[For::Drag as usize] = None;
        match done.and_then(|b| Ok((write(&self.dir, &b).map_err(|e| format!("{e:#}"))?, b))) {
            Ok((path, b)) => Taken::Ready(path, b),
            Err(e) => Taken::Failed(e),
        }
    }

    /// Once when a package is done that came too late for its drag: its name.
    pub fn late(&mut self) -> Option<Result<String, String>> {
        let done = self.look(For::Drag)?.clone();
        self.wanted[For::Drag as usize] = None;
        Some(done.map(|b| b.title.clone()))
    }
}

/// Writes a package into a new folder, so that the file has exactly its name.
fn write(dir: &Path, b: &Built) -> Result<PathBuf> {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let ms = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let sub = dir.join(format!("{ms}-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&sub)?;
    let path = sub.join(resonite::file_name(&b.title));
    std::fs::write(&path, &b.bytes)?;
    Ok(path)
}

/// Deletes the folders of drags that are older than `age`. Leaves everything else alone.
fn clean(dir: &Path, age: Duration) {
    let ours = |name: &str| name.split('-').count() == 3 && name.split('-').all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    let Ok(list) = std::fs::read_dir(dir) else { return };
    for e in list.flatten().filter(|e| ours(&e.file_name().to_string_lossy())) {
        let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|a| a >= age));
        if old {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anim::{Anim, Fix, Source, Stored};

    const LONG: Duration = Duration::from_secs(60);

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("modelshelf-packer-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn sheet(file: &Path, cells: u32) -> Sprite {
        image::RgbaImage::from_pixel(cells * 8, 8, image::Rgba([1, 2, 3, 255])).save(file).unwrap();
        let a = Anim::grid(Source::Json, (cells * 8, 8), (cells, 1, cells), 100.0, true);
        Sprite { name: "hero: run".into(), files: vec![file.into()], anim: Some(a), clip: None }
    }

    #[test]
    fn made_once_until_something_changes() {
        let d = dir("cache");
        let s = sheet(&d.join("a.png"), 4);
        let mut p = Packer::new(d.join("resonite"));
        let mut get = |s: &Sprite| match p.take(s.clone(), LONG, || {}) {
            Taken::Ready(path, b) => (path, b),
            Taken::Later => panic!("late"),
            Taken::Failed(e) => panic!("{e}"),
        };
        let (path, first) = get(&s);
        assert_eq!(path.file_name().unwrap(), "hero_ run.resonitepackage");
        assert_eq!(std::fs::read(&path).unwrap(), first.bytes);
        let (again, b) = get(&s);
        assert!(Arc::ptr_eq(&first, &b) && again != path && path.is_file());
        // a correction
        let fix = Stored { fix: Fix { cols: Some(2), rows: Some(1), ..Default::default() }, px: (32, 8) };
        let fixed = Sprite { anim: Some(fix.apply(s.anim.as_ref().unwrap(), (32, 8), None)), ..s.clone() };
        assert_eq!((get(&fixed).1.cells, first.cells), (2, 4));
        let slow = Fix { fps: Some(5.0), ..Default::default() };
        let slow = Stored { fix: slow, px: (32, 8) }.apply(s.anim.as_ref().unwrap(), (32, 8), None);
        assert_eq!(get(&Sprite { anim: Some(slow), ..s.clone() }).1.fps, Some(5.0));
        // the file
        let s = sheet(&d.join("a.png"), 6);
        assert_eq!(get(&s).1.cells, 6);
        // one that failed is tried again
        std::fs::remove_file(&s.files[0]).unwrap();
        assert!(matches!(p.take(s.clone(), LONG, || {}), Taken::Failed(_)));
        sheet(&s.files[0], 6);
        assert!(matches!(p.take(s, LONG, || {}), Taken::Ready(..)));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn late_ones_are_finished() {
        let d = dir("late");
        let s = sheet(&d.join("a.png"), 4);
        let mut p = Packer::new(d.join("resonite"));
        assert!(p.late().is_none());
        let (tx, rx) = mpsc::channel();
        assert!(matches!(p.take(s.clone(), Duration::ZERO, move || tx.send(()).unwrap()), Taken::Later));
        // something else being hovered doesn't stop it
        p.prepare(For::Tile, Sprite { name: "other".into(), ..s.clone() }, || {});
        rx.recv().unwrap();
        assert_eq!((p.late(), p.late()), (Some(Ok("hero: run".into())), None));
        assert!(matches!(p.take(s, Duration::ZERO, || {}), Taken::Ready(..)));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn stops_what_nobody_wants() {
        let d = dir("stop");
        let s = sheet(&d.join("a.png"), 4);
        let named = |n: &str| Sprite { name: n.into(), ..s.clone() };
        let mut p = Packer::new(d.join("resonite"));
        // two that are never finished
        let (_tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        p.entries.push(Entry { key: Key::new(named("a")), state: State::Building(rx, cancel.clone()) });
        p.prepare(For::Tile, named("a"), || {});
        p.prepare(For::Details, named("b"), || {});
        assert!(!cancel.load(Ordering::Relaxed) && p.entries.len() == 2 && p.look(For::Tile).is_none());
        p.prepare(For::Tile, named("b"), || {});
        assert!(cancel.load(Ordering::Relaxed) && p.entries.len() == 1);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn cleans_only_old_drags() {
        let d = dir("clean");
        for name in ["1700000000000-12-0", "1700000000000-12", "notes", "a-b-c"] {
            std::fs::create_dir_all(d.join(name)).unwrap();
            std::fs::write(d.join(name).join("x"), "").unwrap();
        }
        clean(&d, KEEP);
        assert!(d.join("1700000000000-12-0").is_dir());
        clean(&d, Duration::ZERO);
        assert!(!d.join("1700000000000-12-0").exists());
        assert!(["1700000000000-12", "notes", "a-b-c"].iter().all(|n| d.join(n).join("x").is_file()));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
