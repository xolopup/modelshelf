//! Builds a GIF from an animated sprite, for apps that take pictures. A GIF has at most 256 colours a frame, times in
//! hundredths of a second, and pixels are either there or not.
use crate::anim::{self, Anim};
use crate::player::{Step, shrunk, steps};
use crate::resonite::{Sprite, merge};
use crate::sprites;
use anyhow::{Result, bail};
use gif::{DisposalMethod, Encoder, Frame, Repeat};
use image::RgbaImage;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

/// Shorter times (in hundredths of a second) are slowed down by browsers and most viewers.
const SHORTEST: u32 = 2;
/// Most pixels of all frames together; bigger animations are shrunk.
const PIXELS: u64 = 256 << 20;

pub struct Built {
    /// the finished file, if there is no need for another: a still, or a GIF that plays the same
    pub original: Option<PathBuf>,
    pub bytes: Vec<u8>,
    /// for the user: what is not as in the sprite
    pub note: Option<String>,
}

/// Each step's frame and its time in hundredths of a second. Frames too short for a GIF are left out; the errors of
/// rounding don't add up.
fn times(steps: &[Step]) -> Vec<(usize, u16)> {
    let mut out: Vec<(usize, u16)> = Vec::new();
    let (mut end, mut shown) = (0.0, 0u32);
    for s in steps {
        end += s.time() / 10.0;
        let time = (end.round() as u32).saturating_sub(shown);
        if time >= SHORTEST {
            out.push((s.frame, time.min(u16::MAX as u32) as u16));
            shown += time;
        }
    }
    // everything was too short
    if let (true, Some(s)) = (out.is_empty(), steps.first()) {
        out.push((s.frame, SHORTEST as u16));
    }
    out
}

