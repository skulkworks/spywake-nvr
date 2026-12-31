//! Ignored measurement of still sizes and encode times on public pictures (macOS: ImageIO reads the JPEGs and writes
//! the HEIC and AVIF comparisons; the VideoToolbox decoder reads the videos).
//!
//! Environment (the test prints why it skips when one is not set):
//! - `SW_TEST_IMAGES`: the public COCO images, `fixtures/public/val2017/`.
//! - `SW_TEST_VIDEOS`: the directory holding the public `day.mp4`, `night.mp4` and `walk.mp4`.
//! - `SW_TEST_COUNT`: COCO images to use, the first by name; default 100.
//! - `SW_TEST_BLOCKS`: optional comma-separated blocks to run (`webp`, `methods`, `scale`, `imageio`); all by default.
//! - `SW_TEST_OUT`: optional directory for `still-sizes.json` and, under `samples/`, a few stills of each group at
//!   each width and quality for looking at.
//!
//! Run it in a release build, with the network denied:
//! `sandbox-exec -p '(version 1)(allow default)(deny network*)' cargo test --offline --release -p sw-vision
//! webp::measure -- --ignored --nocapture`.

use super::*;
use crate::test_mp4::mp4_units;
use crate::{Decoder, VtDecoder};
use cidre::{arc, cf, cg};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const WIDTHS: [u16; 2] = [320, 640];
const QUALITIES: [u8; 4] = [50, 60, 70, 80];
const METHODS: [c_int; 4] = [0, 2, 4, 6];
/// ImageIO lossy qualities tried for HEIC and AVIF.
const IIO_QUALITIES: [f64; 6] = [0.3, 0.4, 0.5, 0.6, 0.7, 0.8];
/// Every this many decoded pictures of a video is kept (15 fps: about three a second).
const VIDEO_STEP: usize = 5;
/// One-minute load above which timings wait, up to three times.
const MAX_LOAD: f64 = 4.0;

fn var(name: &str) -> Option<PathBuf> {
    match std::env::var_os(name) {
        Some(v) => Some(PathBuf::from(v)),
        None => {
            println!("skipped: {name} is not set");
            None
        }
    }
}

fn uptime() -> String {
    Command::new("uptime")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// The one-minute load average, from `sysctl vm.loadavg` ("{ 1.23 1.45 1.67 }").
fn load() -> f64 {
    Command::new("sysctl")
        .args(["-n", "vm.loadavg"])
        .output()
        .ok()
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .nth(1)
                .and_then(|v| v.parse().ok())
        })
        .unwrap_or(0.0)
}

/// Waits (3 minutes at a time, at most three times) while the load is above [`MAX_LOAD`]; true if it is still above.
fn wait_for_quiet() -> bool {
    for _ in 0..3 {
        if load() <= MAX_LOAD {
            return false;
        }
        println!("load {:.2} above {MAX_LOAD}: waiting 3 minutes", load());
        std::thread::sleep(Duration::from_secs(180));
    }
    load() > MAX_LOAD
}

// ---- Pictures ----

/// A JPEG centre-cropped to 16:9 and scaled to 640×360 by CoreGraphics (high-quality interpolation), as sRGB RGBX.
fn coco_rgbx(path: &Path) -> Vec<u8> {
    let url = cf::Url::with_file_path(path).unwrap();
    let source = cg::ImageSrc::with_url(&url, None).unwrap();
    let image = source.image_at(0, None).unwrap();
    let (w, h) = (image.width() as f64, image.height() as f64);
    let space = cg::ColorSpace::with_name(cg::color_space::names::srgb()).unwrap();
    let mut rgbx = vec![0u8; 640 * 360 * 4];
    let mut ctx = cg::Context::new_bitmap(
        rgbx.as_mut_ptr().cast(),
        640,
        360,
        8,
        640 * 4,
        &space,
        cg::BitmapInfo::with_alpha(cg::ImageAlphaInfo::NoneSkipLast),
    )
    .unwrap();
    ctx.set_interpolation_quality(cg::InterpolationQuality::High);
    // Fill the frame and crop the overflow equally on both sides.
    let s = (640.0 / w).max(360.0 / h);
    let (dw, dh) = (w * s, h * s);
    ctx.draw_image(
        cg::Rect::new((640.0 - dw) / 2.0, (360.0 - dh) / 2.0, dw, dh),
        &image,
    );
    drop(ctx);
    rgbx
}

