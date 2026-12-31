//! Default tests of the Core ML detector's parts that need no real model: the GPU letterbox on CPU, decoder and
//! unreadable pictures, and the load errors that come before Core ML or from it.

use super::encode::{Spec, encode};
use super::gpu::{LetterboxPass, read_bgra};
use super::*;
use crate::outputs::Letterbox;
use crate::package_sha256;
use cidre::{arc, cf, cv};
use std::fs;
use std::path::Path;
use sw_media::Codec;

/// A CPU picture of one flat colour (video-range Y, Cb, Cr).
fn flat(width: u16, height: u16, aspect: f32, (y, cb, cr): (u8, u8, u8)) -> Picture {
    let (w, h) = (usize::from(width), usize::from(height));
    let uv = [cb, cr].repeat(w * h / 4);
    Picture::from_nv12(0, 0, width, height, aspect, vec![y; w * h], uv).unwrap()
}

/// The pixel at (`x`, `y`) of a BGRA image `side` wide, as (R, G, B).
fn rgb(bgra: &[u8], side: usize, x: usize, y: usize) -> (u8, u8, u8) {
    let at = (y * side + x) * 4;
    (bgra[at + 2], bgra[at + 1], bgra[at])
}

fn near(a: (u8, u8, u8), b: (u8, u8, u8), tolerance: u8) -> bool {
    a.0.abs_diff(b.0) <= tolerance
        && a.1.abs_diff(b.1) <= tolerance
        && a.2.abs_diff(b.2) <= tolerance
}

fn letterbox(pass: &mut LetterboxPass, picture: &Picture, side: u32) -> Vec<u8> {
    let lb = Letterbox::new(side, picture.aspect()).unwrap();
    pass.run(picture, &lb).unwrap();
    read_bgra(pass.input())
}

const BLACK: (u8, u8, u8) = (0, 0, 0);
const WHITE: (u8, u8, u8) = (255, 255, 255);

