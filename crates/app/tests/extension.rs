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

    let quoted = |file: &str, start: &str| -> Vec<String> {
        let code = fs::read_to_string(folder().join(file)).unwrap();
        let texts = code.split(start).skip(1);
        texts
            .filter_map(|rest| Some(rest.split_once('"')?.0.to_owned()))
            .collect()
    };
    let used: BTreeSet<String> = quoted("video.js", "text(\"")
        .into_iter()
        .chain(quoted("formats.js", "text(\""))
        .chain(quoted("popup.js", "text(\""))
        .chain(quoted("popup.html", "data-text=\""))
        .chain(quoted("background.js", "getMessage(\""))
        // How it is, next to the name in the window of the button.
        .chain(["on", "off", "offHere"].map(str::to_owned))
        // The lines of the menu, and what a scan can end with.
        .chain(
            quoted("background.js", "  [\"")
                .into_iter()
                .filter(|name| name.starts_with("scan") || name.starts_with("download")),
        )
        .chain(quoted("background.js", "error.text ?? \""))
        .chain(quoted("background.js", "error.text = \""))
        .chain(["description".to_owned()])
        .collect();
    assert_eq!(used, names(&english));
}

/// Mozilla counts what goes to a program on the same computer as well: links and
/// pages, what someone downloads, and cookies with the rest of a page.
#[test]
fn it_says_what_it_passes_on() {
    let gecko = &json("manifest.json")["browser_specific_settings"]["gecko"];
    assert_eq!(
        gecko["data_collection_permissions"],
        serde_json::json!({
            "required": ["browsingActivity", "websiteActivity", "websiteContent"]
        })
    );
}

#[test]
fn the_package_has_every_file() {
    let script = folder().join("../packaging/windows/build.ps1");
    let script = fs::read_to_string(script).unwrap();
    for entry in fs::read_dir(folder()).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        assert!(
            script.contains(&format!("\"{name}\"")),
            "{name} isn't packed"
        );
    }
    let manifest = json("manifest.json").to_string();
    for name in [
        "background.js",
        "formats.js",
        "icon.svg",
        "links.js",
        "popup.html",
        "streams.js",
        "video.js",
    ] {
        assert!(manifest.contains(name), "{name} isn't used");
    }
    let popup = fs::read_to_string(folder().join("popup.html")).unwrap();
    assert!(popup.contains("\"formats.js\"") && popup.contains("\"popup.js\""));
    // This one only runs when someone asks for it.
    let background = fs::read_to_string(folder().join("background.js")).unwrap();
    assert!(background.contains("\"scan.js\"") && !manifest.contains("scan.js"));
}
