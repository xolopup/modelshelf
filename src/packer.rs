//! Makes the files that sprites are dragged out as ahead of time on worker threads: a Resonite package, and a GIF for
//! every other app. Keeps the last ones in memory, and writes one to a temporary file when an app takes it.
use crate::gifs;
use crate::resonite::{self, Sprite};
use anyhow::Result;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime};

/// Finished files kept in memory, in bytes.
const MEMORY: usize = 64 << 20;
/// Temporary files are deleted after this time: the app they were dropped on may read them late.
const KEEP: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Resonite,
    /// or the image itself, if it doesn't move
    Gif,
}

/// Who wants the files of a sprite. Each wants one sprite at a time.
#[derive(Clone, Copy)]
pub enum For {
    Tile,
    Details,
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

/// A finished file.
pub struct Made {
    /// it is this file, unchanged
    pub original: Option<PathBuf>,
    pub bytes: Vec<u8>,
    /// its file name
    pub name: String,
    /// different frames and frames a second, if a package plays
    pub speed: Option<(usize, f64)>,
    /// for the user: what is not as in the sprite
    pub note: Option<String>,
}

/// None if `cancel` was set.
fn make(kind: Kind, s: &Sprite, cancel: &AtomicBool) -> Result<Option<Made>> {
    Ok(match kind {
        Kind::Resonite => resonite::build(s, cancel)?.map(|b| Made {
            original: None,
            name: resonite::file_name(&b.title, "resonitepackage"),
            speed: b.fps.map(|f| (b.frames, f)),
            bytes: b.bytes,
            note: b.note,
        }),
        Kind::Gif => gifs::build(s, cancel)?.map(|b| Made {
            original: b.original,
            bytes: b.bytes,
            name: resonite::file_name(&s.title(), "gif"),
            speed: None,
            note: b.note,
        }),
    })
}

type Outcome = Result<Arc<Made>, String>;

/// One file being made.
#[derive(Default)]
struct Job {
    cancel: AtomicBool,
    outcome: Mutex<Option<Outcome>>,
    done: Condvar,
}

impl Job {
    fn finish(&self, r: Outcome) {
        *self.outcome.lock().unwrap() = Some(r);
        self.done.notify_all();
    }

    /// The result, waiting for it at most this long.
    fn wait(&self, wait: Duration) -> Option<Outcome> {
        let o = self.outcome.lock().unwrap();
        self.done.wait_timeout_while(o, wait, |o| o.is_none()).unwrap().0.clone()
    }
}

struct Entry {
    kind: Kind,
    key: Key,
    job: Arc<Job>,
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.job.cancel.store(true, Ordering::Relaxed);
    }
}

/// The files of a sprite that is being dragged.
pub struct Files {
    dir: PathBuf,
    jobs: [Arc<Job>; 2],
}

impl Files {
    /// The file and its note, waiting for it at most this long.
    pub fn get(&self, kind: Kind, wait: Duration) -> Result<(PathBuf, Option<String>), String> {
        let made = self.jobs[kind as usize].wait(wait).ok_or("it is still being made, drag it again")??;
        let path = match &made.original {
            Some(p) => p.clone(),
            None => write(&self.dir, &made).map_err(|e| format!("{e:#}"))?,
        };
        Ok((path, made.note.clone()))
    }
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

    /// Make the files of this in the background unless they are there already. `wake` is called when one is done.
    pub fn prepare(&mut self, who: For, s: Sprite, wake: impl Fn() + Clone + Send + 'static) -> Files {
        let key = Key::new(s);
        let jobs = [Kind::Resonite, Kind::Gif].map(|k| self.start(k, &key, wake.clone()));
        self.wanted[who as usize] = Some(key);
        self.tidy();
        Files { dir: self.dir.clone(), jobs }
    }

    fn start(&mut self, kind: Kind, key: &Key, wake: impl Fn() + Send + 'static) -> Arc<Job> {
        // what failed gets another try
        let there = |e: &Entry| e.kind == kind && e.key == *key && !matches!(e.job.wait(Duration::ZERO), Some(Err(_)));
        let entry = match self.entries.iter().position(there) {
            Some(i) => self.entries.remove(i),
            None => {
                let job = Arc::new(Job::default());
                let (j, s) = (job.clone(), key.0.clone());
                std::thread::spawn(move || {
                    // a broken file can make a decoder panic
                    let r = std::panic::catch_unwind(|| make(kind, &s, &j.cancel).map_err(|e| format!("{e:#}")).transpose());
                    j.finish(r.ok().flatten().unwrap_or_else(|| Err("making it stopped".into())).map(Arc::new));
                    wake();
                });
                Entry { kind, key: key.clone(), job }
            }
        };
        let job = entry.job.clone();
        self.entries.push(entry);
        job
    }