/// RGBX to a 640×360 NV12 picture: BT.601 video range, chroma from each 2×2 block's mean.
fn nv12_from_rgbx(rgbx: &[u8], w: usize, h: usize) -> Picture {
    let px = |x: usize, y: usize| {
        let at = (y * w + x) * 4;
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
    Picture::from_nv12(0, 0, w as u16, h as u16, w as f32 / h as f32, y_plane, uv).unwrap()
}

fn coco_pictures(dir: &Path, count: usize) -> Vec<Picture> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "jpg"))
        .collect();
    paths.sort();
    assert!(paths.len() >= count, "only {} images", paths.len());
    paths
        .iter()
        .take(count)
        .map(|p| nv12_from_rgbx(&coco_rgbx(p), 640, 360))
        .collect()
}

/// Every [`VIDEO_STEP`]th picture of a video, decoded by the VideoToolbox decoder and copied to the CPU (a decoder
/// keeps at most 8 pictures alive).
fn video_pictures(path: &Path) -> Vec<Picture> {
    let mut dec = VtDecoder::new(None).unwrap();
    let mut out = Vec::new();
    let mut n = 0usize;
    for unit in mp4_units(path) {
        if let Some(p) = dec.decode(&unit).unwrap() {
            if n.is_multiple_of(VIDEO_STEP) {
                let (y, uv) = p.to_nv12();
                out.push(
                    Picture::from_nv12(p.at_us(), p.sequence(), 640, 360, p.aspect(), y, uv)
                        .unwrap(),
                );
            }
            n += 1;
        }
    }
    out
}

// ---- Statistics ----

fn quantile(sorted: &[f64], q: f64) -> f64 {
    sorted[((q * sorted.len() as f64).ceil() as usize).clamp(1, sorted.len()) - 1]
}

#[derive(Clone, Debug, serde::Serialize)]
struct Row {
    group: String,
    format: String,
    width: u16,
    quality: f64,
    method: Option<c_int>,
    pictures: usize,
    median_bytes: f64,
    p95_bytes: f64,
    mean_bytes: f64,
    median_ms: f64,
}

fn row(
    group: &str,
    format: &str,
    width: u16,
    quality: f64,
    method: Option<c_int>,
    sizes: &[usize],
    ms: &[f64],
) -> Row {
    let mut s: Vec<f64> = sizes.iter().map(|&b| b as f64).collect();
    s.sort_by(f64::total_cmp);
    let mut t = ms.to_vec();
    t.sort_by(f64::total_cmp);
    Row {
        group: group.to_string(),
        format: format.to_string(),
        width,
        quality,
        method,
        pictures: sizes.len(),
        median_bytes: quantile(&s, 0.5),
        p95_bytes: quantile(&s, 0.95),
        mean_bytes: s.iter().sum::<f64>() / s.len() as f64,
        median_ms: quantile(&t, 0.5),
    }
}

fn print_row(r: &Row) {
    println!(
        "{:<6} {:<5} {:>4} q{:<5} m{:<2} n={:<4} median {:>7.0} B  p95 {:>7.0} B  mean {:>7.0} B  {:>6.2} ms",
        r.group,
        r.format,
        r.width,
        r.quality,
        r.method.map_or("-".to_string(), |m| m.to_string()),
        r.pictures,
        r.median_bytes,
        r.p95_bytes,
        r.mean_bytes,
        r.median_ms
    );
}

// ---- WebP ----

/// Encodes every picture once (after one warm-up encode), timing each call.
fn webp_run(
    pictures: &[Picture],
    width: u16,
    quality: u8,
    method: c_int,
) -> (Vec<usize>, Vec<f64>, Vec<Vec<u8>>) {
    let mut enc = WebpEncoder { method };
    enc.encode(&pictures[0], width, quality).unwrap();
    let mut sizes = Vec::new();
    let mut ms = Vec::new();
    let mut bytes = Vec::new();
    for p in pictures {
        let t = Instant::now();
        let still = enc.encode(p, width, quality).unwrap();
        ms.push(t.elapsed().as_secs_f64() * 1000.0);
        sizes.push(still.bytes.len());
        bytes.push(still.bytes);
    }
    (sizes, ms, bytes)
}

/// Median time of the copy-and-scale step alone (what vImage could replace), in ms.
fn scale_ms(pictures: &[Picture], width: u16) -> f64 {
    let height = still_height(width, pictures[0].aspect()).unwrap();
    let mut ms: Vec<f64> = pictures
        .iter()
        .map(|p| {
            let t = Instant::now();
            std::hint::black_box(scaled_planes(p, width, height).unwrap());
            t.elapsed().as_secs_f64() * 1000.0
        })
        .collect();
    ms.sort_by(f64::total_cmp);
    quantile(&ms, 0.5)
}

// ---- ImageIO (HEIC, AVIF) ----

