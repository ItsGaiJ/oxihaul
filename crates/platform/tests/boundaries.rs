//! Fails when system-specific code or libraries appear outside this crate.

use std::fs;
use std::path::{Path, PathBuf};

const CODE: &[&str] = &[
    "target_os",
    "target_family",
    "target_vendor",
    "cfg(windows",
    "cfg(unix",
    "cfg(not(windows",
    "cfg(not(unix",
    "cfg!(windows",
    "cfg!(unix",
    "cfg!(not(windows",
    "cfg!(not(unix",
    "cfg_attr(windows",
    "cfg_attr(unix",
    "os::windows",
    "os::unix",
    "consts::OS",
    "consts::FAMILY",
    "windows_sys",
    "libc::",
];

const LIBRARIES: &[&str] = &[
    "interprocess",
    "directories",
    "auto-launch",
    "notify-rust",
    "rfd",
    "global-hotkey",
    "arboard",
    "windows-registry",
    "windows-sys",
    "widestring",
    "windows",
    "libc",
];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .to_path_buf()
}

fn files(folder: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if path != root().join("crates").join("platform") {
                files(&path, found);
            }
        } else {
            found.push(path);
        }
    }
}

fn outside_platform() -> Vec<PathBuf> {
    let mut found = Vec::new();
    files(&root().join("crates"), &mut found);
    files(&root().join("tests"), &mut found);
    found
}

/// Build scripts and the line that hides the Windows console are allowed.
fn breaks_rule(line: &str) -> bool {
    let line: String = line.split_whitespace().collect();
    !line.contains("windows_subsystem") && CODE.iter().any(|word| line.contains(word))
}

#[test]
fn system_code_stays_in_platform() {
    let mut problems = Vec::new();
    let mut checked = 0;
    for path in outside_platform() {
        if path.extension().is_none_or(|e| e != "rs") || path.ends_with("build.rs") {
            continue;
        }
        checked += 1;
        for (number, line) in fs::read_to_string(&path).unwrap().lines().enumerate() {
            if breaks_rule(line) {
                problems.push(format!("{}:{}: {line}", path.display(), number + 1));
            }
        }
    }
    assert!(checked > 5, "the check found almost no code");
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn system_libraries_stay_in_platform() {
    let mut problems = Vec::new();
    for path in outside_platform() {
        if !path.ends_with("Cargo.toml") {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        for line in text.lines() {
            let name = line.split(['.', '=', ' ']).next().unwrap_or_default();
            if LIBRARIES.contains(&name) || line.starts_with("[target.") {
                problems.push(format!("{}: {line}", path.display()));
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn engine_knows_nothing_about_the_interface() {
    let path = root().join("crates").join("engine").join("Cargo.toml");
    assert!(!fs::read_to_string(path).unwrap().contains("slint"));
}

#[test]
fn the_check_notices_system_code() {
    assert!(breaks_rule("#[cfg(windows)]"));
    assert!(breaks_rule("    #[cfg( not( windows ) )]"));
    assert!(breaks_rule("#[cfg(all(test, target_os = \"macos\"))]"));
    assert!(!breaks_rule(
        "#![cfg_attr(windows, windows_subsystem = \"windows\")]"
    ));
    assert!(!breaks_rule("fn windows_on_demand() {}"));
}