    /// Stops what nobody waits for any more, and forgets the oldest files.
    fn tidy(&mut self) {
        let mut free = MEMORY;
        let mut keep: Vec<bool> = self.entries.iter().rev().map(|e| {
            let wanted = self.wanted.iter().flatten().any(|k| *k == e.key);
            let bytes = e.job.wait(Duration::ZERO).and_then(|r| r.ok()).map(|m| m.bytes.len());
            let fits = bytes.is_some_and(|b| b <= free);
            free = free.saturating_sub(bytes.unwrap_or(0));
            wanted || fits
        }).collect();
        self.entries.retain(|_| keep.pop().unwrap_or(false));
    }

    /// The finished file, or None while it is being made.
    pub fn look(&self, who: For, kind: Kind) -> Option<Outcome> {
        let key = self.wanted[who as usize].as_ref()?;
        self.entries.iter().find(|e| e.kind == kind && e.key == *key)?.job.wait(Duration::ZERO)
    }
}

/// Writes a file into a new folder, so that it has exactly its name.
fn write(dir: &Path, m: &Made) -> Result<PathBuf> {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let ms = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let sub = dir.join(format!("{ms}-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&sub)?;
    let path = sub.join(&m.name);
    std::fs::write(&path, &m.bytes)?;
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
        let mut get = |s: &Sprite, kind| {
            let (path, _) = p.prepare(For::Drag, s.clone(), || {}).get(kind, LONG)?;
            Ok::<_, String>((path, p.look(For::Drag, kind).unwrap().unwrap()))
        };
        let (path, first) = get(&s, Kind::Resonite).unwrap();
        assert_eq!(path.file_name().unwrap(), "hero_ run.resonitepackage");
        assert_eq!(std::fs::read(&path).unwrap(), first.bytes);
        let (again, b) = get(&s, Kind::Resonite).unwrap();
        assert!(Arc::ptr_eq(&first, &b) && again != path && path.is_file());
        let (path, _) = get(&s, Kind::Gif).unwrap();
        assert_eq!(path.file_name().unwrap(), "hero_ run.gif");
        assert!(std::fs::read(&path).unwrap().starts_with(b"GIF89a"));
        // a correction
        let slow = Fix { fps: Some(5.0), ..Default::default() };
        let slow = Stored { fix: slow, px: (32, 8) }.apply(s.anim.as_ref().unwrap(), (32, 8), None);
        let slow = get(&Sprite { anim: Some(slow), ..s.clone() }, Kind::Resonite).unwrap().1;
        assert_eq!((first.speed, slow.speed), (Some((4, 10.0)), Some((4, 5.0))));
        // the file
        let s = sheet(&d.join("a.png"), 6);
        assert_eq!(get(&s, Kind::Resonite).unwrap().1.speed, Some((6, 10.0)));
        // one that failed is tried again
        std::fs::remove_file(&s.files[0]).unwrap();
        assert!(get(&s, Kind::Resonite).is_err() && get(&s, Kind::Gif).is_err());
        sheet(&s.files[0], 6);
        assert!(get(&s, Kind::Resonite).is_ok() && get(&s, Kind::Gif).is_ok());
        // a still is its own file
        let still = Sprite { anim: None, ..s };
        assert_eq!(get(&still, Kind::Gif).unwrap().0, still.files[0]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn stops_what_nobody_wants() {
        let d = dir("stop");
        let s = sheet(&d.join("a.png"), 4);
        let named = |n: &str| Sprite { name: n.into(), ..s.clone() };
        let mut p = Packer::new(d.join("resonite"));
        // two that are never finished
        let jobs = [Kind::Resonite, Kind::Gif].map(|kind| {
            let job = Arc::new(Job::default());
            p.entries.push(Entry { kind, key: Key::new(named("a")), job: job.clone() });
            job
        });
        let stopped = || jobs.iter().filter(|j| j.cancel.load(Ordering::Relaxed)).count();
        let files = p.prepare(For::Tile, named("a"), || {});
        assert!(files.get(Kind::Gif, Duration::ZERO).is_err());
        p.prepare(For::Details, named("b"), || {});
        assert!(stopped() == 0 && p.entries.len() == 4 && p.look(For::Tile, Kind::Gif).is_none());
        p.prepare(For::Tile, named("b"), || {});
        assert!(stopped() == 2 && p.entries.len() == 2);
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
