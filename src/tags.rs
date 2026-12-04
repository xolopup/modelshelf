//! Automatic tags from path, name, structure, materials and the rendered thumbnail.
use crate::model::{Alpha, Model};
use std::collections::BTreeSet;

/// Words that say nothing about the model.
const STOP: &[&str] = &[
    "content", "meshes", "mesh", "models", "model", "sm", "sk", "skm", "mi", "bp", "engine",
    "the", "of", "and", "new", "old", "final", "ue", "geo", "obj", "fbx", "low", "lp", "hp", "copy", "art", "assets",
];

/// Splits `SK_NPC_HopperV2-old` into npc, hopper, v2 ... (lowercase; camelCase and digit boundaries).
pub fn words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in s.split(|c: char| !c.is_alphanumeric()) {
        let chars: Vec<char> = part.chars().collect();
        let mut cur = String::new();
        for i in 0..chars.len() {
            let c = chars[i];
            if i > 0 {
                let p = chars[i - 1];
                let next_lower = chars.get(i + 1).map(|n| n.is_lowercase()).unwrap_or(false);
                let boundary = (p.is_lowercase() && c.is_uppercase())
                    || (p.is_alphabetic() && c.is_ascii_digit() && !is_version(&cur))
                    || (p.is_ascii_digit() && c.is_alphabetic())
                    || (p.is_uppercase() && c.is_uppercase() && next_lower);
                if boundary && !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            cur.push(c);
        }
        if !cur.is_empty() {
            out.push(cur);
        }
    }
    out.into_iter()
        .map(|w| w.to_lowercase())
        .filter(|w| w.len() >= 2 && !w.chars().all(|c| c.is_ascii_digit()) && !STOP.contains(&w.as_str()))
        .collect()
}

fn is_version(cur: &str) -> bool {
    // keeps "v2", "lod0" together
    cur.eq_ignore_ascii_case("v") || cur.eq_ignore_ascii_case("lod")
}

pub fn size_class(max_dim: f32) -> &'static str {
    match max_dim {
        d if d < 0.15 => "tiny",
        d if d < 0.6 => "small",
        d if d < 2.5 => "medium",
        d if d < 10.0 => "large",
        _ => "huge",
    }
}

/// Dominant colors of the visible pixels of a rendered thumbnail.
pub fn colors(rgba: &[u8]) -> Vec<&'static str> {
    const NAMES: [&str; 12] = ["black", "white", "grey", "red", "orange", "yellow", "green", "cyan", "blue", "purple", "pink", "brown"];
    let mut counts = [0u32; 12];
    let mut total = 0u32;
    for px in rgba.chunks_exact(4) {
        if px[3] < 200 {
            continue;
        }
        let (r, g, b) = (px[0] as f32 / 255.0, px[1] as f32 / 255.0, px[2] as f32 / 255.0);
        let mx = r.max(g).max(b);
        let mn = r.min(g).min(b);
        let (v, s) = (mx, if mx > 0.0 { (mx - mn) / mx } else { 0.0 });
        let h = if mx == mn {
            0.0
        } else if mx == r {
            60.0 * (((g - b) / (mx - mn)).rem_euclid(6.0))
        } else if mx == g {
            60.0 * ((b - r) / (mx - mn) + 2.0)
        } else {
            60.0 * ((r - g) / (mx - mn) + 4.0)
        };
        let k = if v < 0.13 {
            0
        } else if s < 0.2 {
            if v > 0.82 { 1 } else { 2 }
        } else {
            match h {
                h if !(15.0..345.0).contains(&h) => if v < 0.5 && s < 0.75 { 11 } else { 3 },
                h if h < 42.0 => if v < 0.6 { 11 } else { 4 },
                h if h < 70.0 => 5,
                h if h < 165.0 => 6,
                h if h < 195.0 => 7,
                h if h < 255.0 => 8,
                h if h < 290.0 => 9,
                _ => 10,
            }
        };
        counts[k] += 1;
        total += 1;
    }
    if total == 0 {
        return vec![];
    }
    let mut v: Vec<(u32, usize)> = counts.iter().enumerate().map(|(i, c)| (*c, i)).collect();
    v.sort_by(|a, b| b.cmp(a));
    v.into_iter().filter(|(c, _)| *c as f32 / total as f32 >= 0.12).take(3).map(|(_, i)| NAMES[i]).collect()
}

