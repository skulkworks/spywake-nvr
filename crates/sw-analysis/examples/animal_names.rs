//! Runs recorded clips through a detector package and the camera step, and prints what the detector called every animal
//! at every run, to measure how an animal gets its name.
//!
//! ```text
//! cargo run --release -p sw-analysis --example animal_names -- clips PACKAGE TILES CLIP.mp4... [--search PACKAGE]
//! cargo run --release -p sw-analysis --example animal_names -- still PACKAGE WIDTH HEIGHT PICTURE.nv12...
//! ```
//!
//! `clips` takes the server's own recording files, of one camera in time order, and prints one JSON line per detector run:
//! `at_us`, `raw` (every score of 0.1 or more of a person, vehicle or animal as `[label, x, y, w, h, score]`, the label as the model numbers it),
//! `boxes` (what each live track measured, as `[track, class, x, y, w, h, confidence]`) and `ended` (the tracks that
//! ended), `events` (the events that opened, changed or closed, as `[event, closed, classes, tracks]`). `--search` adds `seen`, for each animal's and vehicle's box: its track and the search model's score for each word of
//! [`WORDS`]. TILES is the camera's `detail_tiles`. The settings are the server's defaults with no masks and no zones.
//! `still` prints the `raw` line of each picture. Nothing leaves this machine.
#[cfg(target_os = "macos")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    mac::run()
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("animal_names needs a Core ML detector");
}

#[cfg(target_os = "macos")]
mod recording;

#[cfg(target_os = "macos")]
mod mac {
    use std::path::Path;

    use super::recording::units;
    use serde_json::{Value, json};
    use sw_analysis::{CameraConfig, CameraStep, tiles};
    use sw_cadence::Schedule;
    use sw_geom::{ANIMAL, CellMask, Rect, Us, VEHICLE, parent};
    use sw_incident::IncidentEvent;
    use sw_track::{Lifecycle, ReportSettings, RiderSettings, TrackerSettings, report::Op};
    use sw_vision::search::{Rgb, load_pictures, load_words, object_cuts, search_manifest};
    use sw_vision::{CoreMlDetector, Decoder, Detector, Picture, RawDetection, VtDecoder};

    type Fallible<T> = Result<T, Box<dyn std::error::Error>>;

    const SEC: Us = 1_000_000;
    /// The server's default `min_confidence` and `strong_confidence`.
    const MIN: f32 = 0.15;
    const STRONG: f32 = 0.35;
    /// What the search model is asked about each box.
    const WORDS: [&str; 16] = [
        "a dog",
        "a cat",
        "a bird",
        "a deer",
        "a rabbit",
        "a squirrel",
        "a fox",
        "a coyote",
        "a bear",
        "a raccoon",
        "a skunk",
        "a cow",
        "a horse",
        "a car",
        "a truck",
        "an elk",
    ];

