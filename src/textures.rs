//! A model's original texture files, listed by whatever exported it.
//! A `assettray-textures.json` in the model's folder or any folder above it holds
//! `{"base": "<texture folder, relative to the json>", "models": {"<model path without extension>": [[file, role, note], ...]}}`.
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Its name, and the one from when the app was called differently.
pub const MANIFESTS: [&str; 2] = ["assettray-textures.json", OLD];
const OLD: &str = "modelshelf-textures.json";

/// Roles in display order: (key in the json, heading, explanation).
pub const ROLES: [(&str, &str, &str); 4] = [
    ("used", "In this model", "The original files of the textures embedded in the model."),
    ("material", "Also in its materials", "The game's material uses these too, but the model file has no place for them (masks, noise, detail maps)."),
    ("swap", "Swaps", "The game can put these on this model: variants, damage states, skins."),
    ("similar", "Similar names", "A guess: files next to this model's textures with a matching name."),
];

#[derive(Clone, Debug, PartialEq)]
pub struct Texture {
    pub path: PathBuf,
    /// index into `ROLES`
    pub role: usize,
    /// where it comes from (material, blueprint, script field)
    pub note: String,
}

type Lists = HashMap<String, Vec<Texture>>;

fn read(file: &Path) -> Lists {
    let dir = file.parent().unwrap_or(file);
    std::fs::read_to_string(file).ok().and_then(|s| parse(&s, dir)).unwrap_or_else(|| {
        eprintln!("warning: {} is not valid", file.display());
        Lists::new()
    })
}

/// Every texture path (lower case) listed for any model, by the manifests found inside a folder (`inside`)
/// and those in the folders above it.
pub fn listed(root: &Path, inside: &[PathBuf]) -> HashSet<String> {
    let above = root.ancestors().skip(1).flat_map(|d| MANIFESTS.map(|m| d.join(m))).filter(|f| f.is_file());
    above
        .chain(inside.iter().cloned())
        .flat_map(|f| read(&f).into_values().flatten())
        // resolves ".." in the listed name
        .map(|t| std::path::absolute(&t.path).unwrap_or(t.path).to_string_lossy().to_lowercase())
        .collect()
}

/// Parsed manifests, read again when the file changes.
#[derive(Default)]
pub struct Manifests(HashMap<PathBuf, (Option<SystemTime>, Lists)>);

impl Manifests {
    /// The textures listed for a model, in role order. Files that are gone are left out.
    pub fn textures(&mut self, model: &Path) -> Vec<Texture> {
        for (dir, name) in model.ancestors().skip(1).flat_map(|d| MANIFESTS.map(|m| (d, m))) {
            let file = dir.join(name);
            let Ok(meta) = std::fs::metadata(&file) else { continue };
            let mtime = meta.modified().ok();
            if self.0.get(&file).is_none_or(|(t, _)| *t != mtime) {
                self.0.insert(file.clone(), (mtime, read(&file)));
            }
            let key = model.strip_prefix(dir).map(|r| key(&r.with_extension("").to_string_lossy())).unwrap_or_default();
            if let Some(v) = self.0[&file].1.get(&key) {
                return v.iter().filter(|t| t.path.is_file()).cloned().collect();
            }
        }
        vec![]
    }
}

fn key(rel: &str) -> String {
    rel.replace('\\', "/").to_lowercase()
}

fn parse(text: &str, dir: &Path) -> Option<Lists> {
    let v: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    let base = dir.join(v["base"].as_str().unwrap_or("."));
    let base = dunce::canonicalize(&base).unwrap_or(base);
    let mut out = Lists::new();
    for (model, list) in v["models"].as_object()? {
        let mut t: Vec<Texture> = list
            .as_array()?
            .iter()
            .filter_map(|r| {
                let role = r[1].as_str().unwrap_or("used");
                Some(Texture {
                    path: base.join(r[0].as_str()?.replace('/', "\\")),
                    role: ROLES.iter().position(|x| x.0 == role)?,
                    note: r[2].as_str().unwrap_or("").to_string(),
                })
            })
            .collect();
        t.sort_by_key(|t| t.role);
        out.insert(key(model), t);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_manifest_above_the_model() {
        MANIFESTS.into_iter().for_each(reads);
    }

    fn reads(name: &str) {
        let root = std::env::temp_dir().join(format!("assettray-textures-{}", std::process::id()));
        std::fs::create_dir_all(root.join("models/props")).unwrap();
        std::fs::create_dir_all(root.join("tex")).unwrap();
        for f in ["a.png", "a_red.png"] {
            std::fs::write(root.join("tex").join(f), b"x").unwrap();
        }
        std::fs::write(
            root.join("models").join(name),
            r#"{"base":"../tex","models":{"props/Chair.v2":[["a_red.png","swap","BP_Chair"],["a.png","used",""],["gone.png","used",""]]}}"#,
        )
        .unwrap();
        let mut m = Manifests::default();
        let t = m.textures(&root.join("models/props/chair.v2.glb"));
        let names: Vec<_> = t.iter().map(|t| (t.path.file_name().unwrap().to_string_lossy().to_string(), ROLES[t.role].0)).collect();
        assert_eq!(names, [("a.png".to_string(), "used"), ("a_red.png".to_string(), "swap")]);
        assert!(m.textures(&root.join("models/props/table.glb")).is_empty());
        // the same list from inside and from above
        let tex = dunce::canonicalize(root.join("tex")).unwrap().join("a_red.png").to_string_lossy().to_lowercase();
        assert!(listed(&root, &[root.join("models").join(name)]).contains(&tex));
        assert!(listed(&root.join("models/props"), &[]).contains(&tex));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
