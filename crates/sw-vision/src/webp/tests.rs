//! Default tests of the WebP encoder: sizes, determinism, errors, and pictures that survive the encode, checked with
//! libwebp's own decoder.

use super::libwebp::{decode_rgb, decode_yuv, info};
use super::*;

/// A picture of `width`×`height` with smooth gradients and some fine detail in luma and chroma.
fn natural(width: u16, height: u16, aspect: f32) -> Picture {
    let (w, h) = (usize::from(width), usize::from(height));
    let mut y = Vec::with_capacity(w * h);
    for row in 0..h {
        for col in 0..w {
            let (fx, fy) = (col as f64 / w as f64, row as f64 / h as f64);
            // A 3-pixel checker of 20 levels gives the fine detail a blur or a shift would lose.
            let fine = if (col / 3 + row / 3) % 2 == 0 {
                0.0
            } else {
                20.0
            };
            let v = 40.0 + 110.0 * fx + 40.0 * (fy * 9.0).sin() * (fx * 5.0).cos() + fine;
            y.push(v.round().clamp(16.0, 235.0) as u8);
        }
    }
    let mut uv = Vec::with_capacity(w * h / 2);
    for row in 0..h / 2 {
        for col in 0..w / 2 {
            let (fx, fy) = (col as f64 / (w / 2) as f64, row as f64 / (h / 2) as f64);
            uv.push((128.0 + 40.0 * (fx * 4.0).sin()).round() as u8);
            uv.push((128.0 - 40.0 * (fy * 3.0).cos()).round() as u8);
        }
    }
    Picture::from_nv12(7, 1, width, height, aspect, y, uv).unwrap()
}

/// Columns and rows of the block pattern.
const COLS: usize = 8;
const ROWS: usize = 4;

/// Y, Cb and Cr of block (`bx`, `by`): every block differs from its neighbours in all three, and Cb and Cr move in
/// different directions, so swapped chroma, a shifted or cropped scale, or another colour matrix shows.
fn block(bx: usize, by: usize) -> (u8, u8, u8) {
    let i = by * COLS + bx;
    let y = 50 + (i * 37 % 150) as u8;
    let cb = 100 + (i * 13 % 56) as u8;
    let cr = 156 - (i * 23 % 56) as u8;
    (y, cb, cr)
}

/// A 640×360 picture of 8×4 flat blocks (80×90 pixels each, 40×45 in chroma).
fn blocks() -> Picture {
    let (w, h) = (640, 360);
    let mut y = vec![0u8; w * h];
    let mut uv = vec![0u8; w * h / 2];
    for row in 0..h {
        for col in 0..w {
            y[row * w + col] = block(col * COLS / w, row * ROWS / h).0;
        }
    }
    for row in 0..h / 2 {
        for col in 0..w / 2 {
            let (_, cb, cr) = block(col * 2 * COLS / w, row * 2 * ROWS / h);
            uv[row * w + col * 2] = cb;
            uv[row * w + col * 2 + 1] = cr;
        }
    }
    Picture::from_nv12(0, 0, 640, 360, 16.0 / 9.0, y, uv).unwrap()
}

/// RGB of a video-range BT.601 Y'CbCr colour, clamped to 0..=255.
fn bt601(y: u8, cb: u8, cr: u8) -> [u8; 3] {
    let (y, cb, cr) = (
        f64::from(y) - 16.0,
        f64::from(cb) - 128.0,
        f64::from(cr) - 128.0,
    );
    let c = |v: f64| v.round().clamp(0.0, 255.0) as u8;
    [
        c(1.164 * y + 1.596 * cr),
        c(1.164 * y - 0.392 * cb - 0.813 * cr),
        c(1.164 * y + 2.017 * cb),
    ]
}

fn mean_abs_diff(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    a.iter()
        .zip(b)
        .map(|(x, y)| f64::from(x.abs_diff(*y)))
        .sum::<f64>()
        / a.len() as f64
}

