//! The subject crop of an object snapshot: the part of the analysis picture around the
//! incident's boxes, cut from the same picture and encoded beside the snapshot's two widths, so a 96 px list row shows
//! the car or the dog rather than the whole yard.
//!
//! The rule, in the picture's display units:
//! 1. Start from the union of the boxes of the members active at the snapshot's detector run, or of every member
//!    measured at that run when none is active (the image thread chooses them: [`subject_crop`] takes the boxes given).
//! 2. Pad it by 25% of its size on each side.
//! 3. Grow it to 16:9 around its centre.
//! 4. Grow it to at least one third of the picture's width.
//! 5. Move it inside the picture, never shrinking it at an edge.
//! 6. Round its edges and size to even pixels, which the 4:2:0 planes need, so it is within a pixel of 16:9.
//! 7. Give up (no crop) when that even crop is wider than 80% of the picture's width or taller than 80% of its height,
//!    in whole pixels: the whole picture already shows the subject. On a 16:9 picture the two tests are the same.
//!
//! On a 640×360 picture the smallest crop is 214×120 and the largest 512×288. The crop is encoded at its own width,
//! capped at 320, with the snapshot's quality.

use sw_geom::Rect;
use sw_vision::Picture;

/// Padding on each side, as a fraction of the union's width or height.
const PAD: f64 = 0.25;
/// The crop's display aspect.
const ASPECT: f64 = 16.0 / 9.0;
/// The smallest crop, as a fraction of the picture's width.
const MIN_WIDTH: f64 = 1.0 / 3.0;
/// The largest crop, as a fraction of the picture's width and of its height (4/5), compared in whole pixels.
const MAX_SIZE_NUM: u32 = 4;
const MAX_SIZE_DEN: u32 = 5;
/// The widest stored crop.
pub(crate) const MAX_ENCODE_WIDTH: u16 = 320;

/// A crop in pixels of the analysis picture; every value is even.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Crop {
    pub(crate) x: u16,
    pub(crate) y: u16,
    pub(crate) w: u16,
    pub(crate) h: u16,
}

impl Crop {
    /// The crop as fractions of a `width`×`height` picture.
    pub(crate) fn region(self, width: u16, height: u16) -> Rect {
        let (pw, ph) = (f32::from(width), f32::from(height));
        Rect {
            x: f32::from(self.x) / pw,
            y: f32::from(self.y) / ph,
            w: f32::from(self.w) / pw,
            h: f32::from(self.h) / ph,
        }
    }

    /// The width to encode the crop at: its own, at most [`MAX_ENCODE_WIDTH`].
    pub(crate) fn encode_width(self) -> u16 {
        self.w.min(MAX_ENCODE_WIDTH)
    }
}

