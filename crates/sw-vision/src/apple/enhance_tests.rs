use super::super::vt::PixelBuffer;
use super::*;
use crate::enhance::Part;
use std::path::PathBuf;
use std::time::Instant;

/// A picture like a camera's, as the decoder would give it: a wall of bricks in the sun, a dark window, a round lamp, and
/// a colour of its own in every quarter.
fn picture(width: usize, height: usize, matrix: &cf::String) -> Picture {
    use cv::image_buf_attach::keys;
    let mut buffer = surface_buffer(width, height, cv::PixelFormat::_420V).unwrap();
    buffer.set_attach(
        keys::ycbcr_matrix(),
        matrix,
        cv::AttachMode::ShouldPropagate,
    );
    let (w, h) = (width as f32, height as f32);
    let light = |x: usize, y: usize| {
        let (x, y) = (x as f32, y as f32);
        let row = (y / (h / 45.0)) as i32;
        let along = x / (w / 40.0) + if row % 2 == 0 { 0.5 } else { 0.0 };
        let mortar = along.fract() < 0.08 || (y / (h / 45.0)).fract() < 0.12;
        let lamp = ((x - w * 0.6).hypot(y - h * 0.4)) < h * 0.12;
        let window = x > w * 0.2 && x < w * 0.35 && y > h * 0.3 && y < h * 0.6;
        let sun = 40.0 * (x / w) + 25.0 * (y / h * 3.0).sin();
        90.0 + sun
            + if lamp { 60.0 } else { 0.0 }
            + if window { -50.0 } else { 0.0 }
            + if mortar { 35.0 } else { 0.0 }
    };
    // SAFETY: the test's own buffer, locked while its two planes are written within their sizes.
    unsafe {
        let flags = cv::pixel_buffer::LockFlags::DEFAULT;
        assert_eq!(buffer.lock_base_addr(flags).0, 0);
        for plane in [0, 1] {
            let stride = buffer.plane_bytes_per_row(plane);
            let base = buffer.plane_base_address(plane).cast_mut();
            for y in 0..buffer.plane_height(plane) {
                for x in 0..width {
                    let value = if plane == 0 {
                        light(x, y)
                    } else if (x / 2 < width / 4) == (x % 2 == 0) {
                        110.0
                    } else {
                        145.0
                    };
                    base.add(y * stride + x).write(value as u8);
                }
            }
        }
        buffer.unlock_lock_base_addr(flags);
    }
    let (w, h) = (width as u16, height as u16);
    Picture::from_pixel_buffer(0, 0, w, h, 16.0 / 9.0, PixelBuffer::for_test(buffer))
}

fn package() -> PathBuf {
    PathBuf::from(std::env::var_os("SW_ENHANCE_PACKAGE").expect("SW_ENHANCE_PACKAGE"))
}