    pub fn run() -> Fallible<()> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        match &args[..] {
            [mode, package, tiles, rest @ ..] if mode == "clips" => {
                clips(package, tiles.parse()?, rest)
            }
            [mode, package, w, h, rest @ ..] if mode == "still" => {
                let (w, h): (u16, u16) = (w.parse()?, h.parse()?);
                let mut detector = CoreMlDetector::load(Path::new(package), "ane")?;
                let luma = usize::from(w) * usize::from(h);
                for path in rest {
                    let data = std::fs::read(path)?;
                    let (y, uv) = data.split_at_checked(luma).ok_or("short picture")?;
                    let aspect = f32::from(w) / f32::from(h);
                    let picture = Picture::from_nv12(1, 1, w, h, aspect, y.to_vec(), uv.to_vec())?;
                    println!(
                        "{}",
                        json!({"picture": path, "raw": scores(&detector.detect(&picture)?)})
                    );
                }
                Ok(())
            }
            _ => Err("see the top of animal_names.rs for how to call it".into()),
        }
    }

    /// The scores of a run that mean something here: COCO's people and vehicles (1 to 8) and animals (16 to 25).
    fn scores(raw: &[RawDetection]) -> Vec<Value> {
        raw.iter()
            .filter(|d| matches!(d.label, 1..=4 | 6 | 8 | 16..=25))
            .map(|d| {
                json!([
                    d.label,
                    d.rect.x,
                    d.rect.y,
                    d.rect.w,
                    d.rect.h,
                    d.confidence
                ])
            })
            .collect()
    }

    fn config(tiles: u8) -> Fallible<CameraConfig> {
        Ok(CameraConfig {
            camera_index: 0,
            cameras: 1,
            schedule: Schedule::named("steady-1")?,
            aspect: 16.0 / 9.0,
            motion: sw_motion::MotionParams {
                clutter: sw_motion::Clutter::Normal,
                ..Default::default()
            },
            motion_mask: CellMask::empty(sw_motion::GRID_W, sw_motion::GRID_H),
            detection_masks: Vec::new(),
            zones: Vec::new(),
            tracker: TrackerSettings {
                min_confidence: MIN,
                strong: STRONG,
                duplicate_iou: 0.7,
                duplicate_contained: Some(0.9),
                ..TrackerSettings::default()
            },
            riders: RiderSettings::default(),
            report: ReportSettings::default(),
            incidents: sw_incident::IncidentSettings {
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
            snapshot: sw_incident::SnapshotPolicy::default(),
            preview: None,
            left_zones: Vec::new(),
            left_params: sw_motion::LeftObjectParams::default(),
            saved_left_states: Vec::new(),
            tiles,
        })
    }

    fn clips(package: &str, max_tiles: u8, rest: &[String]) -> Fallible<()> {
        let split = rest.iter().position(|a| a == "--search");
        let (files, search) = match split {
            Some(at) => (&rest[..at], rest.get(at + 1)),
            None => (rest, None),
        };
        let mut look = match search {
            Some(dir) => {
                let dir = Path::new(dir);
                let side = usize::try_from(search_manifest(dir)?.input)?;
                let mut words = load_words(dir)?;
                let mut lines = Vec::new();
                for word in WORDS {
                    lines.push(words.vector(word)?);
                }
                Some((load_pictures(dir, true)?, lines, side))
            }
            None => None,
        };
        let mut detector = CoreMlDetector::load(Path::new(package), "ane")?;
        let classes = detector.class_map().clone();
        let mut step = CameraStep::new(config(max_tiles)?)?;
        let mut decoder = VtDecoder::new(None)?;
        let mut last_us = 0;
        let mut ids = 0;
        let mut new_id = move || {
            ids += 1;
            uuid::Uuid::from_u128(ids)
        };
        let native_too = max_tiles > 0 || look.is_some();
        for file in files {
            for unit in units(Path::new(file))? {
                let decoded = if native_too {
                    decoder.decode_with_native(&unit)
                } else {
                    decoder.decode(&unit).map(|p| p.map(|p| (p, None)))
                };
                let Ok(Some((picture, native))) = decoded else {
                    decoder.reset();
                    continue;
                };
                let at_us = unit.wall_us;
                last_us = at_us;
                let out = picture.with_luma(|data, width, height, stride| {
                    step.picture(
                        at_us,
                        sw_motion::Luma {
                            data,
                            width,
                            height,
                            stride,
                        },
                        &mut new_id,
                    )
                })?;
                let mut ended = gone(&out.step.report.lifecycle);
                let mut events = told(&out.step.incidents);
                let Some(ticket) = out.ticket else {
                    if !ended.is_empty() || !events.is_empty() {
                        println!(
                            "{}",
                            json!({"at_us": at_us, "raw": [], "boxes": [], "ended": ended, "events": events})
                        );
                    }
                    continue;
                };
                let crops = match &native {
                    Some(native) if max_tiles > 0 => {
                        let places = step.plan_tiles(&ticket, native.width(), native.height());
                        tiles::cut(native, &places)
                    }
                    _ => Vec::new(),
                };
                let raw = tiles::detect(&mut detector, &picture, &crops, &classes, MIN).result?;
                let done = step.detections(&ticket, classes.apply(&raw, MIN), &mut new_id);
                ended.extend(gone(&done.report.lifecycle));
                events.extend(told(&done.incidents));
                let mut boxes = Vec::new();
                let mut seen = Vec::new();
                for op in &done.report.ops {
                    let Op::Measured {
                        id,
                        class,
                        rect: r,
                        confidence,
                    } = op
                    else {
                        continue;
                    };
                    let id = id.as_u128() as u64;
                    boxes.push(json!([id, class, r.x, r.y, r.w, r.h, confidence]));
                    if let Some((pictures, lines, side)) = &mut look
                        && matches!(parent(*class), ANIMAL | VEHICLE)
                    {
                        let whole = native.as_ref().unwrap_or(&picture);
                        let (near, place) = around(whole, *r)?;
                        let near = rgb(&near)?;
                        if let Some(cut) =
                            object_cuts(&[place], near.width(), near.height()).first()
                        {
                            let vector = pictures.vector(&near.cut(*cut, *side))?;
                            let alike: Vec<f32> = lines
                                .iter()
                                .map(|l| l.iter().zip(&vector).map(|(a, b)| a * b).sum())
                                .collect();
                            seen.push(json!([id, alike]));
                        }
                    }
                }
                println!(
                    "{}",
                    json!({"at_us": at_us, "raw": scores(&raw), "boxes": boxes, "ended": ended, "events": events, "seen": seen})
                );
            }
        }
        let end = step.end(last_us, sw_track::EndReason::ServerRestart);
        println!(
            "{}",
            json!({"at_us": last_us, "raw": [], "boxes": [], "ended": gone(&end.report.lifecycle), "events": told(&end.incidents)})
        );
        Ok(())
    }

    /// The object events that opened, changed or closed, as `[event, closed, classes, tracks]`.
    fn told(events: &[IncidentEvent]) -> Vec<Value> {
        events
            .iter()
            .filter_map(|e| match e {
                IncidentEvent::Opened(s) | IncidentEvent::Changed(s) | IncidentEvent::Closed(s) => {
                    Some(json!([
                        s.id.as_u128() as u64,
                        s.close.is_some(),
                        s.classes,
                        s.tracks
                            .iter()
                            .map(|t| t.as_u128() as u64)
                            .collect::<Vec<_>>()
                    ]))
                }
                _ => None,
            })
            .collect()
    }

    fn gone(events: &[Lifecycle]) -> Vec<Value> {
        events
            .iter()
            .filter_map(|e| match e {
                Lifecycle::Ended(t) => Some(json!([
                    t.id.as_u128() as u64,
                    t.class,
                    t.samples,
                    t.confirmed_us.is_some(),
                    t.moved_us.is_some()
                ])),
                _ => None,
            })
            .collect()
    }

    /// The part of `whole` with twice the room `object_cuts` needs around `r`, and where `r` is in it as fractions, so a
    /// 4K picture isn't turned into colour for one animal.
    fn around(whole: &Picture, r: Rect) -> Fallible<(Picture, [f64; 4])> {
        let (w, h) = (f64::from(whole.width()), f64::from(whole.height()));
        let [x, y, bw, bh] = [
            f64::from(r.x) * w,
            f64::from(r.y) * h,
            f64::from(r.w) * w,
            f64::from(r.h) * h,
        ];
        let room = (2.0 * bw.max(bh)).max(128.0);
        let even = |v: f64, most: f64| (v.clamp(0.0, most) / 2.0).floor() as u16 * 2;
        let (left, top) = (even(x - room, w), even(y - room, h));
        let (right, bottom) = (even(x + bw + room, w), even(y + bh + room, h));
        let part = whole.crop(left, top, right - left, bottom - top)?;
        let (pw, ph) = (f64::from(right - left), f64::from(bottom - top));
        let place = [
            (x - f64::from(left)) / pw,
            (y - f64::from(top)) / ph,
            bw / pw,
            bh / ph,
        ];
        Ok((part, place))
    }

    /// A picture in colour, from the camera's limited-range BT.709.
    fn rgb(picture: &Picture) -> Fallible<Rgb> {
        let (y, uv) = picture.to_nv12();
        let (w, h) = (usize::from(picture.width()), usize::from(picture.height()));
        let mut out = Vec::with_capacity(w * h * 3);
        for (row, line) in y.chunks_exact(w).enumerate() {
            let chroma = &uv[row / 2 * w..(row / 2 + 1) * w];
            for (x, luma) in line.iter().enumerate() {
                let l = 1.164 * (f32::from(*luma) - 16.0);
                let u = f32::from(chroma[x / 2 * 2]) - 128.0;
                let v = f32::from(chroma[x / 2 * 2 + 1]) - 128.0;
                for c in [l + 1.793 * v, l - 0.213 * u - 0.533 * v, l + 2.112 * u] {
                    out.push(c.round().clamp(0.0, 255.0) as u8);
                }
            }
        }
        Rgb::new(w, h, out).ok_or_else(|| "a picture of no size".into())
    }
}
