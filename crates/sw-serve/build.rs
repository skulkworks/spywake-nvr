//! With the `web-ui` feature, embed the web application's build directory as a closed table of files. The directory
//! is `SW_WEB_DIST` (relative to the workspace root, or absolute), by default `web/dist-release` at the workspace root:
//! the shipped build (`pnpm --dir web build:release`), with none of the browser specs' probes. A test build
//! (`test-fixtures`) with no `SW_WEB_DIST` embeds `web-fixture/` instead; the fixture server the specs run sets
//! `SW_WEB_DIST=web/dist`, the test build. Without the feature the table is empty.
#[path = "src/web_list.rs"]
mod web;

use std::{
    env,
    fmt::Write,
    path::{Path, PathBuf},
};

fn main() {
    println!("cargo::rerun-if-env-changed=SW_WEB_DIST");
    // Set when the checked-in test fixture is embedded, so `--version` says so.
    println!("cargo::rustc-check-cfg=cfg(web_fixture)");
    println!("cargo::rerun-if-changed=src/web_list.rs");
    let out =
        PathBuf::from(env::var_os("OUT_DIR").expect("cargo sets OUT_DIR")).join("web_files.rs");
    let mut table = String::from(
        "/// The embedded web application.\npub(crate) static FILES: &[Embedded] = &[\n",
    );
    if env::var_os("CARGO_FEATURE_WEB_UI").is_some() {
        let manifest = PathBuf::from(
            env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"),
        );
        // crates/sw-serve -> the workspace root.
        let workspace = manifest
            .ancestors()
            .nth(2)
            .expect("sw-serve lives two levels below the workspace root")
            .to_path_buf();
        let dir = match env::var_os("SW_WEB_DIST") {
            Some(d) => workspace.join(d),
            None if env::var_os("CARGO_FEATURE_TEST_FIXTURES").is_some() => {
                println!("cargo::rustc-cfg=web_fixture");
                manifest.join("web-fixture")
            }
            None => {
                let dir = workspace.join("web/dist-release");
                if !dir.join("index.html").is_file() {
                    panic!(
                        "web-ui: {} has no build: run `pnpm --dir web build:release` first, or set SW_WEB_DIST",
                        dir.display()
                    );
                }
                dir
            }
        };
        println!("cargo::rerun-if-changed={}", dir.display());
        let files = web::list(&dir).unwrap_or_else(|e| panic!("web-ui: {e}"));
        // The listing refuses links inside the directory; this makes sure no file resolves outside it all the same.
        let root = dir
            .canonicalize()
            .unwrap_or_else(|e| panic!("web-ui: {}: {e}", dir.display()));
        let include = |path: &Path| {
            let path = path
                .canonicalize()
                .unwrap_or_else(|e| panic!("web-ui: {}: {e}", path.display()));
            if !path.starts_with(&root) {
                panic!("web-ui: {} is outside {}", path.display(), root.display());
            }
            println!("cargo::rerun-if-changed={}", path.display());
            if let Some(parent) = path.parent() {
                println!("cargo::rerun-if-changed={}", parent.display());
            }
            let path = path
                .to_str()
                .unwrap_or_else(|| panic!("web-ui: {} is not UTF-8", path.display()));
            format!("include_bytes!({path:?})")
        };
        for f in &files {
            let body = include(f.br.as_ref().unwrap_or(&f.path));
            let packed = f.br.is_some();
            writeln!(
                table,
                "    ({:?}, {:?}, {body}, {packed}),",
                f.route, f.mime
            )
            .expect("writing to a String");
        }
    }
    table.push_str("];\n");
    std::fs::write(&out, table).unwrap_or_else(|e| panic!("web-ui: {}: {e}", out.display()));
}
