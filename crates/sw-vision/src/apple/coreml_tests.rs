//! Ignored tests of the Core ML detector on the model packages, the public COCO images and the prototype's models.
//!
//! Environment (each test prints why it skips when one it needs is not set):
//! - `SW_TEST_MODELS`: the `models/` directory that tools/models makes, holding `<name>/2026.12.1/`.
//! - `SW_TEST_IMAGES`: the public images, `fixtures/public/val2017/`.
//! - `SW_TEST_REFERENCE`: the directory holding the prototype's `rf-small-plain.mlmodelc`, `rf-small.mlmodelc` and
//!   `dfine-small.mlmodelc` (only those three are opened).
//! - `SW_TEST_PYTHON`: the Python of the model tools' environment (`tools/models/.venv/bin/python`), for `compare.py`.
//! - `SW_TEST_COUNT`: images for the agreement tests, default 100.
//! - `SW_TEST_OUT`: a directory to keep the detections and inputs in; a temporary one is used and removed otherwise.
//!
//! Run them with the network denied, for example
//! `sandbox-exec -p '(version 1)(allow default)(deny network*)' cargo test --offline -p sw-vision -- --ignored`.

use super::detector_tests::odd_picture;
use super::encode::{Spec, encode};
use super::*;
use crate::{Detector, RawDetection};
use cidre::{cf, cg, cv};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};
use sw_media::Codec;

const VERSION: &str = "2026.12.1";

fn var(name: &str) -> Option<PathBuf> {
    match std::env::var_os(name) {
        Some(v) => Some(PathBuf::from(v)),
        None => {
            println!("skipped: {name} is not set");
            None
        }
    }
}

fn package(name: &str) -> Option<PathBuf> {
    Some(var("SW_TEST_MODELS")?.join(name).join(VERSION))
}

/// The first `count` JPEGs of the image directory, by name.
fn image_paths(count: usize) -> Option<Vec<PathBuf>> {
    let dir = var("SW_TEST_IMAGES")?;
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "jpg"))
        .collect();
    paths.sort();
    assert!(
        paths.len() >= count,
        "only {} images in {}",
        paths.len(),
        dir.display()
    );
    paths.truncate(count);
    Some(paths)
}

/// Decodes a JPEG with ImageIO into RGBX rows, in its own RGB colour space (sRGB for a grey image).
fn read_jpeg(path: &Path) -> (usize, usize, Vec<u8>) {
    let url = cf::Url::with_file_path(path).unwrap();
    let source = cg::ImageSrc::with_url(&url, None).unwrap();
    let image = source.image_at(0, None).unwrap();
    let (w, h) = (image.width(), image.height());
    let space = match image.color_space() {
        Some(s) if s.model() == cg::ColorSpaceModel::Rgb => s.retained(),
        _ => cg::ColorSpace::with_name(cg::color_space::names::srgb()).unwrap(),
    };
    let mut rgbx = vec![0u8; w * h * 4];
    let mut ctx = cg::Context::new_bitmap(
        rgbx.as_mut_ptr().cast(),
        w,
        h,
        8,
        w * 4,
        &space,
        cg::BitmapInfo::with_alpha(cg::ImageAlphaInfo::NoneSkipLast),
    )
    .unwrap();
    ctx.draw_image(cg::Rect::new(0.0, 0.0, w as f64, h as f64), &image);
    drop(ctx);
    (w, h, rgbx)
}

/// A JPEG as an NV12 picture: cropped to even sides, BT.601 video range, chroma from each 2×2 block's mean.
fn jpeg_picture(path: &Path) -> Picture {
    let (w0, h0, rgbx) = read_jpeg(path);
    let (w, h) = (w0 & !1, h0 & !1);
    let px = |x: usize, y: usize| {
        let at = (y * w0 + x) * 4;
        [
            f64::from(rgbx[at]),
            f64::from(rgbx[at + 1]),
            f64::from(rgbx[at + 2]),
        ]
    };
    let byte = |v: f64| v.round().clamp(0.0, 255.0) as u8;
    let mut y_plane = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let [r, g, b] = px(x, y);
            y_plane.push(byte(16.0 + (65.481 * r + 128.553 * g + 24.966 * b) / 255.0));
        }
    }
    let mut uv = Vec::with_capacity(w * h / 2);
    for y in (0..h).step_by(2) {
        for x in (0..w).step_by(2) {
            let mut sum = [0.0; 3];
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                for (s, v) in sum.iter_mut().zip(px(x + dx, y + dy)) {
                    *s += v / 4.0;
                }
            }
            let [r, g, b] = sum;
            uv.push(byte(128.0 + (-37.797 * r - 74.203 * g + 112.0 * b) / 255.0));
            uv.push(byte(128.0 + (112.0 * r - 93.786 * g - 18.214 * b) / 255.0));
        }
    }
    let aspect = w as f32 / h as f32;
    Picture::from_nv12(0, 0, w as u16, h as u16, aspect, y_plane, uv).unwrap()
}