#[test]
fn wide_tall_and_square_cpu_pictures_get_black_bars() {
    let side = 64u32;
    let s = side as usize;
    let mut pass = LetterboxPass::new(side).unwrap();
    // Video-range white: 235 with neutral chroma.
    let white = (235, 128, 128);

    // 16:9: the picture covers rows 14 to 49 (36 rows), the full width.
    let out = letterbox(&mut pass, &flat(64, 36, 16.0 / 9.0, white), side);
    for y in 0..s {
        let want = if (14..50).contains(&y) { WHITE } else { BLACK };
        for x in [0, 31, 63] {
            assert!(
                near(rgb(&out, s, x, y), want, 1),
                "wide ({x}, {y}): {:?}",
                rgb(&out, s, x, y)
            );
        }
    }
    // 9:16: columns 14 to 49.
    let out = letterbox(&mut pass, &flat(36, 64, 9.0 / 16.0, white), side);
    for x in 0..s {
        let want = if (14..50).contains(&x) { WHITE } else { BLACK };
        for y in [0, 31, 63] {
            assert!(near(rgb(&out, s, x, y), want, 1), "tall ({x}, {y})");
        }
    }
    // Square: no bars, and the picture is scaled up from 32×32.
    let out = letterbox(&mut pass, &flat(32, 32, 1.0, white), side);
    for (x, y) in [(0, 0), (63, 0), (0, 63), (63, 63), (31, 31)] {
        assert!(near(rgb(&out, s, x, y), WHITE, 1), "square ({x}, {y})");
    }
    // Alpha is opaque everywhere.
    assert!(out.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
}

#[test]
fn colours_follow_bt601_video_range() {
    let side = 16u32;
    let mut pass = LetterboxPass::new(side).unwrap();
    // BT.601 video-range codes of the primaries, and black and mid grey.
    for (ycc, want) in [
        ((81, 90, 240), (255, 0, 0)),
        ((145, 54, 34), (0, 255, 0)),
        ((41, 240, 110), (0, 0, 255)),
        ((16, 128, 128), (0, 0, 0)),
        ((126, 128, 128), (128, 128, 128)),
    ] {
        let out = letterbox(&mut pass, &flat(16, 16, 1.0, ycc), side);
        let got = rgb(&out, side as usize, 8, 8);
        assert!(near(got, want, 3), "{ycc:?}: {got:?}, want {want:?}");
    }
}

#[test]
fn picture_is_neither_flipped_nor_mirrored() {
    // Top-left quadrant white, the rest black, in a 16:9 picture.
    let (w, h) = (64usize, 36usize);
    let y: Vec<u8> = (0..h)
        .flat_map(|row| (0..w).map(move |col| if row < h / 2 && col < w / 2 { 235 } else { 16 }))
        .collect();
    let pic = Picture::from_nv12(0, 0, 64, 36, 16.0 / 9.0, y, vec![128; w * h / 2]).unwrap();
    let side = 64u32;
    let mut pass = LetterboxPass::new(side).unwrap();
    let out = letterbox(&mut pass, &pic, side);
    // Active rows 14 to 49: the top half of them is rows 14 to 31.
    assert!(near(rgb(&out, 64, 10, 20), WHITE, 1));
    assert!(near(rgb(&out, 64, 50, 20), BLACK, 1));
    assert!(near(rgb(&out, 64, 10, 44), BLACK, 1));
    assert!(near(rgb(&out, 64, 50, 44), BLACK, 1));
}

#[test]
fn a_picture_at_the_input_width_is_copied_not_blurred() {
    // Columns alternate video-range black and white; at 1:1 they must stay apart.
    let (w, h) = (64usize, 36usize);
    let y: Vec<u8> = (0..w * h)
        .map(|i| if i % 2 == 0 { 16 } else { 235 })
        .collect();
    let pic = Picture::from_nv12(0, 0, 64, 36, 16.0 / 9.0, y, vec![128; w * h / 2]).unwrap();
    let mut pass = LetterboxPass::new(64).unwrap();
    let out = letterbox(&mut pass, &pic, 64);
    for row in 14..50 {
        for x in 0..64 {
            let want = if x % 2 == 0 { BLACK } else { WHITE };
            assert!(
                near(rgb(&out, 64, x, row), want, 1),
                "({x}, {row}): {:?}",
                rgb(&out, 64, x, row)
            );
        }
    }
    // Shrunk (64 wide into 32), the same columns average to grey.
    let mut small = LetterboxPass::new(32).unwrap();
    let out = letterbox(&mut small, &pic, 32);
    assert!(
        near(rgb(&out, 32, 16, 16), (128, 128, 128), 3),
        "{:?}",
        rgb(&out, 32, 16, 16)
    );
}

#[test]
fn decoder_and_cpu_copies_of_a_picture_give_the_same_input() {
    let stream = encode(Spec {
        codec: Codec::H264,
        width: 704,
        height: 480,
        count: 2,
        key_every: 20,
        reorder: false,
    });
    let mut dec = VtDecoder::new(None).unwrap();
    let decoded = dec.decode(&stream.units[0]).unwrap().unwrap();
    assert!(decoded.pixel_buffer().is_some());
    let (y, uv) = decoded.to_nv12();
    let copy = Picture::from_nv12(0, 0, 640, 360, decoded.aspect(), y, uv).unwrap();
    let side = 512u32;
    let mut pass = LetterboxPass::new(side).unwrap();
    let from_gpu_buffer = letterbox(&mut pass, &decoded, side);
    let from_cpu = letterbox(&mut pass, &copy, side);
    assert_eq!(from_gpu_buffer, from_cpu);
    // The pattern is there: not all one value in the active area.
    let active = &from_cpu[112 * 512 * 4..400 * 512 * 4];
    assert!(active.as_chunks::<4>().0.iter().any(|p| p[0] != active[0]));
    // The decoder's picture is still readable after the pass.
    assert_eq!(decoded.to_nv12().0.len(), 640 * 360);
}

/// A decoder-style picture over `buf`, which the decoder would never make.
pub(super) fn odd_picture(buf: arc::R<cv::PixelBuf>) -> Picture {
    let (w, h) = (buf.width() as u16, buf.height() as u16);
    Picture::from_pixel_buffer(0, 0, w, h, 16.0 / 9.0, PixelBuffer::for_test(buf))
}

#[test]
fn unreadable_buffers_fail_and_the_pass_keeps_working() {
    let side = 64u32;
    let mut pass = LetterboxPass::new(side).unwrap();
    let good = flat(64, 36, 16.0 / 9.0, (235, 128, 128));
    let before = letterbox(&mut pass, &good, side);
    let lb = Letterbox::new(side, 16.0 / 9.0).unwrap();

    // NV12 without an IOSurface: Metal cannot wrap it.
    let no_surface = cv::PixelBuf::new(64, 36, cv::PixelFormat::_420V, None).unwrap();
    let err = pass.run(&odd_picture(no_surface), &lb).unwrap_err();
    assert!(err.contains("IOSurface"), "{err}");

    // BGRA with an IOSurface: not NV12.
    let attrs = cf::Dictionary::with_keys_values(
        &[cv::pixel_buffer::keys::io_surf_props()],
        &[cf::Dictionary::new().as_ref()],
    )
    .unwrap();
    let bgra = cv::PixelBuf::new(64, 36, cv::PixelFormat::_32_BGRA, Some(&attrs)).unwrap();
    let err = pass.run(&odd_picture(bgra), &lb).unwrap_err();
    assert!(err.contains("420v"), "{err}");

    assert_eq!(letterbox(&mut pass, &good, side), before);
}

#[test]
fn an_oversized_picture_fails_and_the_pass_keeps_working() {
    let side = 64u32;
    let mut pass = LetterboxPass::new(side).unwrap();
    let good = flat(64, 36, 16.0 / 9.0, (235, 128, 128));
    let before = letterbox(&mut pass, &good, side);
    // Wider than any Apple GPU's texture limit: Metal would abort the process if asked for it.
    let wide = flat(32_770, 2, 10.0, (235, 128, 128));
    let lb = Letterbox::new(side, wide.aspect()).unwrap();
    let err = pass.run(&wide, &lb).unwrap_err();
    assert!(err.contains("32770×2") && !err.contains('\n'), "{err}");
    assert_eq!(letterbox(&mut pass, &good, side), before);
}

#[test]
fn cpu_pictures_of_changing_sizes_reuse_or_replace_the_staging_buffer() {
    let side = 32u32;
    let s = side as usize;
    let mut pass = LetterboxPass::new(side).unwrap();
    assert_eq!(pass.staging_id(), None);
    // (width, height, colour, whether the staging buffer is kept from the run before)
    let red = ((81, 90, 240), (255, 0, 0));
    let green = ((145, 54, 34), (0, 255, 0));
    let blue = ((41, 240, 110), (0, 0, 255));
    let runs = [
        (32u16, 18u16, red, false),
        (32, 18, green, true),
        (16, 16, blue, false),
        (32, 18, red, false),
    ];
    let mut last = None;
    for (w, h, (ycc, want), kept) in runs {
        let out = letterbox(
            &mut pass,
            &flat(w, h, f32::from(w) / f32::from(h), ycc),
            side,
        );
        let id = pass.staging_id();
        assert!(id.is_some());
        assert_eq!(
            id == last,
            kept,
            "{w}×{h}: staging buffer kept {}",
            id == last
        );
        last = id;
        // 32×18 covers rows 7 to 24 (bars above and below); 16×16 covers the whole input.
        let picture_rows = if h == 18 { 7..25 } else { 0..s };
        for y in 0..s {
            let expect = if picture_rows.contains(&y) {
                want
            } else {
                BLACK
            };
            for x in [0, 15, 31] {
                let got = rgb(&out, s, x, y);
                assert!(
                    near(got, expect, 3),
                    "{w}×{h} ({x}, {y}): {got:?}, want {expect:?}"
                );
            }
        }
    }
}

/// A CPU picture whose luma and chroma come from `f(x, y)`; chroma is taken at each 2×2 block's top-left pixel.
fn painted(
    width: u16,
    height: u16,
    aspect: f32,
    f: impl Fn(usize, usize) -> (u8, u8, u8),
) -> Picture {
    let (w, h) = (usize::from(width), usize::from(height));
    let y = (0..h)
        .flat_map(|row| (0..w).map(move |col| (row, col)))
        .map(|(row, col)| f(col, row).0)
        .collect();
    let mut uv = Vec::with_capacity(w * h / 2);
    for row in (0..h).step_by(2) {
        for col in (0..w).step_by(2) {
            let (_, cb, cr) = f(col, row);
            uv.extend([cb, cr]);
        }
    }
    Picture::from_nv12(0, 0, width, height, aspect, y, uv).unwrap()
}

#[test]
fn rows_at_the_input_height_are_copied_not_blurred() {
    // 64×36 into 64: 1:1 on both axes. Rows alternate black and white.
    let pic = painted(64, 36, 16.0 / 9.0, |_, y| {
        if y % 2 == 0 {
            (16, 128, 128)
        } else {
            (235, 128, 128)
        }
    });
    let mut pass = LetterboxPass::new(64).unwrap();
    let out = letterbox(&mut pass, &pic, 64);
    for row in 0..36 {
        let want = if row % 2 == 0 { BLACK } else { WHITE };
        for x in [0, 20, 63] {
            let got = rgb(&out, 64, x, row + 14);
            assert!(near(got, want, 1), "({x}, {row}): {got:?}");
        }
    }
}

#[test]
fn a_one_to_one_axis_stays_sharp_when_float_rounding_shrinks_it() {
    // 640×172 into 640: 640 / (640 / 172) is 171.99998 in f32, a hair under the 172 rows the picture has.
    let lb = Letterbox::new(640, 640.0 / 172.0).unwrap();
    assert!(lb.size().1 < 172.0);
    let pic = painted(640, 172, 640.0 / 172.0, |_, y| {
        if y % 2 == 0 {
            (16, 128, 128)
        } else {
            (235, 128, 128)
        }
    });
    let mut pass = LetterboxPass::new(640).unwrap();
    let out = letterbox(&mut pass, &pic, 640);
    let top = lb.origin().1.round() as usize;
    for row in 0..172 {
        let want = if row % 2 == 0 { BLACK } else { WHITE };
        let got = rgb(&out, 640, 320, top + row);
        assert!(near(got, want, 1), "row {row}: {got:?}");
    }
}

#[test]
fn a_four_to_one_shrink_averages_four_taps() {
    // 256×144 into 64: 4:1 on both axes. Columns run black, white, white, black, so each output pixel's four source
    // columns average to mid grey, while a single lookup at the pixel's centre (between the two whites) gives white.
    let pic = painted(256, 144, 16.0 / 9.0, |x, _| {
        if matches!(x % 4, 1 | 2) {
            (235, 128, 128)
        } else {
            (16, 128, 128)
        }
    });
    let mut pass = LetterboxPass::new(64).unwrap();
    let out = letterbox(&mut pass, &pic, 64);
    for x in [5, 30, 58] {
        let got = rgb(&out, 64, x, 32);
        assert!(near(got, (128, 128, 128), 4), "({x}, 32): {got:?}");
    }
}

#[test]
fn chroma_is_read_where_the_luma_is() {
    // 1:1, left half red and right half blue on the top rows, the other way round below.
    let (red, blue) = ((81, 90, 240), (41, 240, 110));
    let pic = painted(64, 36, 16.0 / 9.0, |x, y| {
        if (x < 32) == (y < 18) { red } else { blue }
    });
    let mut pass = LetterboxPass::new(64).unwrap();
    let out = letterbox(&mut pass, &pic, 64);
    for (x, y, want) in [
        (4, 4, (255, 0, 0)),
        (60, 4, (0, 0, 255)),
        (4, 32, (0, 0, 255)),
        (60, 32, (255, 0, 0)),
    ] {
        let got = rgb(&out, 64, x, y + 14);
        assert!(near(got, want, 3), "({x}, {y}): {got:?}, want {want:?}");
    }
}

#[test]
fn detector_is_send() {
    fn check<T: Send>() {}
    check::<CoreMlDetector>();
    check::<LetterboxPass>();
}

/// Writes a package whose hash is right, with `manifest` changes applied to a valid RF-DETR manifest.
fn package(dir: &Path, family: &str, letterbox: &str, model: &[u8]) {
    fs::create_dir_all(dir.join("model.mlmodelc")).unwrap();
    fs::write(dir.join("model.mlmodelc/model.mil"), model).unwrap();
    let classes = b"[labels]\n1 = 1\n";
    fs::write(dir.join("classes.toml"), classes).unwrap();
    let hash = package_sha256(&[
        ("classes.toml".to_string(), classes.to_vec()),
        ("model.mlmodelc/model.mil".to_string(), model.to_vec()),
    ]);
    let manifest = format!(
        r#"{{"name": "test", "version": "1", "family": "{family}", "input": 64, "letterbox": "{letterbox}",
            "compute": ["gpu"], "licence": "MIT", "source": "s", "checkpoint_url": "c",
            "checkpoint_sha256": "0", "classes": "coco", "converter": {{}}, "built": "today",
            "package_sha256": "{hash}"}}"#
    );
    fs::write(dir.join("manifest.json"), manifest).unwrap();
}