/// With the real model: the result has its size, it is the same picture (each pixel of the part is about the mean of those
/// it became), and where two pieces meet the picture changes no more from one pixel to the next than elsewhere. By hand,
/// with the package fetch.sh built: `SW_ENHANCE_PACKAGE=<dir> cargo test --release -p sw-vision -- --ignored --nocapture
/// an_enlarged_part`. `SW_ENHANCE_OUT=<dir>` keeps the pictures.
#[test]
#[ignore = "needs Enhance's model"]
fn an_enlarged_part_is_the_same_picture_without_joins() {
    use cv::image_buf_attach::ycbcr_matrix::{itu_r_601_4, itu_r_709_2};
    crate::enhance::load_enhance_package(&package()).unwrap();
    for neural_engine in [true, false] {
        // Given up before the model, and before its first run.
        for runs in [0, 1] {
            let asked = std::cell::Cell::new(0);
            let next = || asked.replace(asked.get() + 1) < runs;
            assert!(EnhanceModel::load(&package(), neural_engine, &next).is_err());
            assert_eq!(asked.get(), runs + 1);
        }
        let started = Instant::now();
        let mut model = EnhanceModel::load(&package(), neural_engine, &|| true).unwrap();
        println!(
            "Neural Engine {neural_engine}: loaded in {:?}",
            started.elapsed()
        );
        for (width, height, part, said, matrix) in [
            (
                3840,
                2160,
                (0.25, 0.25, 0.5, 0.5),
                itu_r_709_2(),
                Matrix::BT709,
            ),
            (
                3840,
                2160,
                (0.97, 0.9, 0.03, 0.1),
                itu_r_709_2(),
                Matrix::BT709,
            ),
            (
                2560,
                1440,
                (0.1, 0.2, 0.3, 0.3),
                itu_r_709_2(),
                Matrix::BT709,
            ),
            (704, 480, (0.0, 0.0, 1.0, 1.0), itu_r_601_4(), Matrix::BT601),
        ] {
            let picture = picture(width, height, said);
            let part = Part {
                x: part.0,
                y: part.1,
                w: part.2,
                h: part.3,
            };
            let cut = part.cut(width, height).unwrap();
            let plan = cut.plan(width, height);
            let started = Instant::now();
            let mut out = model.enhance(&picture, &cut, &|| true, &|_| true).unwrap();
            let took = started.elapsed();
            assert_eq!(out.size(), plan.result());

            // Made as small as the model was given it, without its last step: the picture that went in.
            let (y, uv) = picture.to_nv12();
            let (mut off, mut n) = (0f64, 0f64);
            let cell = 16;
            for row in (0..cut.height - cell).step_by(cell) {
                for column in (0..cut.width - cell).step_by(cell) {
                    let mean = |w: usize,
                                x0: f64,
                                y0: f64,
                                dx: f64,
                                dy: f64,
                                at: &dyn Fn(usize) -> [f32; 3]| {
                        let (mut sum, mut count) = ([0f64; 3], 0f64);
                        for y in y0.round() as usize..(y0 + dy).round() as usize {
                            for x in x0.round() as usize..(x0 + dx).round() as usize {
                                let rgb = at(y * w + x);
                                (0..3).for_each(|i| sum[i] += f64::from(rgb[i]));
                                count += 1.0;
                            }
                        }
                        sum.map(|v| v / count)
                    };
                    let c = cell as f64;
                    let want = mean(
                        width,
                        (cut.x + column) as f64,
                        (cut.y + row) as f64,
                        c,
                        c,
                        &|at| {
                            let colour = at / width / 2 * width + at % width / 2 * 2;
                            matrix
                                .rgb(
                                    f32::from(y[at]),
                                    f32::from(uv[colour]),
                                    f32::from(uv[colour + 1]),
                                )
                                .map(|v| v * 255.0)
                        },
                    );
                    let (sx, sy) = (
                        out.width as f64 / cut.width as f64,
                        out.height as f64 / cut.height as f64,
                    );
                    let got = mean(
                        out.width,
                        column as f64 * sx,
                        row as f64 * sy,
                        c * sx,
                        c * sy,
                        &|at| [0, 1, 2].map(|i| f32::from(out.rgbx[at * 4 + i])),
                    );
                    for i in 0..3 {
                        off += (got[i] - want[i]).powi(2);
                        n += 1.0;
                    }
                }
            }
            let off = (off / n).sqrt();

            // From one column to the next, on average over the rows: in the middle of the joins, and everywhere.
            let step = |x: usize| {
                let at = |y: usize, x: usize| f64::from(out.rgbx[(y * out.width + x) * 4 + 1]);
                (0..out.height)
                    .map(|y| (at(y, x + 1) - at(y, x)).abs())
                    .sum::<f64>()
                    / out.height as f64
            };
            // How much more it changes there than at the most within 60 columns either way.
            let joins = plan.joins(model.side);
            let worst = joins.iter().map(|&x| {
                let around =
                    (8..60).flat_map(|d| [x.saturating_sub(d), (x + d).min(out.width - 2)]);
                step(x) - around.map(step).fold(0.0, f64::max)
            });
            let worst = worst.fold(f64::MIN, f64::max);
            let jpeg = out.jpeg().unwrap();
            println!(
                "{width}x{height} {cut:?}: {took:?}, {:?}, off by {off:.2}, a join more than beside it {worst:.2}, {} bytes",
                out.size(),
                jpeg.len()
            );
            if let Some(dir) = std::env::var_os("SW_ENHANCE_OUT").map(PathBuf::from) {
                std::fs::write(
                    dir.join(format!("{neural_engine}-{width}-{}.jpg", cut.width)),
                    &jpeg,
                )
                .unwrap();
            }
            // The lines between the small stream's bricks are a pixel wide, and are drawn anew.
            assert!(off < 8.0, "{cut:?}: {off}");
            assert!(worst < 1.0, "{cut:?}: {worst} at a join");
        }
    }
}