/// The subject crop of a `width`×`height` picture shown at display `aspect`, from the snapshot's boxes (fractions of
/// the picture); `None` when there is no usable box, the picture's geometry is unusable, or the crop would be too
/// large to be worth storing.
pub(crate) fn subject_crop(boxes: &[Rect], width: u16, height: u16, aspect: f32) -> Option<Crop> {
    let a = f64::from(aspect);
    if !a.is_finite() || a <= 0.0 || width < 2 || height < 2 {
        return None;
    }
    let mut union: Option<[f64; 4]> = None;
    for b in boxes {
        let [x, y, w, h] = [b.x, b.y, b.w, b.h].map(f64::from);
        if ![x, y, w, h].iter().all(|v| v.is_finite()) || w <= 0.0 || h <= 0.0 {
            continue;
        }
        let edges = [
            x.clamp(0.0, 1.0),
            y.clamp(0.0, 1.0),
            (x + w).clamp(0.0, 1.0),
            (y + h).clamp(0.0, 1.0),
        ];
        union = Some(match union {
            None => edges,
            Some([l, t, r, b]) => [
                l.min(edges[0]),
                t.min(edges[1]),
                r.max(edges[2]),
                b.max(edges[3]),
            ],
        });
    }
    let [l, t, r, b] = union?;
    if r <= l || b <= t {
        return None;
    }
    // Display units: the picture is `a` wide and 1 high.
    let (cx, cy) = ((l + r) / 2.0 * a, (t + b) / 2.0);
    let mut w = (r - l) * a * (1.0 + 2.0 * PAD);
    let mut h = (b - t) * (1.0 + 2.0 * PAD);
    if w / h < ASPECT {
        w = h * ASPECT;
    } else {
        h = w / ASPECT;
    }
    let min_w = a * MIN_WIDTH;
    if w < min_w {
        w = min_w;
        h = w / ASPECT;
    }
    let x0 = (cx - w / 2.0).clamp(0.0, (a - w).max(0.0));
    let y0 = (cy - h / 2.0).clamp(0.0, (1.0 - h).max(0.0));
    // To pixels, rounded to even values and kept inside the picture.
    let (sx, sy) = (f64::from(width) / a, f64::from(height));
    let pw = even(w * sx).clamp(2, even_floor(width));
    let ph = even(h * sy).clamp(2, even_floor(height));
    // The limit, on the final even crop in whole pixels: wider than 80% of the width or taller than 80% of the height.
    let over = |crop: u16, picture: u16| {
        u32::from(crop) * MAX_SIZE_DEN > u32::from(picture) * MAX_SIZE_NUM
    };
    if over(pw, width) || over(ph, height) {
        return None;
    }
    let px = even(x0 * sx).min(width - pw);
    let py = even(y0 * sy).min(height - ph);
    Some(Crop {
        x: px,
        y: py,
        w: pw,
        h: ph,
    })
}

/// `v` rounded to the nearest even integer, at least 0 and at most `u16::MAX - 1`.
fn even(v: f64) -> u16 {
    let pairs = (v / 2.0).round().clamp(0.0, f64::from(u16::MAX / 2));
    // In 0..=u16::MAX / 2 after the clamp, so the conversion cannot truncate.
    (pairs as u16) * 2
}

fn even_floor(v: u16) -> u16 {
    v & !1
}

