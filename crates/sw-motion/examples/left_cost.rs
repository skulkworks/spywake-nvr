//! What left-object detection costs per picture at the sub-stream size (640×360) with 0, 1, and 4
//! watched zones, and the synthetic lighting and noise measurements used to choose the default
//! thresholds (`threshold = 18.0`, `lighting_luma_delta = 15.0`, `lighting_zone_fraction = 0.40`).
//!
//! Run in release, alone on the machine for numbers worth comparing:
//! `cargo run --release --offline --locked -p sw-motion --example left_cost [pictures]`.
//! Prints one JSON object.

use std::time::Instant;

use sw_geom::{CellMask, Point, Polygon};
use sw_motion::{
    Clutter, GRID_H, GRID_W, LeftObjectDetector, LeftObjectKind, LeftObjectParams, Luma,
    MotionDetector, MotionParams, WatchedZone,
};

const WIDTH: usize = 640;
const HEIGHT: usize = 360;
const FRAME_US: i64 = 50_000;

struct Lcg(u32);

impl Lcg {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        self.0 >> 8
    }

    fn noise(&mut self, amp: i32) -> i32 {
        (self.next() as i32 % (2 * amp + 1)) - amp
    }
}

fn rect_polygon(x0: f32, y0: f32, x1: f32, y1: f32) -> Polygon {
    Polygon::new(vec![
        Point { x: x0, y: y0 },
        Point { x: x1, y: y0 },
        Point { x: x1, y: y1 },
        Point { x: x0, y: y1 },
    ])
    .expect("valid rectangle polygon")
}

