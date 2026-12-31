use rusqlite::{Connection, params};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use sw_analysis_store::{
    AnalysisStore, IncidentRow, NewRun, Recovered, RunId, RunKind, SampleRow, StoreError, TrackRow,
    WriteBatcher, WriteOp, decode_chunk, encode_chunk,
};
use sw_geom::Rect;
use tempfile::TempDir;
use uuid::Uuid;

fn temp_store() -> (TempDir, PathBuf, PathBuf, AnalysisStore) {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("analysis.sqlite");
    let image_root = dir.path().join("analysis");
    let store = AnalysisStore::open(&db_path, &image_root).unwrap();
    (dir, db_path, image_root, store)
}

fn sample_run(hash: &str, started_us: i64) -> NewRun {
    NewRun {
        kind: RunKind::Live,
        model: "rf-detr@1".to_owned(),
        model_sha256: hash.to_owned(),
        compute: "ane".to_owned(),
        label: None,
        started_us,
    }
}

fn make_track(uuid: Uuid, run: RunId, camera: &str, start_us: i64, last_us: i64) -> TrackRow {
    TrackRow {
        uuid,
        run,
        camera: camera.to_owned(),
        class: 1,
        start_us,
        last_us,
        end_us: None,
        end_reason: None,
        confirmed_us: Some(start_us),
        moved_us: None,
        counted_us: None,
        stationary_since_us: None,
        max_confidence: 50_000,
        samples: 0,
    }
}

fn make_sample(at_us: i64, i: u16) -> SampleRow {
    SampleRow {
        at_us,
        x: 1000u16.wrapping_add(i),
        y: 2000u16.wrapping_add(i),
        w: 500,
        h: 600,
        confidence: 40_000,
        measured: i.is_multiple_of(2),
        still: false,
    }
}

fn read_all_chunks(db: &Connection, track_uuid: Uuid) -> Vec<(i64, i64, usize, Vec<SampleRow>)> {
    let mut stmt = db
        .prepare(
            "SELECT sc.start_us, sc.end_us, sc.count, sc.data
             FROM sample_chunks sc
             JOIN tracks t ON t.id = sc.track
             WHERE t.uuid = ?1
             ORDER BY sc.start_us ASC",
        )
        .unwrap();
    stmt.query_map([track_uuid.as_bytes().as_slice()], |r| {
        let start_us: i64 = r.get(0)?;
        let end_us: i64 = r.get(1)?;
        let count: i64 = r.get(2)?;
        let data: Vec<u8> = r.get(3)?;
        Ok((start_us, end_us, count as usize, data))
    })
    .unwrap()
    .map(|row| {
        let (start_us, end_us, count, data) = row.unwrap();
        let samples = decode_chunk(start_us, count, &data).unwrap();
        (start_us, end_us, count, samples)
    })
    .collect()
}