/// The crop as a picture of its own, at the source's time and pixel aspect; `None` if it is not inside the picture or
/// not even.
pub(crate) fn cut(picture: &Picture, crop: Crop) -> Option<Picture> {
    picture.crop(crop.x, crop.y, crop.w, crop.h).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: u16 = 640;
    const H: u16 = 360;
    const A: f32 = 16.0 / 9.0;

    /// A box from pixel edges of the 640×360 picture.
    fn px(left: f32, top: f32, right: f32, bottom: f32) -> Rect {
        Rect {
            x: left / 640.0,
            y: top / 360.0,
            w: (right - left) / 640.0,
            h: (bottom - top) / 360.0,
        }
    }

    fn crop(x: u16, y: u16, w: u16, h: u16) -> Option<Crop> {
        Some(Crop { x, y, w, h })
    }

    #[test]
    fn a_small_box_in_the_middle_is_padded_grown_to_16_9_and_centred() {
        // 160×96, padded to 240×144, grown to 256×144 around (320, 180).
        let b = px(240.0, 132.0, 400.0, 228.0);
        assert_eq!(subject_crop(&[b], W, H, A), crop(192, 108, 256, 144));
        let region = crop(192, 108, 256, 144).unwrap().region(W, H);
        assert_eq!(
            (region.x, region.y, region.w, region.h),
            (0.3, 0.3, 0.4, 0.4)
        );
    }

    #[test]
    fn a_box_at_an_edge_or_a_corner_moves_the_crop_inside_without_shrinking_it() {
        // The same 160×96 box against each edge and in the bottom-right corner.
        let cases = [
            (px(0.0, 132.0, 160.0, 228.0), crop(0, 108, 256, 144)),
            (px(480.0, 132.0, 640.0, 228.0), crop(384, 108, 256, 144)),
            (px(240.0, 0.0, 400.0, 96.0), crop(192, 0, 256, 144)),
            (px(240.0, 264.0, 400.0, 360.0), crop(192, 216, 256, 144)),
            (px(480.0, 264.0, 640.0, 360.0), crop(384, 216, 256, 144)),
            (px(0.0, 0.0, 160.0, 96.0), crop(0, 0, 256, 144)),
        ];
        for (b, want) in cases {
            assert_eq!(subject_crop(&[b], W, H, A), want, "{b:?}");
        }
    }

    #[test]
    fn two_boxes_far_apart_make_a_union_too_wide_for_a_crop() {
        let left = px(32.0, 144.0, 96.0, 216.0);
        let right = px(544.0, 144.0, 608.0, 216.0);
        assert_eq!(subject_crop(&[left, right], W, H, A), None);
        // Each alone has one.
        assert!(subject_crop(&[left], W, H, A).is_some());
        // Two boxes near each other: the crop covers their union.
        let near = px(200.0, 150.0, 260.0, 210.0);
        let other = px(380.0, 150.0, 440.0, 210.0);
        // Union 240×60, padded 360×90, grown to 360×202.5 around (320, 180): 360×202 from (140, 78).
        assert_eq!(
            subject_crop(&[near, other], W, H, A),
            crop(140, 78, 360, 202)
        );
    }

    #[test]
    fn the_80_percent_limit_is_on_the_padded_crop() {
        // 340 px wide pads to 510 (under 512) and grows to 510×286.9: a crop. 344 pads to 516: none.
        assert_eq!(
            subject_crop(&[px(151.0, 170.0, 491.0, 190.0)], W, H, A),
            crop(66, 36, 510, 286)
        );
        assert_eq!(
            subject_crop(&[px(148.0, 170.0, 492.0, 190.0)], W, H, A),
            None
        );
        // A tall box: 196 px high pads to 294, over 80% of 360 (288).
        assert_eq!(
            subject_crop(&[px(300.0, 82.0, 340.0, 278.0)], W, H, A),
            None
        );
    }

    /// The limit holds on the final even crop, in whole pixels, so the boundary lands as the
    /// rule says whatever the rounding before it.
    #[test]
    fn the_80_percent_limit_holds_on_the_final_even_pixels() {
        // A box exactly 8/15 of the width pads to exactly 80% (512 px), which is not wider than 80%: a crop, though
        // 8/15 as f32 is a little over.
        let b = Rect {
            x: 0.2,
            y: 0.3,
            w: 8.0 / 15.0,
            h: 0.1,
        };
        assert_eq!(
            subject_crop(&[b], W, H, A).map(|c| (c.w, c.h)),
            Some((512, 288))
        );
        // On a 3:1 picture of 640×214 (square pixels), a padded height of 79.95% (171.1 px) rounds to an even 172 px,
        // 80.4% of 214: none. A padded height of 79% (169.1 px) rounds to 170, 79.4%: a crop.
        let aspect = 640.0 / 214.0;
        let tall = |padded: f32| Rect {
            x: 0.45,
            y: (1.0 - padded / 1.5) / 2.0,
            w: 0.05,
            h: padded / 1.5,
        };
        assert_eq!(subject_crop(&[tall(0.7995)], 640, 214, aspect), None);
        assert_eq!(
            subject_crop(&[tall(0.79)], 640, 214, aspect).map(|c| c.h),
            Some(170)
        );
    }

    #[test]
    fn a_tiny_box_gets_the_smallest_crop_not_a_blown_up_one() {
        // 6.4×3.6 around (323.2, 181.8): one third of the width, 213.3×120, rounds to 214×120.
        let b = Rect {
            x: 0.5,
            y: 0.5,
            w: 0.01,
            h: 0.01,
        };
        assert_eq!(subject_crop(&[b], W, H, A), crop(216, 122, 214, 120));
        assert_eq!(crop(216, 122, 214, 120).unwrap().encode_width(), 214);
    }

    #[test]
    fn a_box_wider_than_16_9_grows_in_height_and_a_taller_one_in_width() {
        // 320×36 pads to 480×54 and grows to 480×270 around (288, 181).
        assert_eq!(
            subject_crop(&[px(128.0, 163.0, 448.0, 199.0)], W, H, A),
            crop(48, 46, 480, 270)
        );
        assert_eq!(crop(48, 46, 480, 270).unwrap().encode_width(), 320);
        // 32×144 pads to 48×216 and grows to 384×216 around (304, 180).
        assert_eq!(
            subject_crop(&[px(288.0, 108.0, 320.0, 252.0)], W, H, A),
            crop(112, 72, 384, 216)
        );
    }

    #[test]
    fn every_crop_is_even_inside_the_picture_near_16_9_and_within_its_limits() {
        let mut crops = 0;
        for i in 0..40 {
            for j in 0..30 {
                for size in [0.005_f32, 0.05, 0.2, 0.4] {
                    let b = Rect {
                        x: i as f32 / 40.0,
                        y: j as f32 / 30.0,
                        w: size,
                        h: size * 1.3,
                    };
                    let Some(c) = subject_crop(&[b], W, H, A) else {
                        continue;
                    };
                    crops += 1;
                    for v in [c.x, c.y, c.w, c.h] {
                        assert_eq!(v % 2, 0, "{c:?}");
                    }
                    assert!(c.x + c.w <= W && c.y + c.h <= H, "{c:?}");
                    assert!((214..=512).contains(&c.w), "{c:?}");
                    // Within a pixel of 16:9 on each side.
                    let ideal_h = f32::from(c.w) * 9.0 / 16.0;
                    assert!((f32::from(c.h) - ideal_h).abs() <= 2.0, "{c:?}");
                }
            }
        }
        assert!(crops > 3_000, "{crops}");
    }

    #[test]
    fn no_usable_box_or_picture_gives_no_crop() {
        let b = px(240.0, 132.0, 400.0, 228.0);
        assert_eq!(subject_crop(&[], W, H, A), None);
        let empty = Rect {
            x: 0.5,
            y: 0.5,
            w: 0.0,
            h: 0.1,
        };
        let nan = Rect {
            x: f32::NAN,
            y: 0.5,
            w: 0.1,
            h: 0.1,
        };
        assert_eq!(subject_crop(&[empty, nan], W, H, A), None);
        // A bad box beside a good one is skipped.
        assert_eq!(
            subject_crop(&[nan, b], W, H, A),
            subject_crop(&[b], W, H, A)
        );
        assert_eq!(subject_crop(&[b], W, H, f32::NAN), None);
        assert_eq!(subject_crop(&[b], W, H, 0.0), None);
        assert_eq!(subject_crop(&[b], 0, H, A), None);
    }

    #[test]
    fn a_smaller_picture_scales_the_same_rule() {
        // 320×180: the middle box gives the same region at half the pixels.
        let b = px(240.0, 132.0, 400.0, 228.0);
        assert_eq!(subject_crop(&[b], 320, 180, A), crop(96, 54, 128, 72));
    }

    /// A picture whose every luma byte says where it is and every chroma pair names its chroma row and column.
    fn pattern(width: u16, height: u16) -> Picture {
        let (w, h) = (usize::from(width), usize::from(height));
        let y: Vec<u8> = (0..w * h)
            .map(|i| ((i % w) * 7 + (i / w) * 13) as u8)
            .collect();
        let uv: Vec<u8> = (0..w * h / 2)
            .map(|i| {
                let (row, col) = (i / w, i % w);
                if col % 2 == 0 {
                    (col / 2) as u8
                } else {
                    row as u8
                }
            })
            .collect();
        Picture::from_nv12(77, 5, width, height, 16.0 / 9.0, y, uv).unwrap()
    }

    #[test]
    fn the_cut_picture_holds_exactly_the_crops_pixels() {
        let source = pattern(W, H);
        let c = Crop {
            x: 192,
            y: 108,
            w: 256,
            h: 144,
        };
        let cut = cut(&source, c).unwrap();
        assert_eq!(
            (cut.width(), cut.height(), cut.at_us(), cut.sequence()),
            (256, 144, 77, 5)
        );
        assert!((cut.aspect() - 16.0 / 9.0).abs() < 1e-6);
        let (y, uv) = cut.to_nv12();
        for row in 0..144 {
            for col in 0..256 {
                let (sr, sc) = (row + 108, col + 192);
                assert_eq!(y[row * 256 + col], (sc * 7 + sr * 13) as u8);
            }
        }
        for row in 0..72 {
            for pair in 0..128 {
                let (cb, cr) = (uv[row * 256 + pair * 2], uv[row * 256 + pair * 2 + 1]);
                assert_eq!((cb, cr), ((pair + 96) as u8, (row + 54) as u8));
            }
        }
        // The smallest crop keeps its 214×120 pixel aspect.
        let small = super::cut(
            &source,
            Crop {
                x: 0,
                y: 0,
                w: 214,
                h: 120,
            },
        )
        .unwrap();
        assert!((small.aspect() - 214.0 / 120.0).abs() < 1e-5);
        // Outside the picture or odd: none.
        for bad in [
            Crop {
                x: 400,
                y: 0,
                w: 256,
                h: 144,
            },
            Crop {
                x: 1,
                y: 0,
                w: 256,
                h: 144,
            },
        ] {
            assert!(super::cut(&source, bad).is_none());
        }
    }

    // ---- Size measurement (ignored) ----

    /// A deterministic pseudo-random byte stream (64-bit LCG, high bits).
    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self) -> u8 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 56) as u8
        }
    }

    /// Value noise: a random lattice every `cell` pixels, interpolated bilinearly.
    fn value_noise(rng: &mut Lcg, w: usize, h: usize, cell: usize) -> Vec<f32> {
        let (gw, gh) = (w / cell + 2, h / cell + 2);
        let grid: Vec<f32> = (0..gw * gh)
            .map(|_| f32::from(rng.next()) / 255.0)
            .collect();
        let mut out = vec![0.0; w * h];
        for y in 0..h {
            for x in 0..w {
                let (gx, gy) = (x / cell, y / cell);
                let (fx, fy) = (
                    (x % cell) as f32 / cell as f32,
                    (y % cell) as f32 / cell as f32,
                );
                let g = |i: usize, j: usize| grid[j * gw + i];
                let top = g(gx, gy) * (1.0 - fx) + g(gx + 1, gy) * fx;
                let bottom = g(gx, gy + 1) * (1.0 - fx) + g(gx + 1, gy + 1) * fx;
                out[y * w + x] = top * (1.0 - fy) + bottom * fy;
            }
        }
        out
    }

    /// A synthetic 640×360 scene: textured ground in three octaves, a smooth sky band, a finer-textured object in
    /// `object` (pixel edges), and per-pixel sensor noise; `night` darkens it and lowers the contrast.
    fn scene(seed: u64, object: [usize; 4], night: bool) -> Picture {
        let (w, h) = (640usize, 360usize);
        let mut rng = Lcg(seed);
        let coarse = value_noise(&mut rng, w, h, 64);
        let mid = value_noise(&mut rng, w, h, 16);
        let fine = value_noise(&mut rng, w, h, 4);
        let detail = value_noise(&mut rng, w, h, 2);
        let (base, contrast, noise) = if night {
            (24.0, 40.0, 3.0)
        } else {
            (60.0, 150.0, 5.0)
        };
        let [ox0, oy0, ox1, oy1] = object;
        let mut y = vec![0u8; w * h];
        for row in 0..h {
            for col in 0..w {
                let i = row * w + col;
                let sky = row < h / 4;
                let mut v = if sky {
                    0.7 + 0.1 * coarse[i]
                } else {
                    0.45 * coarse[i] + 0.3 * mid[i] + 0.25 * fine[i]
                };
                if (ox0..ox1).contains(&col) && (oy0..oy1).contains(&row) {
                    v = 0.25 + 0.5 * detail[i] + 0.25 * mid[i];
                }
                let n = (f32::from(rng.next()) / 255.0 - 0.5) * 2.0 * noise;
                y[i] = (base + contrast * v + n).clamp(16.0, 235.0) as u8;
            }
        }
        let mut uv = vec![128u8; w * h / 2];
        for row in 0..h / 2 {
            for pair in 0..w / 2 {
                let i = row * 2 * w + pair * 2;
                let c = coarse[i];
                uv[row * w + pair * 2] = (118.0 + 20.0 * c) as u8;
                uv[row * w + pair * 2 + 1] = (134.0 - 16.0 * c) as u8;
            }
        }
        Picture::from_nv12(0, 0, 640, 360, 16.0 / 9.0, y, uv).unwrap()
    }

    /// Sizes of the subject crop beside the snapshot's pair, and the crop's time (choosing, cutting and encoding it), on
    /// synthetic scenes (never camera footage): four object sizes from a distant person to a near car, by day and by
    /// night, five seeds each. Times are provisional when other work shares the machine (the `uptime` is recorded).
    /// Writes `subject-sizes.json` to
    /// `SW_TEST_OUT` when it is set, and prints the table. Run with
    /// `cargo test --offline --release -p sw-analysis --lib outputs::subject::tests::measure -- --ignored --nocapture`.
    #[test]
    #[ignore = "measurement; run by hand"]
    fn measure_subject_crop_sizes() {
        use sw_vision::{StillEncoder, WebpEncoder};
        let objects: [(&str, [usize; 4]); 4] = [
            ("distant person 24x56", [400, 200, 424, 256]),
            ("person 64x90", [300, 170, 364, 260]),
            ("car 160x96", [240, 200, 400, 296]),
            ("near car 300x160", [170, 150, 470, 310]),
        ];
        let mut enc = WebpEncoder::new();
        let mut rows = Vec::new();
        for night in [false, true] {
            for (name, object) in objects {
                let (mut pair, mut crop_bytes, mut size) = (0usize, 0usize, (0u16, 0u16, 0u16));
                let mut crop_time = std::time::Duration::ZERO;
                let seeds = 5;
                for seed in 0..seeds {
                    let picture = scene(seed + 1, object, night);
                    for width in [640, 320] {
                        pair += enc.encode(&picture, width, 70).unwrap().bytes.len();
                    }
                    let [x0, y0, x1, y1] = object.map(|v| v as f32);
                    let b = px(x0, y0, x1, y1);
                    let started = std::time::Instant::now();
                    let c = subject_crop(&[b], 640, 360, A).unwrap();
                    let still = enc
                        .encode(&cut(&picture, c).unwrap(), c.encode_width(), 70)
                        .unwrap();
                    crop_time += started.elapsed();
                    crop_bytes += still.bytes.len();
                    size = (c.w, still.width, still.height);
                }
                let n = seeds as f64 * 1000.0;
                let (pair_kb, crop_kb) = (pair as f64 / n, crop_bytes as f64 / n);
                let crop_ms = crop_time.as_secs_f64() * 1000.0 / seeds as f64;
                println!(
                    "{:5} {name:22} crop {}px wide, stored {}x{}: pair {pair_kb:.1} KB, crop {crop_kb:.1} KB ({:.0}% of the pair), {crop_ms:.2} ms",
                    if night { "night" } else { "day" },
                    size.0,
                    size.1,
                    size.2,
                    100.0 * crop_kb / pair_kb
                );
                rows.push(serde_json::json!({
                    "light": if night { "night" } else { "day" },
                    "object": name,
                    "crop_width": size.0,
                    "stored": [size.1, size.2],
                    "pair_kb": pair_kb,
                    "crop_kb": crop_kb,
                    "crop_ms": crop_ms,
                }));
            }
        }
        let uptime = std::process::Command::new("uptime")
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        println!("{uptime}");
        rows.push(serde_json::json!({ "uptime": uptime }));
        if let Some(dir) = std::env::var_os("SW_TEST_OUT") {
            let path = std::path::Path::new(&dir).join("subject-sizes.json");
            std::fs::write(&path, serde_json::to_string_pretty(&rows).unwrap()).unwrap();
            println!("wrote {}", path.display());
        }
    }

    /// The cost of motion snapshots on a windy night, on the real step and encoder (never camera footage). One
    /// simulated hour at 10 pictures a second of a 640×360 night scene where three branches sway in gusts: each gust
    /// lasts 0.5 to 12 s and the next comes 1 to 30 s later (a deterministic draw). The camera step (motion,
    /// incidents, the snapshot chooser) asks for snapshots as it would on the server; every ask is encoded at 640 and
    /// 320 with its subject crop. Counts the motion incidents published and dropped, the snapshots kept (of published
    /// incidents) and let go (of dropped intervals), and their sizes. Writes `motion-snapshot-cost.json` to
    /// `SW_TEST_OUT` when it is set, and prints the figures. Run with
    /// `cargo test --offline -p sw-analysis --lib outputs::subject::tests::measure_motion -- --ignored --nocapture`.
    #[test]
    #[ignore = "measurement; run by hand"]
    fn measure_motion_snapshot_cost() {
        use crate::camera::{CameraConfig, CameraStep};
        use std::collections::HashMap;
        use sw_cadence::Schedule;
        use sw_geom::CellMask;
        use sw_incident::{IncidentEvent, IncidentSettings, PreviewPolicy, SnapshotPolicy};
        use sw_motion::{GRID_H, GRID_W, Luma, MotionParams};
        use sw_track::report::ReportSettings;
        use sw_track::rider::RiderSettings;
        use sw_track::tracker::TrackerSettings;
        use sw_vision::{StillEncoder, WebpEncoder};

        const SEC: i64 = 1_000_000;
        const MS: i64 = 1_000;
        let (w, h) = (640usize, 360usize);
        let base = scene(7, [0, 0, 0, 0], true);
        let (base_y, base_uv) = base.to_nv12();
        let mut step = CameraStep::new(CameraConfig {
            camera_index: 0,
            cameras: 1,
            schedule: Schedule::named("steady-2").unwrap(),
            aspect: A,
            motion: MotionParams::default(),
            motion_mask: CellMask::empty(GRID_W, GRID_H),
            detection_masks: Vec::new(),
            zones: Vec::new(),
            tracker: TrackerSettings::default(),
            riders: RiderSettings::default(),
            report: ReportSettings::default(),
            incidents: IncidentSettings {
                pre_roll_us: 5 * SEC,
                post_roll_us: 10 * SEC,
                max_len_us: 1_800 * SEC,
                motion_gap_us: 3 * SEC,
                motion_min_us: 2 * SEC,
                motion_max_us: 600 * SEC,
                activity_hold_us: 2 * SEC,
                motion_records: false,
                record_classes: sw_incident::RecordClasses::ANY,
            },
            snapshot: SnapshotPolicy::default(),
            preview: Some(PreviewPolicy::default()),
            left_zones: Vec::new(),
            tiles: 0,
            left_params: sw_motion::LeftObjectParams::default(),
            saved_left_states: Vec::new(),
        })
        .unwrap();
        let mut ids = 0u128;
        let mut new_id = || {
            ids += 1;
            uuid::Uuid::from_u128(ids)
        };
        // Gusts: (start, end) in µs over the hour.
        let mut rng = Lcg(20);
        let mut gusts = Vec::new();
        let mut t = 2 * SEC;
        while t < 3_600 * SEC {
            let len = 500 * MS + i64::from(rng.next()) * 11_500 * MS / 255;
            gusts.push((t, t + len));
            t += len + SEC + i64::from(rng.next()) * 29 * SEC / 255;
        }
        // Three branches in the upper half, each swaying between two places.
        let branches: [(usize, usize, usize, usize, usize); 3] = [
            (80, 40, 90, 50, 14),
            (300, 20, 120, 60, 18),
            (480, 60, 100, 70, 12),
        ];
        let mut enc = WebpEncoder::new();
        let mut asks: HashMap<uuid::Uuid, Vec<(usize, usize, usize)>> = HashMap::new();
        let (mut published, mut dropped) = (Vec::new(), Vec::new());
        let mut y = base_y.clone();
        let mut at = 0i64;
        while at < 3_600 * SEC {
            y.copy_from_slice(&base_y);
            if gusts.iter().any(|&(a, b)| (a..=b).contains(&at)) {
                let phase = (at / (300 * MS)) % 2 == 0;
                for &(x, top, bw, bh, sway) in &branches {
                    let x0 = if phase { x } else { x + sway };
                    for row in top..top + bh {
                        for col in x0..(x0 + bw).min(w) {
                            let i = row * w + col;
                            y[i] = y[i].saturating_add(40);
                        }
                    }
                }
            }
            let luma = Luma {
                data: &y,
                width: w,
                height: h,
                stride: w,
            };
            let out = step.picture(at, luma, &mut new_id).unwrap();
            if let Some(ask) = &out.step.snapshot {
                let picture =
                    Picture::from_nv12(at, 0, 640, 360, A, y.clone(), base_uv.clone()).unwrap();
                let pair: usize = [640, 320]
                    .iter()
                    .map(|&width| enc.encode(&picture, width, 70).unwrap().bytes.len())
                    .sum();
                let crop = ask
                    .motion
                    .and_then(|b| subject_crop(&[b], 640, 360, A))
                    .map_or(0, |c| {
                        enc.encode(&cut(&picture, c).unwrap(), c.encode_width(), 70)
                            .unwrap()
                            .bytes
                            .len()
                    });
                asks.entry(ask.incident)
                    .or_default()
                    .push((pair, crop, usize::from(crop > 0)));
            }
            for e in out.step.incidents {
                match e {
                    IncidentEvent::Motion(s) => published.push(s.id),
                    IncidentEvent::MotionDropped(id) => dropped.push(id),
                    _ => {}
                }
            }
            if let Some(ticket) = out.ticket {
                step.detections(&ticket, Vec::new(), &mut new_id);
            }
            at += 100 * MS;
        }
        let sum = |set: &[uuid::Uuid]| {
            set.iter()
                .flat_map(|id| asks.get(id).into_iter().flatten())
                .fold(
                    (0usize, 0usize, 0usize, 0usize),
                    |(n, p, c, k), &(pair, crop, has)| (n + 1, p + pair, c + crop, k + has),
                )
        };
        let (kept, pair_bytes, crop_bytes, crops) = sum(&published);
        let (let_go, _, _, _) = sum(&dropped);
        let kb = |b: usize, n: usize| b as f64 / n.max(1) as f64 / 1000.0;
        let per_hour_kb = (pair_bytes + crop_bytes) as f64 / 1000.0;
        println!(
            "{} gusts; {} motion incidents published, {} intervals dropped; {kept} snapshots kept ({:.2} an incident), {let_go} let go; pair {:.1} KB, crop {:.1} KB ({crops} of {kept} with a crop); {per_hour_kb:.0} KB an hour",
            gusts.len(),
            published.len(),
            dropped.len(),
            kept as f64 / published.len().max(1) as f64,
            kb(pair_bytes, kept),
            kb(crop_bytes, crops),
        );
        if let Some(dir) = std::env::var_os("SW_TEST_OUT") {
            let path = std::path::Path::new(&dir).join("motion-snapshot-cost.json");
            let json = serde_json::json!({
                "gusts": gusts.len(),
                "published": published.len(),
                "dropped": dropped.len(),
                "snapshots_kept": kept,
                "snapshots_let_go": let_go,
                "pair_kb": kb(pair_bytes, kept),
                "crop_kb": kb(crop_bytes, crops),
                "crops": crops,
                "kb_per_hour": per_hour_kb,
            });
            std::fs::write(&path, serde_json::to_string_pretty(&json).unwrap()).unwrap();
            println!("wrote {}", path.display());
        }
    }
}
