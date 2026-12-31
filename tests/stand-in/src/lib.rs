//! Puts the stand-in for yt-dlp where Oxihaul looks for the real one.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use oxihaul_media::{Helper, Helpers};

pub const VERSION: &str = "1.2.3";

/// The program. Cargo builds it together with the tests of the workspace, and
/// puts it in a folder above theirs. How far above depends on Cargo's version.
pub fn program() -> PathBuf {
    let test = env::current_exe().unwrap();
    let name = format!("oxihaul-stand-in{}", env::consts::EXE_SUFFIX);
    test.ancestors()
        .skip(1)
        .map(|folder| folder.join(&name))
        .find(|program| program.is_file())
        .expect("run `cargo build --workspace` first: the stand-in is missing")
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
