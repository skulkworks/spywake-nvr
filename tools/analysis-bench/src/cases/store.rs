//! The store cases: a synthetic analysis store built through `sw-analysis-store`'s public API, the range queries
//! timed on it, and retention passes timed on it.
//!
//! **What is in a store of `days` days.** Ten cameras (`cam-01` to `cam-10`), one live run, and per camera per day
//! the counts of a usual day: 500 tracks (497 moving ones of 145 samples at 10 Hz, 72,065 samples in all, and 3
//! parked cars of 17,268 samples each, one every 5 s from 00:00:30 to 23:59:30); 150 object incidents (each linking its share of the
//! moving tracks, a class and, for every other one, a zone) and 300 motion incidents (with a 30-byte grid: 12 rows of 20 bits, as schema.sql defines `motion_grid`);
//! with `packs`, 375 snapshots (2 or 3 per object incident, each in two renditions, the newest named by the incident) and a preview pack for every
//! hour. The first [`DENSE_DAYS`] days hold every preview picture (11,520 a camera-day: one every 10 s
//! for 22 hours, one every 2 s in the busy hours 07:00 and 17:00); later days hold one preview per pack, because the
//! store API writes previews one transaction at a time and 3.57 million of them took 655 s to write (on the M5 Max under
//! load), far past the run's budget. The retention case removes only dense hours, so every pass it times deletes a
//! full hour's previews, and it checks all 7,750 pack rows as a month's would; what the sparse days leave out is the
//! depth of the preview index (350,000 rows rather than 3.57 million). Image bytes are 16 to 48 bytes each:
//! retention checks that each pack file exists and unlinks it, which costs the same whatever its size, and real
//! sizes would take 33 GB a month. Times start at 2026-01-01T00:00Z. Packs older than the last hour
//! (previews) and day (snapshots) are sealed, as the writer leaves them.
//!
//! The month store (31 days, with packs) is what ten cameras are expected to store; the ten-times store (310 days,
//! no packs) is ten times the rows of every table the queries read.

use crate::report::Measured;
use crate::stats::Summary;
use anyhow::{Context, Result};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::Instant;
use sw_analysis_store::{
    ActivityQuery, AnalysisStore, Image, IncidentQuery, IncidentRow, NewRun, NewSnapshot,
    RetentionLimits, RetentionReport, RunKind, SampleRow, StoreReader, TrackRow, WriteOp,
};
use sw_geom::Us;
use uuid::Uuid;

/// Cameras in every store.
pub const CAMERAS: usize = 10;
const SECOND: Us = 1_000_000;
const HOUR: Us = 3_600 * SECOND;
const DAY: Us = 24 * HOUR;
/// 2026-01-01T00:00:00Z.
pub const START_US: Us = 1_767_225_600 * SECOND;

const MOVING_TRACKS: usize = 497;
const MOVING_SAMPLES: usize = 145;
const PARKED_TRACKS: usize = 3;
const PARKED_EVERY: Us = 5 * SECOND;
/// A motion incident's `motion_grid`: the 20×12 bin map of schema.sql, 12 rows of 20 bits.
const MOTION_GRID_BYTES: usize = 30;
const OBJECT_INCIDENTS: usize = 150;
const MOTION_INCIDENTS: usize = 300;
const PRE_ROLL: Us = 5 * SECOND;
const POST_ROLL: Us = 10 * SECOND;
const BUSY_HOURS: [i64; 2] = [7, 17];
/// Days at the start of a store with packs that hold every preview picture; later days hold one per pack.
pub const DENSE_DAYS: u32 = 3;

/// Where the store of `days` days lives in the scratch directory.
pub fn store_dir(scratch: &Path, days: u32) -> PathBuf {
    scratch.join(format!("store-{days}"))
}

pub(crate) fn open(dir: &Path) -> Result<AnalysisStore> {
    std::fs::create_dir_all(dir.join("images")).context("cannot make the store directory")?;
    AnalysisStore::open(&dir.join("analysis.sqlite"), &dir.join("images"))
        .context("cannot open the store")
}

/// Camera `i`'s name.
pub fn camera(i: usize) -> String {
    format!("cam-{:02}", i + 1)
}