fn load_err(dir: &Path, compute: &str) -> VisionError {
    match CoreMlDetector::load(dir, compute) {
        Ok(_) => panic!("loaded"),
        Err(e) => e,
    }
}

#[test]
fn unknown_policy_family_and_letterbox_are_unsupported() {
    let dir = tempfile::tempdir().unwrap();
    package(dir.path(), "rf-detr", "black", b"not a model");
    assert!(
        matches!(load_err(dir.path(), "cpu"), VisionError::Unsupported(m) if m.contains("\"cpu\""))
    );

    let yolo = tempfile::tempdir().unwrap();
    package(yolo.path(), "yolo", "black", b"not a model");
    for compute in ["gpu", "ane", "all"] {
        assert!(
            matches!(load_err(yolo.path(), compute), VisionError::Unsupported(m) if m.contains("yolo"))
        );
    }

    let grey = tempfile::tempdir().unwrap();
    package(grey.path(), "d-fine", "grey114", b"not a model");
    assert!(
        matches!(load_err(grey.path(), "gpu"), VisionError::Unsupported(m) if m.contains("grey114"))
    );
}

#[test]
fn package_checks_come_first_and_a_broken_model_is_not_loaded() {
    let dir = tempfile::tempdir().unwrap();
    package(dir.path(), "rf-detr", "black", b"not a model");
    // A changed model file fails the hash before Core ML sees it.
    fs::write(dir.path().join("model.mlmodelc/model.mil"), b"changed").unwrap();
    assert_eq!(load_err(dir.path(), "gpu"), VisionError::HashMismatch);
    // With the hash right, Core ML refuses the bytes.
    let dir = tempfile::tempdir().unwrap();
    package(dir.path(), "d-fine", "black", b"not a model");
    let err = load_err(dir.path(), "gpu");
    let VisionError::NotLoaded(message) = &err else {
        panic!("expected NotLoaded, got {err:?}");
    };
    println!("{message}");
    assert!(!message.contains('\n'), "{message}");
    // Neither the package's directory (as given, or as Core ML resolves it) nor any file URL is in the message.
    let tmp = dir.path().to_str().unwrap();
    let resolved = dir.path().canonicalize().unwrap();
    let tmp_name = dir.path().file_name().unwrap().to_str().unwrap();
    for leak in [tmp, resolved.to_str().unwrap(), tmp_name, "file://"] {
        assert!(!message.contains(leak), "{message:?} contains {leak:?}");
    }
}

