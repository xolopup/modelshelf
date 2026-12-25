mod ai;
mod anim;
mod db;
mod dragout;
mod facts;
mod gifs;
mod gui;
mod index;
mod items;
mod model;
mod packer;
mod playall;
mod player;
mod render;
mod resonite;
mod sprites;
mod sprites_ui;
mod tags;
mod textures;
mod theme;
mod touch;
mod widgets;
mod window;

use anyhow::{bail, Result};
use index::{Event, Library, Opts};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

const USAGE: &str = "modelshelf - thumbnails, tags and search for folders of 3D models and 2D sprites
  (.glb .gltf .vrm .fbx .obj .stl .ply; same-named files in different formats are one model;
   sprites: .png .gif .apng, numbered frames like walk_01.png walk_02.png walk_03.png are one sprite)

  modelshelf                         open the window (add folders there, or drop them on it)
  modelshelf add DIR [--unreal] [--sprites|--both]
                                   add a folder, then render and tag what is new
                                   (--unreal: its models face -Z, as Unreal exports do;
                                   --sprites: it holds sprites, --both: models and sprites)
  modelshelf kind DIR models|sprites|both
                                   change what a folder holds, then index it again
  modelshelf remove DIR              take a folder out of the index
  modelshelf folders                 list the folders
  modelshelf index [--force] [--only TEXT] [--limit N] [--threads N] [--filter point|linear] [--no-ai]
                                   render and tag what is new or changed in every folder
                                   (--filter: texture filtering in thumbnails, default point; it is
                                   remembered, and changing it re-renders everything)
  modelshelf setup-ai                install the AI tagger (Python venv + PyTorch, about 5 GB)
  modelshelf classify                re-run the AI tagger, e.g. after editing the word list
  modelshelf search QUERY...         print matching file paths
  modelshelf frames FILE [--grid CxR] [--count N] [--fps N] [--reset]
                                   show an indexed sprite's frames, clips and timing, or correct them:
                                   columns x rows of a sheet (1x1: not an animation), number of frames,
                                   frames a second; --reset goes back to what was detected
  modelshelf resonite FILE [--clip NAME] [--out PATH]
                                   write an indexed sprite as a .resonitepackage to drop into Resonite
                                   (default: all its clips, into the current folder)
  modelshelf gif FILE [--clip NAME] [--out PATH]
                                   the same as a .gif (a sprite that doesn't move: its image)
  modelshelf textures MODEL          list a model's original texture files (see README)

  --library DIR                    where the index lives (default: MODELSHELF_HOME, else %LOCALAPPDATA%\\modelshelf)

Query: words (prefix match), \"a phrase\", exact tags (root:models size:large color:red ai:chair),
       kind:sprite, kind:model,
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

/// What a folder's entries are called next to their number.
fn unit(k: db::Kinds) -> &'static str {
    if k == db::Kinds::Both { "entries" } else { k.as_str() }
}

/// The added folder a command names; it may be gone from the disk.
fn find_root(c: &rusqlite::Connection, dir: &str) -> Result<db::Root> {
    let want = index::norm_dir(&PathBuf::from(dir)).unwrap_or_else(|_| dir.to_string());
    match db::roots(c)?.into_iter().find(|r| r.path.eq_ignore_ascii_case(&want)) {
        Some(r) => Ok(r),
        None => bail!("{dir} is not in the index (see `modelshelf folders`)"),
    }
}

/// The entry of a sprite's file.
fn find_sprite(c: &rusqlite::Connection, file: &str) -> Result<db::Detail> {
    let path = PathBuf::from(file);
    let path = dunce::canonicalize(&path).or_else(|_| std::path::absolute(&path))?;
    match sprites::find(c, &path)?.map(|id| db::detail(c, id)).transpose()?.flatten() {
        Some(d) => Ok(d),
        None => bail!("{} is not a sprite in the index", path.display()),
    }
}