/// What a client sends is read as it was, and nothing but a JPEG of a size that can be enlarged is.
#[test]
fn a_photo_is_read_as_it_was_sent() {
    let (width, height) = (640, 360);
    let rgbx: Vec<u8> = (0..width * height)
        .flat_map(|at| [(at % width / 3) as u8, (at / width / 2) as u8, 90, 255])
        .collect();
    let mut sent = Enlarged {
        width,
        height,
        rgbx: rgbx.clone(),
    };
    let file = sent.jpeg().unwrap();
    let photo = Photo::from_jpeg(&file).unwrap();
    assert_eq!(photo.size(), (width, height));
    let worst = rgbx
        .iter()
        .zip(&photo.rgbx)
        .map(|(a, b)| a.abs_diff(*b))
        .max();
    assert!(worst.unwrap() < 12, "{worst:?}");

    // Half of it came.
    assert!(Photo::from_jpeg(&file[..file.len() / 2]).is_none());
    assert!(Photo::from_jpeg(b"").is_none());
    assert!(Photo::from_jpeg(&[0xff, 0xd8, 0xff, 0xe0, 0, 16]).is_none());
    assert!(Photo::from_jpeg(b"\x89PNG\r\n\x1a\n").is_none());
    let mut wide = Enlarged {
        width: 1921,
        height: 2,
        rgbx: vec![0; 1921 * 2 * 4],
    };
    assert!(Photo::from_jpeg(&wide.jpeg().unwrap()).is_none());
}

/// The letters of [`plate`], 5x9 each, a row in five bits.
const LETTERS: [[u8; 9]; 6] = [
    [31, 16, 16, 16, 30, 16, 16, 16, 31],
    [17, 17, 17, 17, 31, 17, 17, 17, 17],
    [30, 17, 17, 17, 30, 20, 18, 17, 17],
    [14, 17, 1, 1, 6, 1, 1, 17, 14],
    [2, 6, 10, 18, 18, 31, 2, 2, 2],
    [14, 17, 16, 16, 30, 17, 17, 17, 14],
];
/// How large a plate is.
const PLATE: (usize, usize) = (48, 17);

/// A light plate with dark letters, their strokes one pixel wide or two, 0 to 1.
fn plate(x: usize, y: usize, wide: bool) -> f32 {
    let on = |x: usize| {
        let (Some(x), Some(y)) = (x.checked_sub(4), y.checked_sub(4)) else {
            return false;
        };
        let letter = LETTERS.get(x / 7).filter(|_| y < 9 && x % 7 < 5);
        letter.is_some_and(|rows| rows[y] >> (4 - x % 7) & 1 == 1)
    };
    if on(x) || wide && x > 0 && on(x - 1) {
        0.18
    } else {
        0.72
    }
}

/// `width`x`height` of a street without much in it, as a lens draws it: slow light, and at each of `plates` one with letters.
fn street(width: usize, height: usize, plates: &[(usize, usize)]) -> Vec<u8> {
    let light = |x: usize, y: usize| {
        for (i, (left, top)) in plates.iter().enumerate() {
            if (*left..left + PLATE.0).contains(&x) && (*top..top + PLATE.1).contains(&y) {
                return plate(x - left, y - top, i % 2 == 1);
            }
        }
        0.35 + 0.1 * (x as f32 / 90.0).sin() + 0.1 * (y as f32 / 70.0).cos()
    };
    (0..width * height)
        .flat_map(|at| {
            let (x, y) = (at % width, at / width);
            // A little softer than drawn, as no lens is as sharp as its pixels.
            let near = |v: usize, d: usize, side: usize| (v + d).saturating_sub(1).min(side - 1);
            let all = (0..9).map(|i| {
                let share = [1.0, 6.0, 1.0];
                let (i, j) = (i % 3, i / 3);
                light(near(x, i, width), near(y, j, height)) * share[i] * share[j] / 64.0
            });
            let v = (all.sum::<f32>() * 255.0).round() as u8;
            [v, v, v, 255]
        })
        .collect()
}

