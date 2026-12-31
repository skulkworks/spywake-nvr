//! The replay command's own parts.
use super::*;
use crate::kept_video::ArchiveFootage;
use sw_analysis::replay::{Footage, FootageItem};
use sw_api::CameraAnalysisValues;
use sw_media::{Parameters, StreamKey, StreamKind};
use sw_store::ArchiveReader;

#[test]
fn times_parse_and_print_in_utc() {
    assert_eq!(parse_time("1970-01-01T00:00Z").unwrap(), 0);
    assert_eq!(
        parse_time("2026-12-14T10:30:15Z").unwrap(),
        1_797_244_215 * SEC
    );
    assert_eq!(format_time(1_797_244_215 * SEC), "2026-12-14T10:30:15Z");
    assert_eq!(
        format_time(parse_time("2024-02-29T23:59Z").unwrap()),
        "2024-02-29T23:59:00Z"
    );
    for bad in [
        "2026-12-14T10:30",
        "2026-02-30T00:00Z",
        "2026-12-14 10:30Z",
        "2026-1-14T10:30Z",
        "2026-12-14T24:00Z",
    ] {
        assert!(parse_time(bad).is_err(), "{bad}");
    }
}

#[test]
fn motion_parameters_are_checked() {
    let p = motion_params(&["k=3.5".into(), "persistence=1".into()]).unwrap();
    assert_eq!((p.k, p.persistence), (3.5, 1));
    assert!(motion_params(&["persistence=3".into()]).is_err());
    assert!(motion_params(&["speed=1".into()]).is_err());
    assert!(motion_params(&["k".into()]).is_err());
    assert!(motion_params(&["k=fast".into()]).is_err());
}