/// Whether a pixel is drawn. Of half see-through ones only a part is, in a fine pattern, so that fog and light stay.
fn there(x: u32, y: u32, alpha: u8) -> bool {
    const ORDER: [[u32; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
    alpha as u32 * 32 > (ORDER[y as usize % 4][x as usize % 4] * 2 + 1) * 255
}

/// The picture with a palette of its own. The last colour stands for nothing there.
fn indexed(im: &RgbaImage) -> Frame<'static> {
    let seen = || im.enumerate_pixels().filter(|(x, y, p)| there(*x, *y, p[3])).map(|(_, _, p)| p);
    let rgb = |p: &image::Rgba<u8>| [p[0], p[1], p[2]];
    let mut colors: HashMap<[u8; 3], u8> = HashMap::new();
    let mut palette = Vec::new();
    for p in seen() {
        if colors.contains_key(&rgb(p)) {
            continue;
        }
        if colors.len() == 255 {
            // too many: the nearest of 255
            let all: Vec<u8> = seen().flat_map(|p| [p[0], p[1], p[2], 255]).collect();
            // small pictures need every pixel, big ones a part of them
            let q = color_quant::NeuQuant::new((all.len() / 4 / 30_000).clamp(1, 10) as i32, 255, &all);
            palette = q.color_map_rgb();
            colors.clear();
            for p in seen() {
                colors.entry(rgb(p)).or_insert_with(|| q.index_of(&[p[0], p[1], p[2], 255]) as u8);
            }
            break;
        }
        colors.insert(rgb(p), colors.len() as u8);
        palette.extend(rgb(p));
    }
    let none = (palette.len() / 3) as u8;
    palette.extend([0; 3]);
    let buffer: Vec<u8> = im.enumerate_pixels().map(|(x, y, p)| if there(x, y, p[3]) { colors[&rgb(p)] } else { none }).collect();
    Frame {
        width: im.width() as u16,
        height: im.height() as u16,
        buffer: buffer.into(),
        palette: Some(palette),
        transparent: Some(none),
        dispose: DisposalMethod::Background,
        ..Default::default()
    }
}

/// The file itself is what a GIF of it would be.
fn finished(s: &Sprite, a: &Anim) -> Result<bool> {
    if a.source != anim::Source::Gif || s.clip.is_some() {
        return Ok(false);
    }
    // unless its speed was corrected
    let own = anim::embedded(&std::fs::read(&s.files[0])?, a.source, |_| {})?;
    Ok(own.clips == a.clips)
}

/// Builds the GIF of a sprite. Slow, for worker threads. None if `cancel` was set.
pub fn build(s: &Sprite, cancel: &AtomicBool) -> Result<Option<Built>> {
    let Some(first) = s.files.first() else { bail!("no files") };
    let original = || Ok(Some(Built { original: Some(first.clone()), bytes: vec![], note: None }));
    let Some(a) = s.anim.as_ref().filter(|a| a.len() > 1 && !a.clips.is_empty()) else { return original() };
    if finished(s, a)? {
        return original();
    }
    let all = merge(steps(a, s.clip, a.len()));
    let play = times(&all);
    let mut notes = Vec::new();
    if play.len() < all.len() {
        notes.push(format!("{} of {} frames left out, a GIF can't show them so shortly", all.len() - play.len(), all.len()));
    }
    let mut wanted: Vec<usize> = play.iter().map(|p| p.0).collect();
    wanted.sort_unstable();
    wanted.dedup();
    let Some(last) = wanted.last().copied() else { bail!("it has no frames") };
    let full = (a.size.0.max(1), a.size.1.max(1));
    let side = full.0.max(full.1).min(u16::MAX as u32);
    let part = PIXELS as f64 / (full.0 as f64 * full.1 as f64 * wanted.len() as f64);
    let size = shrunk(full, if part < 1.0 { ((side as f64 * part.sqrt()) as u32).max(1) } else { side });
    if size != full {
        notes.push(format!("shrunk from {} x {} to {} x {} pixels", full.0, full.1, size.0, size.1));
    }
    let go = || !cancel.load(Ordering::Relaxed);
    let mut soft = false;
    let mut frames: HashMap<usize, Frame> = HashMap::new();
    let lost = anim::each(&s.files, a, |i| go() && wanted.binary_search(&i).is_ok(), |i, im| {
        let im = sprites::shrink(im, size.0.max(size.1));
        soft |= im.pixels().any(|p| (1..255).contains(&p[3]));
        frames.insert(i, indexed(&im));
        i < last && go()
    })?;
    if !go() {
        return Ok(None);
    }
    let lost = lost + wanted.len() - frames.len();
    if lost >= wanted.len() {
        bail!("its frames can't be read");
    }
    if lost > 0 {
        notes.push(format!("{lost} frames could not be read"));
    }
    if soft {
        notes.push("half see-through pixels are a pattern of dots, a GIF has none".into());
    }
    let mut bytes = Vec::new();
    let mut e = Encoder::new(&mut bytes, size.0 as u16, size.1 as u16, &[])?;
    e.set_repeat(Repeat::Infinite)?;
    for (i, time) in play {
        if let Some(f) = frames.get_mut(&i) {
            f.delay = time;
            e.write_frame(f)?;
        }
    }
    drop(e);
    Ok(Some(Built { original: None, bytes, note: (!notes.is_empty()).then(|| notes.join("; ")) }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anim::{Clip, Frames, Source};
    use image::Rgba;

    fn step(frame: usize, ms: f64) -> Step {
        Step { frame, ms, hold: 0.0 }
    }

    #[test]
    fn times_keep_their_sum() {
        // 60 a second: 1.67 hundredths each, every other one is shown a little longer
        let all: Vec<Step> = (0..60).map(|i| step(i, 1000.0 / 60.0)).collect();
        let t = times(&all);
        assert!(t.iter().all(|x| x.1 >= 2));
        assert!((98..=100).contains(&t.iter().map(|x| x.1).sum::<u16>()));
        assert_eq!(times(&[step(0, 83.333), step(1, 83.333), step(2, 83.333)]), [(0, 8), (1, 9), (2, 8)]);
        assert_eq!(times(&[step(3, 1.0)]), [(3, 2)]);
    }

    #[test]
    fn faint_pixels_are_dots() {
        let part = |a| (0..16).filter(|i| there(i % 4, i / 4, a)).count();
        assert_eq!([0, 1, 40, 128, 254, 255].map(part), [0, 0, 3, 8, 16, 16]);
    }

    #[test]
    fn plays_the_same() {
        let dir = std::env::temp_dir().join(format!("modelshelf-gifs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.png");
        // three frames of 32 x 32: few colours, more than a GIF has, nothing but faint pixels
        let sheet = RgbaImage::from_fn(96, 32, |x, y| match x / 32 {
            0 if x < 16 => Rgba([200, 0, 0, 255]),
            0 => Rgba([0, 0, 0, 0]),
            1 if y < 4 => Rgba([0, 0, 0, 0]),
            1 => Rgba([(x - 32) as u8 * 8, y as u8 * 8, 0, 255]),
            _ => Rgba([255, 255, 255, 40]),
        });
        sheet.save(&file).unwrap();
        let mut a = Anim::grid(Source::Json, (96, 32), (3, 1, 3), 100.0, true);
        a.clips = vec![Clip { name: "x".into(), frames: vec![1, 0, 1, 2], ms: vec![50.0, 100.0, 200.0, 70.0], loops: true }];
        let s = Sprite { name: "a".into(), files: vec![file.clone()], anim: Some(a), clip: None };
        let b = build(&s, &AtomicBool::new(false)).unwrap().unwrap();
        assert!(b.original.is_none() && b.note.unwrap().contains("half see-through"));
        let mut seen = Vec::new();
        let back = anim::embedded(&b.bytes, Source::Gif, |im| seen.push(im)).unwrap();
        assert_eq!((back.size, back.frames), ((32, 32), Frames::Embedded(4)));
        assert_eq!((&back.clips[0].ms[..], back.clips[0].loops), (&[50.0, 100.0, 200.0, 70.0][..], true));
        let mut off = [0; 3];
        for (im, f) in seen.iter().zip([1, 0, 1, 2]) {
            for (x, y, p) in im.enumerate_pixels() {
                let q = sheet.get_pixel(f * 32 + x, y);
                assert_eq!(p[3] == 255, there(x, y, q[3]), "frame {f} at {x} {y}");
                if p[3] > 0 {
                    off[f as usize] += (0..3).map(|c| p[c].abs_diff(q[c]) as u32).sum::<u32>();
                }
            }
        }
        // on average, over both times it shows
        let mean = off[1] as f64 / (2 * 32 * 28 * 3) as f64;
        assert!(off[0] == 0 && mean < 6.0, "{off:?} {mean}");

        // that GIF is its own file, until its speed is corrected
        let gif = dir.join("b.gif");
        std::fs::write(&gif, &b.bytes).unwrap();
        let mut s = Sprite { name: "b".into(), files: vec![gif.clone()], anim: Some(anim::embedded(&b.bytes, Source::Gif, |_| {}).unwrap()), clip: None };
        let made = |s: &Sprite| build(s, &AtomicBool::new(false)).unwrap().unwrap().original;
        assert_eq!(made(&s), Some(gif));
        s.anim.as_mut().unwrap().clips[0].ms.fill(40.0);
        assert_eq!(made(&s), None);
        assert_eq!(made(&Sprite { anim: None, files: vec![file.clone()], ..s.clone() }), Some(file));
        assert!(build(&s, &AtomicBool::new(true)).unwrap().is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
