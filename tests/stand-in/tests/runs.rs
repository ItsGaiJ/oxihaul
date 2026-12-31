//! Also makes Cargo build the program for the tests of other crates.

use std::process::Command;

#[test]
fn complains_like_the_real_one() {
    let program = env!("CARGO_BIN_EXE_oxihaul-stand-in");
    let output = Command::new(program).arg("http://a/").output().unwrap();
    assert!(!output.status.success());
    assert!(output.stderr.starts_with(b"ERROR: "));
}