/// 30 December 2026: a number plate that was plain to read in a paused 4K recording, in letters of 5 pixels, was much worse once
/// enhanced, as it was made half as large first. With the real model, on lettering of that size, compressed as a camera's
/// picture is: brought back to its own size the result agrees with what was drawn, and beside it it is as clean as before. By
/// hand, as the test above: `... --ignored --nocapture small_lettering`.
#[test]
#[ignore = "needs Enhance's model"]
fn small_lettering_can_still_be_read() {
    let (width, height) = (480, 270);
    let plates = [(120, 60), (300, 180)];
    let drawn = street(width, height, &plates);
    let mut sent = Enlarged {
        width,
        height,
        rgbx: drawn.clone(),
    };
    let photo = Photo::from_jpeg(&sent.jpeg_of(0.45).unwrap()).unwrap();
    let mut model = EnhanceModel::load(&package(), true, &|| true).unwrap();
    // How far the brightness is off, 0 to 255, in the two plates and in everything well away from them.
    let off = |made: Enlarged| {
        let back = made.at_most(width);
        let mut sums = [(0f64, 0f64); 3];
        for (at, (a, b)) in drawn.chunks(4).zip(back.rgbx.chunks(4)).enumerate() {
            let (x, y) = (at % width, at / width);
            let around = |by: usize| {
                plates.iter().position(|(left, top)| {
                    (left - by..left + PLATE.0 + by).contains(&x)
                        && (top - by..top + PLATE.1 + by).contains(&y)
                })
            };
            let which = match (around(0), around(12)) {
                (Some(plate), _) => plate,
                (None, None) => 2,
                _ => continue,
            };
            sums[which].0 += (f64::from(a[1]) - f64::from(b[1])).powi(2);
            sums[which].1 += 1.0;
        }
        sums.map(|(sum, n)| (sum / n).sqrt())
    };
    let all = Cut {
        x: 0,
        y: 0,
        width,
        height,
    };
    let source = Source {
        width,
        height,
        pixels: Pixels::Rgbx(&photo.rgbx),
    };
    let ready = Ready::new(&source, &all.plan(3840, 2160), model.side).unwrap();
    let half = off(enhance::first_pass(&ready, &mut model).unwrap());
    println!("off by, thin letters, thick ones, beside them: {half:.1?} halved");
    // With the time for a second pass, and without.
    for more in [true, false] {
        let made = model.enhance_photo(&photo, 3840, 2160, &|| true, &|_| more);
        let made = made.unwrap();
        assert_eq!(made.size(), (width * 4, height * 4));
        let now = off(made);
        println!("second pass {more}: {now:.1?}");
        for plate in [0, 1] {
            assert!(now[plate] < half[plate] * 0.6, "{half:?} {now:?}");
        }
        assert!(now[2] < half[2] + 0.3, "{half:?} {now:?}");
    }
}

/// How long it takes, by the part's width, for a picture full of detail and for one with little. By hand, on the computer it is
/// about, with nothing else running: `SW_ENHANCE_PACKAGE=<dir> cargo test --release -p sw-vision -- --ignored --nocapture
/// how_long_a_part_takes`. `SW_ENHANCE_OUT=<dir>` gets the numbers as `enhance-times.json`.
#[test]
#[ignore = "a measurement, with Enhance's model"]
fn how_long_a_part_takes() {
    /// The longest second pass, as the server has it.
    const MOST: Duration = Duration::from_secs(3);
    let mut model = EnhanceModel::load(&package(), true, &|| true).unwrap();
    let mut all = Vec::new();
    for width in [240, 640, 1280, 1920] {
        let height = width * 9 / 16;
        let little = street(width, height, &[(width / 3, height / 3)]);
        // Leaves, more or less: every few pixels another light.
        let much: Vec<u8> = (0..width * height)
            .flat_map(|at| {
                let (x, y) = ((at % width) as f32, (at / width) as f32);
                let leaf = (x * 1.9 + (y * 0.31).sin() * 4.0).sin() * (y * 1.7 + x * 0.23).cos();
                let v = (120.0 + 70.0 * leaf) as u8;
                [v, v, v / 2, 255]
            })
            .collect();
        for (detail, rgbx) in [("little", little), ("much", much)] {
            let photo = Photo {
                width,
                height,
                rgbx,
            };
            let mut took = |most: Duration| {
                let (first, again) = (std::cell::Cell::new(0), std::cell::Cell::new(0));
                let end = std::cell::OnceCell::new();
                let next = || first.replace(first.get() + 1) < usize::MAX;
                let more = |needs: Duration| {
                    let end = *end.get_or_init(|| Instant::now() + most);
                    let go = Instant::now() + needs < end;
                    again.set(again.get() + usize::from(go));
                    go
                };
                let started = Instant::now();
                let made = model.enhance_photo(&photo, 3840, 2160, &next, &more);
                made.unwrap();
                (started.elapsed().as_secs_f64(), first.get(), again.get())
            };
            let (halved, pieces, _) = took(Duration::ZERO);
            let (built, _, again) = took(MOST);
            let (without_limit, _, wanted) = took(Duration::from_secs(60));
            let line = serde_json::json!({
                "width": width, "detail": detail, "first_pass_s": halved, "pieces": pieces, "as_built_s": built,
                "again": again, "without_limit_s": without_limit, "again_without_limit": wanted,
            });
            println!("{line}");
            all.push(line);
        }
    }
    if let Some(dir) = std::env::var_os("SW_ENHANCE_OUT").map(PathBuf::from) {
        let all = serde_json::to_vec_pretty(&all).unwrap();
        std::fs::write(dir.join("enhance-times.json"), all).unwrap();
    }
}
