//! Optional AI tags: a Python venv in `<library>\ai\venv` runs classify.py (SigLIP 2 via open_clip).
//! The script and the default word list are built into the exe and written to `<library>\ai\`;
//! the word list there (`vocab.txt`) is the user's to edit.
use crate::index::{Event, Library};
use anyhow::{bail, Result};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

const SCRIPT: &str = include_str!("../classify/classify.py");
const VOCAB: &str = include_str!("../classify/vocab.txt");

/// Rough size of what `setup` downloads, for the confirmation text.
pub const DOWNLOAD: &str = "about 5 GB";

pub fn python(lib: &Library) -> PathBuf {
    lib.ai_dir().join(r"venv\Scripts\python.exe")
}

pub fn vocab(lib: &Library) -> PathBuf {
    lib.ai_dir().join("vocab.txt")
}

pub fn installed(lib: &Library) -> bool {
    python(lib).is_file()
}

fn command(exe: &Path) -> Command {
    let mut c = Command::new(exe);
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: no console pops up from the window app
    }
    c
}

/// Run a command, passing each output line to `line`. Kills it when `cancel` is set.
fn stream(mut cmd: Command, cancel: &AtomicBool, mut line: impl FnMut(&str)) -> Result<bool> {
    let mut child = cmd.spawn()?;
    let err = child.stderr.take().map(|e| {
        std::thread::spawn(move || BufReader::new(e).lines().map_while(Result::ok).collect::<Vec<_>>())
    });
    let out = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for l in BufReader::new(out).lines().map_while(Result::ok) {
            if tx.send(l).is_err() {
                break;
            }
        }
    });
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(false);
        }
        match rx.recv_timeout(std::time::Duration::from_millis(200)) {
            Ok(l) => line(&l),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let st = child.wait()?;
    if !st.success() {
        let tail = err.and_then(|h| h.join().ok()).unwrap_or_default();
        let last: Vec<&String> = tail.iter().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
        bail!("{} failed ({st}): {}", cmd.get_program().to_string_lossy(), last.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(" | "));
    }
    Ok(true)
}

/// Write the script, and the default word list if there is none yet.
pub fn classify_prepare(lib: &Library) -> Result<PathBuf> {
    let dir = lib.ai_dir();
    std::fs::create_dir_all(&dir)?;
    let script = dir.join("classify.py");
    std::fs::write(&script, SCRIPT)?;
    if !vocab(lib).is_file() {
        std::fs::write(vocab(lib), VOCAB)?;
    }
    Ok(script)
}

/// Embed new thumbnails and (re)write all AI tags.
pub fn classify(lib: &Library, sink: &dyn Fn(Event), cancel: &AtomicBool) -> Result<()> {
    if !installed(lib) {
        bail!("AI tags are not set up yet (run `modelshelf setup-ai`)");
    }
    let script = classify_prepare(lib)?;
    sink(Event::Status("AI tags: loading the image model".into()));
    let mut cmd = command(&python(lib));
    cmd.arg("-I").arg(&script).arg("--db").arg(lib.db()).arg("--thumbs").arg(lib.thumbs()).arg("--vocab").arg(vocab(lib));
    cmd.env("PYTHONIOENCODING", "utf-8");
    stream(cmd, cancel, |l| {
        if let Some(rest) = l.strip_prefix("PROGRESS ") {
            let mut it = rest.split_whitespace().filter_map(|x| x.parse::<usize>().ok());
            if let (Some(done), Some(total)) = (it.next(), it.next()) {
                sink(Event::Progress { label: "AI tags".into(), done, total });
            }
        } else if !l.trim().is_empty() {
            sink(Event::Status(format!("AI tags: {}", l.trim())));
        }
    })?;
    sink(Event::Changed);
    Ok(())
}

/// Find a Python 3.10+ to make the venv with: the `py` launcher, else `python` on PATH.
fn find_python() -> Result<(PathBuf, Vec<&'static str>)> {
    for (exe, args) in [("py", vec!["-3"]), ("python", vec![]), ("python3", vec![])] {
        let mut c = command(Path::new(exe));
        c.args(&args).arg("-c").arg("import sys; print(sys.version_info[0], sys.version_info[1])");
        if let Ok(out) = c.output() {
            let s = String::from_utf8_lossy(&out.stdout);
            let v: Vec<u32> = s.split_whitespace().filter_map(|x| x.parse().ok()).collect();
            if out.status.success() && v.len() == 2 && (v[0], v[1]) >= (3, 10) {
                return Ok((PathBuf::from(exe), args));
            }
        }
    }
    bail!("Python 3.10 or newer was not found. Install it from python.org (tick \"Add to PATH\"), then try again.")
}

fn has_nvidia() -> bool {
    command(Path::new("nvidia-smi")).output().is_ok_and(|o| o.status.success())
}

/// Make the venv and install PyTorch, open_clip and friends into it.
pub fn setup(lib: &Library, sink: &dyn Fn(Event), cancel: &AtomicBool) -> Result<String> {
    classify_prepare(lib)?;
    let venv = lib.ai_dir().join("venv");
    if !installed(lib) {
        let (py, args) = find_python()?;
        sink(Event::Status("AI setup: making a Python environment".into()));
        let mut c = command(&py);
        c.args(&args).arg("-m").arg("venv").arg(&venv);
        stream(c, cancel, |_| {})?;
    }
    let vp = python(lib);
    let gpu = has_nvidia();
    let torch_index = if gpu { "https://download.pytorch.org/whl/cu130" } else { "https://download.pytorch.org/whl/cpu" };
    let steps: [(&str, Vec<&str>); 3] = [
        ("pip", vec!["install", "--upgrade", "pip"]),
        ("PyTorch", vec!["install", "torch", "torchvision", "--index-url", torch_index]),
        ("open_clip", vec!["install", "open_clip_torch", "transformers", "sentencepiece", "pillow", "numpy"]),
    ];
    for (i, (what, args)) in steps.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Ok("AI setup cancelled".into());
        }
        sink(Event::Progress { label: format!("AI setup: {what}"), done: i, total: steps.len() });
        let mut c = command(&vp);
        c.arg("-m").arg("pip").args(args).arg("--progress-bar").arg("off").arg("--disable-pip-version-check");
        let ok = stream(c, cancel, |l| {
            let l = l.trim();
            if l.starts_with("Downloading") || l.starts_with("Collecting") || l.starts_with("Installing") || l.starts_with("Successfully") {
                sink(Event::Status(format!("AI setup: {l}")));
            }
        })?;
        if !ok {
            return Ok("AI setup cancelled".into());
        }
    }
    sink(Event::Progress { label: "AI setup".into(), done: steps.len(), total: steps.len() });
    Ok(format!("√ AI tags are set up ({})", if gpu { "NVIDIA GPU" } else { "CPU only, slower" }))
}
