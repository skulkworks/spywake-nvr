use rusqlite::{Connection, params};
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use sw_analysis_store::{
    AnalysisStore, Image, IncidentRow, NewRun, NewSnapshot, NewSubject, PackRepair,
    RetentionLimits, RunId, RunKind, SampleRow, StoreError, StoredSubject, TrackRow, WriteOp,
    packs::SNAPSHOT_SEAL_GRACE_US,
};
use sw_geom::{Rect, Us};
use tempfile::TempDir;
use uuid::Uuid;

const SEC: Us = 1_000_000;
const HOUR: Us = 3_600 * SEC;
const DAY: Us = 86_400 * SEC;
const MB: usize = 1_000_000;

/// A rendition's deadline that never passes in a test.
fn far() -> std::time::Instant {
    std::time::Instant::now() + std::time::Duration::from_secs(3_600)
}

fn temp_store() -> (TempDir, PathBuf, PathBuf, AnalysisStore) {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("analysis.sqlite");
    let image_root = dir.path().join("analysis");
    let store = AnalysisStore::open(&db_path, &image_root).unwrap();
    (dir, db_path, image_root, store)
}

fn live_run(store: &mut AnalysisStore, started_us: Us) -> RunId {
    store
        .live_run(NewRun {
            kind: RunKind::Live,
            model: "rf-detr@1".to_owned(),
            model_sha256: "hash-live".to_owned(),
            compute: "ane".to_owned(),
            label: None,
            started_us,
        })
        .unwrap()
        .id
}

fn make_track(
    uuid: Uuid,
    run: RunId,
    camera: &str,
    start_us: Us,
    last_us: Us,
    ended: bool,
) -> TrackRow {
    TrackRow {
        uuid,
        run,
        camera: camera.to_owned(),
        class: 1,
        start_us,
        last_us,
        end_us: ended.then_some(last_us),
        end_reason: ended.then(|| "left".to_owned()),
        confirmed_us: Some(start_us),
        moved_us: None,
        counted_us: None,
        stationary_since_us: None,
        max_confidence: 50_000,
        samples: 0,
    }
}

fn make_incident(
    uuid: Uuid,
    run: RunId,
    camera: &str,
    start_us: Us,
    end_us: Option<Us>,
    tracks: Vec<Uuid>,
) -> IncidentRow {
    let activity_end_us = end_us.unwrap_or(start_us);
    IncidentRow {
        uuid,
        run,
        camera: camera.to_owned(),
        kind: "object".to_owned(),
        start_us,
        end_us,
        activity_start_us: start_us,
        activity_end_us,
        snapshot: None,
        motion_peak: None,
        motion_grid: None,
        detector_ran: None,
        camera_kind: None,
        topic: None,
        end_reason: end_us.map(|_| "quiet".to_owned()),
        tracks,
        classes: vec![(1, 1)],
        zones: vec!["driveway".to_owned()],
        region: None,
        with_person: None,
    }
}

/// The files under `root`, but for the image directory's marker (`.sw-images`, not a pack).
fn collect_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if !root.exists() {
        return out;
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let ft = entry.file_type().unwrap();
            if ft.is_dir() {
                stack.push(entry.path());
            } else if entry.file_name() != ".sw-images" {
                out.push(entry.path());
            }
        }
    }
    out.sort();
    out
}

#[test]
fn preview_append_and_read() {
    let (_dir, _db, _root, mut store) = temp_store();
    let img10 = Image {
        width: 320,
        height: 180,
        bytes: b"pic-at-10s".to_vec(),
    };
    let img20 = Image {
        width: 320,
        height: 180,
        bytes: b"pic-at-20s-payload".to_vec(),
    };
    let img30 = Image {
        width: 320,
        height: 180,
        bytes: b"pic-at-30s".to_vec(),
    };

    store
        .append_preview("front", 10 * SEC, img10, "image/webp")
        .unwrap();
    store
        .append_preview("front", 20 * SEC, img20.clone(), "image/webp")
        .unwrap();
    store
        .append_preview("front", 30 * SEC, img30, "image/webp")
        .unwrap();

    let reader = store.reader().unwrap();

    let got_24 = reader
        .preview_at("front", 24 * SEC, 15 * SEC)
        .unwrap()
        .expect("expected 20 s picture");
    assert_eq!(got_24.camera, "front");
    assert_eq!(got_24.at_us, 20 * SEC);
    assert_eq!(got_24.width, 320);
    assert_eq!(got_24.height, 180);
    assert_eq!(got_24.media_type, "image/webp");
    assert_eq!(got_24.bytes, img20.bytes);

    let got_25 = reader
        .preview_at("front", 25 * SEC, 15 * SEC)
        .unwrap()
        .expect("expected earlier picture on tie");
    assert_eq!(got_25.at_us, 20 * SEC);
    assert_eq!(got_25.bytes, img20.bytes);

    let got_100 = reader.preview_at("front", 100 * SEC, 15 * SEC).unwrap();
    assert_eq!(got_100, None);
}