#[test]
fn cropped_decoder_picture_letterboxes_identical_to_standalone_tile() {
    let stream = encode(Spec {
        codec: Codec::H264,
        width: 1280,
        height: 720,
        count: 4,
        key_every: 4,
        reorder: false,
    });
    let mut dec = VtDecoder::new(None).unwrap();
    let (scaled, native) = dec
        .decode_with_native(&stream.units[0])
        .unwrap()
        .expect("picture");
    assert_eq!((scaled.width(), scaled.height()), (640, 360));
    let native = native.expect("native picture from VtDecoder::decode_with_native");
    assert_eq!((native.width(), native.height()), (1280, 720));

    let crop = native.crop(320, 40, 640, 640).unwrap();
    let (cy, cuv) = crop.to_nv12();
    let standalone = Picture::from_nv12(
        crop.at_us(),
        crop.sequence(),
        crop.width(),
        crop.height(),
        crop.aspect(),
        cy,
        cuv,
    )
    .unwrap();

    for side in [512u32, 640u32] {
        let mut pass = LetterboxPass::new(side).unwrap();
        let zero_copy = letterbox(&mut pass, &crop, side);
        let copied = letterbox(&mut pass, &standalone, side);
        assert_eq!(
            zero_copy, copied,
            "side {side}: zero-copy crop diverged from standalone copy"
        );
    }
}

