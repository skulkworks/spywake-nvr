//! What the clutter filter costs per picture at the sub stream size (640×360), with the filter off (the motion
//! detector without the filter: the filter adds only a copy of the regions) and at each level, and how much of a walker
//! it keeps among foliage and rain.
//!
//! The pictures are synthetic and made here: a textured background, a block of 32×64 pixels walking across every 14 s
//! (it starts in the first picture, so the place it starts from stays foreground for a while, as the old detector
//! always had it), and three scenes around it: foliage swaying in place over a fifth of the picture and rain (60
//! bright drops of 3×3 pixels a picture), foliage alone, and rain alone. Each level runs the same pictures through
//! [`MotionDetector::update`] (reduction included) at 20 pictures a second and times every call. The walker counts as
//! in view from 30 pixels in until it starts to leave, and as kept on a picture only when a kept box overlaps it (its
//! recall); a picture keeping a box that does not overlap the walker counts as clutter kept.
//!
//! Run in release, alone on the machine for numbers worth comparing:
//! `cargo run --release --offline --locked -p sw-motion --example clutter_cost [pictures]`. It prints one JSON object.

use std::time::Instant;

use sw_motion::{Clutter, Luma, MotionDetector, MotionParams};

const WIDTH: usize = 640;
const HEIGHT: usize = 360;
const FRAME_US: i64 = 50_000;

struct Lcg(u32);

impl Lcg {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        self.0 >> 8
    }
}

/// What is around the walker.
#[derive(Clone, Copy)]
struct Scene {
    name: &'static str,
    foliage: bool,
    rain: bool,
}

/// The walker's left edge in the `n`th picture, in pixels (off the picture from 608 on).
fn walker_x(n: usize) -> usize {
    (n * 3) % (WIDTH + 200)
}

/// The `n`th picture of `scene`.
fn draw(
    scene: Scene,
    n: usize,
    background: &[u8],
    leaves: &[(usize, i64)],
    rng: &mut Lcg,
    out: &mut [u8],
) {
    out.copy_from_slice(background);
    let at = n as i64 * FRAME_US;
    // Foliage: 8×8-pixel leaves swinging by 40 codes, each with its own period.
    if scene.foliage {
        for &(start, period) in leaves {
            let up = (at % period) < period / 2;
            for row in 0..8 {
                for p in &mut out[start + row * WIDTH..start + row * WIDTH + 8] {
                    *p = if up {
                        p.saturating_add(40)
                    } else {
                        p.saturating_sub(40)
                    };
                }
            }
        }
    }
    if scene.rain {
        for _ in 0..60 {
            let x = rng.next() as usize % (WIDTH - 3);
            let y = rng.next() as usize % (HEIGHT - 3);
            for row in 0..3 {
                out[(y + row) * WIDTH + x..(y + row) * WIDTH + x + 3].fill(230);
            }
        }
    }
    let x = walker_x(n);
    if x + 32 < WIDTH {
        for row in 160..224 {
            out[row * WIDTH + x..row * WIDTH + x + 32].fill(210);
        }
    }
}