/// Writes a sprite's Resonite package or GIF.
fn package(lib: &Library, gif: bool, file: &str, clip: Option<String>, out: Option<PathBuf>) -> Result<()> {
    if file.is_empty() {
        bail!("which file? modelshelf {} <file>", if gif { "gif" } else { "resonite" });
    }
    let d = find_sprite(&lib.open()?, file)?;
    let clip = match clip {
        Some(name) => {
            let names: Vec<String> = d.anim.iter().flat_map(|a| &a.clips).enumerate().map(|(i, c)| c.label(i)).collect();
            let Some(i) = names.iter().position(|n| n.eq_ignore_ascii_case(&name)) else {
                bail!("{} has no clip {name}{}{}", d.name, if names.is_empty() { "" } else { ", only: " }, names.join(", "))
            };
            Some(i)
        }
        None => None,
    };
    let s = resonite::Sprite::of(&d, clip);
    let write = |name: String, bytes: &[u8]| -> Result<PathBuf> {
        let out = match out {
            Some(p) if p.is_dir() => p.join(name),
            Some(p) => p,
            None => name.into(),
        };
        std::fs::write(&out, bytes).map_err(|e| anyhow::anyhow!("{}: {e}", out.display()))?;
        Ok(out)
    };
    let start = std::time::Instant::now();
    if gif {
        let Some(b) = gifs::build(&s, &AtomicBool::new(false))? else { return Ok(()) };
        let time = start.elapsed();
        if let Some(p) = b.original {
            println!("{} needs no GIF, use {}", d.name, p.display());
            return Ok(());
        }
        println!("{}  {}", s.title(), write(resonite::file_name(&s.title(), "gif"), &b.bytes)?.display());
        println!("built in    {} ms, {} bytes", time.as_millis(), b.bytes.len());
        if let Some(n) = &b.note {
            println!("note        {n}");
        }
        return Ok(());
    }
    let Some(b) = resonite::build(&s, &AtomicBool::new(false))? else { return Ok(()) };
    let time = start.elapsed();
    let out = write(resonite::file_name(&b.title, "resonitepackage"), &b.bytes)?;
    println!("{}  {}", b.title, out.display());
    println!("frames      {}, in {} cell(s)", b.frames, b.cells);
    let (image, (cols, rows)) = (if b.original { "the original file" } else { "packed again" }, b.grid);
    println!("sheet       {} x {} px, {cols} x {rows} cells, {image}", b.sheet.0, b.sheet.1);
    println!("speed       {}", b.fps.map_or("still".into(), |f| format!("{} fps", (f * 1000.0).round() / 1000.0)));
    println!("built in    {} ms, {} bytes", time.as_millis(), b.bytes.len());
    if let Some(n) = &b.note {
        println!("note        {n}");
    }
    Ok(())
}