/// A deterministic id: `kind` (1 track, 2 incident, 3 snapshot), camera, day and index.
fn id(kind: u8, cam: usize, day: u32, index: usize) -> Uuid {
    Uuid::from_u128(
        (u128::from(kind) << 120) | ((cam as u128) << 96) | (u128::from(day) << 64) | index as u128,
    )
}

fn sample(at_us: Us, step: u16) -> SampleRow {
    SampleRow {
        at_us,
        x: 1_000 + step % 30_000,
        y: 20_000,
        w: 6_000,
        h: 9_000,
        confidence: 50_000,
        measured: true,
        still: false,
    }
}

/// Sizes of what was built.
#[derive(Default)]
struct Built {
    tracks: u64,
    samples: u64,
    incidents: u64,
    snapshots: u64,
    previews: u64,
}

/// Builds the store of `days` days. Returns the case's figures (time to build and what is in it).
pub fn build(scratch: &Path, days: u32, packs: bool) -> Result<Measured> {
    let dir = store_dir(scratch, days);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).context("cannot clear an old store")?;
    }
    let started = Instant::now();
    let mut store = open(&dir)?;
    let run = store
        .live_run(NewRun {
            kind: RunKind::Live,
            model: "rf-detr-small@2026.12.1".into(),
            model_sha256: "0".repeat(64),
            compute: "gpu".into(),
            label: None,
            started_us: START_US,
        })
        .context("cannot start the run")?
        .id;
    let mut ops = Vec::new();
    for cam in 0..CAMERAS {
        ops.push(WriteOp::CameraSettings {
            camera: camera(cam),
            run,
            from_us: START_US,
            settings: "{\"schedule\":\"steady-2\"}".into(),
        });
    }
    store
        .apply(std::mem::take(&mut ops))
        .context("cannot write settings")?;
    let mut built = Built::default();
    for day in 0..days {
        let day_us = START_US + i64::from(day) * DAY;
        for cam in 0..CAMERAS {
            let name = camera(cam);
            let mut incidents = Vec::new();
            // Object incidents with their moving tracks, spread over the day.
            for j in 0..OBJECT_INCIDENTS {
                let at = day_us + (j as i64 * DAY) / OBJECT_INCIDENTS as i64 + 60 * SECOND;
                let first = j * MOVING_TRACKS / OBJECT_INCIDENTS;
                let last = (j + 1) * MOVING_TRACKS / OBJECT_INCIDENTS;
                let mut tracks = Vec::new();
                for t in first..last {
                    let start = at + (t - first) as i64 * 3 * SECOND;
                    let uuid = id(1, cam, day, t);
                    let samples: Vec<SampleRow> = (0..MOVING_SAMPLES)
                        .map(|k| sample(start + k as i64 * 100_000, k as u16 * 200))
                        .collect();
                    let end = samples.last().map_or(start, |s| s.at_us);
                    push_track(
                        &mut ops,
                        run,
                        &name,
                        uuid,
                        1 + (t % 3) as u16,
                        start,
                        end,
                        samples,
                        t == first,
                    );
                    tracks.push(uuid);
                    built.tracks += 1;
                    built.samples += MOVING_SAMPLES as u64;
                }
                let activity_end =
                    at + (tracks.len() as i64 - 1) * 3 * SECOND + MOVING_SAMPLES as i64 * 100_000;
                let class = 1 + (j % 3) as u16;
                incidents.push(IncidentRow {
                    uuid: id(2, cam, day, j),
                    run,
                    camera: name.clone(),
                    kind: "object".into(),
                    start_us: at - PRE_ROLL,
                    end_us: Some(activity_end + POST_ROLL),
                    activity_start_us: at,
                    activity_end_us: activity_end,
                    // The newest of its 2 or 3 snapshots (written below), as the incident writer records it.
                    snapshot: packs.then(|| id(3, cam, day, j * 3 + 1 + j % 2)),
                    motion_peak: None,
                    motion_grid: None,
                    detector_ran: Some(true),
                    camera_kind: None,
                    topic: None,
                    end_reason: Some("ended".into()),
                    tracks,
                    classes: vec![(class, sw_geom::parent(class))],
                    zones: if j % 2 == 0 {
                        vec!["driveway".into()]
                    } else {
                        Vec::new()
                    },
                    region: None,
                    with_person: None,
                });
            }
            // Parked cars, all day.
            for p in 0..PARKED_TRACKS {
                let uuid = id(1, cam, day, MOVING_TRACKS + p);
                let start = day_us + 30 * SECOND + p as i64 * SECOND;
                let samples: Vec<SampleRow> = (0..(DAY - 2 * 30 * SECOND) / PARKED_EVERY)
                    .map(|k| sample(start + k * PARKED_EVERY, 0))
                    .collect();
                built.samples += samples.len() as u64;
                let end = samples.last().map_or(start, |s| s.at_us);
                push_track(&mut ops, run, &name, uuid, 2, start, end, samples, false);
                built.tracks += 1;
            }
            // Motion incidents, between the object ones.
            for m in 0..MOTION_INCIDENTS {
                let at = day_us + (m as i64 * DAY) / MOTION_INCIDENTS as i64 + 150 * SECOND;
                incidents.push(IncidentRow {
                    uuid: id(2, cam, day, OBJECT_INCIDENTS + m),
                    run,
                    camera: name.clone(),
                    kind: "motion".into(),
                    start_us: at - PRE_ROLL,
                    end_us: Some(at + 8 * SECOND + POST_ROLL),
                    activity_start_us: at,
                    activity_end_us: at + 8 * SECOND,
                    snapshot: None,
                    motion_peak: Some(0.4),
                    motion_grid: Some(vec![0x5a; MOTION_GRID_BYTES]),
                    detector_ran: Some(true),
                    camera_kind: None,
                    topic: None,
                    end_reason: Some("ended".into()),
                    tracks: Vec::new(),
                    classes: Vec::new(),
                    zones: Vec::new(),
                    region: None,
                    with_person: None,
                });
            }
            built.incidents += incidents.len() as u64;
            let object: Vec<(Uuid, Us)> = incidents
                .iter()
                .filter(|i| i.kind == "object")
                .map(|i| (i.uuid, i.activity_start_us))
                .collect();
            ops.extend(incidents.into_iter().map(WriteOp::Incident));
            flush(&mut store, &mut ops)?;
            if packs {
                for (j, (incident, at)) in object.iter().enumerate() {
                    for s in 0..(2 + j % 2) {
                        let at_us = at + s as i64 * 2 * SECOND;
                        store
                            .append_snapshot(
                                NewSnapshot {
                                    uuid: id(3, cam, day, j * 3 + s),
                                    incident: *incident,
                                    camera: name.clone(),
                                    at_us,
                                    media_type: "image/webp".into(),
                                    boxes_json: "[]".into(),
                                    subject: None,
                                },
                                vec![
                                    Image {
                                        width: 640,
                                        height: 360,
                                        bytes: vec![1; 48],
                                    },
                                    Image {
                                        width: 320,
                                        height: 180,
                                        bytes: vec![2; 24],
                                    },
                                ],
                            )
                            .context("cannot write a snapshot")?;
                        built.snapshots += 1;
                    }
                }
                for hour in 0..24 {
                    let every = if day >= DENSE_DAYS {
                        HOUR
                    } else if BUSY_HOURS.contains(&hour) {
                        2 * SECOND
                    } else {
                        10 * SECOND
                    };
                    let mut at = day_us + hour * HOUR;
                    while at < day_us + (hour + 1) * HOUR {
                        store
                            .append_preview(
                                &name,
                                at,
                                Image {
                                    width: 320,
                                    height: 180,
                                    bytes: vec![3; 16],
                                },
                                "image/webp",
                            )
                            .context("cannot write a preview")?;
                        built.previews += 1;
                        at += every;
                    }
                }
            }
        }
        if packs {
            store
                .seal_due(START_US + i64::from(day + 1) * DAY)
                .context("cannot seal packs")?;
        }
    }
    drop(store);
    let measured_s = started.elapsed().as_secs_f64();
    Ok(Measured {
        measured_s,
        details: json!({
            "days": days,
            "cameras": CAMERAS,
            "packs": packs,
            "build_s": measured_s,
            "tracks": built.tracks,
            "samples": built.samples,
            "incidents": built.incidents,
            "snapshots": built.snapshots,
            "previews": built.previews,
            "dense_preview_days": if packs { DENSE_DAYS.min(days) } else { 0 },
            "database_bytes": file_bytes(&dir.join("analysis.sqlite")),
            "pack_bytes": dir_bytes(&dir.join("images")),
            "pack_files": dir_files(&dir.join("images")),
        }),
        ..Measured::default()
    })
}