fn main() {
    let pictures: usize = std::env::args()
        .nth(1)
        .and_then(|a| a.parse().ok())
        .unwrap_or(6_000);
    let mut rng = Lcg(7);
    let background: Vec<u8> = (0..WIDTH * HEIGHT)
        .map(|_| 50 + (rng.next() % 20) as u8)
        .collect();
    let mut leaves = Vec::new();
    for y in (40..200).step_by(8) {
        for x in (400..560).step_by(8) {
            leaves.push((y * WIDTH + x, 300_000 + i64::from(rng.next() % 700_000)));
        }
    }
    let mut frame = vec![0_u8; WIDTH * HEIGHT];

    let scenes = [
        Scene {
            name: "foliage and rain",
            foliage: true,
            rain: true,
        },
        Scene {
            name: "foliage",
            foliage: true,
            rain: false,
        },
        Scene {
            name: "rain",
            foliage: false,
            rain: true,
        },
    ];
    let mut out = Vec::new();
    for scene in scenes {
        let mut results = Vec::new();
        for level in [Clutter::Off, Clutter::Normal, Clutter::Strong] {
            let mut det = MotionDetector::new(MotionParams {
                clutter: level,
                ..MotionParams::default()
            })
            .expect("the default parameters are valid");
            let mut rng = Lcg(9);
            let mut times = Vec::with_capacity(pictures);
            let (mut with_regions, mut with_subjects) = (0_usize, 0_usize);
            let (mut walker, mut walker_kept, mut clutter_kept) = (0_usize, 0_usize, 0_usize);
            // Clutter kept once the first 20 s (400 pictures), while new foliage is being learned, are over.
            let mut clutter_kept_later = 0_usize;
            // Of those, the pictures where no kept box is on the walker: clutter on its own, which makes plain motion.
            let mut clutter_alone_later = 0_usize;
            for n in 0..pictures {
                draw(scene, n, &background, &leaves, &mut rng, &mut frame);
                let luma = Luma {
                    data: &frame,
                    width: WIDTH,
                    height: HEIGHT,
                    stride: WIDTH,
                };
                let start = Instant::now();
                let motion = det
                    .update(n as i64 * FRAME_US, luma)
                    .expect("the picture's geometry is valid");
                times.push(start.elapsed().as_nanos() as f64 / 1_000.0);
                with_regions += usize::from(!motion.regions.is_empty());
                with_subjects += usize::from(!motion.subjects.is_empty());
                let x = walker_x(n);
                let on_walker = |r: &sw_geom::Rect| {
                    let (left, right) = (x as f32 / WIDTH as f32, (x + 32) as f32 / WIDTH as f32);
                    let (top, bottom) = (160.0 / HEIGHT as f32, 224.0 / HEIGHT as f32);
                    x + 32 < WIDTH
                        && r.x < right
                        && r.x + r.w > left
                        && r.y < bottom
                        && r.y + r.h > top
                };
                if (30..WIDTH - 32).contains(&x) {
                    walker += 1;
                    walker_kept += usize::from(motion.subjects.iter().any(on_walker));
                }
                let clutter = usize::from(motion.subjects.iter().any(|r| !on_walker(r)));
                clutter_kept += clutter;
                if n >= 400 {
                    clutter_kept_later += clutter;
                    if !motion.subjects.iter().any(on_walker) {
                        clutter_alone_later += clutter;
                    }
                }
            }
            // The first 100 pictures warm up.
            let mut timed: Vec<f64> = times.into_iter().skip(100).collect();
            timed.sort_by(f64::total_cmp);
            let mean = timed.iter().sum::<f64>() / timed.len() as f64;
            let at = |q: f64| timed[((timed.len() - 1) as f64 * q) as usize];
            results.push(format!(
                "{{\"clutter\":\"{}\",\"mean_us\":{mean:.1},\"p50_us\":{:.1},\"p99_us\":{:.1},\"pictures_with_regions\":{with_regions},\"pictures_with_subjects\":{with_subjects},\"walker_pictures\":{walker},\"walker_pictures_kept\":{walker_kept},\"clutter_pictures_kept\":{clutter_kept},\"clutter_pictures_kept_after_20s\":{clutter_kept_later},\"clutter_alone_after_20s\":{clutter_alone_later}}}",
                level.name(),
                at(0.5),
                at(0.99)
            ));
        }
        out.push(format!(
            "{{\"scene\":\"{}\",\"levels\":[{}]}}",
            scene.name,
            results.join(",")
        ));
    }
    println!(
        "{{\"width\":{WIDTH},\"height\":{HEIGHT},\"pictures\":{pictures},\"scenes\":[{}]}}",
        out.join(",")
    );
}