/// The picture scaled as the WebP encoder scales it, as a CGImage (BT.601 video range to sRGB RGBX).
fn cg_image(picture: &Picture, width: u16) -> arc::R<cg::Image> {
    let height = still_height(width, picture.aspect()).unwrap();
    let planes = scaled_planes(picture, width, height).unwrap();
    let (w, h) = (planes.width, planes.height);
    let cw = w.div_ceil(2);
    let mut rgbx = vec![0u8; w * h * 4];
    let c = |v: f64| v.round().clamp(0.0, 255.0) as u8;
    for y in 0..h {
        for x in 0..w {
            let l = f64::from(planes.y[y * w + x]) - 16.0;
            let cb = f64::from(planes.u[(y / 2) * cw + x / 2]) - 128.0;
            let cr = f64::from(planes.v[(y / 2) * cw + x / 2]) - 128.0;
            let at = (y * w + x) * 4;
            rgbx[at] = c(1.164 * l + 1.596 * cr);
            rgbx[at + 1] = c(1.164 * l - 0.392 * cb - 0.813 * cr);
            rgbx[at + 2] = c(1.164 * l + 2.017 * cb);
        }
    }
    let space = cg::ColorSpace::with_name(cg::color_space::names::srgb()).unwrap();
    let ctx = cg::Context::new_bitmap(
        rgbx.as_mut_ptr().cast(),
        w,
        h,
        8,
        w * 4,
        &space,
        cg::BitmapInfo::with_alpha(cg::ImageAlphaInfo::NoneSkipLast),
    )
    .unwrap();
    ctx.bitmap_image().unwrap()
}

/// Writes `image` with ImageIO as `uti`, with `props` on the image; `None` if ImageIO cannot.
fn iio_write(
    source: &cg::ImageSrc,
    uti: &str,
    props: Option<&cf::DictionaryOf<cf::String, cf::Type>>,
) -> Option<Vec<u8>> {
    let mut data = cf::DataMut::with_capacity(0);
    let ty = cf::String::from_str(uti);
    let mut dst = cg::ImageDst::with_data(&mut data, &ty, 1)?;
    dst.add_image_from_src(source, 0, props);
    if !dst.finalize() {
        return None;
    }
    Some(data.as_slice().to_vec())
}

/// The scaled picture as an ImageIO source over an uncompressed TIFF, made before timing starts: ImageIO takes the
/// lossy quality only as a per-image property, which cidre accepts with `cf::String` keys only when the image comes
/// from a source.
fn iio_source(picture: &Picture, width: u16) -> arc::R<cg::ImageSrc> {
    let image = cg_image(picture, width);
    let mut data = cf::DataMut::with_capacity(0);
    let ty = cf::String::from_str("public.tiff");
    let mut dst = cg::ImageDst::with_data(&mut data, &ty, 1).unwrap();
    dst.add_image(&image, None);
    assert!(dst.finalize());
    let tiff = cf::Data::from_slice(data.as_slice()).unwrap();
    cg::ImageSrc::with_data(&tiff, None).unwrap()
}

/// Encodes `source` as `uti` at `quality` (0 to 1); `None` if ImageIO cannot.
fn iio_encode(source: &cg::ImageSrc, uti: &str, quality: f64) -> Option<Vec<u8>> {
    let key: &cf::String = cg::image::destination::OptKey::lossy_compression_quality();
    let value = cf::Number::from_f64(quality);
    let props = cf::DictionaryOf::with_keys_values(&[key], &[value.as_type_ref()]);
    iio_write(source, uti, Some(&props))
}

fn iio_run(
    sources: &[arc::R<cg::ImageSrc>],
    uti: &str,
    quality: f64,
) -> Option<(Vec<usize>, Vec<f64>)> {
    iio_encode(&sources[0], uti, quality)?;
    let mut sizes = Vec::new();
    let mut ms = Vec::new();
    for source in sources {
        let t = Instant::now();
        let bytes = iio_encode(source, uti, quality)?;
        ms.push(t.elapsed().as_secs_f64() * 1000.0);
        sizes.push(bytes.len());
    }
    Some((sizes, ms))
}

fn supported_types() -> Vec<String> {
    cg::ImageDst::supported_type_ids()
        .iter()
        .map(|s| s.to_string())
        .collect()
}

// ---- The measurement ----

