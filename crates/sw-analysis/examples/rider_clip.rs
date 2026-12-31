//! Runs a clip through a detector package and the camera step, and prints the tracks as JSON lines, to check the rider
//! rule on public daylight video, which `spywake analysis replay` can't read.
//!
//! ```text
//! tools/models/fetch.sh fixtures
//! ffmpeg -i fixtures/public/day.mp4 -f rawvideo -pix_fmt nv12 day.nv12
//! cargo run --release -p sw-analysis --example rider_clip -- models/rf-detr-medium/2026.12.2 day.nv12 15 [off] [boxes]
//! ```
//!
//! The raw clip is 640×360 NV12 at the rate given; `off` turns the rider rule off, and `boxes` prints the person and
//! two-wheeler boxes of every run. Every picture is offered to the
//! `steady-1` schedule with minimum confidence 0.2 and strong 0.3.
#[cfg(target_os = "macos")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use sw_analysis::{CameraConfig, CameraStep};
    use sw_cadence::Schedule;
    use sw_geom::{CellMask, Us};
    use sw_track::{Lifecycle, ReportSettings, RiderSettings, TrackState, TrackerSettings};
    use sw_vision::{CoreMlDetector, Detector, Picture};

    const SEC: Us = 1_000_000;
    const LUMA: usize = 640 * 360;
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [package, clip, rate, rest @ ..] = &args[..] else {
        return Err("usage: rider_clip PACKAGE CLIP.nv12 FRAMES_A_SECOND [off] [boxes]".into());
    };
    let rate: i64 = rate.parse()?;
    let mut riders = RiderSettings::default();
    if rest.iter().any(|a| a == "off") {
        riders.pose_runs = 0;
    }
    let show_boxes = rest.iter().any(|a| a == "boxes");
    let mut detector = CoreMlDetector::load(std::path::Path::new(package), "gpu")?;
    let classes = detector.class_map().clone();
    let mut step = CameraStep::new(CameraConfig {
        camera_index: 0,
        cameras: 1,
        schedule: Schedule::named("steady-1")?,
        aspect: 16.0 / 9.0,
        motion: sw_motion::MotionParams::default(),
        motion_mask: CellMask::empty(sw_motion::GRID_W, sw_motion::GRID_H),
        detection_masks: Vec::new(),
        zones: Vec::new(),
        tracker: TrackerSettings {
            min_confidence: 0.2,
            strong: 0.3,
            ..TrackerSettings::default()
        },
        riders,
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
        tiles: 0,
    })?;
    let mut ids = 0;
    let mut new_id = move || {
        ids += 1;
        uuid::Uuid::from_u128(ids)
    };
    let names = sw_geom::builtin_classes();
    let mut tracks: Vec<(TrackState, sw_geom::Rect)> = Vec::new();
    let mut note = |events: &[Lifecycle]| {
        for event in events {
            let (Lifecycle::Started(t)
            | Lifecycle::Confirmed(t)
            | Lifecycle::Changed(t)
            | Lifecycle::Ended(t)) = event;
            match tracks.iter_mut().find(|(known, _)| known.id == t.id) {
                Some((known, _)) => *known = t.clone(),
                None => tracks.push((t.clone(), t.last_rect)),
            }
        }
    };
    let raw = std::fs::read(clip)?;
    for (n, frame) in raw.as_chunks::<{ LUMA * 3 / 2 }>().0.iter().enumerate() {
        let at_us = 60 * SEC + i64::try_from(n)? * SEC / rate;
        let (y, uv) = frame.split_at(LUMA);
        let luma = sw_motion::Luma {
            data: y,
            width: 640,
            height: 360,
            stride: 640,
        };
        let out = step.picture(at_us, luma, &mut new_id)?;
        note(&out.step.report.lifecycle);
        if let Some(ticket) = out.ticket {
            let picture =
                Picture::from_nv12(at_us, 1, 640, 360, 16.0 / 9.0, y.to_vec(), uv.to_vec())?;
            let boxes = classes.apply(&detector.detect(&picture)?, 0.2);
            if show_boxes {
                for (r, confidence, class) in &boxes {
                    if sw_geom::parent(*class) == sw_geom::PERSON
                        || sw_geom::rider_of(*class).is_some()
                    {
                        eprintln!(
                            "{:.2} {class} x {:.3} y {:.3} w {:.3} h {:.3} {confidence:.2}",
                            (at_us - 60 * SEC) as f64 / SEC as f64,
                            r.x,
                            r.y,
                            r.w,
                            r.h
                        );
                    }
                }
            }
            let out = step.detections(&ticket, boxes, &mut new_id);
            note(&out.report.lifecycle);
        }
    }
    let last = 60 * SEC + i64::try_from(raw.len() / (LUMA * 3 / 2))? * SEC / rate;
    note(
        &step
            .end(last, sw_track::EndReason::ServerRestart)
            .report
            .lifecycle,
    );
    for (t, first) in &tracks {
        let name = names
            .iter()
            .find(|c| c.code == t.class)
            .map_or("?", |c| c.name.as_str());
        let show = |r: sw_geom::Rect| [r.x, r.y, r.w, r.h].map(|v| (v * 1e3).round() / 1e3);
        let seconds = |us: Us| (us - 60 * SEC) as f64 / SEC as f64;
        println!(
            "{{\"class\":\"{name}\",\"from_s\":{:.2},\"to_s\":{:.2},\"samples\":{},\"confirmed\":{},\"moved\":{},\"first_box\":{:?},\"last_box\":{:?}}}",
            seconds(t.start_us),
            seconds(t.last_us),
            t.samples,
            t.confirmed_us.is_some(),
            t.moved_us.is_some(),
            show(*first),
            show(t.last_rect),
        );
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("rider_clip needs a Core ML detector");
}
