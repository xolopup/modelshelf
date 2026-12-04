mod db;
mod gui;
mod index;
mod items;
mod model;
mod render;
mod tags;
mod theme;
mod widgets;

use anyhow::{bail, Result};
use std::path::PathBuf;

const USAGE: &str = "glbshelf - thumbnails + tags + search for a folder of .glb models

  glbshelf [gui] [--root DIR]                  open the browser window (default)
  glbshelf index [--root DIR] [--force] [--only TEXT] [--limit N] [--threads N]
                     [--filter point|linear] [--no-ai]
                                               render thumbnails and tags for new/changed files,
                                               then AI tags (classify\\classify.py) unless --no-ai
                                               (--filter: texture filtering in thumbnails, default point;
                                               it is remembered, and changing it re-renders everything)
  glbshelf classify [--root DIR]               (re)run only the AI tagger, e.g. after editing classify\\vocab.txt
  glbshelf search [--root DIR] QUERY...        print matching paths

Query: words (prefix match), \"a phrase\", tag:value / game:votv / size:large / color:red,
       -exclude, clips>10 verts<5000 tris>1e5 bones>0 height>2 mb>50
Default root: the folder the exe was started in if it has a .glbshelf folder, else D:\\gamerips\\out_resonite";

fn default_root() -> PathBuf {
    let cwd = std::env::current_dir().unwrap_or_default();
    if cwd.join(".glbshelf").is_dir() {
        cwd
    } else {
        PathBuf::from(r"D:\gamerips\out_resonite")
    }
}

/// When started from the Start menu / Explorer, Windows gives the exe its own console window.
/// Close it in window mode; keep it when run from a terminal (the console is shared then).
#[cfg(windows)]
fn detach_own_console() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetConsoleProcessList(list: *mut u32, count: u32) -> u32;
        fn FreeConsole() -> i32;
    }
    let mut ids = [0u32; 4];
    unsafe {
        if GetConsoleProcessList(ids.as_mut_ptr(), ids.len() as u32) == 1 {
            FreeConsole();
        }
    }
}
#[cfg(not(windows))]
fn detach_own_console() {}

fn main() -> Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = if args.first().is_some_and(|a| !a.starts_with('-')) { args.remove(0) } else { "gui".into() };
    let mut root = default_root();
    let mut opts = index::Opts { force: false, only: None, limit: None, threads: 6, filter: None, ai: true };
    let mut rest = Vec::new();
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--root" => root = PathBuf::from(it.next().unwrap_or_default()),
            "--force" => opts.force = true,
            "--no-ai" => opts.ai = false,
            "--only" => opts.only = it.next(),
            "--limit" => opts.limit = it.next().and_then(|s| s.parse().ok()),
            "--filter" => opts.filter = it.next().map(|s| s.to_lowercase()),
            "--threads" => opts.threads = it.next().and_then(|s| s.parse().ok()).unwrap_or(6),
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            _ => rest.push(a),
        }
    }
    match cmd.as_str() {
        "index" => index::run(&root, opts),
        "classify" => index::classify(&root),
        "search" => {
            let c = db::open(&index::data_dir(&root).join("shelf.db"))?;
            let hits = db::search(&c, &rest.join(" "), 100_000)?;
            for h in &hits {
                println!("{}", h.rel);
            }
            eprintln!("{} matches", hits.len());
            Ok(())
        }
        "gui" => {
            detach_own_console();
            gui::run(root)
        }
        "help" => {
            println!("{USAGE}");
            Ok(())
        }
        other => bail!("unknown command {other}\n\n{USAGE}"),
    }
}