#[allow(clippy::too_many_arguments)]
fn push_track(
    ops: &mut Vec<WriteOp>,
    run: sw_analysis_store::RunId,
    camera: &str,
    uuid: Uuid,
    class: u16,
    start: Us,
    end: Us,
    samples: Vec<SampleRow>,
    zone: bool,
) {
    let row = TrackRow {
        uuid,
        run,
        camera: camera.to_string(),
        class,
        start_us: start,
        last_us: start,
        end_us: None,
        end_reason: None,
        confirmed_us: Some(start),
        moved_us: Some(start),
        stationary_since_us: None,
        max_confidence: 50_000,
        samples: 0,
        counted_us: None,
    };
    ops.push(WriteOp::Track(row.clone()));
    if zone {
        ops.push(WriteOp::TrackZone {
            track: uuid,
            zone: "driveway".into(),
            entered_us: start,
        });
    }
    ops.push(WriteOp::Samples {
        track: uuid,
        samples,
    });
    ops.push(WriteOp::Track(TrackRow {
        last_us: end,
        end_us: Some(end),
        end_reason: Some("lost".into()),
        ..row
    }));
}

/// Applies the ops in batches of at most 2,000, as the writer does.
fn flush(store: &mut AnalysisStore, ops: &mut Vec<WriteOp>) -> Result<()> {
    while !ops.is_empty() {
        let rest = ops.split_off(ops.len().min(2_000));
        store
            .apply(std::mem::replace(ops, rest))
            .context("cannot write the store")?;
    }
    Ok(())
}