#[test]
fn sizes_follow_the_display_aspect() {
    let cases = [
        (640, 360, 16.0 / 9.0, [(320, 180), (640, 360)]),
        (640, 480, 4.0 / 3.0, [(320, 240), (640, 480)]),
        (640, 1280, 0.5, [(320, 640), (640, 1280)]),
    ];
    let mut enc = WebpEncoder::new();
    for (w, h, aspect, outs) in cases {
        let picture = natural(w, h, aspect);
        for (ow, oh) in outs {
            let still = enc.encode(&picture, ow, 70).unwrap();
            assert_eq!((still.width, still.height), (ow, oh), "{w}×{h} at {ow}");
            assert_eq!(
                info(&still.bytes),
                Some((usize::from(ow), usize::from(oh))),
                "{w}×{h} at {ow}: header"
            );
        }
    }
    // A picture whose pixels are not square: 704×480 shown at 16:9 gives 320×180 and 640×360.
    let anamorphic = natural(704, 480, 16.0 / 9.0);
    let still = enc.encode(&anamorphic, 640, 70).unwrap();
    assert_eq!(info(&still.bytes), Some((640, 360)));
}

#[test]
fn media_type_is_webp_and_the_bytes_are_a_webp_file() {
    let still = WebpEncoder::new()
        .encode(&natural(640, 360, 16.0 / 9.0), 320, 60)
        .unwrap();
    assert_eq!(still.media_type, "image/webp");
    assert_eq!(&still.bytes[..4], b"RIFF");
    assert_eq!(&still.bytes[8..16], b"WEBPVP8 ");
}

#[test]
fn same_input_gives_the_same_bytes_from_any_instance() {
    let picture = natural(640, 360, 16.0 / 9.0);
    let mut first = WebpEncoder::new();
    let mut second = WebpEncoder::default();
    for (width, quality) in [(320, 60), (640, 70)] {
        let a = first.encode(&picture, width, quality).unwrap();
        let b = first.encode(&picture, width, quality).unwrap();
        let c = second.encode(&picture, width, quality).unwrap();
        assert_eq!(a, b);
        assert_eq!(a, c);
    }
    // And from a clone of the picture on another thread.
    let copy = picture.clone();
    let other = std::thread::spawn(move || WebpEncoder::new().encode(&copy, 320, 60).unwrap())
        .join()
        .unwrap();
    assert_eq!(other, first.encode(&picture, 320, 60).unwrap());
}

#[test]
fn quality_bounds() {
    let picture = natural(640, 360, 16.0 / 9.0);
    let mut enc = WebpEncoder::new();
    let low = enc.encode(&picture, 320, 0).unwrap();
    let high = enc.encode(&picture, 320, 100).unwrap();
    assert!(low.bytes.len() < high.bytes.len());
    assert!(matches!(
        enc.encode(&picture, 320, 101).unwrap_err(),
        VisionError::Unsupported(_)
    ));
    assert!(matches!(
        enc.encode(&picture, 320, 255).unwrap_err(),
        VisionError::Unsupported(_)
    ));
}

#[test]
fn width_zero_and_enlarging_are_bad_geometry() {
    let picture = natural(640, 360, 16.0 / 9.0);
    let mut enc = WebpEncoder::new();
    assert_eq!(
        enc.encode(&picture, 0, 70).unwrap_err(),
        VisionError::BadGeometry
    );
    // Wider than the picture.
    assert_eq!(
        enc.encode(&picture, 642, 70).unwrap_err(),
        VisionError::BadGeometry
    );
    // As wide, but taller than the picture once the aspect is applied.
    let squeezed = natural(640, 360, 1.0);
    assert_eq!(
        enc.encode(&squeezed, 640, 70).unwrap_err(),
        VisionError::BadGeometry
    );
    // An aspect whose height overflows u16.
    let thin = natural(640, 360, 1e-6);
    assert_eq!(
        enc.encode(&thin, 320, 70).unwrap_err(),
        VisionError::BadGeometry
    );
    // Small and odd widths work: 1 wide gives the minimum height of 2, but that is not taller than the picture.
    let tiny = enc.encode(&picture, 1, 70).unwrap();
    assert_eq!((tiny.width, tiny.height), (1, 2));
    assert_eq!(info(&tiny.bytes), Some((1, 2)));
    let odd = enc.encode(&picture, 321, 70).unwrap();
    assert_eq!(info(&odd.bytes), Some((321, 180)));
}