pub struct Tagged {
    /// (tag, source)
    pub tags: Vec<(String, &'static str)>,
    /// extra searchable text: material names, clip names, source path
    pub text: String,
}

/// Tags for a file that could not be read.
pub fn derive_error(rel: &str, root_name: &str, formats: &[String]) -> Vec<(String, &'static str)> {
    let mut v = vec![(format!("root:{root_name}"), "auto"), ("error".to_string(), "auto")];
    v.extend(formats.iter().map(|f| (format!("format:{f}"), "auto")));
    if let Some((first, _)) = rel.split_once('/') {
        v.push((format!("folder:{}", first.to_lowercase()), "auto"));
    }
    v
}

/// `rel`: path inside the added folder (forward slashes), `root_name`: that folder's name.
/// `formats`: extensions of all the model's files (chair.fbx + chair.glb -> fbx, glb).
pub fn derive(rel: &str, root_name: &str, m: &Model, colors: &[&str], items: &[String], formats: &[String]) -> Tagged {
    let mut tags: Vec<(String, &'static str)> = Vec::new();
    let mut seen = BTreeSet::new();
    let mut add = |t: String, src: &'static str, tags: &mut Vec<(String, &'static str)>| {
        if seen.insert(t.clone()) {
            tags.push((t, src));
        }
    };
    let parts: Vec<&str> = rel.split(['/', '\\']).collect();
    add(format!("root:{root_name}"), "auto", &mut tags);
    if parts.len() > 1 {
        add(format!("folder:{}", parts[0].to_lowercase()), "auto", &mut tags);
    }
    let file = parts.last().copied().unwrap_or("");
    let name = file.rsplit_once('.').map(|(n, _)| n).unwrap_or(file);
    for f in formats {
        add(format!("format:{f}"), "auto", &mut tags);
    }

    // Folder words (after an Unreal "Content" folder if there is one).
    let start = parts.iter().position(|p| p.eq_ignore_ascii_case("content")).map(|i| i + 1).unwrap_or(0);
    for dir in parts.iter().take(parts.len().saturating_sub(1)).skip(start) {
        for w in words(dir) {
            add(w, "path", &mut tags);
        }
    }
    for w in words(name) {
        add(w, "name", &mut tags);
    }
    if parts.iter().take(2).any(|p| p.eq_ignore_ascii_case("engine")) {
        add("engine".into(), "auto", &mut tags);
    }

    let kind = if !m.clips.is_empty() {
        "animated"
    } else if m.rigged {
        "rigged"
    } else {
        "static"
    };
    add(kind.into(), "auto", &mut tags);
    if m.rigged {
        add("rigged".into(), "auto", &mut tags);
    }
    if m.animation_library_for.is_some() {
        add("animlib".into(), "auto", &mut tags);
    }
    let dims = m.bbox_max - m.bbox_min;
    add(format!("size:{}", size_class(dims.max_element())), "auto", &mut tags);
    if m.vertex_count == 0 {
        add("empty".into(), "auto", &mut tags);
    }

    let used: BTreeSet<usize> = m.prims.iter().filter_map(|p| p.material).collect();
    let mats: Vec<_> = used.iter().filter_map(|i| m.materials.get(*i)).collect();
    if mats.iter().any(|x| x.alpha == Alpha::Blend) {
        add("transparent".into(), "auto", &mut tags);
    }
    if mats.iter().any(|x| matches!(x.alpha, Alpha::Mask(_))) {
        add("cutout".into(), "auto", &mut tags);
    }
    if mats.iter().any(|x| x.emissive_image.is_some() || x.emissive_factor.iter().any(|v| *v > 0.01)) {
        add("emissive".into(), "auto", &mut tags);
    }
    if mats.iter().any(|x| x.double_sided) {
        add("doublesided".into(), "auto", &mut tags);
    }
    if !mats.is_empty() && mats.iter().all(|x| x.base_image.is_none()) {
        add("untextured".into(), "auto", &mut tags);
    }
    for c in colors {
        add(format!("color:{c}"), "color", &mut tags);
    }
    for it in items {
        add(format!("item:{}", it.to_lowercase()), "item", &mut tags);
    }

    let mut text = String::new();
    for x in &mats {
        text.push_str(&x.name);
        text.push(' ');
        if let Some(u) = &x.ue_material {
            text.push_str(u.rsplit('/').next().unwrap_or(""));
            text.push(' ');
        }
    }
    for c in &m.clips {
        text.push_str(c);
        text.push(' ');
        for w in words(c) {
            text.push_str(&w);
            text.push(' ');
        }
    }
    for it in items {
        text.push_str(it);
        text.push(' ');
    }
    if let Some(s) = &m.source_asset {
        text.push_str(s);
    }
    Tagged { tags, text }
}

#[cfg(test)]
mod t {
    use super::*;
    #[test]
    fn split() {
        assert_eq!(words("SK_NPC_Hopper"), vec!["npc", "hopper"]);
        assert_eq!(words("chairOfficeV1"), vec!["chair", "office", "v1"]);
        assert_eq!(words("baseV2Geometry_1"), vec!["base", "v2", "geometry"]);
        assert_eq!(words("SM_Door_LOD0"), vec!["door", "lod0"]);
    }
}