fn file_bytes(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| m.len())
}

/// Calls `f` for every file under `dir` except the hidden ones: the image directory's own bookkeeping (its `.sw-images`
/// marker and the like) is not a pack, so neither the pack count nor the pack bytes include it.
fn walk(dir: &Path, f: &mut dyn FnMut(&std::fs::Metadata)) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        if e.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let Ok(m) = e.metadata() else { continue };
        if m.is_dir() {
            walk(&e.path(), f);
        } else {
            f(&m);
        }
    }
}

fn dir_bytes(dir: &Path) -> u64 {
    let mut total = 0;
    walk(dir, &mut |m| total += m.len());
    total
}

fn dir_files(dir: &Path) -> u64 {
    let mut n = 0;
    walk(dir, &mut |_| n += 1);
    n
}

/// One timed query: a name and the call.
type Query = (String, Box<dyn Fn(&StoreReader) -> Result<usize>>);

/// The queries timed, at the oldest, middle and newest day (camera_tracks: the middle hour of that day) of the
/// store, plus the incident list's first page with no range. `incidents` runs three ways a day: newest first (the
/// list's default page), oldest first, and filtered to one camera's object incidents in one zone.
fn queries(days: u32) -> Vec<Query> {
    let mut out: Vec<Query> = Vec::new();
    let last = i64::from(days.max(1)) - 1;
    let end_of_data = START_US + i64::from(days) * DAY;
    for (label, day) in [("oldest", 0), ("middle", last / 2), ("newest", last)] {
        let day_us = START_US + day * DAY;
        out.push((
            format!("incidents/day/{label}"),
            Box::new(move |r: &StoreReader| {
                let q = IncidentQuery {
                    start_us: Some(day_us),
                    end_us: Some(day_us + DAY),
                    limit: 100,
                    ..IncidentQuery::default()
                };
                Ok(r.incidents(&q)?.0.len())
            }),
        ));
        // Ascending from the day's start: the index scan's lower side is unbounded, so it walks every earlier day.
        out.push((
            format!("incidents/day-asc/{label}"),
            Box::new(move |r: &StoreReader| {
                let q = IncidentQuery {
                    start_us: Some(day_us),
                    end_us: Some(day_us + DAY),
                    ascending: true,
                    limit: 100,
                    ..IncidentQuery::default()
                };
                Ok(r.incidents(&q)?.0.len())
            }),
        ));
        // One camera's object incidents in one zone: 75 a day, fewer than a page, so the scan runs to its
        // unbounded side.
        out.push((
            format!("incidents/day-filtered/{label}"),
            Box::new(move |r: &StoreReader| {
                let q = IncidentQuery {
                    cameras: vec![camera(0)],
                    kinds: vec!["object".into()],
                    zones: vec!["driveway".into()],
                    start_us: Some(day_us),
                    end_us: Some(day_us + DAY),
                    limit: 100,
                    ..IncidentQuery::default()
                };
                Ok(r.incidents(&q)?.0.len())
            }),
        ));
        out.push((
            format!("activity/day-5min/{label}"),
            Box::new(move |r: &StoreReader| {
                let q = ActivityQuery {
                    cameras: Vec::new(),
                    classes: Vec::new(),
                    zones: Vec::new(),
                    kinds: Vec::new(),
                    start_us: day_us,
                    end_us: day_us + DAY,
                    resolution_us: 300 * SECOND,
                    now_us: end_of_data,
                    area: None,
                };
                Ok(r.activity(&q)?
                    .iter()
                    .map(|(_, b)| b.iter().map(|b| b.count as usize).sum::<usize>())
                    .sum())
            }),
        ));
        out.push((
            format!("camera_tracks/hour/{label}"),
            Box::new(move |r: &StoreReader| {
                let from = day_us + 12 * HOUR;
                Ok(r.camera_tracks(&camera(0), from, from + HOUR, true)?
                    .iter()
                    .map(|(_, s)| s.len())
                    .sum())
            }),
        ));
    }
    out.push((
        "incidents/latest-page".into(),
        Box::new(|r: &StoreReader| {
            Ok(r.incidents(&IncidentQuery {
                limit: 100,
                ..IncidentQuery::default()
            })?
            .0
            .len())
        }),
    ));
    out
}

