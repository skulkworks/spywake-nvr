//! Launch the isolated, loopback-only development camera.
use std::{os::unix::process::CommandExt, process::Command};
fn main() {
    let error = Command::new("python3")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/camera.py"))
        .args(std::env::args_os().skip(1))
        .exec();
    eprintln!("cannot start fixture: {}", error.kind());
    std::process::exit(1);
}
