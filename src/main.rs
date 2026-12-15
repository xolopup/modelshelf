mod ai;
mod db;
mod gui;
mod index;
mod items;
mod model;
mod render;
mod tags;
mod textures;
mod theme;
mod widgets;

use anyhow::{bail, Result};
use index::{Event, Library, Opts};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

const USAGE: &str = "modelshelf - thumbnails, tags and search for folders of 3D models
  (.glb .gltf .vrm .fbx .obj .stl .ply; same-named files in different formats are one model)

  modelshelf                         open the window (add folders there, or drop them on it)
  modelshelf add DIR [--unreal]      add a folder, then render and tag what is new
                                   (--unreal: its models face -Z, as Unreal exports do)
  modelshelf remove DIR              take a folder out of the index
  modelshelf folders                 list the folders
  modelshelf index [--force] [--only TEXT] [--limit N] [--threads N] [--filter point|linear] [--no-ai]
                                   render and tag new or changed models in every folder
                                   (--filter: texture filtering in thumbnails, default point; it is
                                   remembered, and changing it re-renders everything)
  modelshelf setup-ai                install the AI tagger (Python venv + PyTorch, about 5 GB)
  modelshelf classify                re-run the AI tagger, e.g. after editing the word list
  modelshelf search QUERY...         print matching file paths
  modelshelf textures MODEL          list a model's original texture files (see README)

  --library DIR                    where the index lives (default: MODELSHELF_HOME, else %LOCALAPPDATA%\\modelshelf)

Query: words (prefix match), \"a phrase\", exact tags (root:models size:large color:red ai:chair),
       -exclude, numbers: clips>10 verts<5000 tris>1e5 bones>0 height>2 mb>50";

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

fn print_event(e: Event) {
    match e {
        Event::Status(s) => println!("{s}"),
        Event::Progress { label, done, total } => {
            if done == total || done % 200 < 25 {
                println!("{label}  {done}/{total}");
            }
        }
        Event::Changed => {}
    }
}

fn main() -> Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = if args.first().is_some_and(|a| !a.starts_with('-')) { args.remove(0) } else { "gui".into() };
    let mut library: Option<PathBuf> = None;
    let mut opts = Opts::default();
    let mut unreal = false;
    let mut rest = Vec::new();
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--library" => library = it.next().map(PathBuf::from),
            "--force" => opts.force = true,
            "--no-ai" => opts.ai = false,
            "--unreal" => unreal = true,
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
    let lib = Library::locate(library);
    let cancel = AtomicBool::new(false);
    match cmd.as_str() {
        "gui" => {
            detach_own_console();
            gui::run(lib)
        }
        "add" => {
            let Some(dir) = rest.first() else { bail!("which folder? modelshelf add <folder>") };
            let path = index::norm_dir(&PathBuf::from(dir))?;
            let c = lib.open()?;
            if db::add_root(&c, &path, unreal)? {
                println!("added {path}");
            } else {
                println!("{path} is already in the index");
            }
            println!("{}", index::run(&lib, &opts, &print_event, &cancel)?);
            Ok(())
        }
        "remove" => {
            let Some(dir) = rest.first() else { bail!("which folder? modelshelf remove <folder>") };
            let c = lib.open()?;
            let want = index::norm_dir(&PathBuf::from(dir)).unwrap_or_else(|_| dir.clone());
            let Some(r) = db::roots(&c)?.into_iter().find(|r| r.path.eq_ignore_ascii_case(&want)) else {
                bail!("{dir} is not in the index (see `modelshelf folders`)")
            };
            let thumbs = db::remove_root(&c, r.id)?;
            index::delete_thumbs(&lib, &thumbs);
            println!("removed {} ({} models)", r.path, r.models);
            Ok(())
        }
        "folders" => {
            let c = lib.open()?;
            println!("library: {}", lib.dir.display());
            for r in db::roots(&c)? {
                println!("{:>7} models  {}{}", r.models, r.path, if r.flip { "  (faces -Z)" } else { "" });
            }
            Ok(())
        }
        "index" => {
            println!("{}", index::run(&lib, &opts, &print_event, &cancel)?);
            Ok(())
        }
        "setup-ai" => {
            println!("{}", ai::setup(&lib, &print_event, &cancel)?);
            ai::classify(&lib, &print_event, &cancel)
        }
        "classify" => ai::classify(&lib, &print_event, &cancel),
        "search" => {
            let c = lib.open()?;
            let hits = db::search(&c, &rest.join(" "), 1_000_000)?;
            for h in &hits {
                println!("{}", h.path);
            }
            eprintln!("{} matches", hits.len());
            Ok(())
        }
        "textures" => {
            let model = std::path::absolute(rest.join(" "))?;
            for t in textures::Manifests::default().textures(&model) {
                println!("{}\t{}\t{}", textures::ROLES[t.role].0, t.path.display(), t.note);
            }
            Ok(())
        }
        "help" => {
            println!("{USAGE}");
            Ok(())
        }
        other => bail!("unknown command {other}\n\n{USAGE}"),
    }
}