/// Corners and fields of one detection, for the JSON `compare.py` reads.
fn row(d: &RawDetection) -> serde_json::Value {
    let r = d.rect;
    serde_json::json!([r.x, r.y, r.x + r.w, r.y + r.h, d.confidence, d.label])
}

/// Runs `compare.py --detections` and returns its summary and whether it passed.
fn compare(
    pkg: &Path,
    reference: &Path,
    detections: &Path,
    compute: &str,
    input: &str,
) -> (serde_json::Value, bool) {
    let python = var("SW_TEST_PYTHON").unwrap();
    let images = var("SW_TEST_IMAGES").unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/models/compare.py");
    let out = Command::new(python)
        .arg("-I")
        .arg(script)
        .arg(pkg)
        .arg(reference)
        .arg("--detections")
        .arg(detections)
        .args(["--compute", compute, "--reference-input", input, "--images"])
        .arg(images)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let summary = serde_json::from_str(&text).unwrap_or_else(|_| {
        panic!(
            "compare.py: {text} {}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    (summary, out.status.success())
}

/// The agreement check for one package: detect on the images, write the detections and inputs, and let `compare.py`
/// run the prototype's reference model on the same inputs and pair the two.
fn agreement(name: &str, compute: &str, reference: &str, units: &str) {
    let (Some(pkg), Some(refs), Some(_), Some(_)) = (
        package(name),
        var("SW_TEST_REFERENCE"),
        var("SW_TEST_PYTHON"),
        var("SW_TEST_IMAGES"),
    ) else {
        return;
    };
    let count = std::env::var("SW_TEST_COUNT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100);
    let paths = image_paths(count).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let out =
        std::env::var_os("SW_TEST_OUT").map_or_else(|| temp.path().to_path_buf(), PathBuf::from);
    let out = out.join(name);
    std::fs::create_dir_all(&out).unwrap();

    let mut det = CoreMlDetector::load(&pkg, compute).unwrap();
    assert!(det.policy_listed());
    let mut images = Vec::new();
    for path in &paths {
        let picture = jpeg_picture(path);
        let found = det.detect(&picture).unwrap();
        let file = path.file_name().unwrap().to_str().unwrap().to_string();
        let input = out.join(file.replace(".jpg", ".bgra"));
        std::fs::write(&input, det.input_bgra()).unwrap();
        images.push(serde_json::json!({
            "image": file,
            "input": input,
            "aspect": picture.aspect(),
            "detections": found.iter().map(row).collect::<Vec<_>>(),
        }));
    }
    let detections = out.join("detections.json");
    std::fs::write(
        &detections,
        serde_json::json!({ "images": images }).to_string(),
    )
    .unwrap();

    let reference = refs.join(reference);
    let (same, passed) = compare(&pkg, &reference, &detections, units, "detector");
    println!("{name} on {compute}, reference fed the detector's input:\n{same:#}");
    let (jpeg, _) = compare(&pkg, &reference, &detections, units, "jpeg");
    println!(
        "{name} on {compute}, reference fed its own letterbox of the JPEG (not checked):\n{jpeg:#}"
    );
    assert!(passed, "{name}: outside tolerance");
}

#[test]
#[ignore = "needs the model packages, the public images, the prototype's models and the model tools' Python"]
fn agreement_rf_detr_small_gpu() {
    agreement(
        "rf-detr-small",
        "gpu",
        "rf-small-plain.mlmodelc",
        "cpu_and_gpu",
    );
}

#[test]
#[ignore = "needs the model packages, the public images, the prototype's models and the model tools' Python"]
fn agreement_rf_detr_small_ane() {
    agreement(
        "rf-detr-small-ane",
        "ane",
        "rf-small.mlmodelc",
        "cpu_and_ne",
    );
}

#[test]
#[ignore = "needs the model packages, the public images, the prototype's models and the model tools' Python"]
fn agreement_d_fine_s_gpu() {
    agreement("d-fine-s", "gpu", "dfine-small.mlmodelc", "cpu_and_gpu");
}

#[test]
#[ignore = "needs the model packages and the public images"]
fn two_instances_on_two_threads_match_one() {
    let (Some(pkg), Some(paths)) = (package("rf-detr-small"), image_paths(20)) else {
        return;
    };
    let pictures: Arc<Vec<Picture>> = Arc::new(paths.iter().map(|p| jpeg_picture(p)).collect());
    let mut one = CoreMlDetector::load(&pkg, "gpu").unwrap();
    let expected: Vec<_> = pictures.iter().map(|p| one.detect(p).unwrap()).collect();
    drop(one);
    let start = Arc::new(Barrier::new(2));
    let threads: Vec<_> = (0..2)
        .map(|_| {
            let (pkg, pictures, start) = (pkg.clone(), Arc::clone(&pictures), Arc::clone(&start));
            std::thread::spawn(move || {
                let mut det = CoreMlDetector::load(&pkg, "gpu").unwrap();
                start.wait();
                // Three passes, so the two threads overlap for most of the run.
                (0..3)
                    .map(|_| {
                        pictures
                            .iter()
                            .map(|p| det.detect(p).unwrap())
                            .collect::<Vec<_>>()
                    })
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    for t in threads {
        for pass in t.join().unwrap() {
            assert_eq!(pass, expected);
        }
    }
    let boxes: usize = expected.iter().map(Vec::len).sum();
    println!(
        "two instances: {} pictures × 3 passes each, {boxes} detections per pass, identical",
        pictures.len()
    );
}

#[test]
#[ignore = "needs the model packages and the public images"]
fn a_failed_detect_leaves_the_instance_working() {
    let (Some(pkg), Some(paths)) = (package("d-fine-s"), image_paths(2)) else {
        return;
    };
    let mut det = CoreMlDetector::load(&pkg, "gpu").unwrap();
    let good = jpeg_picture(&paths[1]);
    let before = det.detect(&good).unwrap();
    assert!(!before.is_empty());
    // A buffer Metal cannot wrap, then a picture too wide to leave a row of the input.
    let no_surface = cv::PixelBuf::new(640, 360, cv::PixelFormat::_420V, None).unwrap();
    let sliver = Picture::from_nv12(0, 0, 2, 2, 1000.0, vec![16; 4], vec![128; 2]).unwrap();
    for bad in [odd_picture(no_surface), sliver] {
        match det.detect(&bad) {
            Err(VisionError::Failed(reason)) => {
                assert!(!reason.contains('\n'));
                println!("failed as expected: {reason}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        assert_eq!(det.detect(&good).unwrap(), before);
    }
}

#[test]
#[ignore = "needs the model packages"]
fn a_policy_outside_the_list_loads_runs_and_is_logged_once() {
    let Some(pkg) = package("rf-detr-small") else {
        return;
    };
    let listed = vec!["gpu".to_string()];
    let gpu = CoreMlDetector::load(&pkg, "gpu").unwrap();
    assert!(gpu.policy_listed());
    assert_eq!(gpu.compute_units(), "cpu_and_gpu");
    assert_eq!(gpu.load_messages(&listed).len(), 1);
    assert!(gpu.load_time() > Duration::ZERO);
    let mut all = CoreMlDetector::load(&pkg, "all").unwrap();
    assert!(!all.policy_listed());
    assert_eq!(all.compute_units(), "all");
    assert_eq!(all.model().compute, "all");
    let lines = all.load_messages(&listed);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines.iter().filter(|l| l.contains("not in")).count(), 1);
    let picture = Picture::from_nv12(
        0,
        0,
        64,
        36,
        16.0 / 9.0,
        vec![16; 64 * 36],
        vec![128; 64 * 18],
    )
    .unwrap();
    all.detect(&picture).unwrap();
    for (d, l) in [(&gpu, "gpu"), (&all, "all")] {
        println!(
            "{l}: loaded in {:?}, units {}",
            d.load_time(),
            d.compute_units()
        );
    }
}

fn uptime() -> String {
    Command::new("uptime")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// Eight 640×360 pictures from the VideoToolbox decoder (a decoder keeps at most 8 alive).
fn decoder_pictures() -> Vec<Picture> {
    let stream = encode(Spec {
        codec: Codec::H264,
        width: 704,
        height: 480,
        count: 8,
        key_every: 20,
        reorder: false,
    });
    let mut dec = VtDecoder::new(None).unwrap();
    stream
        .units
        .iter()
        .map(|u| dec.decode(u).unwrap().unwrap())
        .collect()
}

/// Runs `detect` round the pictures for `seconds` after a 2 s warm-up; returns the time of each run in ms and the
/// elapsed seconds of the measured part.
fn run_for(
    det: &mut CoreMlDetector,
    pictures: &[Picture],
    start: Option<&Barrier>,
    seconds: u64,
) -> (Vec<f64>, f64) {
    let warm = Instant::now();
    let mut i = 0usize;
    while warm.elapsed() < Duration::from_secs(2) {
        det.detect(&pictures[i % pictures.len()]).unwrap();
        i += 1;
    }
    if let Some(start) = start {
        start.wait();
    }
    let began = Instant::now();
    let mut ms = Vec::new();
    while began.elapsed() < Duration::from_secs(seconds) {
        let t = Instant::now();
        det.detect(&pictures[i % pictures.len()]).unwrap();
        ms.push(t.elapsed().as_secs_f64() * 1000.0);
        i += 1;
    }
    (ms, began.elapsed().as_secs_f64())
}

fn quantile(sorted: &[f64], q: f64) -> f64 {
    sorted[((q * sorted.len() as f64).ceil() as usize).clamp(1, sorted.len()) - 1]
}

/// Serial, and with `lanes` instances on as many threads, each with its own decoder pictures.
fn throughput(name: &str, compute: &str, lanes: usize) {
    let Some(pkg) = package(name) else {
        return;
    };
    let seconds = std::env::var("SW_TEST_SECONDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10);
    let before = uptime();
    let start = Arc::new(Barrier::new(lanes));
    let threads: Vec<_> = (0..lanes)
        .map(|_| {
            let (pkg, compute, start) = (pkg.clone(), compute.to_string(), Arc::clone(&start));
            std::thread::spawn(move || {
                let pictures = decoder_pictures();
                let mut det = CoreMlDetector::load(&pkg, &compute).unwrap();
                run_for(&mut det, &pictures, Some(&start), seconds)
            })
        })
        .collect();
    let mut all = Vec::new();
    let mut elapsed = 0f64;
    for t in threads {
        let (ms, secs) = t.join().unwrap();
        all.extend(ms);
        elapsed = elapsed.max(secs);
    }
    let after = uptime();
    all.sort_by(f64::total_cmp);
    let line = serde_json::json!({
        "model": name, "compute": compute, "instances": lanes, "runs": all.len(), "elapsed_s": elapsed,
        "runs_per_s": all.len() as f64 / elapsed, "median_ms": quantile(&all, 0.5), "p95_ms": quantile(&all, 0.95),
        "uptime_before": before, "uptime_after": after,
    });
    println!("{line}");
}

#[test]
#[ignore = "needs the model packages; run alone, after the other tests"]
fn throughput_rf_detr_small_gpu() {
    throughput("rf-detr-small", "gpu", 1);
    throughput("rf-detr-small", "gpu", 2);
}

#[test]
#[ignore = "needs the model packages; run alone, after the other tests"]
fn throughput_d_fine_s_gpu() {
    throughput("d-fine-s", "gpu", 1);
    throughput("d-fine-s", "gpu", 2);
}

#[test]
#[ignore = "needs the model packages; run alone, after the other tests"]
fn throughput_rf_detr_small_ane() {
    throughput("rf-detr-small-ane", "ane", 1);
}
