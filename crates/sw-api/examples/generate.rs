//! Regenerate with cargo run -p sw-api --features schema --example generate.
//! Pass --check to compare without modifying files.
#[path = "generate/routes.rs"]
mod routes;
#[path = "generate/typescript.rs"]
mod typescript;

use std::{error::Error, fs, path::Path};

fn main() -> Result<(), Box<dyn Error>> {
    let openapi = routes::document();
    let types = typescript::declarations(&openapi["components"]["schemas"])?;
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("generated");
    let check = std::env::args().skip(1).any(|arg| arg == "--check");
    for (file, value) in [
        (
            "openapi.json",
            serde_json::to_string_pretty(&openapi)? + "\n",
        ),
        ("api.ts", types),
    ] {
        let path = directory.join(file);
        if check {
            if fs::read_to_string(&path)? != value {
                return Err(format!("stale generated file: {}", path.display()).into());
            }
        } else {
            fs::write(path, value)?;
        }
    }
    Ok(())
}