#[test]
fn schema_matches_the_design() {
    let (_dir, db_path, _image_root, _store) = temp_store();
    let db = Connection::open(&db_path).unwrap();

    let tables: BTreeSet<String> = db
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let expected_tables: BTreeSet<String> = [
        "meta",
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
        "snapshot_subjects",
        "removed_cameras",
        "running_age_floor",
        "store_identity",
        "retired_cameras",
        "incident_left_objects",
        "left_object_zones",
        "restarts",
        // Additions that need no version: search.sql, later.sql, movement.sql.
        "search_models",
        "search_vectors",
        "looks",
        "look_runs",
        "found_later",
        "look_offers",
        "movement",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(tables, expected_tables);

    let indexes: BTreeSet<String> = db
        .prepare("SELECT name FROM sqlite_master WHERE type = 'index' AND name NOT LIKE 'sqlite_%'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let expected_indexes: BTreeSet<String> = [
        "tracks_camera_last",
        "tracks_open",
        "tracks_by_run",
        "incidents_camera_start",
        "incidents_start",
        "incidents_open",
        "incidents_by_run",
        "incidents_length",
        "incident_tracks_by_track",
        "incident_classes_by_parent",
        "packs_age",
        "snapshots_by_incident",
        "snapshot_images_by_pack",
        "previews_by_pack",
        "snapshot_subjects_by_pack",
        "camera_settings_by_run",
        "found_later_by_look",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(indexes, expected_indexes);

    let expected_columns: &[(&str, &[(&str, &str)])] = &[
        (
            "meta",
            &[("singleton", "INTEGER"), ("schema_version", "INTEGER")],
        ),
        (
            "runs",
            &[
                ("id", "INTEGER"),
                ("uuid", "BLOB"),
                ("kind", "TEXT"),
                ("model", "TEXT"),
                ("model_sha256", "TEXT"),
                ("compute", "TEXT"),
                ("label", "TEXT"),
                ("started_us", "INTEGER"),
                ("ended_us", "INTEGER"),
                ("options", "TEXT"),
            ],
        ),
        (
            "camera_settings",
            &[
                ("camera", "TEXT"),
                ("run", "INTEGER"),
                ("from_us", "INTEGER"),
                ("settings", "TEXT"),
                ("sha256", "TEXT"),
            ],
        ),
        (
            "tracks",
            &[
                ("id", "INTEGER"),
                ("uuid", "BLOB"),
                ("run", "INTEGER"),
                ("camera", "TEXT"),
                ("class", "INTEGER"),
                ("start_us", "INTEGER"),
                ("last_us", "INTEGER"),
                ("end_us", "INTEGER"),
                ("end_reason", "TEXT"),
                ("confirmed_us", "INTEGER"),
                ("moved_us", "INTEGER"),
                ("stationary_since_us", "INTEGER"),
                ("max_confidence", "INTEGER"),
                ("samples", "INTEGER"),
                ("counted_us", "INTEGER"),
            ],
        ),
        (
            "restarts",
            &[("started_us", "INTEGER"), ("last_us", "INTEGER")],
        ),
        (
            "track_zones",
            &[
                ("track", "INTEGER"),
                ("zone", "TEXT"),
                ("entered_us", "INTEGER"),
            ],
        ),
        (
            "sample_chunks",
            &[
                ("track", "INTEGER"),
                ("start_us", "INTEGER"),
                ("end_us", "INTEGER"),
                ("count", "INTEGER"),
                ("data", "BLOB"),
            ],
        ),
        (
            "incidents",
            &[
                ("id", "INTEGER"),
                ("uuid", "BLOB"),
                ("run", "INTEGER"),
                ("camera", "TEXT"),
                ("kind", "TEXT"),
                ("start_us", "INTEGER"),
                ("end_us", "INTEGER"),
                ("activity_start_us", "INTEGER"),
                ("activity_end_us", "INTEGER"),
                ("snapshot_uuid", "BLOB"),
                ("motion_peak", "REAL"),
                ("motion_grid", "BLOB"),
                ("end_reason", "TEXT"),
                ("detector_ran", "INTEGER"),
                ("camera_kind", "TEXT"),
                ("topic", "TEXT"),
            ],
        ),
        (
            "incident_tracks",
            &[("incident", "INTEGER"), ("track", "INTEGER")],
        ),
        (
            "incident_classes",
            &[
                ("incident", "INTEGER"),
                ("class", "INTEGER"),
                ("parent", "INTEGER"),
            ],
        ),
        (
            "incident_zones",
            &[("incident", "INTEGER"), ("zone", "TEXT")],
        ),
        (
            "packs",
            &[
                ("id", "INTEGER"),
                ("kind", "TEXT"),
                ("camera", "TEXT"),
                ("path", "TEXT"),
                ("first_us", "INTEGER"),
                ("last_us", "INTEGER"),
                ("bytes", "INTEGER"),
                ("sealed", "INTEGER"),
            ],
        ),
        (
            "snapshots",
            &[
                ("id", "INTEGER"),
                ("uuid", "BLOB"),
                ("incident", "INTEGER"),
                ("camera", "TEXT"),
                ("at_us", "INTEGER"),
                ("media_type", "TEXT"),
                ("boxes", "TEXT"),
            ],
        ),
        (
            "snapshot_images",
            &[
                ("snapshot", "INTEGER"),
                ("width", "INTEGER"),
                ("height", "INTEGER"),
                ("pack", "INTEGER"),
                ("offset", "INTEGER"),
                ("length", "INTEGER"),
            ],
        ),
        (
            "previews",
            &[
                ("camera", "TEXT"),
                ("at_us", "INTEGER"),
                ("pack", "INTEGER"),
                ("offset", "INTEGER"),
                ("length", "INTEGER"),
                ("width", "INTEGER"),
                ("height", "INTEGER"),
                ("media_type", "TEXT"),
            ],
        ),
        (
            "snapshot_subjects",
            &[
                ("snapshot", "INTEGER"),
                ("x", "REAL"),
                ("y", "REAL"),
                ("w", "REAL"),
                ("h", "REAL"),
                ("width", "INTEGER"),
                ("height", "INTEGER"),
                ("pack", "INTEGER"),
                ("offset", "INTEGER"),
                ("length", "INTEGER"),
            ],
        ),
        (
            "removed_cameras",
            &[("camera", "TEXT"), ("files_pending", "INTEGER")],
        ),
        (
            "running_age_floor",
            &[("singleton", "INTEGER"), ("floor_us", "INTEGER")],
        ),
        (
            "store_identity",
            &[
                ("singleton", "INTEGER"),
                ("store_id", "TEXT"),
                ("held_pictures", "INTEGER"),
                ("verified_once", "INTEGER"),
            ],
        ),
        ("retired_cameras", &[("camera", "TEXT")]),
        (
            "incident_left_objects",
            &[
                ("incident", "INTEGER"),
                ("x", "REAL"),
                ("y", "REAL"),
                ("w", "REAL"),
                ("h", "REAL"),
                ("with_person", "INTEGER"),
            ],
        ),
        (
            "left_object_zones",
            &[
                ("camera", "TEXT"),
                ("zone", "TEXT"),
                ("config_hash", "BLOB"),
                ("updated_us", "INTEGER"),
                ("state", "BLOB"),
            ],
        ),
        (
            "search_models",
            &[
                ("id", "INTEGER"),
                ("package", "TEXT"),
                ("complete", "INTEGER"),
            ],
        ),
        (
            "search_vectors",
            &[
                ("incident", "INTEGER"),
                ("model", "INTEGER"),
                ("part", "INTEGER"),
                ("snapshot", "INTEGER"),
                ("norm", "INTEGER"),
                ("v", "BLOB"),
            ],
        ),
        (
            "looks",
            &[("id", "INTEGER"), ("uuid", "BLOB"), ("doc", "TEXT")],
        ),
        ("look_runs", &[("run", "INTEGER"), ("look", "INTEGER")]),
        (
            "found_later",
            &[
                ("incident", "INTEGER"),
                ("look", "INTEGER"),
                ("at_us", "INTEGER"),
            ],
        ),
        ("look_offers", &[("model", "TEXT")]),
        (
            "movement",
            &[
                ("camera", "TEXT"),
                ("minute_us", "INTEGER"),
                ("seconds", "BLOB"),
            ],
        ),
    ];
    assert_eq!(expected_columns.len(), expected_tables.len());
    for &(table, expected) in expected_columns {
        let mut stmt = db.prepare(&format!("PRAGMA table_info({table})")).unwrap();
        let actual: Vec<(String, String)> = stmt
            .query_map([], |r| Ok((r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let expected_vec: Vec<(String, String)> = expected
            .iter()
            .map(|&(name, ty)| (name.to_owned(), ty.to_owned()))
            .collect();
        assert_eq!(actual, expected_vec, "column mismatch on table {table}");
    }

    let schema_version: i64 = db
        .query_row(
            "SELECT schema_version FROM meta WHERE singleton = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(schema_version, 11);

    let journal_mode: String = db
        .pragma_query_value(None, "journal_mode", |r| r.get(0))
        .unwrap();
    assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
}

#[test]
fn chunk_round_trip() {
    let samples = vec![
        SampleRow {
            at_us: 1_000,
            x: 100,
            y: 200,
            w: 300,
            h: 400,
            confidence: 50_000,
            measured: true,
            still: false,
        },
        SampleRow {
            at_us: 1_100,
            x: 110,
            y: 210,
            w: 300,
            h: 400,
            confidence: 45_000,
            measured: false,
            still: false,
        },
        SampleRow {
            at_us: 6_000,
            x: 120,
            y: 220,
            w: 310,
            h: 410,
            confidence: 60_000,
            measured: true,
            still: false,
        },
    ];

    let encoded = encode_chunk(1_000, &samples).unwrap();
    assert_eq!(encoded.len(), 45);
    let third_dt = u32::from_le_bytes(encoded[30..34].try_into().unwrap());
    assert_eq!(third_dt, 5_000);

    let decoded = decode_chunk(1_000, 3, &encoded).unwrap();
    assert_eq!(decoded, samples);
}

#[test]
fn sample_from_box_fits_the_wire() {
    let rect = Rect::new(0.5, 0.5, 0.5, 0.5).unwrap();
    let sample = SampleRow::from_box(0, rect, 0.5, true, false);
    assert_eq!(
        sample,
        SampleRow {
            at_us: 0,
            x: 32768,
            y: 32768,
            w: 32767,
            h: 32767,
            confidence: 32768,
            measured: true,
            still: false,
        }
    );
}

#[test]
fn chunk_rejects_bad_length() {
    let bad = vec![0u8; 44];
    let err = decode_chunk(1_000, 3, &bad).unwrap_err();
    assert!(matches!(err, StoreError::BadChunk));
}

#[test]
fn samples_split_into_chunks() {
    let (_dir, db_path, _image_root, mut store) = temp_store();
    let run = store.live_run(sample_run("hash-a", 0)).unwrap();
    let track_uuid = Uuid::new_v4();
    let samples: Vec<SampleRow> = (0..600)
        .map(|i| make_sample(i64::from(i) * 100_000, i))
        .collect();

    store
        .apply(vec![WriteOp::Track(make_track(
            track_uuid,
            run.id,
            "front",
            0,
            samples.last().unwrap().at_us,
        ))])
        .unwrap();

    for batch in samples.chunks(7) {
        store
            .apply(vec![WriteOp::Samples {
                track: track_uuid,
                samples: batch.to_vec(),
            }])
            .unwrap();
    }

    let db = Connection::open(&db_path).unwrap();
    let chunks = read_all_chunks(&db, track_uuid);
    let counts: Vec<usize> = chunks.iter().map(|c| c.2).collect();
    assert_eq!(counts, vec![256, 256, 88]);

    let decoded_all: Vec<SampleRow> = chunks.into_iter().flat_map(|c| c.3).collect();
    assert_eq!(decoded_all, samples);

    let stored_samples: i64 = db
        .query_row(
            "SELECT samples FROM tracks WHERE uuid = ?1",
            [track_uuid.as_bytes().as_slice()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stored_samples, 600);
}

#[test]
fn equal_sample_times_are_refused() {
    let (_dir, db_path, _image_root, mut store) = temp_store();
    let run = store.live_run(sample_run("hash-a", 0)).unwrap();
    let track_uuid = Uuid::new_v4();
    store
        .apply(vec![WriteOp::Track(make_track(
            track_uuid, run.id, "front", 0, 200,
        ))])
        .unwrap();

    let same_op = store.apply(vec![WriteOp::Samples {
        track: track_uuid,
        samples: vec![make_sample(100, 0), make_sample(100, 1)],
    }]);
    assert!(matches!(same_op, Err(StoreError::BadChunk)), "{same_op:?}");
    let db = Connection::open(&db_path).unwrap();
    assert!(read_all_chunks(&db, track_uuid).is_empty());

    store
        .apply(vec![WriteOp::Samples {
            track: track_uuid,
            samples: vec![make_sample(100, 0), make_sample(200, 1)],
        }])
        .unwrap();
    let next_op = store.apply(vec![WriteOp::Samples {
        track: track_uuid,
        samples: vec![make_sample(200, 2), make_sample(300, 3)],
    }]);
    assert!(matches!(next_op, Err(StoreError::BadChunk)), "{next_op:?}");

    let stored: Vec<SampleRow> = read_all_chunks(&db, track_uuid)
        .into_iter()
        .flat_map(|c| c.3)
        .collect();
    assert_eq!(stored, vec![make_sample(100, 0), make_sample(200, 1)]);
}

#[test]
fn stationary_chunk_spans_300_s() {
    let (_dir, db_path, _image_root, mut store) = temp_store();
    let run = store.live_run(sample_run("hash-a", 0)).unwrap();
    let track_uuid = Uuid::new_v4();
    let samples: Vec<SampleRow> = (0..140)
        .map(|i| make_sample(i64::from(i) * 5_000_000, i))
        .collect();

    store
        .apply(vec![
            WriteOp::Track(make_track(
                track_uuid,
                run.id,
                "driveway",
                0,
                samples.last().unwrap().at_us,
            )),
            WriteOp::Samples {
                track: track_uuid,
                samples: samples.clone(),
            },
        ])
        .unwrap();

    let db = Connection::open(&db_path).unwrap();
    let chunks = read_all_chunks(&db, track_uuid);
    let summary: Vec<(i64, i64, usize)> = chunks.iter().map(|c| (c.0, c.1, c.2)).collect();
    assert_eq!(
        summary,
        vec![
            (0, 300_000_000, 61),
            (305_000_000, 605_000_000, 61),
            (610_000_000, 695_000_000, 18),
        ]
    );
    let decoded_all: Vec<SampleRow> = chunks.into_iter().flat_map(|c| c.3).collect();
    assert_eq!(decoded_all, samples);
}

#[test]
fn chunk_closes_at_256() {
    let (_dir, db_path, _image_root, mut store) = temp_store();
    let run = store.live_run(sample_run("hash-a", 0)).unwrap();
    let track_uuid = Uuid::new_v4();
    let samples: Vec<SampleRow> = (0..300)
        .map(|i| make_sample(i64::from(i) * 1_000, i))
        .collect();

    store
        .apply(vec![
            WriteOp::Track(make_track(
                track_uuid,
                run.id,
                "porch",
                0,
                samples.last().unwrap().at_us,
            )),
            WriteOp::Samples {
                track: track_uuid,
                samples: samples.clone(),
            },
        ])
        .unwrap();

    let db = Connection::open(&db_path).unwrap();
    let chunks = read_all_chunks(&db, track_uuid);
    let counts: Vec<usize> = chunks.iter().map(|c| c.2).collect();
    assert_eq!(counts, vec![256, 44]);
    let decoded_all: Vec<SampleRow> = chunks.into_iter().flat_map(|c| c.3).collect();
    assert_eq!(decoded_all, samples);
}

#[test]
fn open_chunk_rewritten_closed_chunk_not() {
    let (_dir, db_path, _image_root, mut store) = temp_store();
    let run = store.live_run(sample_run("hash-a", 0)).unwrap();
    let track_uuid = Uuid::new_v4();
    let first: Vec<SampleRow> = (0..5)
        .map(|i| make_sample(i64::from(i) * 100_000, i))
        .collect();
    let second: Vec<SampleRow> = (5..10)
        .map(|i| make_sample(i64::from(i) * 100_000, i))
        .collect();

    store
        .apply(vec![
            WriteOp::Track(make_track(track_uuid, run.id, "front", 0, 400_000)),
            WriteOp::Samples {
                track: track_uuid,
                samples: first.clone(),
            },
        ])
        .unwrap();

    store
        .apply(vec![WriteOp::Samples {
            track: track_uuid,
            samples: second.clone(),
        }])
        .unwrap();

    let db = Connection::open(&db_path).unwrap();
    let chunks = read_all_chunks(&db, track_uuid);
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].2, 10);
    let mut expected = first;
    expected.extend(second);
    assert_eq!(chunks[0].3, expected);

    let mut ended = make_track(track_uuid, run.id, "front", 0, 900_000);
    ended.end_us = Some(900_000);
    ended.end_reason = Some("lost".to_owned());
    store.apply(vec![WriteOp::Track(ended)]).unwrap();

    let err = store
        .apply(vec![WriteOp::Samples {
            track: track_uuid,
            samples: vec![make_sample(1_000_000, 10)],
        }])
        .unwrap_err();
    assert!(matches!(err, StoreError::UnknownTrack(u) if u == track_uuid));
}

#[test]
fn incident_links_replaced() {
    let (_dir, db_path, _image_root, mut store) = temp_store();
    let run = store.live_run(sample_run("hash-a", 0)).unwrap();
    let track_a = Uuid::new_v4();
    let track_b = Uuid::new_v4();
    let track_c = Uuid::new_v4();
    let incident_uuid = Uuid::new_v4();

    store
        .apply(vec![
            WriteOp::Track(make_track(track_a, run.id, "front", 10, 20)),
            WriteOp::Track(make_track(track_b, run.id, "front", 15, 25)),
            WriteOp::Track(make_track(track_c, run.id, "front", 20, 30)),
            WriteOp::Incident(IncidentRow {
                uuid: incident_uuid,
                run: run.id,
                camera: "front".to_owned(),
                kind: "object".to_owned(),
                start_us: 0,
                end_us: None,
                activity_start_us: 10,
                activity_end_us: 25,
                snapshot: None,
                motion_peak: None,
                motion_grid: None,
                detector_ran: None,
                camera_kind: None,
                topic: None,
                end_reason: None,
                tracks: vec![track_a, track_b],
                classes: vec![(1, 1)],
                zones: vec!["entry".to_owned()],
                region: None,
                with_person: None,
            }),
        ])
        .unwrap();

    store
        .apply(vec![WriteOp::Incident(IncidentRow {
            uuid: incident_uuid,
            run: run.id,
            camera: "front".to_owned(),
            kind: "object".to_owned(),
            start_us: 0,
            end_us: None,
            activity_start_us: 10,
            activity_end_us: 30,
            snapshot: None,
            motion_peak: None,
            motion_grid: None,
            detector_ran: None,
            camera_kind: None,
            topic: None,
            end_reason: None,
            tracks: vec![track_a, track_b, track_c],
            classes: vec![(1, 1), (2, 2)],
            zones: vec!["entry".to_owned(), "porch".to_owned()],
            region: None,
            with_person: None,
        })])
        .unwrap();

    let db = Connection::open(&db_path).unwrap();
    let linked: BTreeSet<Uuid> = db
        .prepare(
            "SELECT t.uuid
             FROM incident_tracks it
             JOIN incidents i ON i.id = it.incident
             JOIN tracks t ON t.id = it.track
             WHERE i.uuid = ?1",
        )
        .unwrap()
        .query_map([incident_uuid.as_bytes().as_slice()], |r| {
            let bytes: Vec<u8> = r.get(0)?;
            Ok(Uuid::from_slice(&bytes).unwrap())
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(linked, BTreeSet::from([track_a, track_b, track_c]));

    let classes: Vec<(u16, u16)> = db
        .prepare(
            "SELECT ic.class, ic.parent
             FROM incident_classes ic
             JOIN incidents i ON i.id = ic.incident
             WHERE i.uuid = ?1
             ORDER BY ic.class ASC",
        )
        .unwrap()
        .query_map([incident_uuid.as_bytes().as_slice()], |r| {
            Ok((r.get::<_, i64>(0)? as u16, r.get::<_, i64>(1)? as u16))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(classes, vec![(1, 1), (2, 2)]);

    let zones: Vec<String> = db
        .prepare(
            "SELECT iz.zone
             FROM incident_zones iz
             JOIN incidents i ON i.id = iz.incident
             WHERE i.uuid = ?1
             ORDER BY iz.zone ASC",
        )
        .unwrap()
        .query_map([incident_uuid.as_bytes().as_slice()], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(zones, vec!["entry".to_owned(), "porch".to_owned()]);
}

#[test]
fn updates_keep_children() {
    let (_dir, db_path, _image_root, mut store) = temp_store();
    let run = store.live_run(sample_run("hash-a", 0)).unwrap();
    let track_a = Uuid::new_v4();
    let incident_x = Uuid::new_v4();
    let snap_uuid = Uuid::new_v4();
    let samples: Vec<SampleRow> = (0..20)
        .map(|i| make_sample(i64::from(i) * 100_000, i))
        .collect();

    store
        .apply(vec![
            WriteOp::Track(make_track(track_a, run.id, "front", 0, 1_900_000)),
            WriteOp::Samples {
                track: track_a,
                samples: samples.clone(),
            },
            WriteOp::TrackZone {
                track: track_a,
                zone: "driveway".to_owned(),
                entered_us: 500_000,
            },
            WriteOp::Incident(IncidentRow {
                uuid: incident_x,
                run: run.id,
                camera: "front".to_owned(),
                kind: "object".to_owned(),
                start_us: 0,
                end_us: None,
                activity_start_us: 0,
                activity_end_us: 1_900_000,
                snapshot: Some(snap_uuid),
                motion_peak: None,
                motion_grid: None,
                detector_ran: None,
                camera_kind: None,
                topic: None,
                end_reason: None,
                tracks: vec![track_a],
                classes: vec![(1, 1)],
                zones: vec!["driveway".to_owned()],
                region: None,
                with_person: None,
            }),
        ])
        .unwrap();

    let db = Connection::open(&db_path).unwrap();
    db.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    let track_id_before: i64 = db
        .query_row(
            "SELECT id FROM tracks WHERE uuid = ?1",
            [track_a.as_bytes().as_slice()],
            |r| r.get(0),
        )
        .unwrap();
    let incident_id_before: i64 = db
        .query_row(
            "SELECT id FROM incidents WHERE uuid = ?1",
            [incident_x.as_bytes().as_slice()],
            |r| r.get(0),
        )
        .unwrap();

    db.execute(
        "INSERT INTO packs(kind, camera, path, first_us, last_us, bytes, sealed)
         VALUES ('snapshot', 'front', 'front/snap-0.pack', 0, 1000, 200, 0)",
        [],
    )
    .unwrap();
    let pack_id = db.last_insert_rowid();
    db.execute(
        "INSERT INTO snapshots(uuid, incident, camera, at_us, media_type, boxes)
         VALUES (?1, ?2, 'front', 1000, 'image/jpeg', '[]')",
        params![snap_uuid.as_bytes().as_slice(), incident_id_before],
    )
    .unwrap();
    let snap_id = db.last_insert_rowid();
    db.execute(
        "INSERT INTO snapshot_images(snapshot, width, height, pack, offset, length)
         VALUES (?1, 640, 360, ?2, 0, 100), (?1, 1280, 720, ?2, 100, 100)",
        params![snap_id, pack_id],
    )
    .unwrap();

    store
        .apply(vec![
            WriteOp::Track(make_track(track_a, run.id, "front", 0, 2_500_000)),
            WriteOp::Incident(IncidentRow {
                uuid: incident_x,
                run: run.id,
                camera: "front".to_owned(),
                kind: "object".to_owned(),
                start_us: 0,
                end_us: None,
                activity_start_us: 0,
                activity_end_us: 2_500_000,
                snapshot: Some(snap_uuid),
                motion_peak: None,
                motion_grid: None,
                detector_ran: None,
                camera_kind: None,
                topic: None,
                end_reason: None,
                tracks: vec![track_a],
                classes: vec![(1, 1)],
                zones: vec!["driveway".to_owned()],
                region: None,
                with_person: None,
            }),
        ])
        .unwrap();

    let track_id_after: i64 = db
        .query_row(
            "SELECT id FROM tracks WHERE uuid = ?1",
            [track_a.as_bytes().as_slice()],
            |r| r.get(0),
        )
        .unwrap();
    let incident_id_after: i64 = db
        .query_row(
            "SELECT id FROM incidents WHERE uuid = ?1",
            [incident_x.as_bytes().as_slice()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(track_id_after, track_id_before);
    assert_eq!(incident_id_after, incident_id_before);

    let chunks = read_all_chunks(&db, track_a);
    let decoded_samples: Vec<SampleRow> = chunks.into_iter().flat_map(|c| c.3).collect();
    assert_eq!(decoded_samples, samples);

    let zone_count: i64 = db
        .query_row(
            "SELECT count(*) FROM track_zones WHERE track = ?1 AND zone = 'driveway'",
            [track_id_after],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(zone_count, 1);

    let link_count: i64 = db
        .query_row(
            "SELECT count(*) FROM incident_tracks WHERE incident = ?1 AND track = ?2",
            params![incident_id_after, track_id_after],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(link_count, 1);

    let snap_count: i64 = db
        .query_row(
            "SELECT count(*) FROM snapshots WHERE id = ?1 AND incident = ?2",
            params![snap_id, incident_id_after],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(snap_count, 1);

    let image_count: i64 = db
        .query_row(
            "SELECT count(*) FROM snapshot_images WHERE snapshot = ?1",
            [snap_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(image_count, 2);
}

#[test]
fn apply_is_atomic() {
    let (_dir, db_path, _image_root, mut store) = temp_store();
    let run = store.live_run(sample_run("hash-a", 0)).unwrap();
    let good_track = Uuid::new_v4();
    let bad_track = Uuid::new_v4();

    let err = store
        .apply(vec![
            WriteOp::Track(make_track(good_track, run.id, "front", 0, 100)),
            WriteOp::Samples {
                track: good_track,
                samples: vec![make_sample(0, 0)],
            },
            WriteOp::Track(make_track(bad_track, RunId(999_999), "front", 0, 100)),
        ])
        .unwrap_err();
    assert!(matches!(err, StoreError::Sql(_)));

    let db = Connection::open(&db_path).unwrap();
    let track_count: i64 = db
        .query_row("SELECT count(*) FROM tracks", [], |r| r.get(0))
        .unwrap();
    let chunk_count: i64 = db
        .query_row("SELECT count(*) FROM sample_chunks", [], |r| r.get(0))
        .unwrap();
    assert_eq!(track_count, 0);
    assert_eq!(chunk_count, 0);
}

#[test]
fn batcher_due_by_age_and_count() {
    let mut batcher = WriteBatcher::new(Duration::from_millis(500), 2_000);
    let t0 = Instant::now();
    let op = WriteOp::CameraSettings {
        camera: "front".to_owned(),
        run: RunId(1),
        from_us: 0,
        settings: "{}".to_owned(),
    };

    assert!(!batcher.due(t0));
    for i in 0..1_999u64 {
        let now = t0 + Duration::from_micros(i * 50);
        batcher.push(op.clone(), now);
    }
    let t_100ms = t0 + Duration::from_millis(100);
    assert_eq!(batcher.len(), 1_999);
    assert!(!batcher.due(t_100ms));

    batcher.push(op.clone(), t_100ms);
    assert_eq!(batcher.len(), 2_000);
    assert!(batcher.due(t_100ms));

    let taken = batcher.take();
    assert_eq!(taken.len(), 2_000);
    assert_eq!(batcher.len(), 0);
    assert!(!batcher.due(t_100ms + Duration::from_secs(1)));

    let t1 = t_100ms + Duration::from_secs(2);
    batcher.push(op, t1);
    assert_eq!(batcher.len(), 1);
    assert!(!batcher.due(t1 + Duration::from_millis(499)));
    assert!(batcher.due(t1 + Duration::from_millis(500)));
}

#[test]
fn recover_closes_everything() {
    let (_dir, db_path, _image_root, mut store) = temp_store();
    let run = store.live_run(sample_run("hash-a", 0)).unwrap();
    let track1 = Uuid::new_v4();
    let track2 = Uuid::new_v4();
    let incident = Uuid::new_v4();

    store
        .apply(vec![
            WriteOp::Track(make_track(track1, run.id, "front", 1_000_000, 10_000_000)),
            WriteOp::Track(make_track(track2, run.id, "front", 2_000_000, 20_000_000)),
            WriteOp::Incident(IncidentRow {
                uuid: incident,
                run: run.id,
                camera: "front".to_owned(),
                kind: "object".to_owned(),
                start_us: 0,
                end_us: None,
                activity_start_us: 1_000_000,
                activity_end_us: 30_000_000,
                snapshot: None,
                motion_peak: None,
                motion_grid: None,
                detector_ran: None,
                camera_kind: None,
                topic: None,
                end_reason: None,
                tracks: vec![track1, track2],
                classes: vec![(1, 1)],
                zones: vec!["entry".to_owned()],
                region: None,
                with_person: None,
            }),
        ])
        .unwrap();

    let recovered = store.recover(&|_camera| 10_000_000).unwrap();
    assert_eq!(recovered.tracks.len(), 2);
    assert_eq!(recovered.tracks[0].uuid, track1);
    assert_eq!(recovered.tracks[0].end_us, Some(10_000_000));
    assert_eq!(
        recovered.tracks[0].end_reason.as_deref(),
        Some("server_restart")
    );
    assert_eq!(recovered.tracks[1].uuid, track2);
    assert_eq!(recovered.tracks[1].end_us, Some(20_000_000));
    assert_eq!(
        recovered.tracks[1].end_reason.as_deref(),
        Some("server_restart")
    );

    assert_eq!(recovered.incidents.len(), 1);
    assert_eq!(recovered.incidents[0].uuid, incident);
    assert_eq!(recovered.incidents[0].end_us, Some(40_000_000));
    assert_eq!(
        recovered.incidents[0].end_reason.as_deref(),
        Some("server_restart")
    );
    assert_eq!(recovered.incidents[0].tracks, vec![track1, track2]);
    assert_eq!(recovered.incidents[0].classes, vec![(1, 1)]);
    assert_eq!(recovered.incidents[0].zones, vec!["entry".to_owned()]);

    let db = Connection::open(&db_path).unwrap();
    let open_tracks: i64 = db
        .query_row(
            "SELECT count(*) FROM tracks WHERE end_us IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let open_incidents: i64 = db
        .query_row(
            "SELECT count(*) FROM incidents WHERE end_us IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(open_tracks, 0);
    assert_eq!(open_incidents, 0);
}

#[test]
fn live_run_kept_or_replaced() {
    let (_dir, db_path, _image_root, mut store) = temp_store();
    let r1 = store.live_run(sample_run("hash-1", 1_000)).unwrap();
    let r2 = store.live_run(sample_run("hash-1", 2_000)).unwrap();
    assert_eq!(r1.id, r2.id);
    assert_eq!(r1.uuid, r2.uuid);

    let r3 = store.live_run(sample_run("hash-2", 5_000)).unwrap();
    assert_ne!(r3.id, r1.id);
    assert_eq!(r3.ended_us, None);

    let db = Connection::open(&db_path).unwrap();
    let old_ended: Option<i64> = db
        .query_row("SELECT ended_us FROM runs WHERE id = ?1", [r1.id.0], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(old_ended, Some(5_000));
}

#[test]
fn too_new_schema_refused() {
    let (_dir, db_path, image_root, store) = temp_store();
    drop(store);

    let db = Connection::open(&db_path).unwrap();
    db.execute(
        "UPDATE meta SET schema_version = 12 WHERE singleton = 1",
        [],
    )
    .unwrap();
    drop(db);

    let err = match AnalysisStore::open(&db_path, &image_root) {
        Ok(_) => panic!("expected TooNew(12)"),
        Err(e) => e,
    };
    assert!(matches!(err, StoreError::TooNew(12)));
}

#[test]
fn ended_track_cannot_reopen() {
    let (_dir, db_path, _image_root, mut store) = temp_store();
    let run = store.live_run(sample_run("hash-a", 0)).unwrap();
    let track_uuid = Uuid::new_v4();
    let samples: Vec<SampleRow> = (0..5)
        .map(|i| make_sample(i64::from(i) * 100_000, i))
        .collect();

    store
        .apply(vec![
            WriteOp::Track(make_track(track_uuid, run.id, "front", 0, 400_000)),
            WriteOp::Samples {
                track: track_uuid,
                samples,
            },
        ])
        .unwrap();

    let mut ended = make_track(track_uuid, run.id, "front", 0, 400_000);
    ended.end_us = Some(400_000);
    ended.end_reason = Some("lost".to_owned());
    store.apply(vec![WriteOp::Track(ended.clone())]).unwrap();

    // Updating an already-ended track with end_us still set is an ordinary update.
    ended.end_reason = Some("left_frame".to_owned());
    store.apply(vec![WriteOp::Track(ended)]).unwrap();

    // Attempting to reopen with end_us = None fails with UnknownTrack.
    let err = store
        .apply(vec![WriteOp::Track(make_track(
            track_uuid, run.id, "front", 0, 500_000,
        ))])
        .unwrap_err();
    assert!(matches!(err, StoreError::UnknownTrack(u) if u == track_uuid));

    let db = Connection::open(&db_path).unwrap();
    let (stored_end, stored_reason): (Option<i64>, Option<String>) = db
        .query_row(
            "SELECT end_us, end_reason FROM tracks WHERE uuid = ?1",
            [track_uuid.as_bytes().as_slice()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(stored_end, Some(400_000));
    assert_eq!(stored_reason.as_deref(), Some("left_frame"));
}

#[test]
fn restart_does_not_reopen_a_closed_chunk() {
    let (_dir, db_path, image_root, mut store) = temp_store();
    let run = store.live_run(sample_run("hash-a", 0)).unwrap();
    let track_uuid = Uuid::new_v4();
    let samples: Vec<SampleRow> = (0..5)
        .map(|i| make_sample(i64::from(i) * 100_000, i))
        .collect();

    let mut ended = make_track(track_uuid, run.id, "front", 0, 400_000);
    ended.end_us = Some(400_000);
    ended.end_reason = Some("lost".to_owned());

    store
        .apply(vec![
            WriteOp::Track(make_track(track_uuid, run.id, "front", 0, 400_000)),
            WriteOp::Samples {
                track: track_uuid,
                samples,
            },
            WriteOp::Track(ended),
        ])
        .unwrap();

    let db = Connection::open(&db_path).unwrap();
    let before: (i64, Vec<u8>) = db
        .query_row(
            "SELECT sc.count, sc.data
             FROM sample_chunks sc
             JOIN tracks t ON t.id = sc.track
             WHERE t.uuid = ?1",
            [track_uuid.as_bytes().as_slice()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    drop(store);

    let mut reopened = AnalysisStore::open(&db_path, &image_root).unwrap();
    let after: (i64, Vec<u8>) = db
        .query_row(
            "SELECT sc.count, sc.data
             FROM sample_chunks sc
             JOIN tracks t ON t.id = sc.track
             WHERE t.uuid = ?1",
            [track_uuid.as_bytes().as_slice()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(after, before);

    let err = reopened
        .apply(vec![WriteOp::Samples {
            track: track_uuid,
            samples: vec![make_sample(500_000, 5)],
        }])
        .unwrap_err();
    assert!(matches!(err, StoreError::UnknownTrack(u) if u == track_uuid));
}

#[test]
fn sample_count_is_the_stores() {
    let (_dir, db_path, image_root, mut store) = temp_store();
    let run = store.live_run(sample_run("hash-a", 0)).unwrap();
    let track_uuid = Uuid::new_v4();
    let first_ten: Vec<SampleRow> = (0..10)
        .map(|i| make_sample(i64::from(i) * 100_000, i))
        .collect();
    let next_five: Vec<SampleRow> = (10..15)
        .map(|i| make_sample(i64::from(i) * 100_000, i))
        .collect();

    let mut row = make_track(track_uuid, run.id, "front", 0, 900_000);
    row.samples = 3;
    store
        .apply(vec![
            WriteOp::Track(row),
            WriteOp::Samples {
                track: track_uuid,
                samples: first_ten,
            },
        ])
        .unwrap();

    let db = Connection::open(&db_path).unwrap();
    let stored = |db: &Connection| -> i64 {
        db.query_row(
            "SELECT samples FROM tracks WHERE uuid = ?1",
            [track_uuid.as_bytes().as_slice()],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(stored(&db), 10);

    let mut update = make_track(track_uuid, run.id, "front", 0, 1_400_000);
    update.samples = 99;
    store.apply(vec![WriteOp::Track(update)]).unwrap();
    assert_eq!(stored(&db), 10);

    store
        .apply(vec![WriteOp::Samples {
            track: track_uuid,
            samples: next_five,
        }])
        .unwrap();
    assert_eq!(stored(&db), 15);

    drop(store);
    let mut reopened = AnalysisStore::open(&db_path, &image_root).unwrap();
    let chunk_sum: i64 = db
        .query_row(
            "SELECT sum(sc.count) FROM sample_chunks sc
             JOIN tracks t ON t.id = sc.track
             WHERE t.uuid = ?1",
            [track_uuid.as_bytes().as_slice()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stored(&db), chunk_sum);
    assert_eq!(chunk_sum, 15);

    let recovered = reopened.recover(&|_| 0).unwrap();
    assert_eq!(recovered.tracks.len(), 1);
    assert_eq!(recovered.tracks[0].samples, 15);
}

#[test]
fn schema_version_below_one_is_refused() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("analysis.sqlite");
    let image_root = dir.path().join("analysis");

    let db = Connection::open(&db_path).unwrap();
    db.execute_batch(
        "CREATE TABLE meta(singleton INTEGER PRIMARY KEY CHECK(singleton=1), schema_version INTEGER NOT NULL);
         INSERT INTO meta(singleton, schema_version) VALUES (1, 0);",
    )
    .unwrap();
    drop(db);

    let before = std::fs::read(&db_path).unwrap();
    let err = match AnalysisStore::open(&db_path, &image_root) {
        Ok(_) => panic!("expected InvalidData error"),
        Err(e) => e,
    };
    assert!(
        matches!(err, StoreError::Io(ref io) if io.kind() == std::io::ErrorKind::InvalidData),
        "unexpected error: {err:?}"
    );
    let after = std::fs::read(&db_path).unwrap();
    assert_eq!(after, before);
}

#[test]
fn corrupt_last_chunk_does_not_stop_open() {
    let (_dir, db_path, image_root, mut store) = temp_store();
    let run = store.live_run(sample_run("hash-a", 0)).unwrap();
    let track_uuid = Uuid::new_v4();
    let samples: Vec<SampleRow> = (0..5)
        .map(|i| make_sample(i64::from(i) * 100_000, i))
        .collect();

    store
        .apply(vec![
            WriteOp::Track(make_track(track_uuid, run.id, "front", 0, 400_000)),
            WriteOp::Samples {
                track: track_uuid,
                samples,
            },
        ])
        .unwrap();
    drop(store);

    let db = Connection::open(&db_path).unwrap();
    let (track_id, start_us, mut bad_data): (i64, i64, Vec<u8>) = db
        .query_row(
            "SELECT sc.track, sc.start_us, sc.data
             FROM sample_chunks sc
             JOIN tracks t ON t.id = sc.track
             WHERE t.uuid = ?1",
            [track_uuid.as_bytes().as_slice()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    bad_data[14] |= 0x04;
    db.execute(
        "UPDATE sample_chunks SET data = ?1 WHERE track = ?2 AND start_us = ?3",
        params![bad_data, track_id, start_us],
    )
    .unwrap();

    let mut reopened = AnalysisStore::open(&db_path, &image_root).unwrap();

    // The corrupt chunk row is left as it was.
    let stored_corrupt: (i64, Vec<u8>) = db
        .query_row(
            "SELECT count, data FROM sample_chunks WHERE track = ?1 AND start_us = ?2",
            params![track_id, start_us],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(stored_corrupt.0, 5);
    assert_eq!(stored_corrupt.1, bad_data);

    // A later Samples op starts a new chunk without touching the corrupt one.
    let next_sample = make_sample(500_000, 5);
    reopened
        .apply(vec![WriteOp::Samples {
            track: track_uuid,
            samples: vec![next_sample],
        }])
        .unwrap();

    let chunk_rows: Vec<(i64, i64, i64, Vec<u8>)> = db
        .prepare(
            "SELECT start_us, end_us, count, data
             FROM sample_chunks
             WHERE track = ?1
             ORDER BY start_us ASC",
        )
        .unwrap()
        .query_map([track_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(chunk_rows.len(), 2);
    assert_eq!(chunk_rows[0], (0, 400_000, 5, bad_data));
    assert_eq!(chunk_rows[1].0, 500_000);
    assert_eq!(chunk_rows[1].1, 500_000);
    assert_eq!(chunk_rows[1].2, 1);
    assert_eq!(
        decode_chunk(500_000, 1, &chunk_rows[1].3).unwrap(),
        vec![next_sample]
    );

    let recovered = reopened.recover(&|_| 0).unwrap();
    assert_eq!(recovered.tracks.len(), 1);
    assert_eq!(recovered.tracks[0].uuid, track_uuid);
    assert_eq!(recovered.tracks[0].end_us, Some(400_000));
    assert_eq!(
        recovered.tracks[0].end_reason.as_deref(),
        Some("server_restart")
    );
}

#[test]
fn recover_twice_returns_nothing() {
    let (_dir, _db_path, _image_root, mut store) = temp_store();
    let run = store.live_run(sample_run("hash-a", 0)).unwrap();
    let track_uuid = Uuid::new_v4();
    let incident_uuid = Uuid::new_v4();

    store
        .apply(vec![
            WriteOp::Track(make_track(track_uuid, run.id, "front", 0, 10_000_000)),
            WriteOp::Incident(IncidentRow {
                uuid: incident_uuid,
                run: run.id,
                camera: "front".to_owned(),
                kind: "object".to_owned(),
                start_us: 0,
                end_us: None,
                activity_start_us: 0,
                activity_end_us: 10_000_000,
                snapshot: None,
                motion_peak: None,
                motion_grid: None,
                detector_ran: None,
                camera_kind: None,
                topic: None,
                end_reason: None,
                tracks: vec![track_uuid],
                classes: vec![(1, 1)],
                zones: vec![],
                region: None,
                with_person: None,
            }),
        ])
        .unwrap();

    let first = store.recover(&|_| 5_000_000).unwrap();
    assert_eq!(first.tracks.len(), 1);
    assert_eq!(first.incidents.len(), 1);

    let second = store.recover(&|_| 5_000_000).unwrap();
    assert_eq!(second, Recovered::default());
}

#[test]
fn too_new_database_is_left_unmodified() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("analysis.sqlite");
    let image_root = dir.path().join("analysis");

    let db = Connection::open(&db_path).unwrap();
    db.execute_batch(
        "CREATE TABLE meta(singleton INTEGER PRIMARY KEY CHECK(singleton=1), schema_version INTEGER NOT NULL);
         INSERT INTO meta(singleton, schema_version) VALUES (1, 12);",
    )
    .unwrap();
    let mode_before: String = db
        .pragma_query_value(None, "journal_mode", |r| r.get(0))
        .unwrap();
    assert_eq!(mode_before.to_ascii_lowercase(), "delete");
    drop(db);

    let before = std::fs::read(&db_path).unwrap();
    let err = match AnalysisStore::open(&db_path, &image_root) {
        Ok(_) => panic!("expected TooNew(12)"),
        Err(e) => e,
    };
    assert!(matches!(err, StoreError::TooNew(12)));

    let after = std::fs::read(&db_path).unwrap();
    assert_eq!(after, before);

    let ro =
        Connection::open_with_flags(&db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mode_after: String = ro
        .pragma_query_value(None, "journal_mode", |r| r.get(0))
        .unwrap();
    assert_eq!(mode_after.to_ascii_lowercase(), "delete");
}

#[test]
fn huge_count_is_bad_chunk() {
    assert!(matches!(
        decode_chunk(0, usize::MAX, &[]),
        Err(StoreError::BadChunk)
    ));
    let overflow_count = (usize::MAX / 15) + 1;
    assert_eq!(overflow_count.checked_mul(15), None);
    assert!(matches!(
        decode_chunk(0, overflow_count, &[]),
        Err(StoreError::BadChunk)
    ));
}

#[test]
fn a_schema_1_database_gains_snapshot_subjects_and_keeps_its_rows() {
    let (_dir, db_path, image_root, mut store) = temp_store();
    let run = store.live_run(sample_run("hash-a", 0)).unwrap();
    drop(store);
    // Back to schema 1: no snapshot_subjects.
    let db = Connection::open(&db_path).unwrap();
    db.execute_batch(
        "DROP TABLE snapshot_subjects;
         UPDATE meta SET schema_version = 1 WHERE singleton = 1;",
    )
    .unwrap();
    drop(db);

    let store = AnalysisStore::open(&db_path, &image_root).unwrap();
    let db = Connection::open(&db_path).unwrap();
    let version: i64 = db
        .query_row(
            "SELECT schema_version FROM meta WHERE singleton = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(version, 11);
    let tables: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name IN ('snapshot_subjects', 'snapshot_subjects_by_pack')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(tables, 2);
    let runs: i64 = db
        .query_row("SELECT count(*) FROM runs WHERE id = ?1", [run.id.0], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(runs, 1);
    drop(store);
    // Opening again changes nothing.
    AnalysisStore::open(&db_path, &image_root).unwrap();
}

#[test]
fn open_current_refuses_an_older_schema_without_writing_and_opens_a_current_one() {
    let (_dir, db_path, image_root, store) = temp_store();
    drop(store);
    let db = Connection::open(&db_path).unwrap();
    db.execute_batch(
        "DROP TABLE snapshot_subjects;
         UPDATE meta SET schema_version = 1 WHERE singleton = 1;",
    )
    .unwrap();
    drop(db);
    let before = std::fs::read(&db_path).unwrap();
    match AnalysisStore::open_current(&db_path, &image_root) {
        Err(StoreError::TooOld(1)) => {}
        Err(e) => panic!("unexpected error: {e}"),
        Ok(_) => panic!("an older schema was opened without its upgrade"),
    }
    assert_eq!(std::fs::read(&db_path).unwrap(), before);
    let version: i64 = Connection::open(&db_path)
        .unwrap()
        .query_row("SELECT schema_version FROM meta", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 1);

    drop(AnalysisStore::open(&db_path, &image_root).unwrap());
    AnalysisStore::open_current(&db_path, &image_root).unwrap();
}

/// A reader that opens while the version 3 step is under way (here a connection holding
/// the write lock with the step run and not committed, as an upgrading open does) sees the committed schema 2
/// throughout. `open_current` refuses the store as older, and a read-only connection reads the old tables. Once the
/// step commits, both find version 3.
#[test]
fn a_reader_opening_during_the_upgrade_sees_the_committed_schema() {
    let (_dir, db_path, image_root, store) = temp_store();
    drop(store);
    let db = Connection::open(&db_path).unwrap();
    db.execute_batch(
        "DROP TABLE removed_cameras;
         DROP TABLE running_age_floor;
         DROP TABLE store_identity;
         DROP INDEX camera_settings_by_run;
         UPDATE meta SET schema_version = 2;",
    )
    .unwrap();
    db.execute_batch("BEGIN IMMEDIATE;").unwrap();
    db.execute_batch(include_str!("../src/schema-3.sql"))
        .unwrap();
    db.execute_batch("UPDATE meta SET schema_version = 3;")
        .unwrap();

    match AnalysisStore::open_current(&db_path, &image_root) {
        Err(StoreError::TooOld(2)) => {}
        Err(e) => panic!("unexpected error: {e}"),
        Ok(_) => panic!("a store under upgrade was opened at its old version"),
    }
    let ro =
        Connection::open_with_flags(&db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let seen = |conn: &Connection| -> (i64, i64) {
        let version = conn
            .query_row("SELECT schema_version FROM meta", [], |r| r.get(0))
            .unwrap();
        let tables = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name IN ('removed_cameras', 'running_age_floor', 'store_identity')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        (version, tables)
    };
    assert_eq!(seen(&ro), (2, 0));
    let runs: i64 = ro
        .query_row("SELECT count(*) FROM runs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(runs, 0);

    db.execute_batch("COMMIT;").unwrap();
    assert_eq!(seen(&ro), (3, 3));
    // Version 4 is one more step, which an upgrading open runs.
    drop(AnalysisStore::open(&db_path, &image_root).unwrap());
    AnalysisStore::open_current(&db_path, &image_root).unwrap();
}

/// Another opener holds an uncommitted initialization of a new database at
/// schema 2 when `open_current` starts, and commits it while `open_current` waits for the write lock. `open_current`
/// reads the version again inside its transaction and refuses the store as older, leaving it at version 2.
#[test]
fn open_current_refuses_a_store_another_opener_initialized_at_an_older_version_meanwhile() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("analysis.sqlite");
    let image_root = dir.path().join("analysis");
    // An empty database in WAL mode, as an opener leaves it between setting its pragmas and making the schema.
    let init = Connection::open(&db_path).unwrap();
    let mode: String = init
        .query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    init.execute_batch("BEGIN IMMEDIATE;").unwrap();
    init.execute_batch(include_str!("../src/schema.sql"))
        .unwrap();
    init.execute_batch(include_str!("../src/schema-2.sql"))
        .unwrap();
    init.execute_batch("INSERT INTO meta(singleton, schema_version) VALUES (1, 2);")
        .unwrap();
    std::thread::scope(|scope| {
        let opening =
            scope.spawn(|| AnalysisStore::open_current(&db_path, &image_root).map(|_| ()));
        // `open_current` finds no committed schema, then waits for the write lock.
        std::thread::sleep(Duration::from_millis(300));
        init.execute_batch("COMMIT;").unwrap();
        match opening.join().unwrap() {
            Err(StoreError::TooOld(2)) => {}
            other => panic!("expected TooOld(2), got {other:?}"),
        }
    });
    let version: i64 = init
        .query_row("SELECT schema_version FROM meta", [], |r| r.get(0))
        .unwrap();
    let identity: i64 = init
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name = 'store_identity'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!((version, identity), (2, 0));
}

/// `open_current` refuses a schema 2 store whose last changes are still in its write-ahead log,
/// with no connection open, and leaves both files byte for byte as they were: it reads the version through a
/// read-only connection, which never checkpoints the log into the database or removes it.
#[test]
fn open_current_refuses_an_older_store_and_leaves_its_uncheckpointed_log_alone() {
    let dir = TempDir::new().unwrap();
    let live = dir.path().join("live.sqlite");
    let image_root = dir.path().join("analysis");
    drop(AnalysisStore::open(&live, &image_root).unwrap());
    let writer = Connection::open(&live).unwrap();
    writer
        .execute_batch(
            "PRAGMA wal_autocheckpoint = 0;
             UPDATE meta SET schema_version = 2 WHERE singleton = 1;",
        )
        .unwrap();
    // A copy of the files while the writer still holds them: the version change is only in the log.
    let copy = dir.path().join("copy");
    std::fs::create_dir(&copy).unwrap();
    let db_path = copy.join("analysis.sqlite");
    for suffix in ["", "-wal", "-shm"] {
        std::fs::copy(
            format!("{}{suffix}", live.display()),
            format!("{}{suffix}", db_path.display()),
        )
        .unwrap();
    }
    drop(writer);
    let wal = copy.join("analysis.sqlite-wal");
    let before = (
        std::fs::read(&db_path).unwrap(),
        std::fs::read(&wal).unwrap(),
    );
    assert!(!before.1.is_empty());

    match AnalysisStore::open_current(&db_path, &image_root) {
        Err(StoreError::TooOld(2)) => {}
        Err(e) => panic!("expected TooOld(2), got {e}"),
        Ok(_) => panic!("expected TooOld(2), the store opened"),
    }
    let after = (
        std::fs::read(&db_path).unwrap(),
        std::fs::read(&wal).expect("the write-ahead log was removed"),
    );
    assert!(after.0 == before.0, "the database file changed");
    assert!(after.1 == before.1, "the write-ahead log changed");
}

fn incident_row(uuid: Uuid, run: RunId, kind: &str, detector_ran: Option<bool>) -> IncidentRow {
    IncidentRow {
        uuid,
        run,
        camera: "front".to_owned(),
        kind: kind.to_owned(),
        start_us: 0,
        end_us: Some(40),
        activity_start_us: 10,
        activity_end_us: 30,
        snapshot: None,
        motion_peak: (kind == "motion").then_some(0.4),
        motion_grid: (kind == "motion").then(|| vec![0; 30]),
        detector_ran,
        camera_kind: None,
        topic: None,
        end_reason: Some("ended".to_owned()),
        tracks: Vec::new(),
        classes: Vec::new(),
        zones: Vec::new(),
        region: None,
        with_person: None,
    }
}

/// A schema 4 database gains `incidents.detector_ran`, null on every row it had, and keeps every row; new rows
/// store the marker and read it back; opening again changes nothing.
#[test]
fn a_schema_4_database_gains_detector_ran_and_keeps_every_incident() {
    let (_dir, db_path, image_root, mut store) = temp_store();
    let run = store.live_run(sample_run("hash-a", 0)).unwrap();
    let (object, motion) = (Uuid::new_v4(), Uuid::new_v4());
    store
        .apply(vec![
            WriteOp::Incident(incident_row(object, run.id, "object", None)),
            WriteOp::Incident(incident_row(motion, run.id, "motion", None)),
        ])
        .unwrap();
    drop(store);
    // Back to schema 4: no detector_ran, camera_kind, or topic.
    let db = Connection::open(&db_path).unwrap();
    db.execute_batch(
        "ALTER TABLE incidents DROP COLUMN detector_ran;
         ALTER TABLE incidents DROP COLUMN camera_kind;
         ALTER TABLE incidents DROP COLUMN topic;
         UPDATE meta SET schema_version = 4 WHERE singleton = 1;",
    )
    .unwrap();
    drop(db);

    let mut store = AnalysisStore::open(&db_path, &image_root).unwrap();
    let db = Connection::open(&db_path).unwrap();
    let version: i64 = db
        .query_row("SELECT schema_version FROM meta", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 11);
    let (rows, nulls): (i64, i64) = db
        .query_row(
            "SELECT count(*), count(*) FILTER (WHERE detector_ran IS NULL) FROM incidents",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((rows, nulls), (2, 2));
    let reader = store.reader().unwrap();
    for id in [object, motion] {
        let row = reader.incident(id).unwrap().unwrap().row;
        assert_eq!(row.detector_ran, None, "{id}");
    }

    // A motion incident published while the detector was down, and the object one rewritten.
    let down = Uuid::new_v4();
    store
        .apply(vec![
            WriteOp::Incident(incident_row(down, run.id, "motion", Some(false))),
            WriteOp::Incident(incident_row(object, run.id, "object", Some(true))),
        ])
        .unwrap();
    assert_eq!(
        reader.incident(down).unwrap().unwrap().row.detector_ran,
        Some(false)
    );
    assert_eq!(
        reader.incident(object).unwrap().unwrap().row.detector_ran,
        Some(true)
    );
    assert!(
        db.execute("UPDATE incidents SET detector_ran = 2", [])
            .is_err(),
        "only 0, 1 or null"
    );
    drop((reader, store));
    drop(AnalysisStore::open(&db_path, &image_root).unwrap());
    let rows: i64 = db
        .query_row("SELECT count(*) FROM incidents", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 3);
}

/// Parked replay: schema 6 gives a stored sample's flags byte bit 1, the track was still. A schema 5 database is
/// brought to 6 with no rewrite: its samples read back as they were, the bit clear; new samples keep it. A server
/// that knows only schema 5 refuses the store (`too_new_schema_refused`), and its decoder refuses bit 1.
#[test]
fn a_schema_5_database_becomes_6_and_its_samples_read_back_not_still() {
    let (_dir, db_path, image_root, mut store) = temp_store();
    let run = store.live_run(sample_run("hash-a", 0)).unwrap();
    let old = Uuid::new_v4();
    let samples: Vec<SampleRow> = (0..4).map(|i| make_sample(100 * i64::from(i), i)).collect();
    store
        .apply(vec![
            WriteOp::Track(make_track(old, run.id, "front", 0, 300)),
            WriteOp::Samples {
                track: old,
                samples: samples.clone(),
            },
        ])
        .unwrap();
    drop(store);
    let db = Connection::open(&db_path).unwrap();
    let before: Vec<Vec<u8>> = db
        .prepare("SELECT data FROM sample_chunks ORDER BY start_us")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    db.execute_batch(
        "ALTER TABLE incidents DROP COLUMN camera_kind;
         ALTER TABLE incidents DROP COLUMN topic;
         UPDATE meta SET schema_version = 5 WHERE singleton = 1;",
    )
    .unwrap();
    drop(db);

    let mut store = AnalysisStore::open(&db_path, &image_root).unwrap();
    let db = Connection::open(&db_path).unwrap();
    let version: i64 = db
        .query_row("SELECT schema_version FROM meta", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 11);
    let after: Vec<Vec<u8>> = db
        .prepare("SELECT data FROM sample_chunks ORDER BY start_us")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(after, before, "no row is rewritten");
    let read: Vec<SampleRow> = read_all_chunks(&db, old)
        .into_iter()
        .flat_map(|(_, _, _, s)| s)
        .collect();
    assert_eq!(read, samples);
    assert!(read.iter().all(|s| !s.still));

    let new = Uuid::new_v4();
    let still = [
        make_sample(1_000, 0),
        SampleRow {
            still: true,
            ..make_sample(2_000, 1)
        },
    ];
    store
        .apply(vec![
            WriteOp::Track(make_track(new, run.id, "front", 1_000, 2_000)),
            WriteOp::Samples {
                track: new,
                samples: still.to_vec(),
            },
        ])
        .unwrap();
    let read: Vec<SampleRow> = read_all_chunks(&db, new)
        .into_iter()
        .flat_map(|(_, _, _, s)| s)
        .collect();
    assert_eq!(read, still);
}

#[test]
fn left_object_and_object_removed_incidents_round_trip_and_kinds_filter() {
    let (_dir, db_path, image_root, mut store) = temp_store();
    let run = store.live_run(sample_run("hash-lo", 0)).unwrap();

    let obj_id = Uuid::new_v4();
    let left_id = Uuid::new_v4();
    let removed_id = Uuid::new_v4();
    let region = sw_geom::Rect::new(0.25, 0.30, 0.10, 0.12).unwrap();

    store
        .apply(vec![
            WriteOp::Incident(incident_row(obj_id, run.id, "object", Some(true))),
            WriteOp::Incident(IncidentRow {
                uuid: left_id,
                run: run.id,
                camera: "front".to_owned(),
                kind: "left_object".to_owned(),
                start_us: 100,
                end_us: Some(400),
                activity_start_us: 100,
                activity_end_us: 400,
                snapshot: None,
                motion_peak: None,
                motion_grid: None,
                detector_ran: None,
                camera_kind: None,
                topic: None,
                end_reason: Some("ended".to_owned()),
                tracks: Vec::new(),
                classes: Vec::new(),
                zones: vec!["porch".to_owned()],
                region: Some(region),
                with_person: Some(true),
            }),
            WriteOp::Incident(IncidentRow {
                uuid: removed_id,
                run: run.id,
                camera: "front".to_owned(),
                kind: "object_removed".to_owned(),
                start_us: 500,
                end_us: Some(800),
                activity_start_us: 500,
                activity_end_us: 800,
                snapshot: None,
                motion_peak: None,
                motion_grid: None,
                detector_ran: None,
                camera_kind: None,
                topic: None,
                end_reason: Some("ended".to_owned()),
                tracks: Vec::new(),
                classes: Vec::new(),
                zones: vec!["porch".to_owned()],
                region: Some(region),
                with_person: Some(false),
            }),
        ])
        .unwrap();

    let reader = store.reader().unwrap();

    // Default kinds (empty) returns only object and motion, not left_object or object_removed.
    let (default_items, _) = reader
        .incidents(&sw_analysis_store::IncidentQuery::default())
        .unwrap();
    assert_eq!(default_items.len(), 1);
    assert_eq!(default_items[0].row.uuid, obj_id);

    // Explicit kinds filter returns left_object and object_removed with region and with_person.
    let (lo_items, _) = reader
        .incidents(&sw_analysis_store::IncidentQuery {
            kinds: vec!["left_object".to_owned(), "object_removed".to_owned()],
            ascending: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(lo_items.len(), 2);
    assert_eq!(lo_items[0].row.uuid, left_id);
    assert_eq!(lo_items[0].row.region, Some(region));
    assert_eq!(lo_items[0].row.with_person, Some(true));
    assert_eq!(lo_items[1].row.uuid, removed_id);
    assert_eq!(lo_items[1].row.region, Some(region));
    assert_eq!(lo_items[1].row.with_person, Some(false));

    // Direct lookup by id returns region and with_person too.
    let one = reader.incident(left_id).unwrap().unwrap();
    assert_eq!(one.row.region, Some(region));
    assert_eq!(one.row.with_person, Some(true));

    // Schema 6 database upgrades cleanly through schema 7 to schema 8 without rewriting existing rows.
    drop((reader, store));
    let db = Connection::open(&db_path).unwrap();
    db.execute_batch(
        "DROP TABLE IF EXISTS incident_left_objects;
         DROP TABLE IF EXISTS left_object_zones;
         ALTER TABLE runs DROP COLUMN options;
         UPDATE meta SET schema_version = 6 WHERE singleton = 1;",
    )
    .unwrap();
    drop(db);

    let store = AnalysisStore::open(&db_path, &image_root).unwrap();
    let db = Connection::open(&db_path).unwrap();
    let version: i64 = db
        .query_row("SELECT schema_version FROM meta", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 11);
    let old_obj = store.reader().unwrap().incident(obj_id).unwrap().unwrap();
    assert_eq!(old_obj.row.region, None);
    assert_eq!(old_obj.row.with_person, None);
}

#[test]
fn schema_6_upgrades_to_8_adding_run_options_and_left_tables() {
    let (_dir, db_path, image_root, mut store) = temp_store();
    let old_run = store.live_run(sample_run("hash-6", 0)).unwrap();
    drop(store);

    let db = Connection::open(&db_path).unwrap();
    db.execute_batch(
        "DROP TABLE IF EXISTS incident_left_objects;
         DROP TABLE IF EXISTS left_object_zones;
         ALTER TABLE runs DROP COLUMN options;
         UPDATE meta SET schema_version = 6 WHERE singleton = 1;",
    )
    .unwrap();
    drop(db);

    let mut store = AnalysisStore::open(&db_path, &image_root).unwrap();
    let reader = store.reader().unwrap();
    let got = reader.run(old_run.id).unwrap().unwrap();
    assert_eq!(got.row.uuid, old_run.uuid);
    assert_eq!(got.options, None);

    let replay = store
        .start_replay_with_options(
            NewRun {
                kind: RunKind::Replay,
                model: "m@1".to_owned(),
                model_sha256: "h".to_owned(),
                compute: "gpu".to_owned(),
                label: Some("t2".to_owned()),
                started_us: 10,
            },
            Some(r#"{"tiles":2}"#),
        )
        .unwrap();
    assert_eq!(
        reader.run(replay.id).unwrap().unwrap().options.as_deref(),
        Some(r#"{"tiles":2}"#)
    );
}

#[test]
fn schema_7_with_run_options_upgrades_to_8_preserving_options_and_adding_left_tables() {
    let (_dir, db_path, image_root, mut store) = temp_store();
    let replay = store
        .start_replay_with_options(
            NewRun {
                kind: RunKind::Replay,
                model: "m@1".to_owned(),
                model_sha256: "h7".to_owned(),
                compute: "gpu".to_owned(),
                label: Some("j13a-schema7".to_owned()),
                started_us: 10,
            },
            Some(r#"{"tiles":2,"stream":"main"}"#),
        )
        .unwrap();
    drop(store);

    // Roll back to a schema-7 database (runs.options populated, no left-object tables yet).
    let db = Connection::open(&db_path).unwrap();
    db.execute_batch(
        "DROP TABLE incident_left_objects;
         DROP TABLE left_object_zones;
         UPDATE meta SET schema_version = 7 WHERE singleton = 1;",
    )
    .unwrap();
    drop(db);

    // Reopening upgrades 7 -> 9, keeping runs.options intact and creating the left-object tables.
    let mut store = AnalysisStore::open(&db_path, &image_root).unwrap();
    let db = Connection::open(&db_path).unwrap();
    let version: i64 = db
        .query_row(
            "SELECT schema_version FROM meta WHERE singleton = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(version, 11);
    drop(db);

    let reader = store.reader().unwrap();
    let kept = reader.run(replay.id).unwrap().unwrap();
    assert_eq!(kept.row.uuid, replay.uuid);
    assert_eq!(
        kept.options.as_deref(),
        Some(r#"{"tiles":2,"stream":"main"}"#)
    );

    let left_id = Uuid::new_v4();
    let region = sw_geom::Rect::new(0.2, 0.2, 0.1, 0.1).unwrap();
    store
        .apply(vec![
            WriteOp::Incident(IncidentRow {
                uuid: left_id,
                run: replay.id,
                camera: "front".to_owned(),
                kind: "left_object".to_owned(),
                start_us: 100,
                end_us: Some(400),
                activity_start_us: 100,
                activity_end_us: 400,
                snapshot: None,
                motion_peak: None,
                motion_grid: None,
                detector_ran: None,
                camera_kind: None,
                topic: None,
                end_reason: Some("ended".to_owned()),
                tracks: Vec::new(),
                classes: Vec::new(),
                zones: vec!["porch".to_owned()],
                region: Some(region),
                with_person: Some(true),
            }),
            WriteOp::LeftZoneStates {
                camera: "front".to_owned(),
                states: vec![sw_analysis_store::LeftZoneStateRow {
                    zone: "porch".to_owned(),
                    config_hash: [4u8; 32],
                    updated_us: 400,
                    state: vec![2, 3, 4],
                }],
            },
        ])
        .unwrap();

    let inc = reader.incident(left_id).unwrap().unwrap();
    assert_eq!(inc.row.region, Some(region));
    assert_eq!(inc.row.with_person, Some(true));
    let states = reader.left_zone_states("front").unwrap();
    assert_eq!(states.len(), 1);
    assert_eq!(states[0].state, vec![2, 3, 4]);
}

#[test]
fn left_zone_states_round_trip_hash_and_camera_removal() {
    let (_dir, _db_path, _image_root, mut store) = temp_store();
    let poly_a = sw_geom::Polygon::new(vec![
        sw_geom::Point { x: 0.1, y: 0.1 },
        sw_geom::Point { x: 0.9, y: 0.1 },
        sw_geom::Point { x: 0.9, y: 0.9 },
        sw_geom::Point { x: 0.1, y: 0.9 },
    ])
    .unwrap();
    let empty_mask = sw_geom::CellMask::empty(80, 45);
    let mut mask_b = sw_geom::CellMask::empty(80, 45);
    mask_b.set(10, 10, true);
    let h1 = sw_analysis_store::left_zone_config_hash(&poly_a, &empty_mask, &[]);
    let h2 = sw_analysis_store::left_zone_config_hash(&poly_a, &mask_b, &[]);
    assert_ne!(h1, h2, "mask edit must change config hash");

    store
        .apply(vec![WriteOp::LeftZoneStates {
            camera: "cam-1".to_owned(),
            states: vec![sw_analysis_store::LeftZoneStateRow {
                zone: "zone-1".to_owned(),
                config_hash: h1,
                updated_us: 1_000_000,
                state: vec![1, 2, 3, 4],
            }],
        }])
        .unwrap();

    let reader = store.reader().unwrap();
    let rows = reader.left_zone_states("cam-1").unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].zone, "zone-1");
    assert_eq!(rows[0].config_hash, h1);
    assert_eq!(rows[0].state, vec![1, 2, 3, 4]);

    // Replacing with empty clears old zone rows; remove_camera also removes them.
    store
        .apply(vec![WriteOp::LeftZoneStates {
            camera: "cam-2".to_owned(),
            states: vec![sw_analysis_store::LeftZoneStateRow {
                zone: "zone-2".to_owned(),
                config_hash: h2,
                updated_us: 2_000_000,
                state: vec![9, 8],
            }],
        }])
        .unwrap();
    store.remove_camera("cam-2").unwrap();
    assert!(reader.left_zone_states("cam-2").unwrap().is_empty());

    // A late state write after camera deletion must be ignored so the row stays gone.
    store
        .apply(vec![WriteOp::LeftZoneStates {
            camera: "cam-2".to_owned(),
            states: vec![sw_analysis_store::LeftZoneStateRow {
                zone: "zone-2".to_owned(),
                config_hash: h2,
                updated_us: 3_000_000,
                state: vec![7, 7],
            }],
        }])
        .unwrap();
    assert!(
        reader.left_zone_states("cam-2").unwrap().is_empty(),
        "late LeftZoneStates write for a deleted camera must leave no rows"
    );
}
