//! Optional game-data names: `<root>/.glbshelf/items.json` = { "<source asset path>": ["Display Name", ...] }.
//! Keys are the glb's `asset.extras.source_asset` (e.g. "AbioticFactor/Content/Models/.../SM_Keypad"), any case.
use std::collections::HashMap;
use std::path::Path;

pub fn load(root: &Path) -> HashMap<String, Vec<String>> {
    let p = crate::index::data_dir(root).join("items.json");
    let Ok(s) = std::fs::read_to_string(&p) else { return HashMap::new() };
    match serde_json::from_str::<HashMap<String, Vec<String>>>(s.trim_start_matches('\u{feff}')) {
        Ok(m) => m.into_iter().map(|(k, v)| (k.to_lowercase(), v)).collect(),
        Err(e) => {
            eprintln!("warning: {} is not valid: {e}", p.display());
            HashMap::new()
        }
    }
}
