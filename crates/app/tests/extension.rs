//! Checks the files of the Firefox extension that no other test reads.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

fn folder() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extension")
}

fn json(path: &str) -> Value {
    serde_json::from_str(&fs::read_to_string(folder().join(path)).unwrap()).unwrap()
}

#[test]
fn every_text_is_translated() {
    let english = json("_locales/en/messages.json");
    let french = json("_locales/fr/messages.json");
    let names = |texts: &Value| -> BTreeSet<String> {
        texts.as_object().unwrap().keys().cloned().collect()
    };
    assert_eq!(names(&english), names(&french));
    for (name, text) in english.as_object().unwrap() {
        assert_eq!(text["placeholders"], french[name]["placeholders"], "{name}");
        for used in text["placeholders"].as_object().into_iter().flatten() {
            let mark = format!("${}$", used.0.to_uppercase());
            for text in [text, &french[name]] {
                assert!(text["message"].as_str().unwrap().contains(&mark), "{name}");
            }
        }
    }

    let code = fs::read_to_string(folder().join("video.js")).unwrap();
    let used: BTreeSet<String> = code
        .split("text(\"")
        .skip(1)
        .filter_map(|rest| Some(rest.split_once('"')?.0.to_owned()))
        .chain(["description".to_owned()])
        .collect();
    assert_eq!(used, names(&english));
}

#[test]
fn the_package_has_every_file() {
    let script = folder().join("../packaging/windows/build.ps1");
    let script = fs::read_to_string(script).unwrap();
    for entry in fs::read_dir(folder()).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        assert!(
            name == "README.md" || script.contains(&format!("\"{name}\"")),
            "{name} isn't packed"
        );
    }
    let manifest = json("manifest.json").to_string();
    for name in ["background.js", "links.js", "video.js"] {
        assert!(manifest.contains(name), "{name} isn't used");
    }
}