fn zone(n: u8, x0: f32, y0: f32, x1: f32, y1: f32) -> WatchedZone {
    let mut id = [0u8; 16];
    id[15] = n;
    WatchedZone {
        id,
        polygon: rect_polygon(x0, y0, x1, y1),
    }
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn bench_zones(pictures: usize, zones: Vec<WatchedZone>) -> (f64, f64, f64, f64) {
    let mut rng = Lcg(42);
    let background: Vec<u8> = (0..WIDTH * HEIGHT)
        .map(|_| (75 + (rng.next() % 20)) as u8)
        .collect();
    let mut frame = vec![0u8; WIDTH * HEIGHT];

    let mut motion = MotionDetector::new(MotionParams {
        clutter: Clutter::Normal,
        ..MotionParams::default()
    })
    .expect("valid motion params");
    let mask = CellMask::empty(GRID_W, GRID_H);
    let mut left =
        LeftObjectDetector::new(LeftObjectParams::default(), zones, mask).expect("valid left");

    let mut total_us = Vec::with_capacity(pictures);
    let mut left_us = Vec::with_capacity(pictures);

    for n in 0..pictures {
        frame.copy_from_slice(&background);
        // Add light sensor jitter on a stripe and drop a parcel in zone 1 from frame 200..1200.
        if (200..1_200).contains(&n) {
            for y in 72..120 {
                frame[y * WIDTH + 96..y * WIDTH + 144].fill(185);
            }
        }
        let at_us = n as i64 * FRAME_US;
        let luma = Luma {
            data: &frame,
            width: WIDTH,
            height: HEIGHT,
            stride: WIDTH,
        };
        let t0 = Instant::now();
        motion.update(at_us, luma).expect("valid luma");
        let t1 = Instant::now();
        let _ = left
            .step(at_us, motion.means(), &motion.foreground(), &[])
            .expect("valid step");
        let t2 = Instant::now();
        total_us.push(t2.duration_since(t0).as_secs_f64() * 1e6);
        left_us.push(t2.duration_since(t1).as_secs_f64() * 1e6);
    }

    total_us.sort_by(f64::total_cmp);
    left_us.sort_by(f64::total_cmp);
    (
        percentile(&total_us, 0.50),
        percentile(&total_us, 0.95),
        percentile(&left_us, 0.50),
        percentile(&left_us, 0.95),
    )
}

fn measure_lighting_scenarios() -> String {
    let params = LeftObjectParams::default();
    let mut rng = Lcg(101);
    let base: Vec<u8> = (0..WIDTH * HEIGHT)
        .map(|_| (80 + (rng.next() % 16)) as u8)
        .collect();
    let mut frame = vec![0u8; WIDTH * HEIGHT];

    // 1. Sensor noise (+/-8 luma per pixel) reduced to 80x45 cells over 100 frames.
    let mut ref_means = [0.0_f32; 3600];
    sw_motion::reduce(
        Luma {
            data: &base,
            width: WIDTH,
            height: HEIGHT,
            stride: WIDTH,
        },
        &mut ref_means,
    )
    .expect("reduce");
    let mut max_cell_noise = 0.0_f32;
    let mut max_pic_mean_noise = 0.0_f32;
    let ref_mean: f32 = ref_means.iter().sum::<f32>() / 3600.0;
    let mut cur_means = [0.0_f32; 3600];
    for _ in 0..100 {
        for (dst, &src) in frame.iter_mut().zip(&base) {
            *dst = (i32::from(src) + rng.noise(8)).clamp(0, 255) as u8;
        }
        sw_motion::reduce(
            Luma {
                data: &frame,
                width: WIDTH,
                height: HEIGHT,
                stride: WIDTH,
            },
            &mut cur_means,
        )
        .expect("reduce");
        for (&c, &r) in cur_means.iter().zip(&ref_means) {
            max_cell_noise = max_cell_noise.max((c - r).abs());
        }
        let m: f32 = cur_means.iter().sum::<f32>() / 3600.0;
        max_pic_mean_noise = max_pic_mean_noise.max((m - ref_mean).abs());
    }

    // 2. Whole-picture mean shift caused by a 5% parcel at +120 contrast.
    let parcel_5pct_pic_delta = 0.05 * 120.0_f32;

    // 3. Synthetic scenarios run through LeftObjectDetector.
    let run_scenario = |delta_per_frame: f32, steps: usize, local_zone_only: bool| -> (u64, u64) {
        let mut motion = MotionDetector::new(MotionParams::default()).expect("motion");
        let z = zone(1, 0.1, 0.1, 0.5, 0.5);
        let mut left = LeftObjectDetector::new(params, vec![z], CellMask::empty(GRID_W, GRID_H))
            .expect("left");
        let mut grid = [80.0_f32; 3600];
        motion.update_means(0, &grid).expect("update");
        left.step(0, motion.means(), &motion.foreground(), &[])
            .expect("step");
        let mut raised = 0u64;
        for s in 1..=90 {
            if s <= steps {
                if local_zone_only {
                    for r in 5..22 {
                        for c in 8..39 {
                            grid[r * 80 + c] =
                                (grid[r * 80 + c] + delta_per_frame).clamp(0.0, 255.0);
                        }
                    }
                } else {
                    for v in &mut grid {
                        *v = (*v + delta_per_frame).clamp(0.0, 255.0);
                    }
                }
            }
            let t = s as i64 * 1_000_000;
            motion.update_means(t, &grid).expect("update");
            let ev = left
                .step(t, motion.means(), &motion.foreground(), &[])
                .expect("step");
            raised += ev
                .iter()
                .filter(|e| e.kind == LeftObjectKind::LeftObject)
                .count() as u64;
        }
        (left.stats()[0].1.lighting_resets, raised)
    };

    let (day_night_resets, day_night_false) = run_scenario(60.0, 1, false);
    let (cloud_resets, cloud_false) = run_scenario(-6.0, 5, false); // -30 luma over 5s
    let (porch_light_resets, porch_light_false) = run_scenario(60.0, 1, true);

    // 4. Local shadow ramp (40 luma over 30s on 4x4 cells, then settles).
    let (shadow_ramp_resets, shadow_ramp_events) = {
        let mut motion = MotionDetector::new(MotionParams::default()).expect("motion");
        let z = zone(1, 0.1, 0.1, 0.9, 0.9);
        let mut left = LeftObjectDetector::new(params, vec![z], CellMask::empty(GRID_W, GRID_H))
            .expect("left");
        let mut grid = [80.0_f32; 3600];
        motion.update_means(0, &grid).expect("update");
        left.step(0, motion.means(), &motion.foreground(), &[])
            .expect("step");
        let mut evs = 0u64;
        for s in 1..=75 {
            if s <= 30 {
                let v = 80.0 - s as f32 * (40.0 / 30.0);
                for r in 15..19 {
                    for c in 20..24 {
                        grid[r * 80 + c] = v;
                    }
                }
            }
            let t = s as i64 * 1_000_000;
            motion.update_means(t, &grid).expect("update");
            evs += left
                .step(t, motion.means(), &motion.foreground(), &[])
                .expect("step")
                .len() as u64;
        }
        (left.stats()[0].1.lighting_resets, evs)
    };

    // 5. Sudden local 40-luma shadow over 16 of 100 cells with no activity, then lifts.
    let (sudden_shadow_resets, sudden_shadow_events) = {
        let mut motion = MotionDetector::new(MotionParams::default()).expect("motion");
        let z = zone(1, 0.1, 0.1, 0.225, 0.3223);
        let mut left = LeftObjectDetector::new(params, vec![z], CellMask::empty(GRID_W, GRID_H))
            .expect("left");
        let mut grid = [80.0_f32; 3600];
        let mut evs = 0u64;
        for s in 0..=85 {
            if s == 6 {
                for r in 6..10 {
                    for c in 10..14 {
                        grid[r * 80 + c] = 40.0;
                    }
                }
            } else if s == 46 {
                for r in 6..10 {
                    for c in 10..14 {
                        grid[r * 80 + c] = 80.0;
                    }
                }
            }
            let t = s as i64 * 1_000_000;
            motion.update_means(t, &grid).expect("update");
            evs += left
                .step(t, motion.means(), &motion.foreground(), &[])
                .expect("step")
                .len() as u64;
        }
        (left.stats()[0].1.lighting_resets, evs)
    };

    // 6. Parcel placed with activity covering 50 of 100 cells in a tight zone.
    let (tight_parcel_resets, tight_parcel_events) = {
        let z = zone(1, 0.1, 0.1, 0.225, 0.3223);
        let mut left = LeftObjectDetector::new(params, vec![z], CellMask::empty(GRID_W, GRID_H))
            .expect("left");
        let mut grid = [80.0_f32; 3600];
        let empty = CellMask::empty(GRID_W, GRID_H);
        left.step(0, &grid, &empty, &[]).expect("step");
        let mut act = CellMask::empty(GRID_W, GRID_H);
        for r in 5..11 {
            for c in 8..18 {
                act.set(c, r, true);
            }
        }
        left.step(5_000_000, &grid, &act, &[]).expect("step");
        for r in 5..10 {
            for c in 8..18 {
                grid[r * 80 + c] = 180.0;
            }
        }
        let mut evs = 0u64;
        for s in 6..=40 {
            evs += left
                .step(s as i64 * 1_000_000, &grid, &empty, &[])
                .expect("step")
                .iter()
                .filter(|e| e.kind == LeftObjectKind::LeftObject)
                .count() as u64;
        }
        (left.stats()[0].1.lighting_resets, evs)
    };

    format!(
        "{{\"max_cell_noise_luma\":{max_cell_noise:.2},\"max_pic_mean_noise_luma\":{max_pic_mean_noise:.2},\"parcel_5pct_120contrast_pic_mean_delta\":{parcel_5pct_pic_delta:.2},\"day_night_step\":{{\"resets\":{day_night_resets},\"false_events\":{day_night_false}}},\"cloud_5s_ramp\":{{\"resets\":{cloud_resets},\"false_events\":{cloud_false}}},\"porch_light_local\":{{\"resets\":{porch_light_resets},\"false_events\":{porch_light_false}}},\"local_shadow_ramp\":{{\"resets\":{shadow_ramp_resets},\"events\":{shadow_ramp_events}}},\"sudden_local_40_shadow\":{{\"resets\":{sudden_shadow_resets},\"events\":{sudden_shadow_events}}},\"tight_zone_50pct_parcel\":{{\"resets\":{tight_parcel_resets},\"left_object_events\":{tight_parcel_events}}}}}"
    )
}

fn main() {
    let pictures: usize = std::env::args()
        .nth(1)
        .and_then(|a| a.parse().ok())
        .unwrap_or(6_000);

    let (t0_med, t0_p95, l0_med, l0_p95) = bench_zones(pictures, vec![]);
    let z1 = vec![zone(1, 0.1, 0.15, 0.5, 0.65)];
    let (t1_med, t1_p95, l1_med, l1_p95) = bench_zones(pictures, z1);
    let z4 = vec![
        zone(1, 0.05, 0.05, 0.45, 0.45),
        zone(2, 0.55, 0.05, 0.95, 0.45),
        zone(3, 0.05, 0.55, 0.45, 0.95),
        zone(4, 0.55, 0.55, 0.95, 0.95),
    ];
    let (t4_med, t4_p95, l4_med, l4_p95) = bench_zones(pictures, z4.clone());

    // Measure export + restore of 4 watched zones with remembered objects.
    let (export_4_us, restore_4_us) = {
        let mut left = LeftObjectDetector::new(
            LeftObjectParams::default(),
            z4.clone(),
            CellMask::empty(GRID_W, GRID_H),
        )
        .expect("left");
        let mut grid = [80.0_f32; 3600];
        let empty = CellMask::empty(GRID_W, GRID_H);
        left.step(0, &grid, &empty, &[]).expect("step");
        let mut act = CellMask::empty(GRID_W, GRID_H);
        for &(c0, r0) in &[(10u16, 8u16), (50, 8), (10, 28), (50, 28)] {
            for r in (r0 - 1)..(r0 + 5) {
                for c in (c0 - 1)..(c0 + 5) {
                    act.set(c, r, true);
                }
            }
        }
        left.step(1_000_000, &grid, &act, &[]).expect("step");
        for &(c0, r0) in &[(10usize, 8usize), (50, 8), (10, 28), (50, 28)] {
            for r in r0..(r0 + 4) {
                for c in c0..(c0 + 4) {
                    grid[r * 80 + c] = 180.0;
                }
            }
        }
        for s in 2..=34 {
            left.step(s * 1_000_000, &grid, &empty, &[]).expect("step");
        }
        let t0 = Instant::now();
        let saved = left.export_states();
        let exp = t0.duration_since(t0).as_secs_f64();
        let _ = exp;
        let t_exp = Instant::now();
        for _ in 0..100 {
            std::hint::black_box(left.export_states());
        }
        let export_us = t_exp.elapsed().as_secs_f64() * 1e6 / 100.0;
        let mut restored = LeftObjectDetector::new(
            LeftObjectParams::default(),
            z4,
            CellMask::empty(GRID_W, GRID_H),
        )
        .expect("left");
        let t_res = Instant::now();
        for _ in 0..100 {
            for s in &saved {
                std::hint::black_box(restored.restore_state(s));
            }
        }
        let restore_us = t_res.elapsed().as_secs_f64() * 1e6 / 100.0;
        (export_us, restore_us)
    };

    let lighting = measure_lighting_scenarios();

    println!(
        "{{\
\"pictures\":{pictures},\
\"params\":{{\"hold_us\":{},\"threshold\":{},\"min_area\":{},\"reference_tau_us\":{},\"lighting_zone_fraction\":{},\"lighting_luma_delta\":{}}},\
\"zones_0\":{{\"total_median_us\":{t0_med:.2},\"total_p95_us\":{t0_p95:.2},\"left_median_us\":{l0_med:.2},\"left_p95_us\":{l0_p95:.2}}},\
\"zones_1\":{{\"total_median_us\":{t1_med:.2},\"total_p95_us\":{t1_p95:.2},\"left_median_us\":{l1_med:.2},\"left_p95_us\":{l1_p95:.2}}},\
\"zones_4\":{{\"total_median_us\":{t4_med:.2},\"total_p95_us\":{t4_p95:.2},\"left_median_us\":{l4_med:.2},\"left_p95_us\":{l4_p95:.2}}},\
\"state_4_zones\":{{\"export_us\":{export_4_us:.2},\"restore_us\":{restore_4_us:.2}}},\
\"lighting_measurement\":{lighting}\
}}",
        LeftObjectParams::default().hold_us,
        LeftObjectParams::default().threshold,
        LeftObjectParams::default().min_area,
        LeftObjectParams::default().reference_tau_us,
        LeftObjectParams::default().lighting_zone_fraction,
        LeftObjectParams::default().lighting_luma_delta,
    );
}