#[test]
fn preview_packs_per_hour() {
    let (_dir, _db, root, mut store) = temp_store();
    let t_00_59_59 = 3_599 * SEC;
    let t_01_00_00 = 3_600 * SEC;

    store
        .append_preview(
            "front",
            t_00_59_59,
            Image {
                width: 320,
                height: 180,
                bytes: b"hour-00".to_vec(),
            },
            "image/webp",
        )
        .unwrap();
    store
        .append_preview(
            "front",
            t_01_00_00,
            Image {
                width: 320,
                height: 180,
                bytes: b"hour-01".to_vec(),
            },
            "image/webp",
        )
        .unwrap();

    let files = collect_files(&root.join("preview"));
    assert_eq!(files.len(), 2);
    let suffixes: Vec<String> = files
        .iter()
        .map(|p| {
            p.strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert!(
        suffixes.iter().any(|s| s.ends_with("/00.pack")),
        "expected .../00.pack in {suffixes:?}"
    );
    assert!(
        suffixes.iter().any(|s| s.ends_with("/01.pack")),
        "expected .../01.pack in {suffixes:?}"
    );
}

#[test]
fn snapshot_widths() {
    let (_dir, _db, _root, mut store) = temp_store();
    let run = live_run(&mut store, 0);
    let inc_id = Uuid::new_v4();
    store
        .apply(vec![WriteOp::Incident(make_incident(
            inc_id,
            run,
            "front",
            10 * SEC,
            Some(20 * SEC),
            vec![],
        ))])
        .unwrap();

    let snap_id = Uuid::new_v4();
    let img_640 = Image {
        width: 640,
        height: 360,
        bytes: b"rendition-640".to_vec(),
    };
    let img_320 = Image {
        width: 320,
        height: 180,
        bytes: b"rendition-320".to_vec(),
    };
    store
        .append_snapshot(
            NewSnapshot {
                uuid: snap_id,
                incident: inc_id,
                camera: "front".to_owned(),
                at_us: 15 * SEC,
                media_type: "image/webp".to_owned(),
                boxes_json: "[]".to_owned(),
                subject: None,
            },
            vec![img_640.clone(), img_320.clone()],
        )
        .unwrap();

    let reader = store.reader().unwrap();

    let w300 = reader.snapshot_image(snap_id, Some(300)).unwrap().unwrap();
    assert_eq!(w300.width, 320);
    assert_eq!(w300.height, 180);
    assert_eq!(w300.bytes, img_320.bytes);
    assert_eq!(w300.camera, "front");
    assert_eq!(w300.at_us, 15 * SEC);
    assert_eq!(w300.media_type, "image/webp");

    let w400 = reader.snapshot_image(snap_id, Some(400)).unwrap().unwrap();
    assert_eq!(w400.width, 640);
    assert_eq!(w400.bytes, img_640.bytes);

    let w1000 = reader.snapshot_image(snap_id, Some(1000)).unwrap().unwrap();
    assert_eq!(w1000.width, 640);
    assert_eq!(w1000.bytes, img_640.bytes);

    let w_none = reader.snapshot_image(snap_id, None).unwrap().unwrap();
    assert_eq!(w_none.width, 640);
    assert_eq!(w_none.bytes, img_640.bytes);

    assert_eq!(reader.snapshot_image(Uuid::new_v4(), None).unwrap(), None);
}

#[test]
fn rows_never_point_past_end() {
    let (_dir, _db, root, mut store) = temp_store();
    store
        .append_preview(
            "front",
            10 * SEC,
            Image {
                width: 320,
                height: 180,
                bytes: vec![0xAA; 100],
            },
            "image/webp",
        )
        .unwrap();
    store
        .append_preview(
            "front",
            20 * SEC,
            Image {
                width: 320,
                height: 180,
                bytes: vec![0xBB; 100],
            },
            "image/webp",
        )
        .unwrap();

    let files = collect_files(&root.join("preview"));
    assert_eq!(files.len(), 1);
    let pack_file = &files[0];
    let len = fs::metadata(pack_file).unwrap().len();
    assert_eq!(len, 200);
    OpenOptions::new()
        .write(true)
        .open(pack_file)
        .unwrap()
        .set_len(len - 10)
        .unwrap();

    let repair = store.repair_packs().unwrap();
    // The second preview's 90 bytes left are cut with its row.
    assert_eq!(
        repair,
        PackRepair {
            rows_past_end: 1,
            missing_files: 0,
            orphan_files: 0,
            ignored_entries: 0,
            bad_rows: 0,
            tail_bytes: 90,
        }
    );
    assert_eq!(fs::metadata(pack_file).unwrap().len(), 100);

    let reader = store.reader().unwrap();
    let times = reader.preview_times("front", 0, 100 * SEC, 10).unwrap();
    assert_eq!(times, vec![10 * SEC]);
    let first = reader.preview_at("front", 10 * SEC, 0).unwrap().unwrap();
    assert_eq!(first.bytes, vec![0xAA; 100]);
}

#[test]
fn orphans_and_missing() {
    let (_dir, _db, root, mut store) = temp_store();
    store
        .append_preview(
            "front",
            10 * SEC,
            Image {
                width: 320,
                height: 180,
                bytes: b"gone".to_vec(),
            },
            "image/webp",
        )
        .unwrap();

    let files = collect_files(&root.join("preview"));
    assert_eq!(files.len(), 1);
    fs::remove_file(&files[0]).unwrap();

    let orphan_path = root.join("preview/front/1970-01-01/05.pack");
    fs::create_dir_all(orphan_path.parent().unwrap()).unwrap();
    fs::write(&orphan_path, b"orphan-data").unwrap();

    let repair = store.repair_packs().unwrap();
    assert_eq!(
        repair,
        PackRepair {
            rows_past_end: 0,
            missing_files: 1,
            orphan_files: 1,
            ignored_entries: 0,
            bad_rows: 0,
            tail_bytes: 0,
        }
    );
    assert!(!orphan_path.exists());

    let reader = store.reader().unwrap();
    assert_eq!(
        reader.preview_times("front", 0, 100 * SEC, 10).unwrap(),
        Vec::<Us>::new()
    );
}

#[test]
fn retention_follows_the_floor() {
    let (_dir, db_path, _root, mut store) = temp_store();
    let run = live_run(&mut store, 0);

    let t_old = Uuid::new_v4();
    let t_new = Uuid::new_v4();
    let inc_old = Uuid::new_v4();
    let inc_new = Uuid::new_v4();
    let snap_old = Uuid::new_v4();
    let snap_new = Uuid::new_v4();

    store
        .apply(vec![
            WriteOp::Track(make_track(t_old, run, "front", 10 * SEC, 50 * SEC, true)),
            WriteOp::Track(make_track(t_new, run, "front", 110 * SEC, 150 * SEC, true)),
            WriteOp::Incident(make_incident(
                inc_old,
                run,
                "front",
                10 * SEC,
                Some(50 * SEC),
                vec![t_old],
            )),
            WriteOp::Incident(make_incident(
                inc_new,
                run,
                "front",
                110 * SEC,
                Some(150 * SEC),
                vec![t_new],
            )),
        ])
        .unwrap();

    store
        .append_snapshot(
            NewSnapshot {
                uuid: snap_old,
                incident: inc_old,
                camera: "front".to_owned(),
                at_us: 30 * SEC,
                media_type: "image/webp".to_owned(),
                boxes_json: "[]".to_owned(),
                subject: None,
            },
            vec![Image {
                width: 640,
                height: 360,
                bytes: b"snap-old".to_vec(),
            }],
        )
        .unwrap();
    store
        .append_snapshot(
            NewSnapshot {
                uuid: snap_new,
                incident: inc_new,
                camera: "front".to_owned(),
                at_us: 130 * SEC,
                media_type: "image/webp".to_owned(),
                boxes_json: "[]".to_owned(),
                subject: None,
            },
            vec![Image {
                width: 640,
                height: 360,
                bytes: b"snap-new".to_vec(),
            }],
        )
        .unwrap();

    let report = store
        .retain(
            &["front".to_owned()],
            &|_| Some(100 * SEC),
            200 * SEC,
            RetentionLimits {
                preview_max_bytes: u64::MAX,
                analysis_max_age_us: 31 * DAY,
                free_bytes: None,
                free_reserve_bytes: 0,
            },
        )
        .unwrap();
    assert_eq!(report.incidents, 1);
    assert_eq!(report.tracks, 1);

    let db = Connection::open(&db_path).unwrap();
    let remaining_incidents: Vec<Vec<u8>> = db
        .prepare("SELECT uuid FROM incidents")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(remaining_incidents, vec![inc_new.as_bytes().to_vec()]);

    let remaining_tracks: Vec<Vec<u8>> = db
        .prepare("SELECT uuid FROM tracks")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(remaining_tracks, vec![t_new.as_bytes().to_vec()]);

    let remaining_links: i64 = db
        .query_row("SELECT COUNT(*) FROM incident_tracks", [], |r| r.get(0))
        .unwrap();
    assert_eq!(remaining_links, 1);

    let reader = store.reader().unwrap();
    assert_eq!(reader.snapshot_image(snap_old, None).unwrap(), None);
    assert!(reader.snapshot_image(snap_new, None).unwrap().is_some());
}

#[test]
fn retention_keeps_tracks_of_kept_incidents() {
    let (_dir, db_path, _root, mut store) = temp_store();
    let run = live_run(&mut store, 0);

    let track_id = Uuid::new_v4();
    let inc_id = Uuid::new_v4();
    store
        .apply(vec![
            WriteOp::Track(make_track(track_id, run, "front", 50 * SEC, 90 * SEC, true)),
            WriteOp::Incident(make_incident(
                inc_id,
                run,
                "front",
                50 * SEC,
                Some(150 * SEC),
                vec![track_id],
            )),
        ])
        .unwrap();

    let report = store
        .retain(
            &["front".to_owned()],
            &|_| Some(100 * SEC),
            200 * SEC,
            RetentionLimits {
                preview_max_bytes: u64::MAX,
                analysis_max_age_us: 31 * DAY,
                free_bytes: None,
                free_reserve_bytes: 0,
            },
        )
        .unwrap();
    assert_eq!(report.incidents, 0);
    assert_eq!(report.tracks, 0);

    let db = Connection::open(&db_path).unwrap();
    let track_count: i64 = db
        .query_row("SELECT COUNT(*) FROM tracks", [], |r| r.get(0))
        .unwrap();
    assert_eq!(track_count, 1);
}

fn seed_three_sealed_preview_packs(store: &mut AnalysisStore) {
    let payload = vec![0x5Au8; MB];
    store
        .append_preview(
            "cam1",
            HOUR + 10 * SEC,
            Image {
                width: 320,
                height: 180,
                bytes: payload.clone(),
            },
            "image/webp",
        )
        .unwrap();
    store
        .append_preview(
            "cam2",
            2 * HOUR + 10 * SEC,
            Image {
                width: 320,
                height: 180,
                bytes: payload.clone(),
            },
            "image/webp",
        )
        .unwrap();
    store
        .append_preview(
            "cam3",
            3 * HOUR + 10 * SEC,
            Image {
                width: 320,
                height: 180,
                bytes: payload,
            },
            "image/webp",
        )
        .unwrap();
    // Seal all three packs (hour 3 ends at 4*HOUR, grace is 60 s).
    store.seal_due(4 * HOUR + 60 * SEC).unwrap();
}

#[test]
fn preview_cap_removes_oldest_pack() {
    let (_dir, _db, root, mut store) = temp_store();
    seed_three_sealed_preview_packs(&mut store);

    let cameras = vec!["cam1".to_owned(), "cam2".to_owned(), "cam3".to_owned()];
    let report = store
        .retain(
            &cameras,
            &|_| Some(0),
            5 * HOUR,
            RetentionLimits {
                preview_max_bytes: 2_500_000,
                analysis_max_age_us: 31 * DAY,
                free_bytes: None,
                free_reserve_bytes: 0,
            },
        )
        .unwrap();

    assert_eq!(report.packs_removed, 1);
    assert_eq!(report.bytes_freed, MB as u64);
    assert_eq!(report.previews, 1);

    let reader = store.reader().unwrap();
    assert_eq!(
        reader.preview_at("cam1", HOUR + 10 * SEC, HOUR).unwrap(),
        None
    );
    assert!(
        reader
            .preview_at("cam2", 2 * HOUR + 10 * SEC, HOUR)
            .unwrap()
            .is_some()
    );
    assert!(
        reader
            .preview_at("cam3", 3 * HOUR + 10 * SEC, HOUR)
            .unwrap()
            .is_some()
    );
    assert_eq!(collect_files(&root.join("preview")).len(), 2);
}

#[test]
fn free_space_counts_freed_bytes() {
    let (_dir, _db, root, mut store) = temp_store();
    seed_three_sealed_preview_packs(&mut store);

    let cameras = vec!["cam1".to_owned(), "cam2".to_owned(), "cam3".to_owned()];
    let report = store
        .retain(
            &cameras,
            &|_| Some(0),
            5 * HOUR,
            RetentionLimits {
                preview_max_bytes: u64::MAX,
                analysis_max_age_us: 31 * DAY,
                free_bytes: Some(MB as u64),
                free_reserve_bytes: 2_500_000,
            },
        )
        .unwrap();

    assert_eq!(report.packs_removed, 2);
    assert_eq!(report.bytes_freed, 2 * MB as u64);
    assert_eq!(report.previews, 2);

    let reader = store.reader().unwrap();
    assert_eq!(
        reader.preview_at("cam1", HOUR + 10 * SEC, HOUR).unwrap(),
        None
    );
    assert_eq!(
        reader
            .preview_at("cam2", 2 * HOUR + 10 * SEC, HOUR)
            .unwrap(),
        None
    );
    assert!(
        reader
            .preview_at("cam3", 3 * HOUR + 10 * SEC, HOUR)
            .unwrap()
            .is_some()
    );
    assert_eq!(collect_files(&root.join("preview")).len(), 1);
}

#[test]
fn no_footage_uses_max_age() {
    let (_dir, db_path, _root, mut store) = temp_store();
    let run = live_run(&mut store, 0);

    let now_us = 100 * DAY;
    let inc_old = Uuid::new_v4();
    let inc_recent = Uuid::new_v4();
    store
        .apply(vec![
            WriteOp::Incident(make_incident(
                inc_old,
                run,
                "front",
                now_us - 32 * DAY - 10 * SEC,
                Some(now_us - 32 * DAY),
                vec![],
            )),
            WriteOp::Incident(make_incident(
                inc_recent,
                run,
                "front",
                now_us - 10 * DAY - 10 * SEC,
                Some(now_us - 10 * DAY),
                vec![],
            )),
        ])
        .unwrap();

    let report = store
        .retain(
            &["front".to_owned()],
            &|_| None,
            now_us,
            RetentionLimits {
                preview_max_bytes: u64::MAX,
                analysis_max_age_us: 31 * DAY,
                free_bytes: None,
                free_reserve_bytes: 0,
            },
        )
        .unwrap();
    assert_eq!(report.incidents, 1);

    let db = Connection::open(&db_path).unwrap();
    let remaining: Vec<Vec<u8>> = db
        .prepare("SELECT uuid FROM incidents")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(remaining, vec![inc_recent.as_bytes().to_vec()]);
}

#[test]
fn seal_waits_sixty_seconds() {
    let (_dir, db_path, root, mut store) = temp_store();
    let t_first = 3_599 * SEC + 500_000; // 00:59:59.5 UTC
    let t_second = 3_599 * SEC + 900_000; // 00:59:59.9 UTC

    store
        .append_preview(
            "front",
            t_first,
            Image {
                width: 320,
                height: 180,
                bytes: b"first".to_vec(),
            },
            "image/webp",
        )
        .unwrap();

    // 01:00:30 UTC: only 30 s past the end of hour 00 -> must NOT seal yet.
    store.seal_due(HOUR + 30 * SEC).unwrap();

    let db = Connection::open(&db_path).unwrap();
    let sealed_after_first: i64 = db
        .query_row("SELECT sealed FROM packs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(sealed_after_first, 0);

    // Second picture at 00:59:59.9 lands in the same 00.pack.
    store
        .append_preview(
            "front",
            t_second,
            Image {
                width: 320,
                height: 180,
                bytes: b"second".to_vec(),
            },
            "image/webp",
        )
        .unwrap();

    let files = collect_files(&root.join("preview"));
    assert_eq!(files.len(), 1);
    assert!(files[0].to_string_lossy().ends_with("/00.pack"));

    // 01:01:00 UTC: exactly 60 s past the end of hour 00 -> seals now.
    store.seal_due(HOUR + 60 * SEC).unwrap();
    let sealed_after_second: i64 = db
        .query_row("SELECT sealed FROM packs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(sealed_after_second, 1);

    let reader = store.reader().unwrap();
    assert_eq!(
        reader.preview_times("front", 0, HOUR, 10).unwrap(),
        vec![t_first, t_second]
    );
}

#[test]
fn sealed_packs_unchanged() {
    let (_dir, _db, root, mut store) = temp_store();
    store
        .append_preview(
            "front",
            HOUR + 10 * SEC,
            Image {
                width: 320,
                height: 180,
                bytes: b"before-seal".to_vec(),
            },
            "image/webp",
        )
        .unwrap();

    // Seal at 02:01:00 UTC.
    store.seal_due(2 * HOUR + 60 * SEC).unwrap();

    let files = collect_files(&root.join("preview"));
    assert_eq!(files.len(), 1);
    let before_bytes = fs::read(&files[0]).unwrap();

    // Append for 01:30:00 UTC must fail with StoreError::Sealed.
    let err = store
        .append_preview(
            "front",
            HOUR + 30 * 60 * SEC,
            Image {
                width: 320,
                height: 180,
                bytes: b"late-picture".to_vec(),
            },
            "image/webp",
        )
        .unwrap_err();
    assert!(matches!(err, StoreError::Sealed));

    let after_bytes = fs::read(&files[0]).unwrap();
    assert_eq!(after_bytes, before_bytes);

    let reader = store.reader().unwrap();
    assert_eq!(
        reader.preview_times("front", HOUR, 2 * HOUR, 10).unwrap(),
        vec![HOUR + 10 * SEC]
    );
}

#[test]
fn path_outside_root_is_refused() {
    let (dir, db_path, root, mut store) = temp_store();
    let outside = dir.path().join("outside-sentinel.txt");
    fs::write(&outside, b"do-not-touch").unwrap();

    // Add a healthy camera alongside the bad pack row to verify passes carry on.
    store
        .append_preview(
            "back",
            10 * SEC,
            Image {
                width: 320,
                height: 180,
                bytes: b"healthy".to_vec(),
            },
            "image/webp",
        )
        .unwrap();

    let db = Connection::open(&db_path).unwrap();
    db.execute(
        "INSERT INTO packs(kind, camera, path, first_us, last_us, bytes, sealed)
         VALUES ('preview', 'front', '../outside-sentinel.txt', 0, 1000, 12, 1)",
        [],
    )
    .unwrap();
    let pack_id = db.last_insert_rowid();
    db.execute(
        "INSERT INTO previews(camera, at_us, pack, offset, length, width, height, media_type)
         VALUES ('front', 500, ?1, 0, 12, 320, 180, 'image/webp')",
        params![pack_id],
    )
    .unwrap();

    // Also insert a path that starts with `preview/` and traverses upward with `..`.
    let outside_x = dir.path().join("x.pack");
    fs::write(&outside_x, b"keep-x").unwrap();
    db.execute(
        "INSERT INTO packs(kind, camera, path, first_us, last_us, bytes, sealed)
         VALUES ('preview', 'front', 'preview/a/../../x.pack', 0, 1000, 6, 1)",
        [],
    )
    .unwrap();
    let pack_id2 = db.last_insert_rowid();
    db.execute(
        "INSERT INTO previews(camera, at_us, pack, offset, length, width, height, media_type)
         VALUES ('front', 600, ?1, 0, 6, 320, 180, 'image/webp')",
        params![pack_id2],
    )
    .unwrap();

    // seal_due skips bad rows and seals the healthy camera's pack.
    store.seal_due(HOUR + 60 * SEC).unwrap();
    let back_sealed: i64 = db
        .query_row("SELECT sealed FROM packs WHERE camera = 'back'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(back_sealed, 1);

    // repair_packs skips both bad rows, counts them in bad_rows, and leaves sentinels untouched.
    let repair = store.repair_packs().unwrap();
    assert_eq!(
        repair,
        PackRepair {
            rows_past_end: 0,
            missing_files: 0,
            orphan_files: 0,
            ignored_entries: 0,
            bad_rows: 2,
            tail_bytes: 0,
        }
    );
    assert!(outside.exists());
    assert_eq!(fs::read(&outside).unwrap(), b"do-not-touch");
    assert_eq!(fs::read(&outside_x).unwrap(), b"keep-x");

    // Reader still refuses to read from either bad pack row.
    let reader = store.reader().unwrap();
    let err = reader.preview_at("front", 500, 50).unwrap_err();
    assert!(matches!(err, StoreError::InvalidInput(_)));
    let err2 = reader.preview_at("front", 600, 50).unwrap_err();
    assert!(matches!(err2, StoreError::InvalidInput(_)));
    assert_eq!(fs::read(&outside).unwrap(), b"do-not-touch");
    assert_eq!(fs::read(&outside_x).unwrap(), b"keep-x");

    // retain skips both bad rows, counts bad_rows == 2, removes the healthy camera's expired pack,
    // and leaves sentinels untouched.
    let retained = store
        .retain(
            &["front".to_owned(), "back".to_owned()],
            &|_| Some(HOUR),
            2 * HOUR,
            RetentionLimits {
                preview_max_bytes: 0,
                analysis_max_age_us: 31 * DAY,
                free_bytes: Some(0),
                free_reserve_bytes: 1_000_000,
            },
        )
        .unwrap();
    assert_eq!(retained.bad_rows, 2);
    assert_eq!(retained.packs_removed, 1);
    assert_eq!(retained.bytes_freed, 7);
    assert!(collect_files(&root.join("preview")).is_empty());
    assert!(outside.exists());
    assert_eq!(fs::read(&outside).unwrap(), b"do-not-touch");
    assert_eq!(fs::read(&outside_x).unwrap(), b"keep-x");

    // Camera names with traversal segments are also refused before creating files.
    assert!(matches!(
        store.append_preview(
            "../escape",
            10 * SEC,
            Image {
                width: 320,
                height: 180,
                bytes: b"bad".to_vec(),
            },
            "image/webp",
        ),
        Err(StoreError::InvalidInput(_))
    ));
}

#[test]
fn preview_times_range_and_limit() {
    let (_dir, _db, _root, mut store) = temp_store();
    for i in 1..=5 {
        store
            .append_preview(
                "front",
                i * 10 * SEC,
                Image {
                    width: 320,
                    height: 180,
                    bytes: format!("front-{i}").into_bytes(),
                },
                "image/webp",
            )
            .unwrap();
    }
    store
        .append_preview(
            "back",
            25 * SEC,
            Image {
                width: 320,
                height: 180,
                bytes: b"back".to_vec(),
            },
            "image/webp",
        )
        .unwrap();

    // Overwriting an existing (camera, at_us) updates the row to the newest bytes.
    store
        .append_preview(
            "front",
            20 * SEC,
            Image {
                width: 320,
                height: 180,
                bytes: b"front-2-updated".to_vec(),
            },
            "image/webp",
        )
        .unwrap();

    let reader = store.reader().unwrap();
    assert_eq!(
        reader
            .preview_times("front", 20 * SEC, 40 * SEC, 10)
            .unwrap(),
        vec![20 * SEC, 30 * SEC, 40 * SEC]
    );
    assert_eq!(
        reader
            .preview_times("front", 10 * SEC, 50 * SEC, 2)
            .unwrap(),
        vec![10 * SEC, 20 * SEC]
    );
    assert_eq!(
        reader
            .preview_times("front", 10 * SEC, 50 * SEC, 0)
            .unwrap(),
        Vec::<Us>::new()
    );
    assert_eq!(
        reader
            .preview_times("front", 50 * SEC, 10 * SEC, 10)
            .unwrap(),
        Vec::<Us>::new()
    );
    assert_eq!(reader.preview_at("front", 20 * SEC, -1).unwrap(), None);
    let updated = reader.preview_at("front", 20 * SEC, 0).unwrap().unwrap();
    assert_eq!(updated.bytes, b"front-2-updated");
}

#[test]
fn snapshot_pack_per_day_sealing_and_retention() {
    let (_dir, _db, root, mut store) = temp_store();
    let run = live_run(&mut store, 0);

    let inc_a = Uuid::new_v4();
    let inc_b = Uuid::new_v4();
    store
        .apply(vec![
            WriteOp::Incident(make_incident(
                inc_a,
                run,
                "front",
                10 * SEC,
                Some(50 * SEC),
                vec![],
            )),
            WriteOp::Incident(make_incident(
                inc_b,
                run,
                "front",
                110 * SEC,
                Some(150 * SEC),
                vec![],
            )),
        ])
        .unwrap();

    let snap_a = Uuid::new_v4();
    let snap_b = Uuid::new_v4();
    store
        .append_snapshot(
            NewSnapshot {
                uuid: snap_a,
                incident: inc_a,
                camera: "front".to_owned(),
                at_us: 30 * SEC,
                media_type: "image/webp".to_owned(),
                boxes_json: "[]".to_owned(),
                subject: None,
            },
            vec![Image {
                width: 640,
                height: 360,
                bytes: vec![1u8; 400],
            }],
        )
        .unwrap();
    store
        .append_snapshot(
            NewSnapshot {
                uuid: snap_b,
                incident: inc_b,
                camera: "front".to_owned(),
                at_us: DAY - 500_000, // 23:59:59.5 UTC on day 0
                media_type: "image/webp".to_owned(),
                boxes_json: "[]".to_owned(),
                subject: None,
            },
            vec![Image {
                width: 640,
                height: 360,
                bytes: vec![2u8; 600],
            }],
        )
        .unwrap();

    let files = collect_files(&root.join("snapshot"));
    assert_eq!(files.len(), 1);
    assert!(
        files[0]
            .to_string_lossy()
            .ends_with("snapshot/front/1970-01-01.pack")
    );

    // 60 s past day end, and up to the grace: must NOT seal snapshot pack yet (motion snapshots are held until their
    // incident is published, up to the motion cap later).
    store.seal_due(DAY + 60 * SEC).unwrap();
    store.seal_due(DAY + SNAPSHOT_SEAL_GRACE_US - 1).unwrap();
    // The grace past day end: seals snapshot pack now.
    store.seal_due(DAY + SNAPSHOT_SEAL_GRACE_US).unwrap();

    let before_bytes = fs::read(&files[0]).unwrap();
    assert_eq!(before_bytes.len(), 1_000);

    // Late snapshot for day 0 is refused with StoreError::Sealed and leaves pack untouched.
    let err = store
        .append_snapshot(
            NewSnapshot {
                uuid: Uuid::new_v4(),
                incident: inc_b,
                camera: "front".to_owned(),
                at_us: 500 * SEC,
                media_type: "image/webp".to_owned(),
                boxes_json: "[]".to_owned(),
                subject: None,
            },
            vec![Image {
                width: 640,
                height: 360,
                bytes: b"late".to_vec(),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, StoreError::Sealed));
    assert_eq!(fs::read(&files[0]).unwrap(), before_bytes);

    // Deleting inc_a still leaves inc_b referencing the day-0 snapshot pack, so pack stays.
    let r1 = store
        .retain(
            &["front".to_owned()],
            &|_| Some(100 * SEC),
            2 * DAY,
            RetentionLimits {
                preview_max_bytes: u64::MAX,
                analysis_max_age_us: 31 * DAY,
                free_bytes: None,
                free_reserve_bytes: 0,
            },
        )
        .unwrap();
    assert_eq!(r1.incidents, 1);
    assert_eq!(r1.packs_removed, 0);
    assert!(files[0].exists());

    // Deleting inc_b leaves the sealed snapshot pack unreferenced, so the cleanup unlinks it.
    let r2 = store
        .retain(
            &["front".to_owned()],
            &|_| Some(200 * SEC),
            2 * DAY,
            RetentionLimits {
                preview_max_bytes: u64::MAX,
                analysis_max_age_us: 31 * DAY,
                free_bytes: None,
                free_reserve_bytes: 0,
            },
        )
        .unwrap();
    assert_eq!(r2.incidents, 1);
    assert_eq!(r2.packs_removed, 1);
    assert_eq!(r2.bytes_freed, 1_000);
    assert!(!files[0].exists());
}

/// The day's snapshot pack exists; motion runs from 23:59 to 00:03 UTC, and its snapshot (of a
/// picture at 23:59:30) is stored only when the incident is published, at 00:03:05, after the writer's periodic seal
/// has run. It lands in its day's pack.
#[test]
fn a_motion_snapshot_held_over_midnight_is_stored_in_its_days_pack() {
    let (_dir, db_path, root, mut store) = temp_store();
    let run = live_run(&mut store, 0);
    let earlier = Uuid::new_v4();
    let motion = Uuid::new_v4();
    store
        .apply(vec![WriteOp::Incident(make_incident(
            earlier,
            run,
            "front",
            DAY - 200 * SEC,
            Some(DAY - 150 * SEC),
            vec![],
        ))])
        .unwrap();
    let snapshot = |uuid, incident, at_us| NewSnapshot {
        uuid,
        incident,
        camera: "front".to_owned(),
        at_us,
        media_type: "image/webp".to_owned(),
        boxes_json: "[]".to_owned(),
        subject: None,
    };
    let image = || {
        vec![Image {
            width: 640,
            height: 360,
            bytes: vec![3u8; 500],
        }]
    };
    // 23:58: the day's pack is made.
    store
        .append_snapshot(snapshot(Uuid::new_v4(), earlier, DAY - 180 * SEC), image())
        .unwrap();
    // The writer seals what is due every so often while the motion runs past midnight.
    for at in [
        DAY + 30 * SEC,
        DAY + 60 * SEC,
        DAY + 120 * SEC,
        DAY + 185 * SEC,
    ] {
        store.seal_due(at).unwrap();
    }
    // 00:03:05: the motion incident is published, then its held snapshot stored.
    let mut row = make_incident(
        motion,
        run,
        "front",
        DAY - 65 * SEC,
        Some(DAY + 193 * SEC),
        vec![],
    );
    row.kind = "motion".to_owned();
    store.apply(vec![WriteOp::Incident(row)]).unwrap();
    let held = Uuid::new_v4();
    store
        .append_snapshot(snapshot(held, motion, DAY - 30 * SEC), image())
        .unwrap();
    let files = collect_files(&root.join("snapshot"));
    assert_eq!(files.len(), 1, "{files:?}");
    assert!(
        files[0]
            .to_string_lossy()
            .ends_with("snapshot/front/1970-01-01.pack")
    );
    assert_eq!(fs::read(&files[0]).unwrap().len(), 1_000);
    let stored: Vec<u8> = Connection::open(&db_path)
        .unwrap()
        .query_row(
            "SELECT s.uuid FROM snapshots s JOIN incidents i ON i.id = s.incident WHERE i.uuid = ?1",
            [motion.as_bytes().as_slice()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stored, held.as_bytes());
    // The pack seals at the grace past the day's end.
    store.seal_due(DAY + SNAPSHOT_SEAL_GRACE_US).unwrap();
    let db = Connection::open(&db_path).unwrap();
    let sealed: i64 = db
        .query_row("SELECT sealed FROM packs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(sealed, 1);
}

#[test]
fn retention_open_preview_pack_waits_for_seal() {
    let (_dir, _db, root, mut store) = temp_store();
    store
        .append_preview(
            "front",
            10 * SEC,
            Image {
                width: 320,
                height: 180,
                bytes: vec![0xCC; 500],
            },
            "image/webp",
        )
        .unwrap();

    let files = collect_files(&root.join("preview"));
    assert_eq!(files.len(), 1);

    // Pack is open: preview row is removed, but the open pack file and row wait for sealing.
    let r1 = store
        .retain(
            &["front".to_owned()],
            &|_| Some(100 * SEC),
            200 * SEC,
            RetentionLimits {
                preview_max_bytes: 0,
                analysis_max_age_us: 31 * DAY,
                free_bytes: Some(0),
                free_reserve_bytes: 1_000_000,
            },
        )
        .unwrap();
    assert_eq!(r1.previews, 1);
    assert_eq!(r1.packs_removed, 0);
    assert_eq!(r1.bytes_freed, 0);
    assert!(files[0].exists());

    // After sealing, the next retention pass unlinks the pack.
    store.seal_due(HOUR + 60 * SEC).unwrap();
    let r2 = store
        .retain(
            &["front".to_owned()],
            &|_| Some(100 * SEC),
            2 * HOUR,
            RetentionLimits {
                preview_max_bytes: u64::MAX,
                analysis_max_age_us: 31 * DAY,
                free_bytes: None,
                free_reserve_bytes: 0,
            },
        )
        .unwrap();
    assert_eq!(r2.previews, 0);
    assert_eq!(r2.packs_removed, 1);
    assert_eq!(r2.bytes_freed, 500);
    assert!(!files[0].exists());
}

#[test]
fn retention_floor_boundaries_and_open_incidents() {
    let (_dir, db_path, _root, mut store) = temp_store();
    let run = live_run(&mut store, 0);

    let floor_us = 100 * SEC;
    let t_at_floor = Uuid::new_v4();
    let inc_at_floor = Uuid::new_v4();
    let inc_open = Uuid::new_v4();

    store
        .apply(vec![
            WriteOp::Track(make_track(
                t_at_floor,
                run,
                "front",
                50 * SEC,
                floor_us,
                true,
            )),
            WriteOp::Incident(make_incident(
                inc_at_floor,
                run,
                "front",
                50 * SEC,
                Some(floor_us),
                vec![],
            )),
            WriteOp::Incident(make_incident(
                inc_open,
                run,
                "front",
                10 * SEC,
                None,
                vec![],
            )),
        ])
        .unwrap();
    store
        .append_preview(
            "front",
            floor_us,
            Image {
                width: 320,
                height: 180,
                bytes: b"at-floor".to_vec(),
            },
            "image/webp",
        )
        .unwrap();

    let report = store
        .retain(
            &["front".to_owned()],
            &|_| Some(floor_us),
            200 * SEC,
            RetentionLimits {
                preview_max_bytes: u64::MAX,
                analysis_max_age_us: 31 * DAY,
                free_bytes: None,
                free_reserve_bytes: 0,
            },
        )
        .unwrap();
    assert_eq!(report.incidents, 0);
    assert_eq!(report.tracks, 0);
    assert_eq!(report.previews, 0);

    let db = Connection::open(&db_path).unwrap();
    let inc_count: i64 = db
        .query_row("SELECT COUNT(*) FROM incidents", [], |r| r.get(0))
        .unwrap();
    assert_eq!(inc_count, 2);
}

#[test]
fn retention_cleans_unused_runs_and_keeps_live_run() {
    let (_dir, db_path, _root, mut store) = temp_store();

    // Old live run with camera_settings and an old incident.
    let old_live = store
        .live_run(NewRun {
            kind: RunKind::Live,
            model: "rf-detr@1".to_owned(),
            model_sha256: "hash-v1".to_owned(),
            compute: "ane".to_owned(),
            label: None,
            started_us: 0,
        })
        .unwrap()
        .id;
    store
        .apply(vec![
            WriteOp::CameraSettings {
                camera: "front".to_owned(),
                run: old_live,
                from_us: 0,
                settings: r#"{"fps":5}"#.to_owned(),
            },
            WriteOp::Incident(make_incident(
                Uuid::new_v4(),
                old_live,
                "front",
                10 * SEC,
                Some(20 * SEC),
                vec![],
            )),
        ])
        .unwrap();

    // Current live run replaces old_live; has no tracks or incidents, yet must be kept.
    let cur_live = store
        .live_run(NewRun {
            kind: RunKind::Live,
            model: "rf-detr@2".to_owned(),
            model_sha256: "hash-v2".to_owned(),
            compute: "ane".to_owned(),
            label: None,
            started_us: 100 * SEC,
        })
        .unwrap()
        .id;

    // Unused replay run (must be removed) and referenced replay run (must be kept).
    let unused_replay = store
        .start_replay(NewRun {
            kind: RunKind::Replay,
            model: "rf-detr@1".to_owned(),
            model_sha256: "hash-r1".to_owned(),
            compute: "gpu".to_owned(),
            label: Some("old-replay".to_owned()),
            started_us: 50 * SEC,
        })
        .unwrap()
        .id;
    store.end_run(unused_replay, 60 * SEC).unwrap();

    let kept_replay = store
        .start_replay(NewRun {
            kind: RunKind::Replay,
            model: "rf-detr@1".to_owned(),
            model_sha256: "hash-r2".to_owned(),
            compute: "gpu".to_owned(),
            label: Some("kept-replay".to_owned()),
            started_us: 70 * SEC,
        })
        .unwrap()
        .id;
    store.end_run(kept_replay, 80 * SEC).unwrap();
    store
        .apply(vec![WriteOp::Track(make_track(
            Uuid::new_v4(),
            kept_replay,
            "front",
            120 * SEC,
            150 * SEC,
            true,
        ))])
        .unwrap();

    let report = store
        .retain(
            &["front".to_owned()],
            &|_| Some(100 * SEC),
            200 * SEC,
            RetentionLimits {
                preview_max_bytes: u64::MAX,
                analysis_max_age_us: 31 * DAY,
                free_bytes: None,
                free_reserve_bytes: 0,
            },
        )
        .unwrap();
    assert_eq!(report.incidents, 1);
    assert_eq!(report.runs, 2);

    let db = Connection::open(&db_path).unwrap();
    let remaining_runs: Vec<i64> = db
        .prepare("SELECT id FROM runs ORDER BY id ASC")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(remaining_runs, vec![cur_live.0, kept_replay.0]);
}

#[test]
fn repair_packs_handles_truncated_and_missing_snapshot_pack() {
    let (_dir, _db, root, mut store) = temp_store();
    let run = live_run(&mut store, 0);
    let inc_id = Uuid::new_v4();
    store
        .apply(vec![WriteOp::Incident(make_incident(
            inc_id,
            run,
            "front",
            10 * SEC,
            Some(20 * SEC),
            vec![],
        ))])
        .unwrap();

    let snap_id = Uuid::new_v4();
    store
        .append_snapshot(
            NewSnapshot {
                uuid: snap_id,
                incident: inc_id,
                camera: "front".to_owned(),
                at_us: 15 * SEC,
                media_type: "image/webp".to_owned(),
                boxes_json: "[]".to_owned(),
                subject: None,
            },
            vec![
                Image {
                    width: 320,
                    height: 180,
                    bytes: vec![0x11; 50],
                },
                Image {
                    width: 640,
                    height: 360,
                    bytes: vec![0x22; 100],
                },
            ],
        )
        .unwrap();

    let files = collect_files(&root.join("snapshot"));
    assert_eq!(files.len(), 1);
    // Truncate into the second (640) rendition; 320 stays intact.
    OpenOptions::new()
        .write(true)
        .open(&files[0])
        .unwrap()
        .set_len(120)
        .unwrap();

    let r1 = store.repair_packs().unwrap();
    // The 640 rendition's 70 bytes left are cut with its row.
    assert_eq!(
        r1,
        PackRepair {
            rows_past_end: 1,
            missing_files: 0,
            orphan_files: 0,
            ignored_entries: 0,
            bad_rows: 0,
            tail_bytes: 70,
        }
    );
    assert_eq!(fs::metadata(&files[0]).unwrap().len(), 50);
    let reader = store.reader().unwrap();
    let kept = reader.snapshot_image(snap_id, None).unwrap().unwrap();
    assert_eq!(kept.width, 320);
    assert_eq!(kept.bytes, vec![0x11; 50]);

    // Delete the snapshot pack file completely; repair_packs cleans up snapshot_images and pack.
    fs::remove_file(&files[0]).unwrap();
    let r2 = store.repair_packs().unwrap();
    assert_eq!(
        r2,
        PackRepair {
            rows_past_end: 0,
            missing_files: 1,
            orphan_files: 0,
            ignored_entries: 0,
            bad_rows: 0,
            tail_bytes: 0,
        }
    );
    assert_eq!(reader.snapshot_image(snap_id, None).unwrap(), None);

    // Idempotent second repair reports nothing to fix.
    assert_eq!(store.repair_packs().unwrap(), PackRepair::default());
}

#[test]
fn append_snapshot_unknown_incident_and_empty_images() {
    let (_dir, _db, root, mut store) = temp_store();
    let missing_incident = Uuid::new_v4();
    let err = store
        .append_snapshot(
            NewSnapshot {
                uuid: Uuid::new_v4(),
                incident: missing_incident,
                camera: "front".to_owned(),
                at_us: 10 * SEC,
                media_type: "image/webp".to_owned(),
                boxes_json: "[]".to_owned(),
                subject: None,
            },
            vec![Image {
                width: 640,
                height: 360,
                bytes: b"nope".to_vec(),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, StoreError::UnknownIncident(id) if id == missing_incident));
    assert!(collect_files(&root).is_empty());

    let run = live_run(&mut store, 0);
    let inc_id = Uuid::new_v4();
    store
        .apply(vec![WriteOp::Incident(make_incident(
            inc_id,
            run,
            "front",
            10 * SEC,
            Some(20 * SEC),
            vec![],
        ))])
        .unwrap();
    let snap_id = Uuid::new_v4();
    store
        .append_snapshot(
            NewSnapshot {
                uuid: snap_id,
                incident: inc_id,
                camera: "front".to_owned(),
                at_us: 15 * SEC,
                media_type: "image/webp".to_owned(),
                boxes_json: "[]".to_owned(),
                subject: None,
            },
            vec![],
        )
        .unwrap();
    assert!(collect_files(&root).is_empty());
    let reader = store.reader().unwrap();
    assert_eq!(reader.snapshot_image(snap_id, None).unwrap(), None);
}

#[cfg(unix)]
#[test]
fn symlink_pack_path_refused_and_orphan_symlink_safe() {
    use std::os::unix::fs::symlink;

    let (dir, db_path, root, mut store) = temp_store();
    let outside = dir.path().join("outside-target.txt");
    fs::write(&outside, b"keep-me").unwrap();

    // 1. Orphan symlink inside preview/: repair_packs leaves it in place, counts it in
    // ignored_entries, and leaves its target untouched.
    let orphan_link = root.join("preview/orphan.pack");
    fs::create_dir_all(orphan_link.parent().unwrap()).unwrap();
    symlink(&outside, &orphan_link).unwrap();

    let repair = store.repair_packs().unwrap();
    assert_eq!(repair.orphan_files, 0);
    assert_eq!(repair.ignored_entries, 1);
    assert!(fs::symlink_metadata(&orphan_link).is_ok());
    assert_eq!(fs::read(&outside).unwrap(), b"keep-me");
    fs::remove_file(&orphan_link).unwrap();

    // 2. Pack row whose path traverses a symlink: skipped by seal_due, repair_packs and retain
    // while healthy cameras still proceed, and refused by reader; external target stays untouched.
    store
        .append_preview(
            "back",
            10 * SEC,
            Image {
                width: 320,
                height: 180,
                bytes: b"healthy".to_vec(),
            },
            "image/webp",
        )
        .unwrap();

    let link_pack = root.join("preview/front/1970-01-01/00.pack");
    fs::create_dir_all(link_pack.parent().unwrap()).unwrap();
    symlink(&outside, &link_pack).unwrap();

    let db = Connection::open(&db_path).unwrap();
    db.execute(
        "INSERT INTO packs(kind, camera, path, first_us, last_us, bytes, sealed)
         VALUES ('preview', 'front', 'preview/front/1970-01-01/00.pack', 0, 1000, 7, 0)",
        [],
    )
    .unwrap();
    let pack_id = db.last_insert_rowid();
    db.execute(
        "INSERT INTO previews(camera, at_us, pack, offset, length, width, height, media_type)
         VALUES ('front', 500, ?1, 0, 7, 320, 180, 'image/webp')",
        params![pack_id],
    )
    .unwrap();

    store.seal_due(2 * HOUR).unwrap();
    let front_sealed: i64 = db
        .query_row("SELECT sealed FROM packs WHERE id = ?1", [pack_id], |r| {
            r.get(0)
        })
        .unwrap();
    let back_sealed: i64 = db
        .query_row("SELECT sealed FROM packs WHERE camera = 'back'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(front_sealed, 0);
    assert_eq!(back_sealed, 1);

    let repair = store.repair_packs().unwrap();
    assert_eq!(repair.bad_rows, 1);
    assert_eq!(repair.ignored_entries, 1);

    let reader = store.reader().unwrap();
    let err = reader.preview_at("front", 500, 1000).unwrap_err();
    assert!(matches!(err, StoreError::InvalidInput(_)));

    let retained = store
        .retain(
            &["front".to_owned(), "back".to_owned()],
            &|_| Some(HOUR),
            2 * HOUR,
            RetentionLimits {
                preview_max_bytes: 0,
                analysis_max_age_us: 31 * DAY,
                free_bytes: Some(0),
                free_reserve_bytes: 1_000_000,
            },
        )
        .unwrap();
    assert_eq!(retained.bad_rows, 1);
    assert_eq!(retained.packs_removed, 1);
    assert_eq!(fs::read(&outside).unwrap(), b"keep-me");
}

#[test]
fn sweep_leaves_what_it_did_not_write() {
    let (_dir, _db, root, mut store) = temp_store();
    let control = root.join("control.sqlite");
    let config = root.join("other/config.toml");
    let notes = root.join("preview/front/notes.txt");
    let tmp_pack = root.join("preview/front/2026-12-14/00.pack.tmp");
    let readme = root.join("snapshot/readme.txt");
    let true_orphan = root.join("preview/front/2026-12-14/07.pack");

    for (path, body) in [
        (&control, b"control-db".as_slice()),
        (&config, b"key = 1".as_slice()),
        (&notes, b"keep-notes".as_slice()),
        (&tmp_pack, b"temp-bytes".as_slice()),
        (&readme, b"snapshot-readme".as_slice()),
        (&true_orphan, b"orphan-pack".as_slice()),
    ] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    let repair = store.repair_packs().unwrap();
    assert_eq!(
        repair,
        PackRepair {
            rows_past_end: 0,
            missing_files: 0,
            orphan_files: 1,
            ignored_entries: 3,
            bad_rows: 0,
            tail_bytes: 0,
        }
    );
    assert!(!true_orphan.exists());
    assert_eq!(fs::read(&control).unwrap(), b"control-db");
    assert_eq!(fs::read(&config).unwrap(), b"key = 1");
    assert_eq!(fs::read(&notes).unwrap(), b"keep-notes");
    assert_eq!(fs::read(&tmp_pack).unwrap(), b"temp-bytes");
    assert_eq!(fs::read(&readme).unwrap(), b"snapshot-readme");
}

#[cfg(unix)]
#[test]
fn sweep_never_removes_the_database() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new().unwrap();
    let real_root = dir.path().join("real");
    let alias_root = dir.path().join("alias");
    fs::create_dir_all(&real_root).unwrap();
    symlink(&real_root, &alias_root).unwrap();

    let db_path = real_root.join("analysis.sqlite");
    let mut store = AnalysisStore::open(&db_path, &alias_root).unwrap();
    // Write a run so WAL and SHM files are materialised beside the database.
    let _ = live_run(&mut store, 0);

    let repair = store.repair_packs().unwrap();
    assert_eq!(repair, PackRepair::default());
    assert!(db_path.exists());
    assert!(real_root.join("analysis.sqlite-wal").exists());
    assert!(real_root.join("analysis.sqlite-shm").exists());

    store
        .append_preview(
            "front",
            10 * SEC,
            Image {
                width: 320,
                height: 180,
                bytes: b"still-here".to_vec(),
            },
            "image/webp",
        )
        .unwrap();
    drop(store);

    let reopened = AnalysisStore::open(&db_path, &alias_root).unwrap();
    let reader = reopened.reader().unwrap();
    let got = reader.preview_at("front", 10 * SEC, 0).unwrap().unwrap();
    assert_eq!(got.bytes, b"still-here");
}

#[test]
fn camera_names_must_be_lowercase_safe() {
    let (_dir, _db, root, mut store) = temp_store();
    let run = live_run(&mut store, 0);
    let inc_id = Uuid::new_v4();
    store
        .apply(vec![WriteOp::Incident(make_incident(
            inc_id,
            run,
            "cam",
            0,
            Some(10 * SEC),
            vec![],
        ))])
        .unwrap();

    let long_name = "a".repeat(65);
    let bad_names = [
        "Cam",
        "front door",
        "café",
        long_name.as_str(),
        "",
        ".",
        "..",
        "a/b",
        "a\\b",
        "a\0b",
        "/abs",
    ];
    for name in bad_names {
        let err = store
            .append_preview(
                name,
                10 * SEC,
                Image {
                    width: 320,
                    height: 180,
                    bytes: b"bad".to_vec(),
                },
                "image/webp",
            )
            .unwrap_err();
        assert!(
            matches!(err, StoreError::InvalidInput(msg) if !msg.is_empty() && (name.is_empty() || !msg.contains(name))),
            "expected InvalidInput without name for preview camera {name:?}, got {err:?}"
        );

        let err = store
            .append_snapshot(
                NewSnapshot {
                    uuid: Uuid::new_v4(),
                    incident: inc_id,
                    camera: name.to_owned(),
                    at_us: 10 * SEC,
                    media_type: "image/webp".to_owned(),
                    boxes_json: "[]".to_owned(),
                    subject: None,
                },
                vec![Image {
                    width: 640,
                    height: 360,
                    bytes: b"bad".to_vec(),
                }],
            )
            .unwrap_err();
        assert!(
            matches!(err, StoreError::InvalidInput(msg) if !msg.is_empty() && (name.is_empty() || !msg.contains(name))),
            "expected InvalidInput without name for snapshot camera {name:?}, got {err:?}"
        );
    }
    assert!(collect_files(&root).is_empty());

    // Canonical lowercase UUID is accepted.
    let uuid_cam = Uuid::new_v4().to_string();
    store
        .append_preview(
            &uuid_cam,
            10 * SEC,
            Image {
                width: 320,
                height: 180,
                bytes: b"uuid-ok".to_vec(),
            },
            "image/webp",
        )
        .unwrap();
    let reader = store.reader().unwrap();
    assert_eq!(
        reader
            .preview_at(&uuid_cam, 10 * SEC, 0)
            .unwrap()
            .unwrap()
            .bytes,
        b"uuid-ok"
    );

    // Reviewer's case-collision scenario: "cam" sealed, then "Cam" refused with pack unchanged.
    store
        .append_preview(
            "cam",
            30 * 60 * SEC,
            Image {
                width: 320,
                height: 180,
                bytes: b"first".to_vec(),
            },
            "image/webp",
        )
        .unwrap();
    store.seal_due(HOUR + 60 * SEC).unwrap();
    let cam_pack = root.join("preview/cam/1970-01-01/00.pack");
    let before = fs::read(&cam_pack).unwrap();
    assert_eq!(before.len(), 5);

    let err = store
        .append_preview(
            "Cam",
            40 * 60 * SEC,
            Image {
                width: 320,
                height: 180,
                bytes: b"second".to_vec(),
            },
            "image/webp",
        )
        .unwrap_err();
    assert!(matches!(err, StoreError::InvalidInput(_)));
    assert_eq!(fs::read(&cam_pack).unwrap(), before);

    // Out-of-range timestamps return InvalidInput before touching disk.
    for bad_ts in [i64::MIN, i64::MAX] {
        let err = store
            .append_preview(
                "cam",
                bad_ts,
                Image {
                    width: 320,
                    height: 180,
                    bytes: b"bad-ts".to_vec(),
                },
                "image/webp",
            )
            .unwrap_err();
        assert!(matches!(err, StoreError::InvalidInput(_)));
    }
}

#[test]
fn retention_keeps_open_tracks() {
    let (_dir, db_path, _root, mut store) = temp_store();
    let run = live_run(&mut store, 0);
    let track_id = Uuid::new_v4();

    store
        .apply(vec![WriteOp::Track(make_track(
            track_id,
            run,
            "front",
            10 * SEC,
            50 * SEC,
            false,
        ))])
        .unwrap();

    let report = store
        .retain(
            &["front".to_owned()],
            &|_| Some(100 * SEC),
            200 * SEC,
            RetentionLimits {
                preview_max_bytes: u64::MAX,
                analysis_max_age_us: 31 * DAY,
                free_bytes: None,
                free_reserve_bytes: 0,
            },
        )
        .unwrap();
    assert_eq!(report.tracks, 0);

    let db = Connection::open(&db_path).unwrap();
    let count: i64 = db
        .query_row("SELECT COUNT(*) FROM tracks", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 1);

    // Subsequent samples for the open track still apply cleanly.
    store
        .apply(vec![WriteOp::Samples {
            track: track_id,
            samples: vec![SampleRow {
                at_us: 60 * SEC,
                x: 100,
                y: 100,
                w: 200,
                h: 200,
                confidence: 50_000,
                measured: true,
                still: false,
            }],
        }])
        .unwrap();
}

#[test]
fn retention_keeps_running_replay() {
    let (_dir, _db, _root, mut store) = temp_store();
    let replay = store
        .start_replay(NewRun {
            kind: RunKind::Replay,
            model: "rf-detr@1".to_owned(),
            model_sha256: "hash-replay".to_owned(),
            compute: "gpu".to_owned(),
            label: Some("in-flight".to_owned()),
            started_us: 0,
        })
        .unwrap()
        .id;

    let report = store
        .retain(
            &["front".to_owned()],
            &|_| Some(100 * SEC),
            200 * SEC,
            RetentionLimits {
                preview_max_bytes: u64::MAX,
                analysis_max_age_us: 31 * DAY,
                free_bytes: None,
                free_reserve_bytes: 0,
            },
        )
        .unwrap();
    assert_eq!(report.runs, 0);

    // Subsequent writes on the still-running replay run succeed.
    store
        .apply(vec![WriteOp::Track(make_track(
            Uuid::new_v4(),
            replay,
            "front",
            10 * SEC,
            20 * SEC,
            false,
        ))])
        .unwrap();
}

#[test]
fn reads_check_file_length_and_treat_missing_bytes_as_none() {
    let (_dir, db_path, root, mut store) = temp_store();
    let run = live_run(&mut store, 0);
    let inc_id = Uuid::new_v4();
    store
        .apply(vec![WriteOp::Incident(make_incident(
            inc_id,
            run,
            "front",
            0,
            Some(30 * SEC),
            vec![],
        ))])
        .unwrap();

    // Two previews: 10 s (good) and 20 s (will be corrupted; preview_at(20 s) must not fall back).
    store
        .append_preview(
            "front",
            10 * SEC,
            Image {
                width: 320,
                height: 180,
                bytes: b"good-10".to_vec(),
            },
            "image/webp",
        )
        .unwrap();
    store
        .append_preview(
            "front",
            20 * SEC,
            Image {
                width: 320,
                height: 180,
                bytes: b"target-20".to_vec(),
            },
            "image/webp",
        )
        .unwrap();

    let snap_id = Uuid::new_v4();
    store
        .append_snapshot(
            NewSnapshot {
                uuid: snap_id,
                incident: inc_id,
                camera: "front".to_owned(),
                at_us: 15 * SEC,
                media_type: "image/webp".to_owned(),
                boxes_json: "[]".to_owned(),
                subject: None,
            },
            vec![Image {
                width: 640,
                height: 360,
                bytes: b"snap-bytes".to_vec(),
            }],
        )
        .unwrap();

    let db = Connection::open(&db_path).unwrap();
    let reader = store.reader().unwrap();

    // 1. length = i64::MAX must return Ok(None) without aborting or falling back to 10 s.
    db.execute(
        "UPDATE previews SET length = ?1 WHERE camera = 'front' AND at_us = ?2",
        params![i64::MAX, 20 * SEC],
    )
    .unwrap();
    assert_eq!(
        reader.preview_at("front", 20 * SEC, 15 * SEC).unwrap(),
        None
    );

    db.execute("UPDATE snapshot_images SET length = ?1", params![i64::MAX])
        .unwrap();
    assert_eq!(reader.snapshot_image(snap_id, None).unwrap(), None);

    // 2. 1 byte past the end of the file returns Ok(None).
    let preview_file = root.join("preview/front/1970-01-01/00.pack");
    let preview_len = fs::metadata(&preview_file).unwrap().len() as i64;
    db.execute(
        "UPDATE previews SET offset = 0, length = ?1 WHERE camera = 'front' AND at_us = ?2",
        params![preview_len + 1, 20 * SEC],
    )
    .unwrap();
    assert_eq!(
        reader.preview_at("front", 20 * SEC, 15 * SEC).unwrap(),
        None
    );

    let snap_file = root.join("snapshot/front/1970-01-01.pack");
    let snap_len = fs::metadata(&snap_file).unwrap().len() as i64;
    db.execute(
        "UPDATE snapshot_images SET offset = 0, length = ?1",
        params![snap_len + 1],
    )
    .unwrap();
    assert_eq!(reader.snapshot_image(snap_id, None).unwrap(), None);

    // 3. Negative offset or length returns Ok(None).
    db.execute(
        "UPDATE previews SET offset = -1, length = 5 WHERE camera = 'front' AND at_us = ?1",
        params![20 * SEC],
    )
    .unwrap();
    assert_eq!(
        reader.preview_at("front", 20 * SEC, 15 * SEC).unwrap(),
        None
    );

    // 4. Removed pack file returns Ok(None).
    db.execute(
        "UPDATE snapshot_images SET offset = 0, length = ?1",
        params![snap_len],
    )
    .unwrap();
    fs::remove_file(&preview_file).unwrap();
    fs::remove_file(&snap_file).unwrap();
    assert_eq!(reader.preview_at("front", 10 * SEC, 0).unwrap(), None);
    assert_eq!(reader.snapshot_image(snap_id, None).unwrap(), None);
}

#[test]
fn retention_deletes_rows_before_files_and_repair_cleans_interrupted_unlink() {
    let (_dir, db_path, root, mut store) = temp_store();
    store
        .append_preview(
            "front",
            10 * SEC,
            Image {
                width: 320,
                height: 180,
                bytes: b"hour-00".to_vec(),
            },
            "image/webp",
        )
        .unwrap();
    store
        .append_preview(
            "front",
            HOUR + 10 * SEC,
            Image {
                width: 320,
                height: 180,
                bytes: b"hour-01".to_vec(),
            },
            "image/webp",
        )
        .unwrap();
    store.seal_due(2 * HOUR + 60 * SEC).unwrap();

    let report = store
        .retain(
            &["front".to_owned()],
            &|_| Some(HOUR),
            3 * HOUR,
            RetentionLimits {
                preview_max_bytes: u64::MAX,
                analysis_max_age_us: 31 * DAY,
                free_bytes: None,
                free_reserve_bytes: 0,
            },
        )
        .unwrap();
    assert_eq!(report.packs_removed, 1);

    // Every remaining pack row points to a real file on disk.
    let db = Connection::open(&db_path).unwrap();
    let remaining_paths: Vec<String> = db
        .prepare("SELECT path FROM packs")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(remaining_paths.len(), 1);
    for rel in &remaining_paths {
        assert!(root.join(rel).is_file());
    }

    // Simulate a crash between row delete and file unlink: delete the remaining pack row by hand
    // while leaving its file on disk, then verify repair_packs removes the orphan file.
    db.execute("PRAGMA foreign_keys = ON", []).unwrap();
    db.execute("DELETE FROM packs", []).unwrap();
    let repair = store.repair_packs().unwrap();
    assert_eq!(repair.orphan_files, 1);
    assert_eq!(repair.missing_files, 0);
    assert!(collect_files(&root.join("preview")).is_empty());
}

fn explain_plan(db: &Connection, sql: &str) -> Vec<String> {
    let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    stmt.query_map([], |r| r.get::<_, String>(3))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn retention_and_repair_use_their_indexes() {
    let (_dir, db_path, _root, _store) = temp_store();
    let db = Connection::open(&db_path).unwrap();
    db.execute_batch("PRAGMA foreign_keys = ON;").unwrap();

    let pack_delete_plan = explain_plan(&db, "DELETE FROM packs WHERE id = 1");
    let preview_delete_plan = explain_plan(&db, "DELETE FROM previews WHERE pack = 1");
    let preview_trim_plan = explain_plan(
        &db,
        "DELETE FROM previews
         WHERE pack = 1
           AND (offset < 0 OR length < 0 OR offset > 100 OR length > 100 - offset)",
    );
    let incident_delete_plan = explain_plan(
        &db,
        "DELETE FROM incidents
         WHERE camera = 'front' AND start_us < 100 AND end_us IS NOT NULL AND end_us < 100",
    );
    let last_end_plan = explain_plan(
        &db,
        "SELECT coalesce(max(e), 0) FROM (
             SELECT offset + length AS e FROM previews WHERE pack = 1
             UNION ALL SELECT offset + length FROM snapshot_images WHERE pack = 1
             UNION ALL SELECT offset + length FROM snapshot_subjects WHERE pack = 1)",
    );
    let unused_runs_plan = explain_plan(
        &db,
        "SELECT r.id, 1 + (SELECT COUNT(*) FROM camera_settings s WHERE s.run = r.id)
         FROM runs r
         WHERE r.ended_us IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM tracks t WHERE t.run = r.id)
           AND NOT EXISTS (SELECT 1 FROM incidents i WHERE i.run = r.id)
         ORDER BY r.id ASC",
    );
    // A run's settings are found by run, through their own index.
    let settings_delete_plan = explain_plan(&db, "DELETE FROM camera_settings WHERE run = 1");
    for plan in [&unused_runs_plan, &settings_delete_plan] {
        assert!(
            plan.iter().any(|l| l.contains("camera_settings_by_run")),
            "{plan:?}"
        );
    }

    let forbidden = [
        "SCAN previews",
        "SCAN snapshots",
        "SCAN snapshot_images",
        "SCAN snapshot_subjects",
        "SCAN tracks",
        "SCAN incidents",
        "SCAN t",
        "SCAN i",
    ];
    for (name, plan) in [
        ("pack_delete", &pack_delete_plan),
        ("preview_delete", &preview_delete_plan),
        ("preview_trim", &preview_trim_plan),
        ("last_end", &last_end_plan),
        ("incident_delete", &incident_delete_plan),
        ("unused_runs", &unused_runs_plan),
    ] {
        for line in plan {
            for bad in forbidden {
                assert!(
                    !line.contains(bad),
                    "{name} plan unexpectedly contains {bad:?}: {plan:?}"
                );
            }
        }
    }

    assert!(
        pack_delete_plan
            .iter()
            .any(|l| l.contains("previews_by_pack"))
            && pack_delete_plan
                .iter()
                .any(|l| l.contains("snapshot_images_by_pack"))
            && pack_delete_plan
                .iter()
                .any(|l| l.contains("snapshot_subjects_by_pack")),
        "expected pack cascade indexes in {pack_delete_plan:?}"
    );
    assert!(
        preview_delete_plan
            .iter()
            .any(|l| l.contains("previews_by_pack")),
        "expected previews_by_pack in {preview_delete_plan:?}"
    );
    assert!(
        incident_delete_plan
            .iter()
            .any(|l| l.contains("incidents_camera_start"))
            && incident_delete_plan
                .iter()
                .any(|l| l.contains("snapshots_by_incident")),
        "expected incident delete & cascade indexes in {incident_delete_plan:?}"
    );
    assert!(
        unused_runs_plan.iter().any(|l| l.contains("tracks_by_run"))
            && unused_runs_plan
                .iter()
                .any(|l| l.contains("incidents_by_run")),
        "expected tracks_by_run and incidents_by_run in {unused_runs_plan:?}"
    );
}

#[test]
fn append_refuses_missing_or_short_pack_until_repaired() {
    let (_dir, _db, root, mut store) = temp_store();
    store
        .append_preview(
            "front",
            10 * SEC,
            Image {
                width: 320,
                height: 180,
                bytes: vec![0xAA; 40],
            },
            "image/webp",
        )
        .unwrap();

    let pack_file = root.join("preview/front/1970-01-01/00.pack");
    assert!(pack_file.exists());

    // Truncate by 5 bytes: append must fail with InvalidData and touch nothing.
    OpenOptions::new()
        .write(true)
        .open(&pack_file)
        .unwrap()
        .set_len(35)
        .unwrap();
    let err = store
        .append_preview(
            "front",
            20 * SEC,
            Image {
                width: 320,
                height: 180,
                bytes: b"after-trunc".to_vec(),
            },
            "image/webp",
        )
        .unwrap_err();
    assert!(matches!(err, StoreError::Io(e) if e.kind() == std::io::ErrorKind::InvalidData));
    assert_eq!(fs::metadata(&pack_file).unwrap().len(), 35);
    let reader = store.reader().unwrap();
    assert_eq!(
        reader.preview_times("front", 0, HOUR, 10).unwrap(),
        vec![10 * SEC]
    );

    // Delete the open pack file by hand: append must fail with InvalidData and not recreate it.
    fs::remove_file(&pack_file).unwrap();
    let err = store
        .append_preview(
            "front",
            20 * SEC,
            Image {
                width: 320,
                height: 180,
                bytes: b"after-delete".to_vec(),
            },
            "image/webp",
        )
        .unwrap_err();
    assert!(matches!(err, StoreError::Io(e) if e.kind() == std::io::ErrorKind::InvalidData));
    assert!(!pack_file.exists());
    assert_eq!(
        reader.preview_times("front", 0, HOUR, 10).unwrap(),
        vec![10 * SEC]
    );

    // After repair_packs, appending for the same hour succeeds and reads back.
    let repair = store.repair_packs().unwrap();
    assert_eq!(repair.missing_files, 1);
    store
        .append_preview(
            "front",
            20 * SEC,
            Image {
                width: 320,
                height: 180,
                bytes: b"recovered".to_vec(),
            },
            "image/webp",
        )
        .unwrap();
    let got = reader.preview_at("front", 20 * SEC, 0).unwrap().unwrap();
    assert_eq!(got.bytes, b"recovered");

    // Same check for append_snapshot on a missing open snapshot pack.
    let run = live_run(&mut store, 0);
    let inc_id = Uuid::new_v4();
    store
        .apply(vec![WriteOp::Incident(make_incident(
            inc_id,
            run,
            "front",
            0,
            Some(30 * SEC),
            vec![],
        ))])
        .unwrap();
    store
        .append_snapshot(
            NewSnapshot {
                uuid: Uuid::new_v4(),
                incident: inc_id,
                camera: "front".to_owned(),
                at_us: 10 * SEC,
                media_type: "image/webp".to_owned(),
                boxes_json: "[]".to_owned(),
                subject: None,
            },
            vec![Image {
                width: 640,
                height: 360,
                bytes: b"snap-1".to_vec(),
            }],
        )
        .unwrap();
    let snap_file = root.join("snapshot/front/1970-01-01.pack");
    fs::remove_file(&snap_file).unwrap();

    let snap2 = Uuid::new_v4();
    let err = store
        .append_snapshot(
            NewSnapshot {
                uuid: snap2,
                incident: inc_id,
                camera: "front".to_owned(),
                at_us: 20 * SEC,
                media_type: "image/webp".to_owned(),
                boxes_json: "[]".to_owned(),
                subject: None,
            },
            vec![Image {
                width: 640,
                height: 360,
                bytes: b"snap-2".to_vec(),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, StoreError::Io(e) if e.kind() == std::io::ErrorKind::InvalidData));
    assert!(!snap_file.exists());
    assert_eq!(reader.snapshot_image(snap2, None).unwrap(), None);

    assert_eq!(store.repair_packs().unwrap().missing_files, 1);
    store
        .append_snapshot(
            NewSnapshot {
                uuid: snap2,
                incident: inc_id,
                camera: "front".to_owned(),
                at_us: 20 * SEC,
                media_type: "image/webp".to_owned(),
                boxes_json: "[]".to_owned(),
                subject: None,
            },
            vec![Image {
                width: 640,
                height: 360,
                bytes: b"snap-2-ok".to_vec(),
            }],
        )
        .unwrap();
    assert_eq!(
        reader.snapshot_image(snap2, None).unwrap().unwrap().bytes,
        b"snap-2-ok"
    );
}

#[test]
fn duplicate_snapshot_widths_last_wins() {
    let (_dir, _db, _root, mut store) = temp_store();
    let run = live_run(&mut store, 0);
    let inc_id = Uuid::new_v4();
    store
        .apply(vec![WriteOp::Incident(make_incident(
            inc_id,
            run,
            "front",
            0,
            Some(20 * SEC),
            vec![],
        ))])
        .unwrap();

    let snap_id = Uuid::new_v4();
    store
        .append_snapshot(
            NewSnapshot {
                uuid: snap_id,
                incident: inc_id,
                camera: "front".to_owned(),
                at_us: 10 * SEC,
                media_type: "image/webp".to_owned(),
                boxes_json: "[]".to_owned(),
                subject: None,
            },
            vec![
                Image {
                    width: 640,
                    height: 360,
                    bytes: b"first-640".to_vec(),
                },
                Image {
                    width: 640,
                    height: 480,
                    bytes: b"second-640".to_vec(),
                },
            ],
        )
        .unwrap();

    let reader = store.reader().unwrap();
    let got = reader.snapshot_image(snap_id, Some(640)).unwrap().unwrap();
    assert_eq!(got.height, 480);
    assert_eq!(got.bytes, b"second-640");
}

#[test]
fn missing_open_pack_at_seal_due_and_missing_sealed_pack_at_retain() {
    let (_dir, db_path, root, mut store) = temp_store();
    store
        .append_preview(
            "front",
            10 * SEC,
            Image {
                width: 320,
                height: 180,
                bytes: b"vanished".to_vec(),
            },
            "image/webp",
        )
        .unwrap();

    let pack_file = root.join("preview/front/1970-01-01/00.pack");
    fs::remove_file(&pack_file).unwrap();

    // Missing open pack at seal_due: succeeds without recreating the file and marks it sealed.
    store.seal_due(HOUR + 60 * SEC).unwrap();
    assert!(!pack_file.exists());
    let db = Connection::open(&db_path).unwrap();
    let sealed: i64 = db
        .query_row("SELECT sealed FROM packs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(sealed, 1);

    // Missing sealed pack at retain: row removed, 0 bytes freed.
    let report = store
        .retain(
            &["front".to_owned()],
            &|_| Some(HOUR),
            2 * HOUR,
            RetentionLimits {
                preview_max_bytes: u64::MAX,
                analysis_max_age_us: 31 * DAY,
                free_bytes: None,
                free_reserve_bytes: 0,
            },
        )
        .unwrap();
    assert_eq!(report.packs_removed, 1);
    assert_eq!(report.bytes_freed, 0);
    let pack_count: i64 = db
        .query_row("SELECT COUNT(*) FROM packs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(pack_count, 0);
}

#[cfg(unix)]
#[test]
fn symlinked_directory_mid_path_is_skipped_and_refused() {
    use std::os::unix::fs::symlink;

    let (dir, db_path, root, mut store) = temp_store();
    let external_dir = dir.path().join("external-cam");
    let external_pack = external_dir.join("1970-01-01/00.pack");
    fs::create_dir_all(external_pack.parent().unwrap()).unwrap();
    fs::write(&external_pack, b"external-bytes").unwrap();

    // Symlink `preview/front` to `external_dir` (a directory mid-way down the pack path).
    let cam_dir_link = root.join("preview/front");
    fs::create_dir_all(cam_dir_link.parent().unwrap()).unwrap();
    symlink(&external_dir, &cam_dir_link).unwrap();

    let db = Connection::open(&db_path).unwrap();
    db.execute(
        "INSERT INTO packs(kind, camera, path, first_us, last_us, bytes, sealed)
         VALUES ('preview', 'front', 'preview/front/1970-01-01/00.pack', 0, 1000, 14, 0)",
        [],
    )
    .unwrap();
    let pack_id = db.last_insert_rowid();
    db.execute(
        "INSERT INTO previews(camera, at_us, pack, offset, length, width, height, media_type)
         VALUES ('front', 500, ?1, 0, 14, 320, 180, 'image/webp')",
        params![pack_id],
    )
    .unwrap();

    store.seal_due(2 * HOUR).unwrap();
    let sealed: i64 = db
        .query_row("SELECT sealed FROM packs WHERE id = ?1", [pack_id], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(sealed, 0);

    let repair = store.repair_packs().unwrap();
    assert_eq!(repair.bad_rows, 1);
    assert_eq!(repair.ignored_entries, 1);

    let reader = store.reader().unwrap();
    let err = reader.preview_at("front", 500, 1000).unwrap_err();
    assert!(matches!(err, StoreError::InvalidInput(_)));

    let retained = store
        .retain(
            &["front".to_owned()],
            &|_| Some(HOUR),
            2 * HOUR,
            RetentionLimits {
                preview_max_bytes: 0,
                analysis_max_age_us: 31 * DAY,
                free_bytes: Some(0),
                free_reserve_bytes: 1_000_000,
            },
        )
        .unwrap();
    assert_eq!(retained.bad_rows, 1);
    assert_eq!(retained.packs_removed, 0);

    assert_eq!(fs::read(&external_pack).unwrap(), b"external-bytes");
}

#[test]
fn a_late_snapshot_becomes_its_closed_incidents_snapshot() {
    let (_dir, _db, _root, mut store) = temp_store();
    let run = live_run(&mut store, 0);
    let inc_id = Uuid::new_v4();
    store
        .apply(vec![WriteOp::Incident(make_incident(
            inc_id,
            run,
            "front",
            10 * SEC,
            Some(20 * SEC),
            vec![],
        ))])
        .unwrap();
    let snapshot = |uuid: Uuid| NewSnapshot {
        uuid,
        incident: inc_id,
        camera: "front".to_owned(),
        at_us: 15 * SEC,
        media_type: "image/webp".to_owned(),
        boxes_json: "[]".to_owned(),
        subject: None,
    };
    let image = || Image {
        width: 320,
        height: 180,
        bytes: b"late".to_vec(),
    };
    // A plain append leaves the incident's row as it was.
    let plain = Uuid::new_v4();
    store
        .append_snapshot(snapshot(plain), vec![image()])
        .unwrap();
    let reader = store.reader().unwrap();
    assert_eq!(reader.incident(inc_id).unwrap().unwrap().row.snapshot, None);
    let late = Uuid::new_v4();
    store
        .append_late_snapshot(snapshot(late), vec![image()])
        .unwrap();
    let record = reader.incident(inc_id).unwrap().unwrap();
    assert_eq!(record.row.snapshot, Some(late));
    assert_eq!(record.row.end_us, Some(20 * SEC));
    assert_eq!(record.snapshot_at_us, Some(15 * SEC));
    assert_eq!(record.snapshot_widths, [320]);
}

/// Three cameras, each with 12 ended tracks (half in incidents of their own), a preview every 30 s for four hours
/// (one sealed pack an hour).
fn seed_for_turns(store: &mut AnalysisStore) {
    let run = live_run(store, 0);
    for (c, camera) in ["cam-a", "cam-b", "cam-c"].into_iter().enumerate() {
        let mut ops = vec![];
        for t in 0..12u128 {
            let track = Uuid::from_u128((c as u128) << 32 | t);
            let start = t as i64 * 20 * 60 * SEC;
            ops.push(WriteOp::Track(make_track(
                track,
                run,
                camera,
                start,
                start + 30 * SEC,
                true,
            )));
            if t % 2 == 0 {
                ops.push(WriteOp::Incident(make_incident(
                    Uuid::from_u128((c as u128) << 32 | 1 << 16 | t),
                    run,
                    camera,
                    start,
                    Some(start + 40 * SEC),
                    vec![track],
                )));
            }
        }
        store.apply(ops).unwrap();
        let mut at = 0;
        while at < 4 * HOUR {
            store
                .append_preview(
                    camera,
                    at,
                    Image {
                        width: 320,
                        height: 180,
                        bytes: vec![c as u8; 64],
                    },
                    "image/webp",
                )
                .unwrap();
            at += 30 * SEC;
        }
    }
    store.seal_due(DAY).unwrap();
}

/// Every table's row count and every file under the image root, relative to it.
fn contents(db: &Path, root: &Path) -> (Vec<i64>, Vec<PathBuf>) {
    let conn = Connection::open(db).unwrap();
    let counts = [
        "incidents",
        "tracks",
        "incident_tracks",
        "previews",
        "packs",
        "snapshots",
        "runs",
    ]
    .iter()
    .map(|t| {
        conn.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get(0))
            .unwrap()
    })
    .collect();
    let files = collect_files(root)
        .into_iter()
        .map(|f| f.strip_prefix(root).unwrap().to_owned())
        .collect();
    (counts, files)
}

/// A pass run in small turns, with writes applied between them as the writer does, removes
/// exactly what one unbounded pass removes, and no turn removes more than its budget (7 incident or track rows, one
/// pack) apart from one pack's own previews.
#[test]
fn a_pass_in_bounded_turns_removes_what_one_pass_removes() {
    let cameras: Vec<String> = ["cam-a", "cam-b", "cam-c"].map(String::from).to_vec();
    let limits = RetentionLimits {
        // Over the cap by about one camera's hour of previews, so the cap step runs too.
        preview_max_bytes: 3 * 4 * 120 * 64 - 2 * 120 * 64,
        analysis_max_age_us: i64::MAX,
        free_bytes: None,
        free_reserve_bytes: 0,
    };
    let floor = |_: &str| Some(2 * HOUR + 15 * 60 * SEC);
    // A write that arrives during the pass: a track after the floor.
    let late = |n: u128| {
        WriteOp::Track(make_track(
            Uuid::from_u128(1 << 100 | n),
            RunId(1),
            "cam-a",
            3 * HOUR + n as i64 * SEC,
            3 * HOUR + n as i64 * SEC + SEC,
            true,
        ))
    };

    let (_one_dir, one_db, one_root, mut one) = temp_store();
    seed_for_turns(&mut one);
    let whole = one.retain(&cameras, &floor, DAY, limits).unwrap();

    let (_dir, db, root, mut store) = temp_store();
    seed_for_turns(&mut store);
    let budget = sw_analysis_store::RetainBudget { rows: 7, packs: 1 };
    let mut pass = store.retain_pass(&cameras, &floor, DAY, limits).unwrap();
    let mut before = pass.report().clone();
    let mut writes = 0;
    while !store.retain_turn(&mut pass, budget).unwrap() {
        let now = pass.report().clone();
        let rows = (now.incidents + now.tracks) - (before.incidents + before.tracks);
        let packs = now.packs_removed - before.packs_removed;
        assert!(
            rows <= 7 && packs <= 1,
            "a turn removed {rows} rows and {packs} packs"
        );
        if packs == 0 {
            assert!(now.previews - before.previews <= 7, "{before:?} {now:?}");
        }
        before = now;
        store.apply(vec![late(writes)]).unwrap();
        writes += 1;
    }
    assert!(pass.turns() > 10, "{} turns", pass.turns());
    assert_eq!(*pass.report(), whole);
    assert!(
        whole.packs_removed > 0 && whole.tracks > 0 && whole.previews > 0,
        "{whole:?}"
    );
    one.apply((0..writes).map(late).collect()).unwrap();
    assert_eq!(contents(&db, &root), contents(&one_db, &one_root));
}

/// A turn commits through the evidence its pass rests on. Once that no longer stands, the
/// transaction in hand rolls back, the turn reports it, and nothing more is deleted: the store holds exactly what the
/// committed part of the pass left.
#[test]
fn a_turn_deletes_nothing_once_its_evidence_no_longer_stands() {
    struct Until(std::cell::Cell<u32>);
    impl sw_analysis_store::Standing for Until {
        fn commit(
            &self,
            commit: &mut dyn FnMut() -> Result<(), sw_analysis_store::StoreError>,
        ) -> Option<Result<(), sw_analysis_store::StoreError>> {
            let left = self.0.get();
            self.0.set(left.checked_sub(1)?);
            Some(commit())
        }
    }
    let cameras: Vec<String> = ["cam-a", "cam-b", "cam-c"].map(String::from).to_vec();
    let limits = RetentionLimits {
        preview_max_bytes: 0,
        analysis_max_age_us: i64::MAX,
        free_bytes: None,
        free_reserve_bytes: 0,
    };
    let floor = |_: &str| Some(2 * HOUR + 15 * 60 * SEC);
    let (_dir, db, root, mut store) = temp_store();
    seed_for_turns(&mut store);
    let (before, before_files) = contents(&db, &root);
    let budget = sw_analysis_store::RetainBudget { rows: 7, packs: 1 };
    let mut pass = store.retain_pass(&cameras, &floor, DAY, limits).unwrap();
    // Three commits stand; the fourth finds the evidence gone.
    let standing = Until(std::cell::Cell::new(3));
    let turn = loop {
        match store
            .retain_turn_standing(&mut pass, budget, &standing)
            .unwrap()
        {
            sw_analysis_store::Turn::More => {}
            end => break end,
        }
    };
    assert_eq!(turn, sw_analysis_store::Turn::Stale);
    let report = pass.report().clone();
    assert!(
        report.incidents + report.tracks + report.previews > 0,
        "{report:?}"
    );
    let (after, after_files) = contents(&db, &root);
    assert_eq!(after[0], before[0] - report.incidents as i64);
    assert_eq!(after[1], before[1] - report.tracks as i64);
    assert_eq!(after[3], before[3] - report.previews as i64);
    assert_eq!(after[4], before[4] - report.packs_removed as i64);
    assert_eq!(
        after_files.len(),
        before_files.len() - report.packs_removed as usize
    );
    // The pass is over: another turn finds it finished and deletes nothing.
    assert!(store.retain_turn(&mut pass, budget).unwrap());
    assert_eq!(contents(&db, &root), (after, after_files));
}

/// With a measurer, the free-space reserve step measures the free bytes at each turn, so space
/// freed meanwhile by anything else stops it as soon as the reserve is met; the opening measurement (here none free)
/// is not used. A filesystem that cannot be measured removes nothing for the reserve.
#[test]
fn the_reserve_step_measures_free_space_at_each_turn() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    let cameras: Vec<String> = ["cam-a", "cam-b", "cam-c"].map(String::from).to_vec();
    let limits = RetentionLimits {
        preview_max_bytes: u64::MAX,
        analysis_max_age_us: i64::MAX,
        free_bytes: Some(0),
        free_reserve_bytes: 1_000_000,
    };
    let floor = |_: &str| Some(0);
    let budget = sw_analysis_store::RetainBudget {
        rows: u64::MAX,
        packs: 1,
    };

    let (_dir, _db, _root, mut store) = temp_store();
    seed_for_turns(&mut store);
    let free = Arc::new(AtomicU64::new(0));
    let mut pass = store.retain_pass(&cameras, &floor, DAY, limits).unwrap();
    pass.measure_free_space({
        let free = free.clone();
        move || Some(free.load(Ordering::SeqCst))
    });
    while !store.retain_turn(&mut pass, budget).unwrap() {
        // Two packs in, something else frees enough space: the reserve is met.
        if pass.report().packs_removed == 2 {
            free.store(2_000_000, Ordering::SeqCst);
        }
    }
    assert_eq!(pass.report().packs_removed, 2, "{:?}", pass.report());

    let (_dir, _db, _root, mut store) = temp_store();
    seed_for_turns(&mut store);
    let mut pass = store.retain_pass(&cameras, &floor, DAY, limits).unwrap();
    pass.measure_free_space(|| None);
    while !store.retain_turn(&mut pass, budget).unwrap() {}
    assert_eq!(pass.report().packs_removed, 0, "{:?}", pass.report());
}

/// Within one turn too, each removal the reserve asks for is preceded by a fresh measurement. Here
/// every pack fits in one turn: space freed by something else after the second removal stops the step there, and so
/// does a measurement that fails.
#[test]
fn the_reserve_measures_before_each_removal_in_a_turn() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let cameras: Vec<String> = ["cam-a", "cam-b", "cam-c"].map(String::from).to_vec();
    let limits = RetentionLimits {
        preview_max_bytes: u64::MAX,
        analysis_max_age_us: i64::MAX,
        free_bytes: Some(0),
        free_reserve_bytes: 1_000_000,
    };
    let floor = |_: &str| Some(0);
    // The measurements in order; past the end, the last one again.
    let pass_with = |store: &mut AnalysisStore, script: Vec<Option<u64>>| {
        let mut pass = store.retain_pass(&cameras, &floor, DAY, limits).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        pass.measure_free_space({
            let calls = calls.clone();
            move || {
                let n = calls.fetch_add(1, Ordering::SeqCst);
                script[n.min(script.len() - 1)]
            }
        });
        let one_turn = sw_analysis_store::RetainBudget::UNLIMITED;
        assert!(store.retain_turn(&mut pass, one_turn).unwrap());
        (pass.report().packs_removed, calls.load(Ordering::SeqCst))
    };

    let (_dir, _db, _root, mut store) = temp_store();
    seed_for_turns(&mut store);
    let (removed, calls) = pass_with(&mut store, vec![Some(0), Some(0), Some(2_000_000)]);
    assert_eq!(
        removed, 2,
        "the reserve removed past a measurement that met it"
    );
    assert_eq!(calls, 3);

    let (_dir, _db, _root, mut store) = temp_store();
    seed_for_turns(&mut store);
    let (removed, _) = pass_with(&mut store, vec![Some(0), None, Some(0)]);
    assert_eq!(removed, 1, "the reserve removed past a failed measurement");
}

/// Every row the store holds, in every table but `meta`.
fn all_rows(db: &Path) -> i64 {
    let conn = Connection::open(db).unwrap();
    [
        "runs",
        "camera_settings",
        "tracks",
        "track_zones",
        "sample_chunks",
        "incidents",
        "incident_tracks",
        "incident_classes",
        "incident_zones",
        "packs",
        "snapshots",
        "snapshot_images",
        "previews",
    ]
    .iter()
    .map(|t| {
        conn.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap()
    })
    .sum()
}

/// A turn deletes no more rows than its budget, counting every row a deletion takes with it (an
/// incident's links, a track's chunks, a pack's own row, a run's settings), unless the turn is a single deletion larger
/// than the whole budget; and every candidate pack it looks at is charged, so a long run of bad packs is walked a
/// budget at a time.
#[test]
fn a_turn_charges_every_row_its_deletions_promise() {
    let cameras: Vec<String> = ["cam-a", "cam-b", "cam-c"].map(String::from).to_vec();
    let limits = RetentionLimits {
        preview_max_bytes: 0,
        analysis_max_age_us: i64::MAX,
        free_bytes: None,
        free_reserve_bytes: 0,
    };
    let floor = |_: &str| Some(DAY);
    let (_dir, db, _root, mut store) = temp_store();
    seed_for_turns(&mut store);
    for n in 0..20 {
        let run = store
            .start_replay(NewRun {
                kind: RunKind::Replay,
                model: "rf-detr@1".to_owned(),
                model_sha256: "hash-replay".to_owned(),
                compute: "ane".to_owned(),
                label: None,
                started_us: n,
            })
            .unwrap()
            .id;
        let settings = (0..3)
            .map(|k| WriteOp::CameraSettings {
                camera: "cam-a".to_owned(),
                run,
                from_us: n * 10 + k,
                settings: "{}".to_owned(),
            })
            .collect();
        store.apply(settings).unwrap();
        store.end_run(run, n + 1).unwrap();
    }
    {
        let conn = Connection::open(&db).unwrap();
        for n in 0..30 {
            conn.execute(
                "INSERT INTO packs(id, kind, camera, path, first_us, last_us, bytes, sealed) VALUES (?1, 'preview', 'cam-x', ?2, 0, 0, 10, 1)",
                params![n - 100, format!("../escape-{n}")],
            )
            .unwrap();
        }
    }
    const BUDGET: i64 = 7;
    let budget = sw_analysis_store::RetainBudget {
        rows: BUDGET as u64,
        packs: 8,
    };
    let mut pass = store.retain_pass(&cameras, &floor, DAY, limits).unwrap();
    let (mut rows, mut report) = (all_rows(&db), pass.report().clone());
    let mut idle = 0;
    loop {
        let done = store.retain_turn(&mut pass, budget).unwrap();
        let (now_rows, now) = (all_rows(&db), pass.report().clone());
        let deleted = rows - now_rows;
        if deleted > BUDGET {
            // One pack (a camera's hour of previews) larger than the budget, alone in its turn.
            let mut alone = report.clone();
            alone.packs_removed += 1;
            alone.previews = now.previews;
            alone.bytes_freed = now.bytes_freed;
            assert_eq!(
                now, alone,
                "a turn of {deleted} rows did more than one deletion"
            );
        }
        if now == report {
            idle += 1;
        }
        (rows, report) = (now_rows, now);
        if done {
            break;
        }
    }
    let report = pass.report();
    assert_eq!(report.runs, 20);
    assert_eq!(report.bad_rows, 30);
    assert!(report.incidents > 0 && report.tracks > 0, "{report:?}");
    // The 30 bad packs (their bytes over the cap) come first in the cap step's order: looked at seven a turn, not all
    // in one.
    assert!(idle >= 30 / BUDGET, "{idle} turns only looked at bad packs");
}

/// Every part of a pass is bounded by the turn's row budget. The pack rows' paths are checked
/// seven a turn (here 30 bad ones), a pack loop stops once a pack's previews (120 each) have spent the budget, and the
/// ended runs nothing references (20 of them, with a settings row each) go a few a turn.
#[test]
fn a_turn_bounds_path_checks_pack_rows_and_run_cleanup() {
    let cameras: Vec<String> = ["cam-a", "cam-b", "cam-c"].map(String::from).to_vec();
    let limits = RetentionLimits {
        preview_max_bytes: 0,
        analysis_max_age_us: i64::MAX,
        free_bytes: None,
        free_reserve_bytes: 0,
    };
    let floor = |_: &str| Some(0);
    let (_dir, db, _root, mut store) = temp_store();
    seed_for_turns(&mut store);
    for n in 0..20 {
        let run = store
            .start_replay(NewRun {
                kind: RunKind::Replay,
                model: "rf-detr@1".to_owned(),
                model_sha256: "hash-replay".to_owned(),
                compute: "ane".to_owned(),
                label: None,
                started_us: n,
            })
            .unwrap()
            .id;
        store
            .apply(vec![WriteOp::CameraSettings {
                camera: "cam-a".to_owned(),
                run,
                from_us: n,
                settings: "{}".to_owned(),
            }])
            .unwrap();
        store.end_run(run, n + 1).unwrap();
    }
    {
        let conn = Connection::open(&db).unwrap();
        for n in 0..30 {
            conn.execute(
                // Ids before the seeded packs', so the first turns check them.
                "INSERT INTO packs(id, kind, camera, path, first_us, last_us, sealed) VALUES (?1, 'preview', 'cam-x', ?2, 0, 0, 1)",
                params![n - 100, format!("../escape-{n}")],
            )
            .unwrap();
        }
    }
    let budget = sw_analysis_store::RetainBudget { rows: 7, packs: 8 };
    let mut pass = store.retain_pass(&cameras, &floor, DAY, limits).unwrap();
    assert_eq!(pass.report().bad_rows, 0);
    let mut before = pass.report().clone();
    let mut first = true;
    loop {
        let done = store.retain_turn(&mut pass, budget).unwrap();
        let now = pass.report().clone();
        if first {
            assert_eq!(
                now.bad_rows, 7,
                "the first turn checked more than its budget"
            );
            first = false;
        }
        assert!(
            now.packs_removed - before.packs_removed <= 1,
            "{before:?} {now:?}"
        );
        assert!(now.runs - before.runs <= 7, "{before:?} {now:?}");
        before = now;
        if done {
            break;
        }
    }
    let report = pass.report();
    assert_eq!(report.bad_rows, 30);
    assert_eq!(report.runs, 20);
    assert!(report.packs_removed >= 9, "{report:?}");
}

// --- Subject crops ---

fn subject(region: Rect, width: u16, height: u16, fill: u8) -> NewSubject {
    NewSubject {
        region,
        image: Image {
            width,
            height,
            bytes: vec![fill; 30],
        },
    }
}

fn snapshot_with_subject(
    store: &mut AnalysisStore,
    incident: Uuid,
    at_us: Us,
    subject: Option<NewSubject>,
) -> Uuid {
    let uuid = Uuid::new_v4();
    store
        .append_snapshot(
            NewSnapshot {
                uuid,
                incident,
                camera: "front".to_owned(),
                at_us,
                media_type: "image/webp".to_owned(),
                boxes_json: "[]".to_owned(),
                subject,
            },
            vec![
                Image {
                    width: 640,
                    height: 360,
                    bytes: vec![0x64; 100],
                },
                Image {
                    width: 320,
                    height: 180,
                    bytes: vec![0x32; 50],
                },
            ],
        )
        .unwrap();
    uuid
}

fn retain_at(store: &mut AnalysisStore, floor_us: Us) -> sw_analysis_store::RetentionReport {
    store
        .retain(
            &["front".to_owned()],
            &|_| Some(floor_us),
            2 * DAY,
            RetentionLimits {
                preview_max_bytes: u64::MAX,
                analysis_max_age_us: 31 * DAY,
                free_bytes: None,
                free_reserve_bytes: 0,
            },
        )
        .unwrap()
}

#[test]
fn a_subject_crop_is_stored_with_its_snapshot_and_read_back() {
    let (_dir, db_path, _root, mut store) = temp_store();
    let run = live_run(&mut store, 0);
    let (with, without) = (Uuid::new_v4(), Uuid::new_v4());
    store
        .apply(vec![
            WriteOp::Incident(make_incident(with, run, "front", 10 * SEC, None, vec![])),
            WriteOp::Incident(make_incident(without, run, "front", 11 * SEC, None, vec![])),
        ])
        .unwrap();
    let region = Rect::new(0.25, 0.5, 0.334_375, 1.0 / 3.0).unwrap();
    let a = snapshot_with_subject(
        &mut store,
        with,
        15 * SEC,
        Some(subject(region, 214, 120, 0xcc)),
    );
    let b = snapshot_with_subject(&mut store, without, 16 * SEC, None);
    // The incidents name their snapshots, as the writer's next incident write does.
    let mut row = make_incident(with, run, "front", 10 * SEC, None, vec![]);
    row.snapshot = Some(a);
    let mut row_b = make_incident(without, run, "front", 11 * SEC, None, vec![]);
    row_b.snapshot = Some(b);
    store
        .apply(vec![WriteOp::Incident(row), WriteOp::Incident(row_b)])
        .unwrap();

    let reader = store.reader().unwrap();
    let crop = reader.snapshot_subject_image(a).unwrap().unwrap();
    assert_eq!(
        (crop.width, crop.height, crop.at_us, crop.camera.as_str()),
        (214, 120, 15 * SEC, "front")
    );
    assert_eq!(crop.media_type, "image/webp");
    assert_eq!(crop.bytes, vec![0xcc; 30]);
    // The crop is not one of the snapshot's widths: a 200-wide request still gets the 320 picture.
    assert_eq!(
        reader.snapshot_image(a, Some(200)).unwrap().unwrap().width,
        320
    );
    let record = reader.incident(with).unwrap().unwrap();
    assert_eq!(record.snapshot_widths, [320, 640]);
    assert_eq!(
        record.snapshot_subject,
        Some(StoredSubject {
            region,
            width: 214,
            height: 120
        })
    );
    // A snapshot without a crop, and an unknown snapshot, have none.
    assert_eq!(reader.snapshot_subject_image(b).unwrap(), None);
    assert_eq!(
        reader.incident(without).unwrap().unwrap().snapshot_subject,
        None
    );
    assert_eq!(reader.snapshot_subject_image(Uuid::new_v4()).unwrap(), None);

    // One pack file holds the renditions and then the crop.
    let db = Connection::open(&db_path).unwrap();
    let (offset, length): (i64, i64) = db
        .query_row("SELECT offset, length FROM snapshot_subjects", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!((offset, length), (150, 30));
}

#[test]
fn a_subject_region_outside_the_picture_is_refused_before_any_file() {
    let (_dir, _db, root, mut store) = temp_store();
    let run = live_run(&mut store, 0);
    let inc = Uuid::new_v4();
    store
        .apply(vec![WriteOp::Incident(make_incident(
            inc,
            run,
            "front",
            10 * SEC,
            None,
            vec![],
        ))])
        .unwrap();
    for region in [
        Rect {
            x: 0.9,
            y: 0.0,
            w: 0.2,
            h: 0.2,
        },
        Rect {
            x: f32::NAN,
            y: 0.0,
            w: 0.2,
            h: 0.2,
        },
        Rect {
            x: 0.1,
            y: 0.1,
            w: 0.0,
            h: 0.2,
        },
    ] {
        let err = store
            .append_snapshot(
                NewSnapshot {
                    uuid: Uuid::new_v4(),
                    incident: inc,
                    camera: "front".to_owned(),
                    at_us: 15 * SEC,
                    media_type: "image/webp".to_owned(),
                    boxes_json: "[]".to_owned(),
                    subject: Some(subject(region, 214, 120, 1)),
                },
                Vec::new(),
            )
            .unwrap_err();
        assert!(matches!(err, StoreError::InvalidInput(_)), "{err:?}");
    }
    assert!(collect_files(&root).is_empty());
}

#[test]
fn a_subject_crop_is_removed_with_its_incident_and_its_pack_with_the_last_image() {
    let (_dir, db_path, root, mut store) = temp_store();
    let run = live_run(&mut store, 0);
    let (old, kept) = (Uuid::new_v4(), Uuid::new_v4());
    store
        .apply(vec![
            WriteOp::Incident(make_incident(
                old,
                run,
                "front",
                10 * SEC,
                Some(20 * SEC),
                vec![],
            )),
            WriteOp::Incident(make_incident(
                kept,
                run,
                "front",
                110 * SEC,
                Some(150 * SEC),
                vec![],
            )),
        ])
        .unwrap();
    let region = Rect::new(0.1, 0.1, 0.4, 0.4).unwrap();
    let a = snapshot_with_subject(
        &mut store,
        old,
        15 * SEC,
        Some(subject(region, 256, 144, 1)),
    );
    let b = snapshot_with_subject(
        &mut store,
        kept,
        120 * SEC,
        Some(subject(region, 256, 144, 2)),
    );
    let db = Connection::open(&db_path).unwrap();
    let subjects = |db: &Connection| -> i64 {
        db.query_row("SELECT count(*) FROM snapshot_subjects", [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(subjects(&db), 2);

    // The older incident goes below the floor: its snapshot's crop goes with it, by the cascade.
    let r1 = retain_at(&mut store, 100 * SEC);
    assert_eq!(r1.incidents, 1);
    assert_eq!(subjects(&db), 1);
    let reader = store.reader().unwrap();
    assert_eq!(reader.snapshot_subject_image(a).unwrap(), None);
    assert!(reader.snapshot_subject_image(b).unwrap().is_some());

    // A sealed pack that only a crop still refers to is kept (an interrupted write could leave it so).
    store.seal_due(DAY + SNAPSHOT_SEAL_GRACE_US).unwrap();
    db.execute("DELETE FROM snapshot_images", []).unwrap();
    let r2 = retain_at(&mut store, 100 * SEC);
    assert_eq!(r2.packs_removed, 0);
    assert_eq!(collect_files(&root.join("snapshot")).len(), 1);
    assert_eq!(
        reader.snapshot_subject_image(b).unwrap().unwrap().bytes,
        vec![2; 30]
    );

    // With the last incident gone, nothing refers to the sealed pack, and the cleanup unlinks it.
    let r3 = retain_at(&mut store, 200 * SEC);
    assert_eq!((r3.incidents, r3.packs_removed), (1, 1));
    assert_eq!(subjects(&db), 0);
    assert!(collect_files(&root.join("snapshot")).is_empty());
}

#[test]
fn repair_removes_a_subject_crop_past_its_packs_end_or_in_a_missing_pack() {
    let (_dir, _db, root, mut store) = temp_store();
    let run = live_run(&mut store, 0);
    let inc = Uuid::new_v4();
    store
        .apply(vec![WriteOp::Incident(make_incident(
            inc,
            run,
            "front",
            10 * SEC,
            Some(20 * SEC),
            vec![],
        ))])
        .unwrap();
    let region = Rect::new(0.1, 0.1, 0.4, 0.4).unwrap();
    let snap = snapshot_with_subject(
        &mut store,
        inc,
        15 * SEC,
        Some(subject(region, 256, 144, 9)),
    );
    let files = collect_files(&root.join("snapshot"));
    // Cut into the crop, the last bytes written: the renditions stay.
    OpenOptions::new()
        .write(true)
        .open(&files[0])
        .unwrap()
        .set_len(160)
        .unwrap();
    let r1 = store.repair_packs().unwrap();
    assert_eq!((r1.rows_past_end, r1.missing_files), (1, 0));
    let reader = store.reader().unwrap();
    assert_eq!(reader.snapshot_subject_image(snap).unwrap(), None);
    assert_eq!(
        reader.incident(inc).unwrap().unwrap().snapshot_subject,
        None
    );
    assert_eq!(
        reader.snapshot_image(snap, None).unwrap().unwrap().width,
        640
    );

    // A second crop, then the pack file goes: repair removes every image row of it.
    let snap2 = snapshot_with_subject(
        &mut store,
        inc,
        16 * SEC,
        Some(subject(region, 256, 144, 8)),
    );
    fs::remove_file(&files[0]).unwrap();
    let r2 = store.repair_packs().unwrap();
    assert_eq!(r2.missing_files, 1);
    assert_eq!(reader.snapshot_subject_image(snap2).unwrap(), None);
    assert_eq!(store.repair_packs().unwrap(), PackRepair::default());
}

/// A snapshot's UUID names one content for good, so its immutable `ETag`s stay true. An exact
/// retry is a no-op; any change (a crop's bytes, a crop dropped or added, a rendition, the boxes) is refused before
/// any file is touched, and the first content stays.
#[test]
fn a_snapshot_uuid_keeps_its_first_content_and_an_exact_retry_changes_nothing() {
    let (_dir, db_path, root, mut store) = temp_store();
    let run = live_run(&mut store, 0);
    let inc = Uuid::new_v4();
    store
        .apply(vec![WriteOp::Incident(make_incident(
            inc,
            run,
            "front",
            10 * SEC,
            None,
            vec![],
        ))])
        .unwrap();
    let region = Rect::new(0.25, 0.5, 0.334_375, 1.0 / 3.0).unwrap();
    let uuid = Uuid::new_v4();
    let snapshot = |subject: Option<NewSubject>, boxes: &str| NewSnapshot {
        uuid,
        incident: inc,
        camera: "front".to_owned(),
        at_us: 15 * SEC,
        media_type: "image/webp".to_owned(),
        boxes_json: boxes.to_owned(),
        subject,
    };
    let images = |fill: u8| {
        vec![
            Image {
                width: 640,
                height: 360,
                bytes: vec![fill; 100],
            },
            Image {
                width: 320,
                height: 180,
                bytes: vec![0x32; 50],
            },
        ]
    };
    store
        .append_snapshot(
            snapshot(Some(subject(region, 214, 120, 0xaa)), "[]"),
            images(0x64),
        )
        .unwrap();
    let pack = root.join("snapshot/front/1970-01-01.pack");
    let pack_len = fs::metadata(&pack).unwrap().len();
    let rows = |db: &Connection| -> (i64, i64, i64) {
        db.query_row(
            "SELECT (SELECT count(*) FROM snapshots), (SELECT count(*) FROM snapshot_images),
                    (SELECT count(*) FROM snapshot_subjects)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
    };
    let db = Connection::open(&db_path).unwrap();
    assert_eq!(rows(&db), (1, 2, 1));

    // An exact retry, of either kind of append, writes nothing.
    store
        .append_snapshot(
            snapshot(Some(subject(region, 214, 120, 0xaa)), "[]"),
            images(0x64),
        )
        .unwrap();
    store
        .append_late_snapshot(
            snapshot(Some(subject(region, 214, 120, 0xaa)), "[]"),
            images(0x64),
        )
        .unwrap();
    assert_eq!(fs::metadata(&pack).unwrap().len(), pack_len);
    assert_eq!(rows(&db), (1, 2, 1));

    let other_region = Rect::new(0.25, 0.5, 0.5, 0.5).unwrap();
    for (changed, images) in [
        (
            snapshot(Some(subject(region, 214, 120, 0xbb)), "[]"),
            images(0x64),
        ),
        (
            snapshot(Some(subject(other_region, 214, 120, 0xaa)), "[]"),
            images(0x64),
        ),
        (snapshot(None, "[]"), images(0x64)),
        (
            snapshot(Some(subject(region, 214, 120, 0xaa)), "[]"),
            images(0x65),
        ),
        (
            snapshot(Some(subject(region, 214, 120, 0xaa)), "[]"),
            images(0x64)[..1].to_vec(),
        ),
        (
            snapshot(Some(subject(region, 214, 120, 0xaa)), "[{}]"),
            images(0x64),
        ),
    ] {
        let err = store.append_snapshot(changed, images).unwrap_err();
        assert!(
            matches!(err, StoreError::SnapshotChanged(id) if id == uuid),
            "{err}"
        );
    }
    assert_eq!(fs::metadata(&pack).unwrap().len(), pack_len);
    assert_eq!(rows(&db), (1, 2, 1));
    let reader = store.reader().unwrap();
    assert_eq!(
        reader.snapshot_subject_image(uuid).unwrap().unwrap().bytes,
        vec![0xaa; 30]
    );
    assert_eq!(
        reader
            .snapshot_image(uuid, Some(640))
            .unwrap()
            .unwrap()
            .bytes,
        vec![0x64; 100]
    );

    // A snapshot stored without a crop does not gain one under its UUID.
    let plain = snapshot_with_subject(&mut store, inc, 16 * SEC, None);
    let err = store
        .append_snapshot(
            NewSnapshot {
                uuid: plain,
                at_us: 16 * SEC,
                ..snapshot(Some(subject(region, 214, 120, 0xaa)), "[]")
            },
            vec![
                Image {
                    width: 640,
                    height: 360,
                    bytes: vec![0x64; 100],
                },
                Image {
                    width: 320,
                    height: 180,
                    bytes: vec![0x32; 50],
                },
            ],
        )
        .unwrap_err();
    assert!(matches!(err, StoreError::SnapshotChanged(id) if id == plain));
    assert_eq!(reader.snapshot_subject_image(plain).unwrap(), None);
}

fn pack_bytes(db: &Connection, path: &str) -> i64 {
    db.query_row("SELECT bytes FROM packs WHERE path = ?1", [path], |r| {
        r.get(0)
    })
    .unwrap()
}

/// An append whose transaction fails leaves its pack at the committed length, for a snapshot's
/// renditions, its crop and a preview alike, and the next append lands right after the last committed picture.
#[test]
fn a_failed_append_leaves_its_pack_at_the_committed_length() {
    let (_dir, db_path, root, mut store) = temp_store();
    let run = live_run(&mut store, 0);
    let inc = Uuid::new_v4();
    store
        .apply(vec![WriteOp::Incident(make_incident(
            inc,
            run,
            "front",
            10 * SEC,
            None,
            vec![],
        ))])
        .unwrap();
    let region = Rect::new(0.25, 0.5, 0.334_375, 1.0 / 3.0).unwrap();
    snapshot_with_subject(
        &mut store,
        inc,
        15 * SEC,
        Some(subject(region, 214, 120, 0xaa)),
    );
    let preview = |fill: u8| Image {
        width: 320,
        height: 180,
        bytes: vec![fill; 40],
    };
    store
        .append_preview("front", 15 * SEC, preview(1), "image/webp")
        .unwrap();
    let snap_pack = root.join("snapshot/front/1970-01-01.pack");
    let preview_pack = root.join("preview/front/1970-01-01/00.pack");
    assert_eq!(fs::metadata(&snap_pack).unwrap().len(), 180);
    assert_eq!(fs::metadata(&preview_pack).unwrap().len(), 40);

    let db = Connection::open(&db_path).unwrap();
    for table in ["snapshot_subjects", "snapshot_images", "previews"] {
        db.execute_batch(&format!(
            "CREATE TRIGGER fail BEFORE INSERT ON {table} BEGIN SELECT RAISE(ABORT, 'forced'); END;"
        ))
        .unwrap();
        let with_crop = table == "snapshot_subjects";
        let failed = if table == "previews" {
            store.append_preview("front", 16 * SEC, preview(2), "image/webp")
        } else {
            store.append_snapshot(
                NewSnapshot {
                    uuid: Uuid::new_v4(),
                    incident: inc,
                    camera: "front".to_owned(),
                    at_us: 16 * SEC,
                    media_type: "image/webp".to_owned(),
                    boxes_json: "[]".to_owned(),
                    subject: with_crop.then(|| subject(region, 214, 120, 0xbb)),
                },
                vec![Image {
                    width: 640,
                    height: 360,
                    bytes: vec![0x65; 100],
                }],
            )
        };
        assert!(failed.is_err(), "{table}");
        db.execute_batch("DROP TRIGGER fail").unwrap();
        assert_eq!(fs::metadata(&snap_pack).unwrap().len(), 180, "{table}");
        assert_eq!(fs::metadata(&preview_pack).unwrap().len(), 40, "{table}");
    }
    assert_eq!(pack_bytes(&db, "snapshot/front/1970-01-01.pack"), 180);
    assert_eq!(pack_bytes(&db, "preview/front/1970-01-01/00.pack"), 40);

    // The next appends follow the committed pictures directly.
    snapshot_with_subject(
        &mut store,
        inc,
        17 * SEC,
        Some(subject(region, 214, 120, 0xcc)),
    );
    store
        .append_preview("front", 17 * SEC, preview(3), "image/webp")
        .unwrap();
    assert_eq!(fs::metadata(&snap_pack).unwrap().len(), 360);
    assert_eq!(fs::metadata(&preview_pack).unwrap().len(), 80);
    assert_eq!(store.repair_packs().unwrap(), PackRepair::default());
}

/// After a crash: bytes past the last stored picture of a pack (an append whose rows never
/// committed, whether the pack's recorded length took them in or not) are cut at start, and an append before repair
/// does not keep them either.
#[test]
fn repair_and_the_next_append_reclaim_a_tail_past_the_last_stored_picture() {
    let (_dir, db_path, root, mut store) = temp_store();
    let run = live_run(&mut store, 0);
    let inc = Uuid::new_v4();
    store
        .apply(vec![WriteOp::Incident(make_incident(
            inc,
            run,
            "front",
            10 * SEC,
            None,
            vec![],
        ))])
        .unwrap();
    let region = Rect::new(0.25, 0.5, 0.334_375, 1.0 / 3.0).unwrap();
    snapshot_with_subject(
        &mut store,
        inc,
        15 * SEC,
        Some(subject(region, 214, 120, 0xaa)),
    );
    store
        .append_preview(
            "front",
            15 * SEC,
            Image {
                width: 320,
                height: 180,
                bytes: vec![1; 40],
            },
            "image/webp",
        )
        .unwrap();
    let snap_pack = root.join("snapshot/front/1970-01-01.pack");
    let preview_pack = root.join("preview/front/1970-01-01/00.pack");
    let grow = |path: &Path, n: usize| {
        let mut f = OpenOptions::new().append(true).open(path).unwrap();
        std::io::Write::write_all(&mut f, &vec![0xee; n]).unwrap();
    };
    let db = Connection::open(&db_path).unwrap();

    // A tail the recorded length does not include, and one it does (as repair before this fix recorded it).
    grow(&snap_pack, 70);
    grow(&preview_pack, 25);
    db.execute(
        "UPDATE packs SET bytes = bytes + 25 WHERE path = 'preview/front/1970-01-01/00.pack'",
        [],
    )
    .unwrap();
    let repair = store.repair_packs().unwrap();
    assert_eq!(
        repair,
        PackRepair {
            tail_bytes: 95,
            ..PackRepair::default()
        }
    );
    assert_eq!(fs::metadata(&snap_pack).unwrap().len(), 180);
    assert_eq!(fs::metadata(&preview_pack).unwrap().len(), 40);
    assert_eq!(pack_bytes(&db, "snapshot/front/1970-01-01.pack"), 180);
    assert_eq!(pack_bytes(&db, "preview/front/1970-01-01/00.pack"), 40);
    let reader = store.reader().unwrap();
    assert_eq!(
        reader
            .preview_at("front", 15 * SEC, 0)
            .unwrap()
            .unwrap()
            .bytes,
        vec![1; 40]
    );

    // Without a repair, an append starts at the recorded length.
    grow(&snap_pack, 70);
    let next = snapshot_with_subject(
        &mut store,
        inc,
        16 * SEC,
        Some(subject(region, 214, 120, 0xbb)),
    );
    assert_eq!(fs::metadata(&snap_pack).unwrap().len(), 360);
    assert_eq!(
        reader.snapshot_subject_image(next).unwrap().unwrap().bytes,
        vec![0xbb; 30]
    );
    assert_eq!(store.repair_packs().unwrap(), PackRepair::default());
}

/// The count of incidents a higher floor deletes is what a retention pass at that floor removes
/// beyond one at the lower floor, by the same condition: closed, started and ended before the floor; an open incident
/// and one ending at the floor stay, and another camera's are not counted.
#[test]
fn incidents_before_a_higher_floor_are_what_retention_then_removes() {
    let (_dir, _db_path, _root, mut store) = temp_store();
    let run = live_run(&mut store, 0);
    let incident = |camera: &str, start: Us, end: Option<Us>| {
        WriteOp::Incident(make_incident(
            Uuid::new_v4(),
            run,
            camera,
            start,
            end,
            vec![],
        ))
    };
    store
        .apply(vec![
            incident("front", 10 * SEC, Some(20 * SEC)),
            incident("front", 30 * SEC, Some(60 * SEC)),
            incident("front", 70 * SEC, Some(90 * SEC)),
            incident("front", 80 * SEC, Some(100 * SEC)),
            incident("front", 40 * SEC, None),
            incident("back", 30 * SEC, Some(40 * SEC)),
        ])
        .unwrap();
    let reader = store.reader().unwrap();
    assert_eq!(
        reader
            .incidents_before_floor("front", 50 * SEC, 100 * SEC)
            .unwrap(),
        2
    );
    assert_eq!(
        reader.incidents_before_floor("front", 0, 50 * SEC).unwrap(),
        1
    );
    assert_eq!(
        reader
            .incidents_before_floor("front", 100 * SEC, 50 * SEC)
            .unwrap(),
        0
    );
    let limits = RetentionLimits {
        preview_max_bytes: u64::MAX,
        analysis_max_age_us: 31 * DAY,
        free_bytes: None,
        free_reserve_bytes: 0,
    };
    let at = |store: &mut AnalysisStore, floor: Us| {
        store
            .retain(&["front".to_owned()], &|_| Some(floor), 200 * SEC, limits)
            .unwrap()
            .incidents
    };
    assert_eq!(at(&mut store, 50 * SEC), 1);
    assert_eq!(at(&mut store, 100 * SEC), 2);
}

/// A crash can leave an open incident's row naming an older snapshot than the store holds for it (a snapshot is
/// stored before the incident write that names it, which waits in the writer's batch, and the mirror may already name
/// it). Recovery names on the row the newest snapshot the store holds for the incident (by time, then row), so the
/// list, the incident's GET and the restart's terminal upsert all name that one.
#[test]
fn recovery_names_the_newest_stored_snapshot_on_the_row() {
    let (_dir, _db, _root, mut store) = temp_store();
    let run = live_run(&mut store, 0);
    let (lagging, current, bare) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    for inc in [lagging, current, bare] {
        store
            .apply(vec![WriteOp::Incident(make_incident(
                inc,
                run,
                "front",
                10 * SEC,
                None,
                vec![],
            ))])
            .unwrap();
    }
    // `lagging`: its row names its first snapshot; a newer one was stored and the write naming it never committed.
    let first = snapshot_with_subject(&mut store, lagging, 15 * SEC, None);
    let mut named = make_incident(lagging, run, "front", 10 * SEC, None, vec![]);
    named.snapshot = Some(first);
    store.apply(vec![WriteOp::Incident(named)]).unwrap();
    let region = Rect::new(0.25, 0.5, 0.334_375, 1.0 / 3.0).unwrap();
    let newest = snapshot_with_subject(
        &mut store,
        lagging,
        17 * SEC,
        Some(subject(region, 214, 120, 0xaa)),
    );
    // Stored last but taken earlier: the newest is the latest picture time, not the last row.
    snapshot_with_subject(&mut store, lagging, 16 * SEC, None);
    // `current`: its row already names its newest snapshot, as without a crash.
    let only = snapshot_with_subject(&mut store, current, 12 * SEC, None);
    let mut named = make_incident(current, run, "front", 10 * SEC, None, vec![]);
    named.snapshot = Some(only);
    store.apply(vec![WriteOp::Incident(named)]).unwrap();

    let recovered = store.recover(&|_| 5 * SEC).unwrap();
    let returned: Vec<(Uuid, Option<Uuid>)> = recovered
        .incidents
        .iter()
        .map(|i| (i.uuid, i.snapshot))
        .collect();
    assert_eq!(
        returned,
        [(lagging, Some(newest)), (current, Some(only)), (bare, None)]
    );

    let reader = store.reader().unwrap();
    let record = reader.incident(lagging).unwrap().unwrap();
    assert_eq!(record.row.snapshot, Some(newest));
    assert_eq!(record.snapshot_at_us, Some(17 * SEC));
    assert_eq!(record.snapshot_widths, [320, 640]);
    assert_eq!(
        record.snapshot_subject,
        Some(StoredSubject {
            region,
            width: 214,
            height: 120
        })
    );
    let (page, _) = reader
        .incidents(&sw_analysis_store::IncidentQuery::default())
        .unwrap();
    let listed: Vec<(Uuid, Option<Uuid>)> =
        page.iter().map(|r| (r.row.uuid, r.row.snapshot)).collect();
    assert_eq!(listed.len(), 3);
    for (uuid, snapshot) in returned {
        assert!(listed.contains(&(uuid, snapshot)), "{uuid}: {listed:?}");
    }
}

/// Recovery changes only the incidents it closes. A closed incident's row keeps the snapshot its writer named,
/// even when the store holds a newer one (stored for it after its last write).
#[test]
fn recovery_leaves_a_closed_incidents_snapshot_alone() {
    let (_dir, _db, _root, mut store) = temp_store();
    let run = live_run(&mut store, 0);
    let inc = Uuid::new_v4();
    store
        .apply(vec![WriteOp::Incident(make_incident(
            inc,
            run,
            "front",
            10 * SEC,
            Some(20 * SEC),
            vec![],
        ))])
        .unwrap();
    let first = snapshot_with_subject(&mut store, inc, 15 * SEC, None);
    let mut named = make_incident(inc, run, "front", 10 * SEC, Some(20 * SEC), vec![]);
    named.snapshot = Some(first);
    store.apply(vec![WriteOp::Incident(named)]).unwrap();
    snapshot_with_subject(&mut store, inc, 16 * SEC, None);

    assert!(store.recover(&|_| 5 * SEC).unwrap().incidents.is_empty());
    let reader = store.reader().unwrap();
    assert_eq!(
        reader.incident(inc).unwrap().unwrap().row.snapshot,
        Some(first)
    );
}

/// Recovery names the newest snapshot that still has a picture (an image rendition row). A pack cut
/// at the end of the older snapshot leaves the newer one's row with no picture after repair: the older is named, and
/// with none left, no snapshot.
#[test]
fn recovery_names_the_newest_snapshot_with_a_surviving_picture() {
    let (_dir, _db, root, mut store) = temp_store();
    let run = live_run(&mut store, 0);
    let (fallback, emptied) = (Uuid::new_v4(), Uuid::new_v4());
    for inc in [fallback, emptied] {
        store
            .apply(vec![WriteOp::Incident(make_incident(
                inc,
                run,
                "front",
                10 * SEC,
                None,
                vec![],
            ))])
            .unwrap();
    }
    // Each snapshot is 150 bytes (640 and 320 wide).
    let older = snapshot_with_subject(&mut store, fallback, 15 * SEC, None);
    let mut named = make_incident(fallback, run, "front", 10 * SEC, None, vec![]);
    named.snapshot = Some(older);
    store.apply(vec![WriteOp::Incident(named)]).unwrap();
    snapshot_with_subject(&mut store, fallback, 16 * SEC, None);
    snapshot_with_subject(&mut store, emptied, 17 * SEC, None);
    // A power cut before packs were made durable: the pack ends with the older snapshot.
    OpenOptions::new()
        .write(true)
        .open(root.join("snapshot/front/1970-01-01.pack"))
        .unwrap()
        .set_len(150)
        .unwrap();
    store.repair_packs().unwrap();

    let recovered = store.recover(&|_| 5 * SEC).unwrap();
    let named: Vec<(Uuid, Option<Uuid>)> = recovered
        .incidents
        .iter()
        .map(|i| (i.uuid, i.snapshot))
        .collect();
    assert_eq!(named, [(fallback, Some(older)), (emptied, None)]);
    let reader = store.reader().unwrap();
    let record = reader.incident(fallback).unwrap().unwrap();
    assert_eq!(record.row.snapshot, Some(older));
    assert_eq!(record.snapshot_widths, [320, 640]);
    assert_eq!(
        reader.incident(emptied).unwrap().unwrap().row.snapshot,
        None
    );
}

/// Of two snapshots taken at the same picture time, recovery names the later row.
#[test]
fn recovery_names_the_later_row_at_equal_picture_times() {
    let (_dir, _db, _root, mut store) = temp_store();
    let run = live_run(&mut store, 0);
    let inc = Uuid::new_v4();
    store
        .apply(vec![WriteOp::Incident(make_incident(
            inc,
            run,
            "front",
            10 * SEC,
            None,
            vec![],
        ))])
        .unwrap();
    snapshot_with_subject(&mut store, inc, 15 * SEC, None);
    let later = snapshot_with_subject(&mut store, inc, 15 * SEC, None);
    let recovered = store.recover(&|_| 5 * SEC).unwrap();
    assert_eq!(recovered.incidents[0].snapshot, Some(later));
}

/// An incident whose end the mirror already published closes as that end says: its activity end,
/// its end and its snapshot when the store holds it with a picture; a snapshot it never held, or holds with no
/// rendition left, falls back to the newest with one, and an end naming none names none.
#[test]
fn recovery_closes_an_incident_as_its_published_end_says() {
    use std::collections::HashMap;
    use sw_analysis_store::Published;
    let (_dir, db, _root, mut store) = temp_store();
    let run = live_run(&mut store, 0);
    let (held, unheld, unserved, none) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let mut snapshots = HashMap::new();
    for inc in [held, unheld, unserved, none] {
        store
            .apply(vec![WriteOp::Incident(make_incident(
                inc,
                run,
                "front",
                10 * SEC,
                None,
                vec![],
            ))])
            .unwrap();
        let a = snapshot_with_subject(&mut store, inc, 15 * SEC, None);
        let b = snapshot_with_subject(&mut store, inc, 16 * SEC, None);
        snapshots.insert(inc, (a, b));
    }
    // A power cut kept the snapshot the end names indexed but lost its renditions' rows.
    Connection::open(&db)
        .unwrap()
        .execute(
            "DELETE FROM snapshot_images WHERE snapshot = (SELECT id FROM snapshots WHERE uuid = ?1)",
            [snapshots[&unserved].1.as_bytes().as_slice()],
        )
        .unwrap();
    let ended = |snapshot| Published::Ended {
        snapshot,
        activity_end_us: 18 * SEC,
        end_us: 21 * SEC,
    };
    let published = HashMap::from([
        (held, ended(Some(snapshots[&held].0))),
        (unheld, ended(Some(Uuid::new_v4()))),
        (unserved, ended(Some(snapshots[&unserved].1))),
        (none, ended(None)),
    ]);
    let recovered = store.recover_published(&|_| 5 * SEC, &published).unwrap();
    let reader = store.reader().unwrap();
    for (inc, expect) in [
        (held, Some(snapshots[&held].0)),
        (unheld, Some(snapshots[&unheld].1)),
        (unserved, Some(snapshots[&unserved].0)),
        (none, None),
    ] {
        let row = reader.incident(inc).unwrap().unwrap().row;
        assert_eq!(row.snapshot, expect, "{inc}");
        assert_eq!(row.activity_end_us, 18 * SEC);
        assert_eq!(row.end_us, Some(21 * SEC));
        assert_eq!(row.end_reason.as_deref(), Some("server_restart"));
        let returned = recovered.incidents.iter().find(|i| i.uuid == inc).unwrap();
        assert_eq!(returned, &row);
    }
}

/// A snapshot made on day 0 (640 and 320 wide) and, two days later, its main-stream rendition: a third width,
/// stored in the camera's snapshot pack of the day it is made (day 0's is sealed by then), read as any width is.
fn snapshot_with_rendition() -> (TempDir, PathBuf, AnalysisStore, Uuid, Uuid) {
    let (dir, _db, root, mut store) = temp_store();
    let run = live_run(&mut store, 0);
    let incident = Uuid::new_v4();
    store
        .apply(vec![WriteOp::Incident(make_incident(
            incident,
            run,
            "front",
            10 * SEC,
            Some(50 * SEC),
            vec![],
        ))])
        .unwrap();
    let snapshot = Uuid::new_v4();
    store
        .append_snapshot(
            NewSnapshot {
                uuid: snapshot,
                incident,
                camera: "front".to_owned(),
                at_us: 30 * SEC,
                media_type: "image/webp".to_owned(),
                boxes_json: "[]".to_owned(),
                subject: None,
            },
            vec![
                Image {
                    width: 640,
                    height: 360,
                    bytes: vec![6u8; 400],
                },
                Image {
                    width: 320,
                    height: 180,
                    bytes: vec![3u8; 100],
                },
            ],
        )
        .unwrap();
    store.seal_due(DAY + SNAPSHOT_SEAL_GRACE_US).unwrap();
    let stored = store
        .append_rendition(
            snapshot,
            Image {
                width: 1920,
                height: 1080,
                bytes: vec![19u8; 1_500],
            },
            2 * DAY + HOUR,
            far(),
        )
        .unwrap();
    assert!(stored);
    (dir, root, store, snapshot, incident)
}

#[test]
fn a_rendition_is_a_third_width_stored_in_the_pack_of_the_day_it_is_made() {
    let (_dir, root, store, snapshot, _) = snapshot_with_rendition();
    let reader = store.reader().unwrap();
    let image = |width| reader.snapshot_image(snapshot, width).unwrap().unwrap();
    let wide = image(Some(1920));
    assert_eq!((wide.width, wide.height), (1920, 1080));
    assert_eq!(wide.bytes, vec![19u8; 1_500]);
    // Any width above 640 gets it, and so does a request for the largest; 640 and below keep their widths.
    assert_eq!(image(Some(641)).width, 1920);
    assert_eq!(image(Some(4000)).width, 1920);
    assert_eq!(image(None).width, 1920);
    assert_eq!(image(Some(640)).width, 640);
    assert_eq!(image(Some(320)).width, 320);
    let source = reader.snapshot_source(snapshot).unwrap().unwrap();
    assert_eq!(source.camera, "front");
    assert_eq!(source.at_us, 30 * SEC);
    assert_eq!(source.sizes, vec![(320, 180), (640, 360), (1920, 1080)]);
    assert_eq!(reader.snapshot_source(Uuid::new_v4()).unwrap(), None);
    // Day 0's pack is untouched; the rendition is in day 2's.
    let day0 = root.join("snapshot/front/1970-01-01.pack");
    let day2 = root.join("snapshot/front/1970-01-03.pack");
    assert_eq!(fs::metadata(&day0).unwrap().len(), 500);
    assert_eq!(fs::read(&day2).unwrap(), vec![19u8; 1_500]);
    // Counted in the pictures' use of the location, as every pack is.
    assert_eq!(reader.picture_bytes().unwrap(), 500 + 1_500);
}

#[test]
fn a_rendition_no_wider_than_640_or_a_second_one_is_not_stored() {
    let (_dir, root, mut store, snapshot, _) = snapshot_with_rendition();
    let image = |width: u16, height: u16| Image {
        width,
        height,
        bytes: vec![1u8; 10],
    };
    // 640 and below adds nothing to the snapshot's own widths.
    assert!(matches!(
        store.append_rendition(snapshot, image(640, 360), 2 * DAY + HOUR, far()),
        Err(StoreError::InvalidInput(_))
    ));
    // Another rendition, narrower or as wide: refused, and nothing is stored.
    assert!(matches!(
        store.append_rendition(snapshot, image(1280, 720), 2 * DAY + HOUR, far()),
        Err(StoreError::SnapshotChanged(_))
    ));
    assert!(matches!(
        store.append_rendition(snapshot, image(1920, 1080), 2 * DAY + HOUR, far()),
        Err(StoreError::SnapshotChanged(_))
    ));
    // An unknown snapshot: nothing.
    assert!(
        !store
            .append_rendition(Uuid::new_v4(), image(1920, 1080), 2 * DAY + HOUR, far())
            .unwrap()
    );
    let day2 = root.join("snapshot/front/1970-01-03.pack");
    assert_eq!(fs::metadata(&day2).unwrap().len(), 1_500);
    let reader = store.reader().unwrap();
    assert_eq!(
        reader.snapshot_source(snapshot).unwrap().unwrap().sizes,
        vec![(320, 180), (640, 360), (1920, 1080)]
    );
}

#[test]
fn a_rendition_is_removed_with_its_snapshot() {
    let (_dir, root, mut store, snapshot, _) = snapshot_with_rendition();
    let day2 = root.join("snapshot/front/1970-01-03.pack");
    let limits = RetentionLimits {
        preview_max_bytes: u64::MAX,
        analysis_max_age_us: 31 * DAY,
        free_bytes: None,
        free_reserve_bytes: 0,
    };
    // The incident goes: its snapshot's three rows go with it.
    let report = store
        .retain(&["front".to_owned()], &|_| Some(100 * SEC), 3 * DAY, limits)
        .unwrap();
    assert_eq!(report.incidents, 1);
    let rows: i64 = store
        .reader()
        .unwrap()
        .snapshot_source(snapshot)
        .unwrap()
        .map_or(0, |s| s.sizes.len() as i64);
    assert_eq!(rows, 0);
    // Day 0's pack, sealed and now unreferenced, is unlinked; day 2's waits for its seal, then goes too.
    assert!(!root.join("snapshot/front/1970-01-01.pack").exists());
    assert!(day2.exists());
    store.seal_due(3 * DAY + SNAPSHOT_SEAL_GRACE_US).unwrap();
    let report = store
        .retain(
            &["front".to_owned()],
            &|_| Some(100 * SEC),
            3 * DAY + SNAPSHOT_SEAL_GRACE_US,
            limits,
        )
        .unwrap();
    assert_eq!(report.packs_removed, 1);
    assert_eq!(report.bytes_freed, 1_500);
    assert!(!day2.exists());
}

#[test]
fn a_removed_camera_takes_its_renditions() {
    let (_dir, root, mut store, snapshot, _) = snapshot_with_rendition();
    store.remove_camera("front").unwrap();
    assert_eq!(
        store.reader().unwrap().snapshot_source(snapshot).unwrap(),
        None
    );
    assert!(collect_files(&root.join("snapshot")).is_empty());
    // And none is stored for it again.
    assert!(
        !store
            .append_rendition(
                snapshot,
                Image {
                    width: 1920,
                    height: 1080,
                    bytes: vec![1u8; 10],
                },
                2 * DAY + HOUR,
                far(),
            )
            .unwrap()
    );
}

#[test]
fn a_snapshot_retried_after_its_rendition_is_still_the_same_snapshot() {
    let (_dir, _root, mut store, snapshot, incident) = snapshot_with_rendition();
    // The writer's exact retry of what it stored: the rendition added since is not part of it.
    store
        .append_snapshot(
            NewSnapshot {
                uuid: snapshot,
                incident,
                camera: "front".to_owned(),
                at_us: 30 * SEC,
                media_type: "image/webp".to_owned(),
                boxes_json: "[]".to_owned(),
                subject: None,
            },
            vec![
                Image {
                    width: 640,
                    height: 360,
                    bytes: vec![6u8; 400],
                },
                Image {
                    width: 320,
                    height: 180,
                    bytes: vec![3u8; 100],
                },
            ],
        )
        .unwrap();
}

/// A snapshot of an incident of "front" stored with `images` (on day 0), and its incident.
fn snapshot_of(store: &mut AnalysisStore, images: Vec<Image>) -> (Uuid, NewSnapshot) {
    let run = live_run(store, 0);
    let incident = Uuid::new_v4();
    store
        .apply(vec![WriteOp::Incident(make_incident(
            incident,
            run,
            "front",
            10 * SEC,
            Some(50 * SEC),
            vec![],
        ))])
        .unwrap();
    let snapshot = NewSnapshot {
        uuid: Uuid::new_v4(),
        incident,
        camera: "front".to_owned(),
        at_us: 30 * SEC,
        media_type: "image/webp".to_owned(),
        boxes_json: "[]".to_owned(),
        subject: None,
    };
    store.append_snapshot(snapshot.clone(), images).unwrap();
    (snapshot.uuid, snapshot)
}

fn sized(width: u16, fill: u8) -> Image {
    Image {
        width,
        height: width / 16 * 9,
        bytes: vec![fill; 10 + usize::from(width / 100)],
    }
}

/// A snapshot gets one rendition. A second one, wider or not, is refused and stores nothing; the
/// identical one again (a retry) succeeds.
#[test]
fn a_snapshot_gets_one_rendition_and_a_second_is_refused() {
    let (_dir, _db, root, mut store) = temp_store();
    let (id, _) = snapshot_of(&mut store, vec![sized(320, 3), sized(640, 6)]);
    assert!(
        store
            .append_rendition(id, sized(1280, 12), HOUR, far())
            .unwrap()
    );
    assert!(matches!(
        store.append_rendition(id, sized(1920, 19), HOUR, far()),
        Err(StoreError::SnapshotChanged(refused)) if refused == id
    ));
    assert!(matches!(
        store.append_rendition(id, sized(1280, 13), HOUR, far()),
        Err(StoreError::SnapshotChanged(_))
    ));
    // The same rendition again: stored already, so it succeeds.
    assert!(
        store
            .append_rendition(id, sized(1280, 12), HOUR, far())
            .unwrap()
    );
    let reader = store.reader().unwrap();
    assert_eq!(
        reader.snapshot_source(id).unwrap().unwrap().sizes,
        vec![(320, 180), (640, 360), (1280, 720)]
    );
    let pack = root.join("snapshot/front/1970-01-01.pack");
    let own = sized(320, 3).bytes.len() + sized(640, 6).bytes.len();
    assert_eq!(
        fs::metadata(&pack).unwrap().len() as usize,
        own + sized(1280, 12).bytes.len()
    );
}

/// Snapshot originals are never wider than 640 (`SNAPSHOT_WIDTH`), so `append_snapshot` refuses any
/// image wider than 640 with `StoreError::InvalidInput` (both on a new snapshot and on a retry after a rendition is
/// stored), and every row above 640 is a rendition excluded from the original retry comparison.
#[test]
fn append_snapshot_refuses_an_image_wider_than_640() {
    let (_dir, _db, root, mut store) = temp_store();
    let run = live_run(&mut store, 0);
    let incident = Uuid::new_v4();
    store
        .apply(vec![WriteOp::Incident(make_incident(
            incident,
            run,
            "front",
            10 * SEC,
            Some(50 * SEC),
            vec![],
        ))])
        .unwrap();
    let rejected = NewSnapshot {
        uuid: Uuid::new_v4(),
        incident,
        camera: "front".to_owned(),
        at_us: 30 * SEC,
        media_type: "image/webp".to_owned(),
        boxes_json: "[]".to_owned(),
        subject: None,
    };
    assert!(matches!(
        store.append_snapshot(
            rejected.clone(),
            vec![sized(320, 3), sized(640, 6), sized(1280, 12)]
        ),
        Err(StoreError::InvalidInput(_))
    ));
    assert_eq!(
        store
            .reader()
            .unwrap()
            .snapshot_source(rejected.uuid)
            .unwrap(),
        None
    );
    assert!(collect_files(&root.join("snapshot")).is_empty());

    // After storing 320 and 640 and adding a 1280 rendition, retrying with a 1280 image is refused as InvalidInput
    // (not accepted as a matching retry), while an exact retry of 320 and 640 still succeeds and dropping 640 fails.
    let (id, snapshot) = snapshot_of(&mut store, vec![sized(320, 3), sized(640, 6)]);
    assert!(
        store
            .append_rendition(id, sized(1280, 12), HOUR, far())
            .unwrap()
    );
    assert!(matches!(
        store.append_snapshot(
            snapshot.clone(),
            vec![sized(320, 3), sized(640, 6), sized(1280, 12)]
        ),
        Err(StoreError::InvalidInput(_))
    ));
    store
        .append_snapshot(snapshot.clone(), vec![sized(320, 3), sized(640, 6)])
        .unwrap();
    assert!(matches!(
        store.append_snapshot(snapshot, vec![sized(320, 3)]),
        Err(StoreError::SnapshotChanged(_))
    ));
}

/// A rendition whose time limit has passed by the time its append runs (on the stills' hand, after
/// other calls) stores nothing and writes nothing.
#[test]
fn a_rendition_past_its_deadline_is_not_stored() {
    let (_dir, _db, root, mut store) = temp_store();
    let (id, _) = snapshot_of(&mut store, vec![sized(320, 3), sized(640, 6)]);
    let pack = root.join("snapshot/front/1970-01-01.pack");
    let before = fs::metadata(&pack).unwrap().len();
    let passed = std::time::Instant::now();
    std::thread::sleep(std::time::Duration::from_millis(2));
    assert!(
        !store
            .append_rendition(id, sized(1920, 19), HOUR, passed)
            .unwrap()
    );
    assert_eq!(fs::metadata(&pack).unwrap().len(), before);
    assert_eq!(
        store
            .reader()
            .unwrap()
            .snapshot_source(id)
            .unwrap()
            .unwrap()
            .sizes,
        vec![(320, 180), (640, 360)]
    );
}
