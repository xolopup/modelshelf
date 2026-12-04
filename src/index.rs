//! Scan a folder of .glb files, render thumbnails, derive tags, write the database.
use crate::{db, model, render::Renderer, tags};
use anyhow::Result;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

pub const BG: [u8; 3] = [46, 48, 54];
pub const THUMB: u32 = 512;
pub const SMALL: u32 = 192;

pub struct Opts {
    pub force: bool,
    pub only: Option<String>,
    pub limit: Option<usize>,
    pub threads: usize,
    /// None = keep the filter used last time (default point)
    pub filter: Option<String>,
    /// run classify/classify.py afterwards (if its venv exists)
    pub ai: bool,
}

pub fn data_dir(root: &Path) -> PathBuf {
    root.join(".glbshelf")
}

/// Thumbnail file names are a hash of the relative path, so renames re-render and nothing collides.
pub fn thumb_name(rel: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in rel.to_lowercase().bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

struct Done {
    rel: String,
    bytes: u64,
    mtime: i64,
    result: Result<(model::Model, Vec<&'static str>), String>,
}

pub fn run(root: &Path, o: Opts) -> Result<()> {
    let dd = data_dir(root);
    let thumbs = dd.join("thumbs");
    std::fs::create_dir_all(&thumbs)?;
    let mut conn = db::open(&dd.join("shelf.db"))?;
    // Texture filtering used for the thumbnails; changing it re-renders everything.
    let filter_file = dd.join("filter.txt");
    let last = std::fs::read_to_string(&filter_file).ok().map(|s| s.trim().to_string());
    let filter = o.filter.clone().or(last.clone()).unwrap_or_else(|| "point".into());
    if filter != "point" && filter != "linear" {
        anyhow::bail!("--filter must be point or linear");
    }
    let point = filter == "point";
    let force = o.force || last.as_deref().unwrap_or("linear") != filter;
    if force && !o.force {
        println!("texture filter is now {filter}: re-rendering all thumbnails");
    }
    if o.only.is_none() && o.limit.is_none() {
        // only a full run makes every thumbnail use this filter
        std::fs::write(&filter_file, &filter)?;
    }

    let mut files: Vec<(String, PathBuf, u64, i64)> = Vec::new();
    for e in walkdir::WalkDir::new(root).into_iter().filter_entry(|e| e.file_name() != ".glbshelf").flatten() {
        let p = e.path();
        if !e.file_type().is_file() || !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("glb")) {
            continue;
        }
        let rel = p.strip_prefix(root)?.to_string_lossy().replace('\\', "/");
        let md = e.metadata()?;
        let mtime = md.modified()?.duration_since(std::time::UNIX_EPOCH)?.as_secs() as i64;
        files.push((rel, p.to_path_buf(), md.len(), mtime));
    }
    files.sort();
    let present: HashSet<String> = files.iter().map(|f| f.0.clone()).collect();
    if o.only.is_none() && o.limit.is_none() {
        let n = db::remove_missing(&conn, &present)?;
        if n > 0 {
            println!("removed {n} models that no longer exist");
        }
    }
    let known = db::known(&conn)?;
    let mut todo: Vec<_> = files
        .into_iter()
        .filter(|(rel, _, _, _)| o.only.as_ref().is_none_or(|s| rel.to_lowercase().contains(&s.to_lowercase())))
        .filter(|(rel, _, b, m)| force || known.get(rel) != Some(&(*b as i64, *m)))
        .collect();
    if let Some(l) = o.limit {
        todo.truncate(l);
    }
    println!("{} files to index ({} already up to date)", todo.len(), known.len());
    if todo.is_empty() {
        return Ok(());
    }
    render_all(root, &o, &mut conn, todo, point, &thumbs)?;
    if o.ai {
        classify(root)?;
    }
    Ok(())
}

/// Run the AI tagger (tools/glbshelf/classify) for new thumbnails, if it is installed.
pub fn classify(root: &Path) -> Result<()> {
    let exe = std::env::current_exe()?;
    // <glbshelf>/target/release/glbshelf.exe -> <glbshelf>/classify
    let Some(dir) = exe.ancestors().nth(3).map(|p| p.join("classify")) else { return Ok(()) };
    let py = dir.join(r".venv\Scripts\python.exe");
    if !py.is_file() {
        println!("AI tags: skipped ({} not found)", py.display());
        return Ok(());
    }
    println!("AI tags: running classifier");
    let st = std::process::Command::new(py).arg("-I").arg(dir.join("classify.py")).arg("--root").arg(root).status()?;
    if !st.success() {
        anyhow::bail!("classifier failed ({st})");
    }
    Ok(())
}

fn render_all(
    root: &Path,
    o: &Opts,
    conn: &mut rusqlite::Connection,
    todo: Vec<(String, PathBuf, u64, i64)>,
    point: bool,
    thumbs: &Path,
) -> Result<()> {

    let items = crate::items::load(root);
    println!("item names: {} meshes have a game-data name", items.len());
    let renderer = Renderer::new(THUMB, point)?;
    println!("GPU: {}", renderer.adapter_name);

    let (tx, rx) = std::sync::mpsc::sync_channel::<Done>(16);
    let counter = AtomicUsize::new(0);
    let total = todo.len();
    let t0 = Instant::now();
    let pool = rayon::ThreadPoolBuilder::new().num_threads(o.threads).build()?;

    std::thread::scope(|s| -> Result<()> {
        let thumbs = &thumbs;
        let renderer = &renderer;
        s.spawn(move || {
            pool.install(|| {
                todo.par_iter().for_each_with(tx, |tx, (rel, path, bytes, mtime)| {
                    let result = (|| -> Result<_> {
                        let m = model::load(path, 512, point)?;
                        let shot = renderer.render(&m)?;
                        let colors = tags::colors(&shot.rgba);
                        save_thumbs(&shot.rgba, shot.size, &thumbs.join(thumb_name(rel)))?;
                        Ok((m, colors))
                    })()
                    .map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Done { rel: rel.clone(), bytes: *bytes, mtime: *mtime, result });
                });
            });
        });

        let mut errors = 0;
        let mut batch = conn.transaction()?;
        for d in rx {
            let n = counter.fetch_add(1, Ordering::Relaxed) + 1;
            let game = d.rel.split('/').next().unwrap_or("").to_string();
            let name = d.rel.rsplit('/').next().unwrap_or("").trim_end_matches(".glb").to_string();
            match &d.result {
                Ok((m, colors)) => {
                    let it = m.source_asset.as_ref().and_then(|s| items.get(&s.to_lowercase())).cloned().unwrap_or_default();
                    let tg = tags::derive(&d.rel, m, colors, &it);
                    let dims = m.bbox_max - m.bbox_min;
                    let thumb = thumb_name(&d.rel);
                    db::upsert(
                        &batch,
                        &db::Record {
                            rel: &d.rel,
                            game: &game,
                            name: &name,
                            bytes: d.bytes,
                            mtime: d.mtime,
                            verts: m.vertex_count,
                            tris: m.triangle_count,
                            bones: m.bones,
                            clips: &m.clips,
                            rigged: m.rigged,
                            dims: dims.into(),
                            thumb: Some(&thumb),
                            error: None,
                            source: m.source_asset.as_deref(),
                            tags: &tg.tags,
                            text: &tg.text,
                        },
                    )?;
                }
                Err(e) => {
                    errors += 1;
                    eprintln!("ERROR {}: {e}", d.rel);
                    let tg = vec![(format!("game:{game}"), "auto"), ("error".to_string(), "auto")];
                    db::upsert(
                        &batch,
                        &db::Record {
                            rel: &d.rel, game: &game, name: &name, bytes: d.bytes, mtime: 0, verts: 0, tris: 0, bones: 0,
                            clips: &[], rigged: false, dims: [0.0; 3], thumb: None, error: Some(e), source: None, tags: &tg, text: "",
                        },
                    )?;
                }
            }
            if n % 200 == 0 || n == total {
                batch.commit()?;
                batch = conn.transaction()?;
                let el = t0.elapsed().as_secs_f32();
                println!("{n}/{total}  {:.1} files/s  errors {errors}  eta {:.0}s", n as f32 / el, (total - n) as f32 * el / n as f32);
            }
        }
        batch.commit()?;
        Ok(())
    })?;
    Ok(())
}

fn save_thumbs(rgba: &[u8], size: u32, base: &Path) -> Result<()> {
    // Composite on the background colour; JPEG keeps 8k thumbnails small.
    let mut rgb = image::RgbImage::new(size, size);
    for (i, px) in rgba.chunks_exact(4).enumerate() {
        let a = px[3] as u32;
        let mix = |c: u8, b: u8| ((c as u32 * a + b as u32 * (255 - a)) / 255) as u8;
        rgb.put_pixel(i as u32 % size, i as u32 / size, image::Rgb([mix(px[0], BG[0]), mix(px[1], BG[1]), mix(px[2], BG[2])]));
    }
    let save = |img: &image::RgbImage, p: PathBuf| -> Result<()> {
        let f = std::io::BufWriter::new(std::fs::File::create(p)?);
        image::codecs::jpeg::JpegEncoder::new_with_quality(f, 86).encode_image(img)?;
        Ok(())
    };
    save(&rgb, base.with_extension("jpg"))?;
    let small = image::imageops::resize(&rgb, SMALL, SMALL, image::imageops::FilterType::Triangle);
    save(&small, base.with_extension("s.jpg"))?;
    Ok(())
}

#[allow(dead_code)]
pub type Items = HashMap<String, Vec<String>>;