/// Tile release measurement: time per tile call and per picture with 0, 2 and 4 native 640×640 tiles on the 4K
/// fixture clips (`SW_TEST_CLIPS`, holding `main-h264.mp4` and `main-h265.mp4`). Without `SW_TEST_MODEL`, measures
/// VideoToolbox decode/scale + zero-copy crop + Metal letterbox at 512×512 (no Core ML model file is read); with
/// `SW_TEST_MODEL` pointing at a model package directory (and optional `SW_TEST_COMPUTE`, default `gpu`), runs the
/// full Core ML detector for every full-picture and tile call.
///
/// `SW_TEST_CLIPS=$PWD/media/clips nice -n 15 cargo test --offline --locked -j 4 --release -p sw-vision detector_tests::tile_crop_cost -- --ignored --nocapture`
#[test]
#[ignore = "reads the fixture clips; run in release with SW_TEST_CLIPS set"]
fn tile_crop_cost() {
    use crate::Detector;
    use std::time::{Duration, Instant};

    let Some(dir) = std::env::var_os("SW_TEST_CLIPS").map(std::path::PathBuf::from) else {
        eprintln!("skipped: SW_TEST_CLIPS is not set");
        return;
    };
    let model_dir = std::env::var_os("SW_TEST_MODEL").map(std::path::PathBuf::from);
    let compute = std::env::var("SW_TEST_COMPUTE").unwrap_or_else(|_| "gpu".to_string());
    let mut detector = model_dir
        .as_deref()
        .map(|d| CoreMlDetector::load(d, &compute).expect("load SW_TEST_MODEL"));
    let side = detector.as_ref().map_or(512u32, |d| d.model().input);
    let mut pass = LetterboxPass::new(side).unwrap();
    let mode = match &detector {
        Some(d) => format!(
            "Core ML {} ({}, {}x{})",
            d.model().id(),
            compute,
            side,
            side
        ),
        None => format!(
            "decode + scale + zero-copy crop + Metal letterbox ({side}x{side}, no Core ML model)"
        ),
    };
    println!("Tile cost ({mode}):");

    let tile_origins = [(0u16, 0u16), (640, 0), (1280, 640), (1920, 1280)];
    for name in ["main-h264.mp4", "main-h265.mp4"] {
        let units = crate::test_mp4::mp4_units(&dir.join(name));
        let p = &units[0].parameters;
        println!(
            "  {name}: {:?} {}x{}, {} pictures",
            p.codec,
            p.width,
            p.height,
            units.len()
        );
        for tiles in [0usize, 2, 4] {
            let mut dec = VtDecoder::new(None).unwrap();
            let mut pictures = 0u64;
            let mut tile_calls = 0u64;
            let mut full_time = Duration::ZERO;
            let mut tile_time = Duration::ZERO;
            let total_start = Instant::now();
            for unit in &units {
                let decoded = if tiles == 0 {
                    dec.decode(unit).unwrap().map(|p| (p, None))
                } else {
                    dec.decode_with_native(unit).unwrap()
                };
                let Some((scaled, native)) = decoded else {
                    continue;
                };
                pictures += 1;
                let t0 = Instant::now();
                if let Some(det) = detector.as_mut() {
                    let _ = det.detect(&scaled).unwrap();
                } else {
                    let lb = Letterbox::new(side, scaled.aspect()).unwrap();
                    pass.run(&scaled, &lb).unwrap();
                }
                full_time += t0.elapsed();
                if let Some(native) = native {
                    for &(ox, oy) in tile_origins.iter().take(tiles) {
                        if ox + 640 > native.width() || oy + 640 > native.height() {
                            continue;
                        }
                        let t1 = Instant::now();
                        let crop = native.crop(ox, oy, 640, 640).unwrap();
                        if let Some(det) = detector.as_mut() {
                            let _ = det.detect(&crop).unwrap();
                        } else {
                            let lb = Letterbox::new(side, crop.aspect()).unwrap();
                            pass.run(&crop, &lb).unwrap();
                        }
                        tile_time += t1.elapsed();
                        tile_calls += 1;
                    }
                }
            }
            let total = total_start.elapsed();
            let per_pic_ms = total.as_secs_f64() * 1000.0 / pictures.max(1) as f64;
            let full_ms = full_time.as_secs_f64() * 1000.0 / pictures.max(1) as f64;
            let per_tile_ms = if tile_calls > 0 {
                tile_time.as_secs_f64() * 1000.0 / tile_calls as f64
            } else {
                0.0
            };
            println!(
                "    tiles={tiles}: {pictures} pictures, {tile_calls} tile calls; per picture {per_pic_ms:.3} ms (full call {full_ms:.3} ms, per tile call {per_tile_ms:.3} ms)"
            );
        }
    }
}