/// Opens the store of `days` days for the query case.
pub fn prepare_queries(scratch: &Path, days: u32) -> Result<(AnalysisStore, StoreReader)> {
    let dir = store_dir(scratch, days);
    anyhow::ensure!(
        dir.join("analysis.sqlite").exists(),
        "the store of {days} days was not built"
    );
    let store = open(&dir)?;
    let reader = store.reader().context("cannot open a reader")?;
    Ok((store, reader))
}

/// Calls every query once, untimed, so the first timed call does not pay for reading the pages in.
pub fn warm_queries(reader: &StoreReader, days: u32) -> Result<()> {
    for (_, q) in queries(days) {
        q(reader)?;
    }
    Ok(())
}

/// Runs every query round-robin for `seconds`, each call timed (after [`warm_queries`]).
pub fn time_queries(reader: &StoreReader, days: u32, seconds: f64) -> Result<serde_json::Value> {
    let qs = queries(days);
    let mut times: Vec<Vec<f64>> = vec![Vec::new(); qs.len()];
    let mut rows = vec![0usize; qs.len()];
    let started = Instant::now();
    while started.elapsed().as_secs_f64() < seconds {
        for (i, (_, q)) in qs.iter().enumerate() {
            let t = Instant::now();
            rows[i] = q(reader)?;
            times[i].push(t.elapsed().as_secs_f64() * 1000.0);
        }
    }
    let series: Vec<_> = qs
        .iter()
        .zip(times.iter().zip(&rows))
        .map(|((name, _), (t, n))| json!({"query": name, "ms": Summary::of(t), "result_size": n}))
        .collect();
    Ok(json!({ "days": days, "queries": series }))
}