/// Prints a sprite's frames, after correcting them if asked to.
fn frames(lib: &Library, file: &str, new: anim::Fix, reset: bool) -> Result<()> {
    if file.is_empty() {
        bail!("which file? modelshelf frames <file>");
    }
    let c = lib.open()?;
    let get = || find_sprite(&c, file);
    let mut d = get()?;
    if reset {
        sprites::clear_fix(lib, &d.key)?;
        d = get()?;
    }
    if !new.is_empty() {
        // what isn't given stays as it was corrected before; a new grid has a new number of frames
        let mut f = d.fix.as_ref().map(|s| s.fix.clone()).unwrap_or_default();
        if new.cols.is_some() {
            (f.cols, f.rows, f.count) = (new.cols, new.rows, None);
        } else if let (Some(_), None, Some((cols, rows, _))) = (new.count, f.grid(), d.anim.as_ref().and_then(|a| a.columns_rows())) {
            (f.cols, f.rows) = (Some(cols), Some(rows));
        }
        f.count = new.count.or(f.count);
        f.fps = new.fps.or(f.fps);
        sprites::set_fix(lib, &d.key, &f)?;
        d = get()?;
    }

    println!("{}  {}", d.name, d.path);
    if let Some(e) = &d.error {
        println!("can't be read: {e}");
    }
    if let Some(a) = &d.anim {
        println!("source      {}", a.source.as_str());
        println!("image       {} x {} px, {} file(s)", d.px_w.unwrap_or(0), d.px_h.unwrap_or(0), d.files.len());
        println!("frame       {} x {} px", a.size.0, a.size.1);
        let grid = if let anim::Frames::Grid { cols, rows, .. } = a.frames { format!(" ({cols} x {rows} cells)") } else { String::new() };
        println!("frames      {}{grid}", a.len());
        for c in &a.clips {
            let name = if c.name.is_empty() { "all" } else { &c.name };
            let list = c.frames.iter().map(u32::to_string).collect::<Vec<_>>().join(" ");
            let time = match c.even_ms() {
                Some(ms) => format!("{ms} ms each ({} fps)", (100_000.0 / ms).round() / 100.0),
                None => format!("{} ms", c.ms.iter().map(f32::to_string).collect::<Vec<_>>().join(" ")),
            };
            println!("clip        {name}: frames {list}; {time}; {}", if c.loops { "loops" } else { "plays once" });
        }
        if let (Some((cols, rows)), 1) = (a.guess, a.len()) {
            println!("guess       {cols} x {rows} cells, if it is a sheet (confirm with --grid {cols}x{rows})");
        }
    }
    if let Some(s) = &d.fix {
        let part = |name: &str, v: Option<String>| v.map(|v| format!(" {name} {v}")).unwrap_or_default();
        let f = &s.fix;
        let grid = part("grid", f.grid().map(|(c, r)| format!("{c}x{r}")));
        println!("corrected  {grid}{}{}", part("count", f.count.map(|n| n.to_string())), part("fps", f.fps.map(|n| n.to_string())));
        if let Some(a) = &d.anim_found {
            println!("detected    {} frame(s), source {}", a.len(), a.source.as_str());
        }
        if d.check_frames {
            println!("check it: the image had {} x {} px when it was corrected", s.px.0, s.px.1);
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = if args.first().is_some_and(|a| !a.starts_with('-')) { args.remove(0) } else { "gui".into() };
    let mut library: Option<PathBuf> = None;
    let mut opts = Opts::default();
    let mut unreal = false;
    let mut kinds = db::Kinds::Models;
    let mut fix = anim::Fix::default();
    let mut reset = false;
    let (mut clip, mut out) = (None, None);
    let mut rest = Vec::new();
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--library" => library = it.next().map(PathBuf::from),
            "--force" => opts.force = true,
            "--no-ai" => opts.ai = false,
            "--unreal" => unreal = true,
            "--sprites" => kinds = db::Kinds::Sprites,
            "--both" => kinds = db::Kinds::Both,
            "--only" => opts.only = it.next(),
            "--limit" => opts.limit = it.next().and_then(|s| s.parse().ok()),
            "--filter" => opts.filter = it.next().map(|s| s.to_lowercase()),
            "--threads" => opts.threads = it.next().and_then(|s| s.parse().ok()).unwrap_or(6),
            "--grid" => {
                let v = it.next().unwrap_or_default().to_lowercase();
                let Some((c, r)) = v.split_once('x').and_then(|(c, r)| Some((c.trim().parse().ok()?, r.trim().parse().ok()?))) else {
                    bail!("--grid needs columns x rows, like 8x3")
                };
                (fix.cols, fix.rows) = (Some(c), Some(r));
            }
            "--count" => match it.next().and_then(|s| s.parse().ok()) {
                Some(n) => fix.count = Some(n),
                None => bail!("--count needs a number of frames"),
            },
            "--fps" => match it.next().and_then(|s| s.parse().ok()) {
                Some(n) => fix.fps = Some(n),
                None => bail!("--fps needs a number"),
            },
            "--reset" => reset = true,
            "--clip" => match it.next() {
                Some(s) => clip = Some(s),
                None => bail!("--clip needs the name of a clip"),
            },
            "--out" => match it.next() {
                Some(s) => out = Some(PathBuf::from(s)),
                None => bail!("--out needs a file or folder"),
            },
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
            if db::add_root(&c, &path, unreal, kinds)? {
                println!("added {path}");
            } else {
                println!("{path} is already in the index");
            }
            println!("{}", index::run(&lib, &opts, &print_event, &cancel)?);
            Ok(())
        }
        "kind" => {
            let (Some(dir), Some(kinds)) = (rest.first(), rest.get(1).and_then(|s| db::Kinds::parse(s))) else {
                bail!("modelshelf kind <folder> models|sprites|both")
            };
            let c = lib.open()?;
            let r = find_root(&c, dir)?;
            db::set_root_kinds(&c, r.id, kinds)?;
            println!("{}: {}", r.path, kinds.as_str());
            println!("{}", index::run(&lib, &opts, &print_event, &cancel)?);
            Ok(())
        }
        "remove" => {
            let Some(dir) = rest.first() else { bail!("which folder? modelshelf remove <folder>") };
            let c = lib.open()?;
            let r = find_root(&c, dir)?;
            let thumbs = db::remove_root(&c, r.id)?;
            index::delete_thumbs(&lib, &thumbs);
            println!("removed {} ({} {})", r.path, r.models, unit(r.kinds));
            Ok(())
        }
        "folders" => {
            let c = lib.open()?;
            println!("library: {}", lib.dir.display());
            for r in db::roots(&c)? {
                let kinds = match r.kinds {
                    db::Kinds::Models => "",
                    db::Kinds::Sprites => "  (sprites)",
                    db::Kinds::Both => "  (models and sprites)",
                };
                println!("{:>7} {}  {}{kinds}{}", r.models, unit(r.kinds), r.path, if r.flip { "  (faces -Z)" } else { "" });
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
        "resonite" | "gif" => package(&lib, cmd == "gif", &rest.join(" "), clip, out),
        "frames" => frames(&lib, &rest.join(" "), fix, reset),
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
