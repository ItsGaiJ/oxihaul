//! Lets Firefox find the program that passes its messages to this app.

use std::path::{Path, PathBuf};

use oxihaul_protocol::{BRIDGE, EXTENSION};

use crate::Result;

/// Where people get the extension.
pub const EXTENSION_PAGE: &str = "https://addons.mozilla.org/firefox/addon/oxihaul/";

/// Registers the bridge next to this program, or repairs that.
pub fn register(data_dir: &Path) -> Result<()> {
    let bridge = oxihaul_platform::sibling("oxihaul-bridge")?;
    if !bridge.exists() {
        return Err("the bridge isn't next to the app".into());
    }
    oxihaul_platform::register_bridge(BRIDGE, &manifest(&bridge)?, data_dir)?;
    Ok(())
}

/// What Firefox wants to know about the bridge.
fn manifest(bridge: &Path) -> Result<String> {
    let path: PathBuf = std::path::absolute(bridge)?;
    let manifest = serde_json::json!({
        "name": BRIDGE,
        "description": "Passes downloads to Oxihaul",
        "path": path.to_str().ok_or("the app's folder has an unusual name")?,
        "type": "stdio",
        "allowed_extensions": [EXTENSION],
    });
    Ok(serde_json::to_string_pretty(&manifest)?)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::Value;

    use super::*;

    #[test]
    fn the_manifest_names_the_bridge() {
        let text = manifest(Path::new("é \"x\"")).unwrap();
        let manifest: Value = serde_json::from_str(&text).unwrap();
        let path = Path::new(manifest["path"].as_str().unwrap());
        assert!(path.is_absolute() && path.ends_with("é \"x\""));
        assert_eq!(manifest["allowed_extensions"][0], EXTENSION);
    }

    #[test]
    fn the_readme_leads_to_the_same_page() {
        let readme = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../README.md");
        assert!(fs::read_to_string(readme).unwrap().contains(EXTENSION_PAGE));
    }

    #[test]
    fn the_extension_uses_the_same_names() {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extension");
        let read = |name| fs::read_to_string(folder.join(name)).unwrap();
        let manifest: Value = serde_json::from_str(&read("manifest.json")).unwrap();
        let id = &manifest["browser_specific_settings"]["gecko"]["id"];
        assert_eq!(id, EXTENSION);
        let script = read("background.js");
        assert!(script.contains(&format!("const BRIDGE = \"{BRIDGE}\";")));
        let version = oxihaul_protocol::VERSION;
        assert!(script.contains(&format!("const VERSION = {version};")));
    }
}