/// Tolerances of the 1:1 test at quality 90: mean absolute difference per plane, in 8-bit levels.
const ONE_TO_ONE_LUMA: f64 = 2.0;
const ONE_TO_ONE_CHROMA: f64 = 1.0;

#[test]
fn a_one_to_one_encode_matches_the_source() {
    let picture = natural(640, 360, 16.0 / 9.0);
    let still = WebpEncoder::new().encode(&picture, 640, 90).unwrap();
    let decoded = decode_yuv(&still.bytes).unwrap();
    let (y, uv) = picture.to_nv12();
    let (u, v) = split_chroma(&uv);
    let (dy, du, dv) = (
        mean_abs_diff(&decoded.y, &y),
        mean_abs_diff(&decoded.u, &u),
        mean_abs_diff(&decoded.v, &v),
    );
    assert!(
        dy <= ONE_TO_ONE_LUMA && du <= ONE_TO_ONE_CHROMA && dv <= ONE_TO_ONE_CHROMA,
        "mean differences Y {dy:.2}, U {du:.2}, V {dv:.2}"
    );
    // A one-pixel shift of the source differs by far more than the encode does, so the check would see one.
    let shifted: Vec<u8> = y
        .as_chunks::<640>()
        .0
        .iter()
        .flat_map(|r| r[1..].iter().chain(&r[..1]).copied().collect::<Vec<_>>())
        .collect();
    let ds = mean_abs_diff(&decoded.y, &shifted);
    println!("1:1 at 90: Y {dy:.3}, U {du:.3}, V {dv:.3}; against a 1-pixel shift Y {ds:.3}");
    assert!(ds > 3.0 * dy);
}

/// Tolerance of the pattern test: each channel of a block centre's RGB, in 8-bit levels.
const PATTERN_RGB: u8 = 6;

#[test]
fn a_320_encode_keeps_the_block_pattern_and_its_colours() {
    let still = WebpEncoder::new().encode(&blocks(), 320, 80).unwrap();
    let (w, h, rgb) = decode_rgb(&still.bytes).unwrap();
    assert_eq!((w, h), (320, 180));
    // Blocks are 40×45 at 320 wide; their centres are well away from the edges (and from chroma upsampling there).
    for by in 0..ROWS {
        for bx in 0..COLS {
            let (x, y) = (bx * 40 + 20, by * 45 + 22);
            let at = (y * w + x) * 3;
            let got = [rgb[at], rgb[at + 1], rgb[at + 2]];
            let (yy, cb, cr) = block(bx, by);
            let want = bt601(yy, cb, cr);
            assert!(
                got.iter()
                    .zip(want)
                    .all(|(g, w)| g.abs_diff(w) <= PATTERN_RGB),
                "block ({bx}, {by}) at ({x}, {y}): got {got:?}, want {want:?}"
            );
        }
    }
}

#[test]
fn odd_heights_need_the_rounded_up_chroma_rows() {
    // libwebp reads ceil(height / 2) chroma rows: 2 for a height of 3. One row would let it read past `u` and `v`.
    let short = |rows: usize| super::libwebp::Yuv420 {
        width: 4,
        height: 3,
        y: vec![128; 12],
        u: vec![128; 2 * rows],
        v: vec![128; 2 * rows],
    };
    assert!(super::libwebp::encode(&mut short(1), 70.0, 4).is_err());
    let bytes = super::libwebp::encode(&mut short(2), 70.0, 4).unwrap();
    assert_eq!(info(&bytes), Some((4, 3)));
}

#[test]
fn sides_above_libwebps_limit_are_unsupported() {
    // 16384×2 (49 KB of planes) asked for at its own width: one more than libwebp's 16383.
    let wide = Picture::from_nv12(
        0,
        0,
        16384,
        2,
        8192.0,
        vec![128; 16384 * 2],
        vec![128; 16384],
    )
    .unwrap();
    assert!(matches!(
        WebpEncoder::new().encode(&wide, 16384, 70).unwrap_err(),
        VisionError::Unsupported(_)
    ));
    // At the limit it encodes.
    let at_limit = WebpEncoder::new().encode(&wide, 16383, 70).unwrap();
    assert_eq!(info(&at_limit.bytes), Some((16383, 2)));
}