#[test]
fn tracking_parameters_are_checked() {
    let track = |p: &[&str]| track_params(&p.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    let p = track(&["moved_sure=0.4", "tentative_us=3000000"]).unwrap();
    assert_eq!(p.report.moved_sure, 0.4);
    assert_eq!((p.tentative_us, p.lost_us), (Some(3_000_000), None));
    assert_eq!(
        track(&["lost_us=2000000"]).unwrap().lost_us,
        Some(2_000_000)
    );
    assert_eq!(track(&[]).unwrap(), TrackParams::default());
    for bad in [
        "moved_sure=2",
        "moved_sure=NaN",
        "moved_sure",
        "speed=1",
        "lost_us=-1",
        "lost_us=soon",
        "tentative_us=60000001",
    ] {
        assert!(track(&[bad]).is_err(), "{bad}");
    }
    let twice = track(&["lost_us=1", "moved_sure=0.4", "lost_us=2"]);
    assert!(twice.unwrap_err().to_string().contains("given twice"));
}

#[test]
fn the_clutter_filter_is_normal_unless_the_replay_names_a_level() {
    assert_eq!(motion_params(&[]).unwrap().clutter, Clutter::Normal);
    assert_eq!(server_motion().clutter, Clutter::Normal);
    for (name, level) in [
        ("off", Clutter::Off),
        ("normal", Clutter::Normal),
        ("strong", Clutter::Strong),
    ] {
        let p = motion_params(&[format!("clutter={name}")]).unwrap();
        assert_eq!(p.clutter, level);
    }
    assert!(motion_params(&["clutter=loud".into()]).is_err());

    let dir = tempfile::tempdir().unwrap();
    let camera = setup(sw_store::Config {
        root: dir.path().join("footage"),
        volume: None,
        index: dir.path().join("index.db"),
        segment_seconds: 2,
        quota_bytes: None,
        retention: Default::default(),
        removing: Default::default(),
    });
    let config = camera_config(&camera.analysis, &Overrides::default()).unwrap();
    assert_eq!(config.motion.clutter, Clutter::Normal);
}

#[test]
fn plain_motion_is_counted_per_hour_with_the_filter_off_and_on() {
    let start = parse_time("2026-12-16T00:30Z").unwrap();
    let end = parse_time("2026-12-16T03:00Z").unwrap();
    let at = |t: &str| parse_time(t).unwrap();
    let off = [
        at("2026-12-16T00:31Z"),
        at("2026-12-16T00:59Z"),
        at("2026-12-16T01:00Z"),
        at("2026-12-16T02:59Z"),
    ];
    let on = [at("2026-12-16T01:00Z")];
    let m = PlainMotion::new(start, end, Clutter::Normal, &off, &on);
    assert_eq!(
        (m.off.clone(), m.on.clone()),
        (vec![2, 1, 1], vec![0, 1, 0])
    );

    let v = m.json(2.5);
    assert_eq!(v["filter"], "normal");
    assert_eq!((v["off"].as_u64(), v["on"].as_u64()), (Some(4), Some(1)));
    assert_eq!(v["off_per_camera_hour"].as_f64(), Some(1.6));
    assert_eq!(v["on_per_camera_hour"].as_f64(), Some(0.4));
    let hours = v["hours"].as_array().unwrap();
    assert_eq!(hours.len(), 3);
    assert_eq!(hours[1]["hour"], "2026-12-16T01:00:00Z");
    assert_eq!(
        (hours[1]["off"].as_u64(), hours[1]["on"].as_u64()),
        (Some(1), Some(1))
    );

    let mut text = String::new();
    m.text(&mut text, 2.5);
    assert!(
        text.contains("filter off 4 (1.6 per camera-hour), filter normal 1 (0.4 per camera-hour)"),
        "{text}"
    );
    assert!(text.contains("2026-12-16T02:00:00Z"), "{text}");

    let unfiltered = PlainMotion::new(start, end, Clutter::Off, &off, &off);
    let v = unfiltered.json(2.5);
    assert_eq!((v["off"].as_u64(), v["on"].is_null()), (Some(4), true));
    assert!(v["hours"][0]["on"].is_null());
    let mut text = String::new();
    unfiltered.text(&mut text, 2.5);
    assert!(
        text.contains("4 (1.6 per camera-hour), clutter filter off"),
        "{text}"
    );

    // A replay ending on the hour holds no hour after it; one inside an hour holds that hour.
    assert_eq!(
        PlainMotion::new(start, at("2026-12-16T00:40Z"), Clutter::Off, &[], &[])
            .off
            .len(),
        1
    );
}

// --- A replay beside a recording archive ---

use std::time::{Duration, Instant};
use sw_analysis::replay::fixture;
use sw_analysis_store::WriteOp;
use sw_media::{AccessUnit, UnitSink};

const CAMERA: &str = "00000000-0000-4000-8000-0000000000c1";
/// A 5 fps sub stream with a key every second.
const FRAME: Us = 200_000;

fn parameters() -> Arc<Parameters> {
    let init = include_bytes!("../../../sw-store/tests/synthetic-avc.init");
    let at = init.windows(4).rposition(|p| p == b"avc1").unwrap() - 4;
    let len = u32::from_be_bytes(init[at..at + 4].try_into().unwrap()) as usize;
    Arc::new(Parameters {
        codec: sw_media::Codec::H264,
        width: 640,
        height: 360,
        sample_entry: init[at..at + len].to_vec().into(),
    })
}

fn unit(parameters: &Arc<Parameters>, base: Us, n: i64) -> AccessUnit {
    let at = n * FRAME;
    let key = n % 5 == 0;
    AccessUnit {
        parameters: Arc::clone(parameters),
        key,
        wall_us: base + at,
        arrival_us: base + at,
        sequence: n as u64,
        camera_tick: at * 9 / 100,
        nominal_ticks: 18_000,
        data: vec![0, 0, 0, 2, if key { 0x65 } else { 0x41 }, 1].into(),
    }
}

fn setup(archive: sw_store::Config) -> CameraSetup {
    CameraSetup {
        analysis: CameraAnalysis {
            osd: vec![],
            id: sw_api::Id::try_from(CAMERA.to_owned()).unwrap(),
            values: CameraAnalysisValues::default(),
            aspect: None,
            zones: Vec::new(),
            masks: Vec::new(),
            kind: StreamKind::Sub,
            tiles: 0,
            has: crate::analysis_config::Streams {
                main: true,
                sub: true,
            },
            pre_us: 5 * SEC,
            post_us: 10 * SEC,
            index: 0,
            cameras: 1,
        },
        name: "Fixture".to_owned(),
        kind: StreamKind::Sub,
        video: KeptVideo {
            camera: CAMERA.to_owned(),
            stream: StreamKey::new(CAMERA, StreamKind::Sub).unwrap(),
            archive,
            index_volume: None,
        },
    }
}

/// The live run's own rows: the run and its camera settings.
fn live_rows(db: &Path, run: i64) -> Vec<String> {
    let db = rusqlite::Connection::open(db).unwrap();
    let mut rows: Vec<String> = db
        .prepare("SELECT id, uuid, kind, model, ended_us FROM runs WHERE id = ?1")
        .unwrap()
        .query_map([run], |r| {
            Ok(format!(
                "{:?} {:?} {:?} {:?} {:?}",
                r.get::<_, i64>(0)?,
                r.get::<_, Vec<u8>>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<i64>>(4)?
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let settings: Vec<String> = db
        .prepare("SELECT camera, from_us, settings FROM camera_settings WHERE run = ?1")
        .unwrap()
        .query_map([run], |r| {
            Ok(format!(
                "{} {} {}",
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    rows.extend(settings);
    rows
}

/// The archive is held open by a writer that keeps recording during the replay: the replay reads what was
/// committed, never waits for or takes the writer's lock, and writes only its own run.
#[test]
fn a_replay_reads_beside_a_recording_archive_and_writes_only_its_own_run() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("footage");
    std::fs::create_dir(&root).unwrap();
    let cfg = sw_store::Config {
        volume: Some(sw_store::initialize(&root).unwrap()),
        root,
        index: dir.path().join("index.db"),
        segment_seconds: 60,
        quota_bytes: None,
        retention: Default::default(),
        removing: Default::default(),
    };
    let mut archive = sw_store::Archive::open(cfg.clone()).unwrap();
    let key = StreamKey::new(CAMERA, StreamKind::Sub).unwrap();
    let writer = archive.writer(&key, false).unwrap();
    let params = parameters();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_micros() as Us;
    // On a minute, so the walker crosses in the first 10 s.
    let base = (now - 3_600 * SEC).div_euclid(60 * SEC) * 60 * SEC;
    for n in 0..300 {
        writer.push(unit(&params, base, n)).unwrap();
    }
    // The writer commits its index every few seconds; a reader in another process sees only what is committed.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let ro = ArchiveReader::open_read_only(cfg.clone()).unwrap();
        let covered = ro.coverage(&key, base, base + 60 * SEC).unwrap();
        if covered
            .last()
            .is_some_and(|(_, end)| *end >= base + 299 * FRAME)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the index was not committed: {covered:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    let store_path = dir.path().join("analysis.sqlite");
    let mut store = AnalysisStore::open(&store_path, &dir.path().join("analysis")).unwrap();
    let live = store
        .live_run(NewRun {
            kind: RunKind::Live,
            model: "live@1".to_owned(),
            model_sha256: "0".repeat(64),
            compute: "gpu".to_owned(),
            label: None,
            started_us: base,
        })
        .unwrap();
    store
        .apply(vec![WriteOp::CameraSettings {
            camera: CAMERA.to_owned(),
            run: live.id,
            from_us: base,
            settings: "{\"live\":true}".to_owned(),
        }])
        .unwrap();
    let before = live_rows(&store_path, live.id.0);
    let reader = store.reader().unwrap();

    let camera = setup(cfg.clone());
    let config = camera_config(&camera.analysis, &Overrides::default()).unwrap();
    let footage = camera.video.footage(base, base + 60 * SEC).unwrap();
    let fakes = fixture::fakes();
    let replayed = std::thread::spawn(move || {
        replay(
            ReplayConfig {
                start_us: base,
                end_us: base + 60 * SEC,
                workers: 2,
                source: None,
                schedule: None,
                skipped: Vec::new(),
                detector: fakes.detector,
                run: NewRun {
                    kind: RunKind::Replay,
                    model: "fake@0".to_owned(),
                    model_sha256: "0".repeat(64),
                    compute: "gpu".to_owned(),
                    label: Some("beside".to_owned()),
                    started_us: base,
                },
                stop: Arc::new(AtomicBool::new(false)),
                clock: system_clock(),
            },
            store,
            vec![ReplayCamera {
                id: CAMERA.to_owned(),
                config,
                settings: "{}".to_owned(),
                source: Some("sub".to_owned()),
                footage: Box::new(footage),
                decoder: (fakes.decoder)(),
            }],
        )
    });
    // Recording carries on while the replay runs, every push accepted at once.
    let mut n = 300;
    let mut slowest = Duration::ZERO;
    while !replayed.is_finished() || n == 300 {
        let started = Instant::now();
        writer.push(unit(&params, base, n)).unwrap();
        slowest = slowest.max(started.elapsed());
        n += 1;
        std::thread::sleep(Duration::from_millis(5));
    }
    let report = replayed.join().unwrap().unwrap();
    assert!(slowest < Duration::from_millis(500), "{slowest:?}");
    for _ in 0..5 {
        writer.push(unit(&params, base, n)).unwrap();
        n += 1;
    }
    // The writer's lock is still held by the recording archive.
    assert!(sw_store::Archive::open(cfg.clone()).is_err());

    assert_eq!(report.outcome, Outcome::Completed);
    assert!(report.run_ended);
    assert_eq!(report.run.run.kind, RunKind::Replay);
    let cam = &report.cameras[0];
    assert_eq!(cam.pictures, 300);
    assert_eq!(cam.runs, cam.tickets);
    assert_eq!(cam.tracks, 1);
    let comparison = compare(&reader, &report).unwrap();
    let object = comparison.cameras[0]
        .incidents
        .iter()
        .find(|k| k.kind == "object")
        .unwrap();
    assert_eq!((object.replay, object.live), (1, 0));
    assert_eq!(live_rows(&store_path, live.id.0), before);

    drop(writer);
    archive.close_writer(&key).unwrap();
    archive.shutdown().unwrap();
}

// --- Where the footage starts, and segments removed by retention ---

/// 8 s of the camera's sub stream at 5 fps with a key every 2 s, in 2 s segments, written and closed. Returns the
/// archive's configuration, the base time and the segment files in time order.
fn two_second_gops(dir: &Path) -> (sw_store::Config, Us, Vec<PathBuf>) {
    let root = dir.join("footage");
    std::fs::create_dir(&root).unwrap();
    let cfg = sw_store::Config {
        volume: Some(sw_store::initialize(&root).unwrap()),
        root,
        index: dir.join("index.db"),
        segment_seconds: 2,
        quota_bytes: None,
        retention: Default::default(),
        removing: Default::default(),
    };
    let mut archive = sw_store::Archive::open(cfg.clone()).unwrap();
    let key = StreamKey::new(CAMERA, StreamKind::Sub).unwrap();
    let writer = archive.writer(&key, false).unwrap();
    let params = parameters();
    let base = 1_700_000_040 * SEC;
    for n in 0..40 {
        let mut u = unit(&params, base, n);
        u.key = n % 10 == 0;
        u.data = vec![0, 0, 0, 2, if u.key { 0x65 } else { 0x41 }, 1].into();
        writer.push(u).unwrap();
    }
    drop(writer);
    archive.close_writer(&key).unwrap();
    archive.shutdown().unwrap();
    let db = rusqlite::Connection::open(&cfg.index).unwrap();
    let paths: Vec<String> = db
        .prepare("SELECT path FROM segments ORDER BY wall")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let files = paths.iter().map(|p| cfg.root.join(p)).collect();
    (cfg, base, files)
}

/// Replays `footage` of the camera from `start_us` to `end_us` with the fakes into a new store in `dir`.
fn replay_footage(dir: &Path, footage: ArchiveFootage, start_us: Us, end_us: Us) -> ReplayReport {
    let store = AnalysisStore::open(&dir.join("analysis.sqlite"), &dir.join("analysis")).unwrap();
    let camera = setup(sw_store::Config {
        root: dir.join("footage"),
        volume: None,
        index: dir.join("index.db"),
        segment_seconds: 2,
        quota_bytes: None,
        retention: Default::default(),
        removing: Default::default(),
    });
    let fakes = fixture::fakes();
    replay(
        ReplayConfig {
            start_us,
            end_us,
            workers: 2,
            source: None,
            schedule: None,
            skipped: Vec::new(),
            detector: fakes.detector,
            run: NewRun {
                kind: RunKind::Replay,
                model: "fake@0".to_owned(),
                model_sha256: "0".repeat(64),
                compute: "gpu".to_owned(),
                label: None,
                started_us: start_us,
            },
            stop: Arc::new(AtomicBool::new(false)),
            clock: system_clock(),
        },
        store,
        vec![ReplayCamera {
            id: CAMERA.to_owned(),
            config: camera_config(&camera.analysis, &Overrides::default()).unwrap(),
            settings: "{}".to_owned(),
            source: Some("sub".to_owned()),
            footage: Box::new(footage),
            decoder: (fakes.decoder)(),
        }],
    )
    .unwrap()
}

/// A range starting mid-GOP is analysed from its start: decoding begins at the key before it.
#[test]
fn a_range_starting_between_keys_analyses_every_picture_in_it() {
    let dir = tempfile::tempdir().unwrap();
    let (cfg, base, _) = two_second_gops(dir.path());
    let (start, end) = (base + 1_200_000, base + 2_900_000);
    let reader = ArchiveReader::open_read_only(cfg).unwrap();
    let key = StreamKey::new(CAMERA, StreamKind::Sub).unwrap();
    let footage = ArchiveFootage::open(&reader, &key, start, end).unwrap();
    let report = replay_footage(dir.path(), footage, start, end);
    assert_eq!(report.outcome, Outcome::Completed);
    // 1.2, 1.4, ... 2.8 s.
    assert_eq!(report.cameras[0].pictures, 9);
    assert_eq!(report.cameras[0].first_us, Some(start));
}

/// The first segment removed by retention after the footage was opened is a gap, and the replay goes on.
#[test]
fn a_first_segment_removed_after_opening_is_a_gap_and_the_replay_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let (cfg, base, files) = two_second_gops(dir.path());
    assert!(files.len() >= 3, "{files:?}");
    let reader = ArchiveReader::open_read_only(cfg).unwrap();
    let key = StreamKey::new(CAMERA, StreamKind::Sub).unwrap();
    let footage = ArchiveFootage::open(&reader, &key, base, base + 8 * SEC).unwrap();
    std::fs::remove_file(&files[0]).unwrap();
    let report = replay_footage(dir.path(), footage, base, base + 8 * SEC);
    assert_eq!(report.outcome, Outcome::Completed);
    assert_eq!(report.cameras[0].gaps, 1);
    // 2.0 to 7.8 s.
    assert_eq!(report.cameras[0].pictures, 30);
    assert_eq!(report.cameras[0].first_us, Some(base + 2 * SEC));
}

/// A source reset in the recording with the same decoder parameters still resets the decoder: every parameters
/// announcement after the first is a reset.
#[test]
fn a_source_reset_with_the_same_parameters_resets_the_decoder() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("footage");
    std::fs::create_dir(&root).unwrap();
    let cfg = sw_store::Config {
        volume: Some(sw_store::initialize(&root).unwrap()),
        root,
        index: dir.path().join("index.db"),
        segment_seconds: 60,
        quota_bytes: None,
        retention: Default::default(),
        removing: Default::default(),
    };
    let mut archive = sw_store::Archive::open(cfg.clone()).unwrap();
    let key = StreamKey::new(CAMERA, StreamKind::Sub).unwrap();
    let writer = archive.writer(&key, false).unwrap();
    let params = parameters();
    let base = 1_700_000_040 * SEC;
    for n in 0..20 {
        if n == 10 {
            // The source reset, with no break in time.
            writer.discontinuity().unwrap();
        }
        writer.push(unit(&params, base, n)).unwrap();
    }
    drop(writer);
    archive.close_writer(&key).unwrap();
    archive.shutdown().unwrap();
    let reader = ArchiveReader::open_read_only(cfg).unwrap();
    let mut footage = ArchiveFootage::open(&reader, &key, base, base + 4 * SEC).unwrap();
    let mut items = Vec::new();
    while let Some(item) = footage.next_item().unwrap() {
        items.push(match item {
            FootageItem::Unit(u) => format!("unit {}", u.sequence),
            FootageItem::Reset => "reset".to_owned(),
            FootageItem::Gap { .. } => "gap".to_owned(),
        });
    }
    assert_eq!(items.len(), 21, "{items:?}");
    assert_eq!(items[10], "reset", "{items:?}");
    assert_eq!(
        items.iter().filter(|i| *i == "reset").count(),
        1,
        "{items:?}"
    );
}

#[test]
fn left_params_flag_and_summary_output() {
    let parsed = left_params(&[
        "hold_us=45000000".into(),
        "threshold=22.5".into(),
        "min_area=0.004".into(),
    ])
    .unwrap();
    assert_eq!(parsed.hold_us, 45_000_000);
    assert!((parsed.threshold - 22.5).abs() < 1e-6);
    assert!((parsed.min_area - 0.004).abs() < 1e-6);
    assert!(left_params(&["unknown=1".into()]).is_err());
    assert!(left_params(&["hold_us=0".into()]).is_err());

    let zone_id = "00000000-0000-4000-8000-000000000010";
    let report = ReplayReport {
        run: sw_analysis_store::RunRow {
            id: sw_analysis_store::RunId(2),
            uuid: uuid::Uuid::from_u128(0x2222),
            run: NewRun {
                kind: RunKind::Replay,
                model: "fake@1".into(),
                model_sha256: "0".repeat(64),
                compute: "gpu".into(),
                label: None,
                started_us: 0,
            },
            ended_us: Some(60 * SEC),
        },
        start_us: 0,
        end_us: 60 * SEC,
        tiles: 2,
        outcome: Outcome::Completed,
        run_ended: true,
        dropped_writes: 0,
        skipped: Vec::new(),
        cameras: vec![CameraReport {
            id: CAMERA.into(),
            pictures: 60,
            left_objects: vec![sw_analysis::replay::ZoneLeftReport {
                zone_id: zone_id.into(),
                stats: sw_motion::ZoneLeftStats {
                    left_object: 2,
                    left_object_with_person: 1,
                    object_removed: 1,
                    object_removed_with_person: 1,
                    lighting_resets: 3,
                    half_hold: 4,
                    evicted: 1,
                    qualified_by_track: 5,
                    qualified_by_motion: 2,
                    rejected_ring_lighting: 1,
                },
            }],
            ..CameraReport::default()
        }],
    };
    let comparison = Comparison {
        cameras: vec![CameraComparison {
            camera: CAMERA.into(),
            hours: 1.0,
            pictures: 60,
            runs: 10,
            runs_per_camera_hour: 10.0,
            detector: DetectorCounts::from_raw(10, 4, 1, 2, 100_000, 40_000, 1.0),
            replay_tracks: Default::default(),
            live_tracks: Default::default(),
            incidents: vec![],
        }],
        total: CameraComparison {
            camera: String::new(),
            hours: 1.0,
            pictures: 60,
            runs: 10,
            runs_per_camera_hour: 10.0,
            detector: DetectorCounts::from_raw(10, 4, 1, 2, 100_000, 40_000, 1.0),
            replay_tracks: Default::default(),
            live_tracks: Default::default(),
            incidents: vec![],
        },
    };
    let args = ReplayArgs {
        command: None,
        cameras: vec![],
        from: Some("2026-01-01T00:00:00Z".into()),
        to: Some("2026-01-01T00:01:00Z".into()),
        source: Some("main".into()),
        tiles: Some(2),
        schedule: None,
        model: None,
        compute: None,
        duplicate_iou: None,
        duplicate_contained: None,
        min_confidence: None,
        strong_confidence: None,
        motion: vec![],
        left: vec![],
        track: vec![],
        label: None,
        workers: 1,
        json: false,
    };
    let mut zone_names = std::collections::HashMap::new();
    zone_names.insert(zone_id.to_owned(), "Porch".to_owned());

    let j = json_output_with_zones(&report, &comparison, &args, &zone_names);
    assert_eq!(j["tiles"], 2);
    assert_eq!(j["cameras"][0]["ticket_errors"], 2);
    assert_eq!(j["cameras"][0]["detector"]["tile_calls"], 4);
    let cam_left = &j["cameras"][0]["left_objects"];
    assert_eq!(cam_left["left_object"], 2);
    assert_eq!(cam_left["left_object_with_person"], 1);
    assert_eq!(cam_left["object_removed"], 1);
    assert_eq!(cam_left["object_removed_with_person"], 1);
    assert_eq!(cam_left["lighting_resets"], 3);
    assert_eq!(cam_left["half_hold"], 4);
    assert_eq!(cam_left["evicted"], 1);
    assert_eq!(cam_left["qualified_by_track"], 5);
    assert_eq!(cam_left["qualified_by_motion"], 2);
    assert_eq!(cam_left["rejected_ring_lighting"], 1);
    assert_eq!(cam_left["zones"][0]["zone_id"], zone_id);
    assert_eq!(cam_left["zones"][0]["zone_name"], "Porch");
    assert_eq!(cam_left["zones"][0]["evicted"], 1);
    assert_eq!(cam_left["zones"][0]["qualified_by_track"], 5);
    assert_eq!(cam_left["zones"][0]["qualified_by_motion"], 2);
    assert_eq!(cam_left["zones"][0]["rejected_ring_lighting"], 1);

    let text = text_output_with_zones(&report, &comparison, &args, &zone_names);
    assert!(text.contains("Porch"), "{text}");
    assert!(text.contains("left objects"), "{text}");
    assert!(text.contains("ticket errors 2"), "{text}");
}

#[test]
fn pair_text_camera_prints_coverage_diagnostics_and_warning_above_incidents() {
    let mut out = String::new();
    let cmp = PairCameraComparison {
        camera: CAMERA.to_owned(),
        hours: 1.0,
        a_pictures: 3600,
        b_pictures: 2400,
        a_coverage_us: 3_600 * SEC as u64,
        b_coverage_us: 2_400 * SEC as u64,
        a_gaps: 0,
        b_gaps: 2,
        a_decode_errors: 0,
        b_decode_errors: 1,
        coverage_warning: Some(
            "unequal footage coverage: differs by 33.3% of the window (A 100.0%, B 66.7%)"
                .to_owned(),
        ),
        a_detector: DetectorCounts::default(),
        b_detector: DetectorCounts::from_raw(100, 40, 2, 3, 1_000_000, 500_000, 1.0),
        a_tracks: Default::default(),
        b_tracks: Default::default(),
        incidents: vec![],
    };
    pair_text_camera(&mut out, &cmp);
    assert!(out.contains("coverage"), "{out}");
    assert!(out.contains("2 gaps, 1 decode errors"), "{out}");
    assert!(out.contains("failed 2"), "{out}");
    assert!(out.contains("ticket errors 3"), "{out}");
    let warn_pos = out
        .find("WARNING: unequal footage coverage")
        .expect("{out}");
    let inc_pos = out.find("  incidents").expect("{out}");
    assert!(
        warn_pos < inc_pos,
        "warning must appear above incidents:\n{out}"
    );
}

#[test]
fn pair_outputs_list_skipped_cameras_as_not_compared() {
    let cam2 = "00000000-0000-4000-8000-0000000000c2";
    let skipped = SkippedCamera {
        camera_id: cam2.to_owned(),
        name: "Backyard".to_owned(),
        stream: "main".to_owned(),
        reason: "no_footage".to_owned(),
    };
    let make_summary =
        |id: i64, skipped_list: Vec<SkippedCamera>| sw_analysis::replay::compare::RunSummary {
            run: sw_analysis_store::RunRow {
                id: RunId(id),
                uuid: Uuid::from_u128(id as u128),
                run: NewRun {
                    kind: RunKind::Replay,
                    model: "fake@0".to_owned(),
                    model_sha256: "0".repeat(64),
                    compute: "gpu".to_owned(),
                    label: None,
                    started_us: 0,
                },
                ended_us: Some(60 * SEC),
            },
            options: sw_analysis::replay::options::ReplayOptionsRecord {
                from_us: 0,
                to_us: 60 * SEC,
                source: Some("main".to_owned()),
                tiles: 0,
                schedule: None,
                workers: 1,
                outcome: Some("completed".to_owned()),
                dropped_writes: 0,
                cameras: Vec::new(),
                skipped: skipped_list,
            },
        };
    let cam_cmp = PairCameraComparison {
        camera: CAMERA.to_owned(),
        hours: 1.0 / 60.0,
        a_pictures: 300,
        b_pictures: 300,
        a_coverage_us: 59_800_000,
        b_coverage_us: 59_800_000,
        a_gaps: 0,
        b_gaps: 0,
        a_decode_errors: 0,
        b_decode_errors: 0,
        coverage_warning: None,
        a_detector: DetectorCounts::default(),
        b_detector: DetectorCounts::default(),
        a_tracks: Default::default(),
        b_tracks: Default::default(),
        incidents: vec![],
    };
    let cmp = RunPairComparison {
        a: make_summary(1, vec![]),
        b: make_summary(2, vec![skipped.clone()]),
        start_us: 0,
        end_us: 60 * SEC,
        not_compared: vec![PairSkippedCamera {
            camera_id: cam2.to_owned(),
            name: "Backyard".to_owned(),
            skipped_in_a: None,
            skipped_in_b: Some(skipped),
        }],
        cameras: vec![cam_cmp.clone()],
        total: cam_cmp,
    };

    let text = pair_text_output(&cmp);
    assert!(
        text.contains(&format!(
            "not compared Backyard ({cam2}): skipped in B (no main footage in this window)"
        )),
        "{text}"
    );
    assert!(
        !text.contains("WARNING: unequal footage coverage"),
        "{text}"
    );

    let j = pair_json_output(&cmp);
    assert_eq!(j["a"]["skipped"], json!([]));
    assert_eq!(
        j["b"]["skipped"],
        json!([{"camera_id": cam2, "name": "Backyard", "stream": "main", "reason": "no_footage"}])
    );
    assert_eq!(
        j["not_compared"],
        json!([{
            "camera_id": cam2,
            "name": "Backyard",
            "skipped_in_a": null,
            "skipped_in_b": {"stream": "main", "reason": "no_footage"},
        }])
    );
}

/// `--min-confidence` and `--strong-confidence` are read from the command line, reach the camera's tracker settings
/// and are printed with the run's settings, with the camera's own values when they are not given.
#[test]
fn the_confidence_flags_override_the_camera_and_are_recorded_with_the_settings() {
    #[derive(clap::Parser)]
    struct Cli {
        #[command(flatten)]
        replay: ReplayArgs,
    }
    use clap::Parser;
    let given = Cli::try_parse_from([
        "replay",
        "--min-confidence",
        "0.3",
        "--strong-confidence",
        "0.5",
    ])
    .unwrap()
    .replay;
    assert_eq!(
        (given.min_confidence, given.strong_confidence),
        (Some(0.3), Some(0.5))
    );
    let none = Cli::try_parse_from(["replay"]).unwrap().replay;
    assert_eq!((none.min_confidence, none.strong_confidence), (None, None));

    let camera = CameraAnalysis {
        osd: vec![],
        id: sw_api::Id::try_from(CAMERA.to_owned()).unwrap(),
        values: CameraAnalysisValues::default(),
        aspect: None,
        zones: Vec::new(),
        masks: Vec::new(),
        kind: StreamKind::Sub,
        tiles: 0,
        has: crate::analysis_config::Streams {
            main: true,
            sub: true,
        },
        pre_us: 5 * SEC,
        post_us: 10 * SEC,
        index: 0,
        cameras: 1,
    };
    let settings = |args: &ReplayArgs| {
        let config = camera_config(
            &camera,
            &Overrides {
                min_confidence: args.min_confidence,
                strong_confidence: args.strong_confidence,
                ..Overrides::default()
            },
        )
        .unwrap();
        let text = settings_document(&camera, StreamKind::Sub, &config, args, "fake@0");
        serde_json::from_str::<serde_json::Value>(&text).unwrap()
    };
    let set = settings(&given);
    assert_eq!(set["min_confidence"], 0.3f32);
    assert_eq!(set["strong_confidence"], 0.5f32);
    let own = settings(&none);
    assert_eq!(own["min_confidence"], 0.15f32);
    assert_eq!(own["strong_confidence"], 0.35f32);
}

/// `all`, from before the Neural Engine packages, still parses and means the Neural Engine; any other name is refused.
#[test]
fn the_compute_flag_takes_the_gpu_or_the_neural_engine() {
    #[derive(clap::Parser)]
    struct Cli {
        #[command(flatten)]
        replay: ReplayArgs,
    }
    use clap::Parser;
    for (policy, means) in [
        ("gpu", Compute::Gpu),
        ("ane", Compute::Ane),
        ("all", Compute::Ane),
    ] {
        let args = Cli::try_parse_from(["replay", "--compute", policy])
            .unwrap()
            .replay;
        assert_eq!(args.compute, Some(means));
    }
    let none = Cli::try_parse_from(["replay"]).unwrap().replay;
    assert_eq!(none.compute, None);
    assert!(Cli::try_parse_from(["replay", "--compute", "cpu"]).is_err());
}

/// The stream and tiles `--tiles` gives each camera are what the live server would give it with that `detail_tiles`
/// one on its sub stream moves to main, one brought to main by its own tiles goes back
/// with none, and one with only a sub stream stays on it, without tiles. One with a single stream is replayed on that one
/// whatever its `source` says, and one with none left on the stream `source` names, where its
/// footage from before is (third review, point 4).
#[test]
fn tiles_choose_each_camera_s_stream_as_its_setting_does() {
    let base = tempfile::tempdir().unwrap();
    let data = base.path().canonicalize().unwrap();
    let footage = data.join("footage");
    std::fs::create_dir_all(&footage).unwrap();
    let id =
        |n: u8| sw_api::Id::try_from(format!("33333333-0000-4000-8000-0000000000{n:02}")).unwrap();
    {
        let mut c = Control::open(&data).unwrap();
        let mut put = |kind, id: &sw_api::Id, value: Value| {
            c.authorized(Credential::Owner, "unix", |a| {
                let condition = match kind {
                    ResourceKind::CameraAnalysis => {
                        sw_control::Condition::Match(a.resource(kind, id)?.version.into())
                    }
                    _ => sw_control::Condition::Create,
                };
                a.put_resource(kind, id, condition, value)
            })
            .unwrap();
        };
        put(
            ResourceKind::Storage,
            &id(90),
            json!({"name":"Footage","directory":footage,"purpose":"footage","reserve_bytes":0}),
        );
        let place = json!([{"key":"location_id","value":id(90)}]);
        for (n, main, sub, own) in [
            (1, true, true, json!({"detail_tiles":2})),
            (2, true, true, json!({"detail_tiles":0})),
            (3, false, true, json!({"detail_tiles":0})),
            (4, true, false, json!({"detail_tiles":2})),
            (5, false, true, json!({"source":"main"})),
            (6, false, false, json!({"source":"main"})),
            (7, false, false, json!({"detail_tiles":2})),
        ] {
            put(
                ResourceKind::Camera,
                &id(n),
                json!({"name":format!("C{n}"),"enabled":true,
                    "endpoints":{"main":main.then_some("rtsp://127.0.0.1/main"),"sub":sub.then_some("rtsp://127.0.0.1/sub")},
                    "settings":{"main":place,"sub":place}}),
            );
            put(ResourceKind::CameraAnalysis, &id(n), own);
        }
    }
    let streams = |source, tiles| -> Vec<(StreamKind, u8)> {
        read_setup(&data, &[], source, tiles)
            .unwrap()
            .cameras
            .iter()
            .map(|c| (c.kind, c.analysis.tiles))
            .collect()
    };
    use StreamKind::{Main, Sub};
    assert_eq!(
        streams(None, None),
        [
            (Main, 2),
            (Sub, 0),
            (Sub, 0),
            (Main, 2),
            (Sub, 0),
            (Main, 0),
            (Sub, 0)
        ]
    );
    assert_eq!(
        streams(None, Some(0)),
        [
            (Sub, 0),
            (Sub, 0),
            (Sub, 0),
            (Main, 0),
            (Sub, 0),
            (Main, 0),
            (Sub, 0)
        ]
    );
    assert_eq!(
        streams(None, Some(3)),
        [
            (Main, 3),
            (Main, 3),
            (Sub, 0),
            (Main, 3),
            (Sub, 0),
            (Main, 0),
            (Sub, 0)
        ]
    );
    // `--source` still has the last word.
    assert_eq!(streams(Some(Sub), None), [(Sub, 0); 7]);
    assert_eq!(streams(Some(Main), Some(1)), [(Main, 1); 7]);
}
