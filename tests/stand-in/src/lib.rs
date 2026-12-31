//! Puts the stand-in for yt-dlp where Oxihaul looks for the real one.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use oxihaul_media::{Helper, Helpers};

pub const VERSION: &str = "1.2.3";

/// The program. Cargo builds it together with the tests of the workspace.
pub fn program() -> PathBuf {
    let test = env::current_exe().unwrap();
    let name = format!("oxihaul-stand-in{}", env::consts::EXE_SUFFIX);
    let program = test.ancestors().nth(2).unwrap().join(name);
    assert!(
        program.is_file(),
        "run `cargo build --workspace` first: {} is missing",
        program.display()
    );
    program
}

/// Takes the place of these helper programs.
pub fn install(data_dir: &Path, helpers: &[Helper]) {
    for helper in helpers {
        let unpacked = data_dir.join("helpers").join("stand-in");
        fs::create_dir_all(&unpacked).unwrap();
        fs::copy(program(), unpacked.join(helper.program())).unwrap();
        Helpers::new(data_dir)
            .put(*helper, &unpacked, VERSION, "standin0")
            .unwrap();
    }
}
