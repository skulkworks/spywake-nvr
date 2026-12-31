//! The month store for the first retention pass on the server's writer.
//!
//! The measurement runs on `sw-analysis`'s own writer, its queue and its bounds, so it lives there, as the ignored test
//! `outputs::retention_bench::the_first_pass_on_a_month`: this crate cannot depend on `sw-analysis` without changing the
//! lock file. This case builds the store it runs on (the month store, 10 cameras by 30 days at the usual rates,
//! with packs) and describes it in `bench.json` beside the store: the cameras, the time the pass runs at (the end of the
//! last day) and every camera's floor (the start of the last day, so the pass removes everything older). Run the two
//! one after the other:
//!
//! ```text
//! SW_RETENTION_BENCH_DIR=<dir> cargo test -p analysis-bench --release -- --ignored --nocapture the_month_store_for_the_writer
//! SW_RETENTION_BENCH_STORE=<dir>/store-30 cargo test -p sw-analysis --release -- --ignored --nocapture the_first_pass_on_a_month
//! ```

use anyhow::{Context, Result};
use serde_json::json;
use std::path::{Path, PathBuf};
use sw_geom::Us;

use super::store::{CAMERAS, START_US, build, camera, store_dir};

const DAY: Us = 86_400 * 1_000_000;

/// Builds the store of `days` days in `scratch` and writes its `bench.json`; returns the store's directory.
pub fn store_for_the_writer(scratch: &Path, days: u32) -> Result<PathBuf> {
    build(scratch, days, true)?;
    let dir = store_dir(scratch, days);
    let now_us = START_US + i64::from(days) * DAY;
    let described = json!({
        "days": days,
        "cameras": (0..CAMERAS).map(camera).collect::<Vec<_>>(),
        "now_us": now_us,
        "floor_us": now_us - DAY,
    });
    std::fs::write(
        dir.join("bench.json"),
        serde_json::to_vec_pretty(&described)?,
    )
    .context("cannot write bench.json")?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The description names the store's cameras and puts the floor a day before the pass.
    #[test]
    fn the_store_for_the_writer_is_described_beside_it() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = store_for_the_writer(scratch.path(), 2).unwrap();
        assert!(dir.join("analysis.sqlite").exists());
        let d: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("bench.json")).unwrap()).unwrap();
        assert_eq!(d["cameras"].as_array().unwrap().len(), CAMERAS);
        assert_eq!(d["cameras"][0], camera(0));
        assert_eq!(d["now_us"].as_i64().unwrap(), START_US + 2 * DAY);
        assert_eq!(d["floor_us"].as_i64().unwrap(), START_US + DAY);
    }

    /// Builds the month store for `sw-analysis`'s measurement in `SW_RETENTION_BENCH_DIR` (see the module's text).
    #[test]
    #[ignore]
    fn the_month_store_for_the_writer() {
        let scratch = PathBuf::from(
            std::env::var_os("SW_RETENTION_BENCH_DIR").expect("SW_RETENTION_BENCH_DIR"),
        );
        let t = std::time::Instant::now();
        let dir = store_for_the_writer(&scratch, 30).unwrap();
        eprintln!(
            "built {} in {:.1} s",
            dir.display(),
            t.elapsed().as_secs_f64()
        );
    }
}
