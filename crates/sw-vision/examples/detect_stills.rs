//! Runs this machine's own detector over a file of still pictures and writes what it found, to compare a Linux server's
//! detections with a Mac's and to score a package (tools/models/onnx/README.md).
//!
//!   detect_stills PACKAGE STILLS OUT.jsonl
//!
//! STILLS holds, for each picture, its width and height as little-endian u32 and then its NV12 planes
//! (tools/models/onnx/stills.py makes it). Each line of OUT is one detection: picture, label, confidence, left, top, right,
//! bottom. One line of JSON on standard output says what it ran on and how long the looks took.

use std::error::Error;
use std::io::{BufWriter, Read as _, Write as _};
use std::path::Path;
use std::time::Instant;
use sw_vision::{Detector, Picture};

#[cfg(target_os = "macos")]
fn load(package: &Path) -> Result<Box<dyn Detector>, Box<dyn Error>> {
    Ok(Box::new(sw_vision::CoreMlDetector::load(package, "gpu")?))
}

#[cfg(target_os = "linux")]
fn load(package: &Path) -> Result<Box<dyn Detector>, Box<dyn Error>> {
    let trial = |package: &Path, precision: sw_vision::linux::Precision| {
        let mut command = std::process::Command::new("/proc/self/exe");
        command.arg("--detector-trial").arg(package);
        command.arg(precision.name());
        command
    };
    Ok(Box::new(sw_vision::OnnxDetector::load(
        package, "gpu", &trial,
    )?))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn load(_: &Path) -> Result<Box<dyn Detector>, Box<dyn Error>> {
    Err("there is no detector for this kind of machine".into())
}

fn main() -> Result<(), Box<dyn Error>> {
    // SAFETY: nothing has been started yet, so this is the only thread.
    #[cfg(target_os = "linux")]
    unsafe {
        sw_vision::linux::silence_onnx_runtime()
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(target_os = "linux")]
    if let [trial, package, precision] = args.as_slice()
        && trial == "--detector-trial"
    {
        let precision = sw_vision::linux::Precision::parse(precision).ok_or("fp16 or fp32")?;
        sw_vision::linux::run_trial(Path::new(package), precision);
        return Ok(());
    }
    let [package, stills, out] = args.as_slice() else {
        return Err("detect_stills PACKAGE STILLS OUT.jsonl".into());
    };
    let started = Instant::now();
    let mut detector = load(Path::new(package))?;
    let load_ms = started.elapsed().as_secs_f64() * 1000.0;
    let mut stills = std::io::BufReader::new(std::fs::File::open(stills)?);
    let mut out = BufWriter::new(std::fs::File::create(out)?);
    let mut looks = vec![];
    let mut head = [0u8; 8];
    while stills.read_exact(&mut head).is_ok() {
        let side =
            |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
        let (width, height) = (u16::try_from(side(0))?, u16::try_from(side(4))?);
        let mut y = vec![0; usize::from(width) * usize::from(height)];
        let mut uv = vec![0; y.len() / 2];
        stills.read_exact(&mut y)?;
        stills.read_exact(&mut uv)?;
        let aspect = f32::from(width) / f32::from(height);
        let picture = Picture::from_nv12(0, 0, width, height, aspect, y, uv)?;
        let look = Instant::now();
        let found = detector.detect(&picture)?;
        looks.push(look.elapsed().as_secs_f64() * 1000.0);
        for d in found {
            let r = d.rect;
            let line = (
                looks.len() - 1,
                d.label,
                d.confidence,
                [r.x, r.y, r.x + r.w, r.y + r.h],
            );
            writeln!(out, "{}", serde_json::to_string(&line)?)?;
        }
    }
    out.flush()?;
    looks.sort_by(f64::total_cmp);
    let at = |share: f64| looks.get((looks.len() as f64 * share) as usize).copied();
    let place = detector.place();
    println!(
        "{}",
        serde_json::json!({
            "model": detector.model().id(),
            "package_sha256": detector.model().package_sha256,
            "card": place.map(|p| p.card),
            "runs_on": place.map(|p| p.name.clone()),
            "reason": place.and_then(|p| p.reason.clone()),
            "pictures": looks.len(),
            "load_ms": load_ms,
            "median_ms": at(0.5),
            "p95_ms": at(0.95),
        })
    );
    Ok(())
}