#[test]
#[ignore = "reads the public fixtures; run in release with SW_TEST_IMAGES and SW_TEST_VIDEOS set"]
fn still_sizes_and_times() {
    let (Some(images), Some(videos)) = (var("SW_TEST_IMAGES"), var("SW_TEST_VIDEOS")) else {
        return;
    };
    let count = std::env::var("SW_TEST_COUNT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100);
    let out = std::env::var_os("SW_TEST_OUT").map(PathBuf::from);
    let release = !cfg!(debug_assertions);
    println!("release build: {release}");
    println!("uptime at start: {}", uptime());

    let mut groups: Vec<(&str, Vec<Picture>)> = vec![("coco", coco_pictures(&images, count))];
    for name in ["day", "night", "walk"] {
        groups.push((name, video_pictures(&videos.join(format!("{name}.mp4")))));
    }
    for (name, pictures) in &groups {
        println!("{name}: {} pictures", pictures.len());
    }

    let mut rows = Vec::new();
    let mut blocks = Vec::new();
    let only = std::env::var("SW_TEST_BLOCKS").ok();
    let mut timed = |label: &str, f: &mut dyn FnMut()| {
        if only
            .as_ref()
            .is_some_and(|o| !o.split(',').any(|b| b.trim() == label))
        {
            return;
        }
        let loaded = wait_for_quiet();
        let before = uptime();
        f();
        let after = uptime();
        println!("[{label}] before: {before}\n[{label}] after:  {after}");
        blocks.push(serde_json::json!({
            "block": label, "uptime_before": before, "uptime_after": after, "under_load": loaded,
        }));
    };

    // WebP at the default method, every width and quality.
    timed("webp", &mut || {
        for (name, pictures) in &groups {
            for width in WIDTHS {
                for quality in QUALITIES {
                    let (sizes, ms, bytes) = webp_run(pictures, width, quality, METHOD);
                    let r = row(
                        name,
                        "webp",
                        width,
                        f64::from(quality),
                        Some(METHOD),
                        &sizes,
                        &ms,
                    );
                    print_row(&r);
                    rows.push(r);
                    if let Some(out) = &out {
                        let dir = out.join("samples");
                        std::fs::create_dir_all(&dir).unwrap();
                        for (i, b) in bytes.iter().enumerate().step_by((bytes.len() / 4).max(1)) {
                            let file = format!("{name}-{i:03}-{width}-q{quality}.webp");
                            std::fs::write(dir.join(file), b).unwrap();
                        }
                    }
                }
            }
        }
    });

    // libwebp's methods at the qualities the defaults start from.
    timed("methods", &mut || {
        for (name, pictures) in &groups {
            for (width, quality) in [(320, 60), (640, 70)] {
                for method in METHODS {
                    let (sizes, ms, _) = webp_run(pictures, width, quality, method);
                    let r = row(
                        name,
                        "webp",
                        width,
                        f64::from(quality),
                        Some(method),
                        &sizes,
                        &ms,
                    );
                    print_row(&r);
                    rows.push(r);
                }
            }
        }
    });

    // The copy and scale step alone.
    let mut scale = Vec::new();
    timed("scale", &mut || {
        for (name, pictures) in &groups {
            for width in WIDTHS {
                let ms = scale_ms(pictures, width);
                println!("{name:<6} scale {width}: median {ms:.3} ms");
                scale.push(serde_json::json!({ "group": name, "width": width, "median_ms": ms }));
            }
        }
    });

    // HEIC and AVIF through ImageIO, if this macOS can write them.
    let types = supported_types();
    let mut not_measured = Vec::new();
    timed("imageio", &mut || {
        for (format, uti) in [("heic", "public.heic"), ("avif", "public.avif")] {
            if !types.iter().any(|t| t == uti) {
                println!("{format}: ImageIO lists no {uti} destination");
                not_measured.push(format!("{format}: ImageIO lists no {uti} destination"));
                continue;
            }
            for (name, pictures) in &groups {
                for width in WIDTHS {
                    let sources: Vec<_> = pictures.iter().map(|p| iio_source(p, width)).collect();
                    for quality in IIO_QUALITIES {
                        match iio_run(&sources, uti, quality) {
                            Some((sizes, ms)) => {
                                let r = row(name, format, width, quality, None, &sizes, &ms);
                                print_row(&r);
                                rows.push(r);
                            }
                            None => {
                                println!("{format}: ImageIO failed to write {uti}");
                                not_measured
                                    .push(format!("{format}: ImageIO failed to write {uti}"));
                            }
                        }
                    }
                }
            }
        }
    });

    println!("uptime at end: {}", uptime());
    if let Some(out) = &out {
        let json = serde_json::json!({
            "release_build": release,
            "pictures": groups.iter().map(|(n, p)| (n.to_string(), p.len())).collect::<std::collections::BTreeMap<_, _>>(),
            "video_step": VIDEO_STEP,
            "imageio_destination_types": types,
            "not_measured": not_measured,
            "blocks": blocks,
            "scale": scale,
            "rows": rows,
        });
        std::fs::create_dir_all(out).unwrap();
        std::fs::write(
            out.join("still-sizes.json"),
            serde_json::to_vec_pretty(&json).unwrap(),
        )
        .unwrap();
    }
}