/// Runs retention passes on the month store for `seconds` (at most until the dense days are gone): alternately a pass that removes nothing (the floor
/// unchanged: what every 10-minute pass costs) and a pass with the floor one hour later (what the pass that removes
/// an hour of every camera's data costs). Floors start at the store's first hour.
pub fn time_retention(
    store: &mut AnalysisStore,
    days: u32,
    seconds: f64,
) -> Result<serde_json::Value> {
    let cameras: Vec<String> = (0..CAMERAS).map(camera).collect();
    let now_us = START_US + i64::from(days) * DAY;
    let limits = RetentionLimits {
        preview_max_bytes: 20 << 30,
        analysis_max_age_us: 31 * DAY,
        free_bytes: Some(100 << 30),
        free_reserve_bytes: 1 << 30,
    };
    let mut floor = START_US;
    let mut steady = Vec::new();
    let mut advance = Vec::new();
    let mut removed = RetentionReport::default();
    let started = Instant::now();
    // Only dense hours are removed (see the module's notes), and never the last day.
    let last_floor =
        (START_US + i64::from(DENSE_DAYS.min(days.saturating_sub(1))) * DAY).min(now_us - DAY);
    while started.elapsed().as_secs_f64() < seconds && floor + HOUR <= last_floor {
        for advancing in [false, true] {
            if advancing {
                floor += HOUR;
            }
            let f = floor;
            let t = Instant::now();
            let r = store
                .retain(&cameras, &|_| Some(f), now_us, limits)
                .context("retention pass failed")?;
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            if advancing {
                advance.push(ms)
            } else {
                steady.push(ms)
            }
            removed.incidents += r.incidents;
            removed.tracks += r.tracks;
            removed.previews += r.previews;
            removed.packs_removed += r.packs_removed;
            removed.runs += r.runs;
            removed.bad_rows += r.bad_rows;
        }
    }
    Ok(json!({
        "days": days,
        "steady_pass_ms": Summary::of(&steady),
        "advance_1h_pass_ms": Summary::of(&advance),
        "hours_removed": advance.len(),
        "removed": {
            "incidents": removed.incidents,
            "tracks": removed.tracks,
            "previews": removed.previews,
            "packs": removed.packs_removed,
            "runs": removed.runs,
            "bad_rows": removed.bad_rows,
        },
    }))
}

/// Opens the month store for the retention case.
pub fn prepare_retention(scratch: &Path, days: u32) -> Result<AnalysisStore> {
    let dir = store_dir(scratch, days);
    anyhow::ensure!(
        dir.join("analysis.sqlite").exists(),
        "the store of {days} days was not built"
    );
    open(&dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_small_store_builds_and_answers_every_query_and_retention_pass() {
        let scratch = tempfile::tempdir().unwrap();
        let m = build(scratch.path(), 2, true).unwrap();
        assert_eq!(m.details["tracks"], 2 * 10 * 500);
        assert_eq!(m.details["incidents"], 2 * 10 * 450);
        assert_eq!(m.details["previews"], 2 * 10 * 11_520);
        assert_eq!(m.details["snapshots"], 2 * 10 * 375);
        // 24 preview packs and one snapshot pack per camera-day.
        assert_eq!(m.details["pack_files"], 2 * 10 * 25);
        let (_store, reader) = prepare_queries(scratch.path(), 2).unwrap();
        warm_queries(&reader, 2).unwrap();
        let q = time_queries(&reader, 2, 0.05).unwrap();
        let series = q["queries"].as_array().unwrap();
        assert_eq!(series.len(), 16);
        for s in series {
            assert!(s["ms"]["count"].as_u64().unwrap() >= 1, "{s}");
            assert!(s["result_size"].as_u64().unwrap() > 0, "{s}");
        }
        let filtered = series
            .iter()
            .find(|s| s["query"] == "incidents/day-filtered/newest")
            .unwrap();
        // One camera's object incidents in the driveway zone: every other one of 150.
        assert_eq!(filtered["result_size"], 75);
        // Object incidents carry their newest snapshot, so the list hydrates it as it will in use.
        let (page, _) = reader
            .incidents(&IncidentQuery {
                kinds: vec!["object".into()],
                limit: 50,
                ..IncidentQuery::default()
            })
            .unwrap();
        assert_eq!(page.len(), 50);
        for i in &page {
            assert!(
                i.snapshot_at_us.is_some(),
                "an object incident has no snapshot"
            );
            assert_eq!(i.snapshot_widths, [320, 640]);
        }
        drop(reader);
        let mut store = prepare_retention(scratch.path(), 2).unwrap();
        let r = time_retention(&mut store, 2, 0.05).unwrap();
        assert!(r["advance_1h_pass_ms"]["count"].as_u64().unwrap() >= 1);
        assert_eq!(r["removed"]["bad_rows"], 0);
        assert!(r["removed"]["previews"].as_u64().unwrap() > 0, "{r}");
        assert!(r["removed"]["packs"].as_u64().unwrap() > 0, "{r}");
    }
}
