//! `AnalysisStore::remove_camera`: a deleted camera's rows and pack directories go, other cameras keep theirs, and
//! files a crash left behind the committed rows go at the next startup sweep.
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use sw_analysis_store::{
    AnalysisStore, Image, IncidentRow, NewRun, NewSnapshot, RemovedCamera, RunId, RunKind,
    SampleRow, TrackRow, WriteOp,
};
use sw_geom::Us;
use tempfile::TempDir;
use uuid::Uuid;

const SEC: Us = 1_000_000;
const GONE: &str = "00000000-0000-4000-8000-0000000000a1";
const KEPT: &str = "00000000-0000-4000-8000-0000000000a2";

fn temp_store() -> (TempDir, PathBuf, PathBuf, AnalysisStore) {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("analysis.sqlite");
    let root = dir.path().join("analysis");
    let store = AnalysisStore::open(&db, &root).unwrap();
    (dir, db, root, store)
}

fn track(uuid: Uuid, run: RunId, camera: &str, ended: bool) -> TrackRow {
    TrackRow {
        uuid,
        run,
        camera: camera.to_owned(),
        class: 1,
        start_us: 10 * SEC,
        last_us: 20 * SEC,
        end_us: ended.then_some(20 * SEC),
        end_reason: ended.then(|| "left".to_owned()),
        confirmed_us: Some(10 * SEC),
        moved_us: None,
        counted_us: None,
        stationary_since_us: None,
        max_confidence: 50_000,
        samples: 0,
    }
}

fn incident(uuid: Uuid, run: RunId, camera: &str, tracks: Vec<Uuid>) -> IncidentRow {
    IncidentRow {
        uuid,
        run,
        camera: camera.to_owned(),
        kind: "object".to_owned(),
        start_us: 10 * SEC,
        end_us: Some(20 * SEC),
        activity_start_us: 10 * SEC,
        activity_end_us: 20 * SEC,
        snapshot: None,
        motion_peak: None,
        motion_grid: None,
        detector_ran: None,
        camera_kind: None,
        topic: None,
        end_reason: Some("quiet".to_owned()),
        tracks,
        classes: vec![(1, 1)],
        zones: vec!["driveway".to_owned()],
        region: None,
        with_person: None,
    }
}

fn picture(bytes: &[u8]) -> Image {
    Image {
        width: 320,
        height: 180,
        bytes: bytes.to_vec(),
    }
}

/// One camera's data: an ended track and an open one with samples, an incident with a snapshot, two previews, a
/// settings row.
fn fill(store: &mut AnalysisStore, run: RunId, camera: &str) {
    let ended = Uuid::new_v4();
    let open = Uuid::new_v4();
    let inc = Uuid::new_v4();
    store
        .apply(vec![
            WriteOp::Track(track(ended, run, camera, true)),
            WriteOp::Track(track(open, run, camera, false)),
            WriteOp::TrackZone {
                track: ended,
                zone: "driveway".to_owned(),
                entered_us: 10 * SEC,
            },
            WriteOp::Samples {
                track: open,
                samples: vec![SampleRow {
                    at_us: 10 * SEC,
                    x: 1,
                    y: 1,
                    w: 10,
                    h: 10,
                    confidence: 50_000,
                    measured: true,
                    still: false,
                }],
            },
            WriteOp::Incident(incident(inc, run, camera, vec![ended])),
            WriteOp::CameraSettings {
                camera: camera.to_owned(),
                run,
                from_us: 0,
                settings: "{}".to_owned(),
            },
        ])
        .unwrap();
    store
        .append_snapshot(
            NewSnapshot {
                uuid: Uuid::new_v4(),
                incident: inc,
                camera: camera.to_owned(),
                at_us: 15 * SEC,
                media_type: "image/webp".to_owned(),
                boxes_json: "[]".to_owned(),
                subject: None,
            },
            vec![picture(b"snapshot")],
        )
        .unwrap();
    for at in [10 * SEC, 3_700 * SEC] {
        store
            .append_preview(camera, at, picture(b"preview"), "image/webp")
            .unwrap();
    }
}

fn count(db: &Path, table: &str, camera: &str) -> i64 {
    Connection::open(db)
        .unwrap()
        .query_row(
            &format!("SELECT COUNT(*) FROM {table} WHERE camera = ?1"),
            [camera],
            |r| r.get(0),
        )
        .unwrap()
}

fn all(db: &Path, table: &str) -> i64 {
    Connection::open(db)
        .unwrap()
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

fn setup() -> (TempDir, PathBuf, PathBuf, AnalysisStore) {
    let (dir, db, root, mut store) = temp_store();
    let run = store
        .live_run(NewRun {
            kind: RunKind::Live,
            model: "fake@1".to_owned(),
            model_sha256: "0".repeat(64),
            compute: "ane".to_owned(),
            label: None,
            started_us: 0,
        })
        .unwrap()
        .id;
    fill(&mut store, run, GONE);
    fill(&mut store, run, KEPT);
    (dir, db, root, store)
}

#[test]
fn a_removed_camera_loses_its_rows_and_directories_and_others_keep_theirs() {
    let (_dir, db, root, mut store) = setup();
    let before = |table: &str| all(&db, table);
    let (links, zones, chunks, classes, images) = (
        before("incident_tracks"),
        before("track_zones"),
        before("sample_chunks"),
        before("incident_classes"),
        before("snapshot_images"),
    );

    assert_eq!(store.cameras().unwrap(), vec![GONE, KEPT]);
    let removed = store.remove_camera(GONE).unwrap();
    assert_eq!(store.cameras().unwrap(), vec![KEPT]);
    assert_eq!(
        removed,
        RemovedCamera {
            incidents: 1,
            tracks: 2,
            snapshots: 1,
            previews: 2,
            packs: 3,
            settings: 1,
            directories: 2,
        }
    );
    for table in [
        "incidents",
        "tracks",
        "snapshots",
        "previews",
        "packs",
        "camera_settings",
    ] {
        assert_eq!(count(&db, table, GONE), 0, "{table} of the removed camera");
        assert!(count(&db, table, KEPT) > 0, "{table} of the kept camera");
    }
    // The cascades took exactly the removed camera's half.
    assert_eq!(all(&db, "incident_tracks"), links / 2);
    assert_eq!(all(&db, "track_zones"), zones / 2);
    assert_eq!(all(&db, "sample_chunks"), chunks / 2);
    assert_eq!(all(&db, "incident_classes"), classes / 2);
    assert_eq!(all(&db, "snapshot_images"), images / 2);
    assert_eq!(all(&db, "runs"), 1, "the run is retention's to delete");
    assert!(!root.join("preview").join(GONE).exists());
    assert!(!root.join("snapshot").join(GONE).exists());
    assert!(root.join("preview").join(KEPT).is_dir());
    assert!(root.join("snapshot").join(KEPT).is_dir());

    // Nothing is left to find, and the store keeps working for the other camera.
    assert_eq!(store.remove_camera(GONE).unwrap(), RemovedCamera::default());
    let reader = store.reader().unwrap();
    assert!(reader.preview_at(KEPT, 10 * SEC, SEC).unwrap().is_some());
    assert!(reader.preview_at(GONE, 10 * SEC, SEC).unwrap().is_none());
}

#[test]
fn files_a_crash_left_after_the_rows_go_at_the_startup_sweep() {
    let (_dir, db, root, store) = setup();
    drop(store);
    // The crash: the rows were deleted and committed, the directories were never unlinked.
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    let tx_sql = format!(
        "BEGIN;
         DELETE FROM snapshots WHERE camera = '{GONE}';
         DELETE FROM incidents WHERE camera = '{GONE}';
         DELETE FROM tracks WHERE camera = '{GONE}';
         DELETE FROM previews WHERE camera = '{GONE}';
         DELETE FROM packs WHERE camera = '{GONE}';
         DELETE FROM camera_settings WHERE camera = '{GONE}';
         COMMIT;"
    );
    conn.execute_batch(&tx_sql).unwrap();
    drop(conn);
    assert!(root.join("preview").join(GONE).is_dir());

    let mut store = AnalysisStore::open(&db, &root).unwrap();
    let repair = store.repair_packs().unwrap();
    assert_eq!(repair.orphan_files, 3);
    assert!(!root.join("preview").join(GONE).exists());
    assert!(!root.join("snapshot").join(GONE).exists());
    assert!(root.join("preview").join(KEPT).is_dir());
    assert!(root.join("snapshot").join(KEPT).is_dir());
}

#[cfg(unix)]
#[test]
fn a_symlinked_camera_directory_is_left_in_place() {
    let (dir, db, root, mut store) = setup();
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("keep"), b"x").unwrap();
    // The camera's preview directory is replaced by a link to somewhere else.
    std::fs::remove_dir_all(root.join("preview").join(GONE)).unwrap();
    std::os::unix::fs::symlink(&outside, root.join("preview").join(GONE)).unwrap();

    let removed = store.remove_camera(GONE).unwrap();
    assert_eq!(removed.directories, 1, "only the snapshot directory");
    assert_eq!(count(&db, "packs", GONE), 0);
    assert!(outside.join("keep").exists());
}

#[test]
fn cameras_lists_a_camera_found_in_any_table_once() {
    let (_dir, _db, _root, mut store) = temp_store();
    assert!(store.cameras().unwrap().is_empty());
    let run = store
        .live_run(NewRun {
            kind: RunKind::Live,
            model: "fake@1".to_owned(),
            model_sha256: "0".repeat(64),
            compute: "ane".to_owned(),
            label: None,
            started_us: 0,
        })
        .unwrap()
        .id;
    let t = Uuid::new_v4();
    store
        .apply(vec![
            WriteOp::CameraSettings {
                camera: "settings-only".to_owned(),
                run,
                from_us: 0,
                settings: "{}".to_owned(),
            },
            WriteOp::Track(track(t, run, "track-only", true)),
            WriteOp::Incident(incident(Uuid::new_v4(), run, "incident-only", vec![])),
            WriteOp::Track(track(Uuid::new_v4(), run, "both", true)),
            WriteOp::Incident(incident(Uuid::new_v4(), run, "both", vec![])),
        ])
        .unwrap();
    store
        .append_preview("preview-only", 10 * SEC, picture(b"p"), "image/webp")
        .unwrap();
    assert_eq!(
        store.cameras().unwrap(),
        vec![
            "both",
            "incident-only",
            "preview-only",
            "settings-only",
            "track-only"
        ]
    );
}

/// `oldest_us` is the earliest time a floor is compared with (here the incidents' start at 10 s,
/// before every track end and preview); `None` for an empty store. The stored age floor starts unset and never moves
/// back, and a reopened store keeps it.
#[test]
fn the_oldest_time_and_the_age_floor_that_never_moves_back() {
    let (_dir, db, root, mut store) = temp_store();
    assert_eq!(store.oldest_us().unwrap(), None);
    assert_eq!(store.age_floor().unwrap(), None);
    assert_eq!(store.set_age_floor(500).unwrap(), 500);
    assert_eq!(store.set_age_floor(400).unwrap(), 500);
    assert_eq!(store.set_age_floor(600).unwrap(), 600);
    drop(store);
    let store = AnalysisStore::open(&db, &root).unwrap();
    assert_eq!(store.age_floor().unwrap(), Some(600));
    let (_dir, _db, _root, store) = setup();
    assert_eq!(store.oldest_us().unwrap(), Some(10 * SEC));
}

/// A store at schema 2, made before the age floor existed, gets its table when opened, and starts with no floor.
#[test]
fn a_store_from_before_the_age_floor_gets_it_when_opened() {
    let (_dir, db, root, store) = temp_store();
    drop(store);
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch("DROP TABLE running_age_floor; UPDATE meta SET schema_version = 2;")
        .unwrap();
    let mut store = AnalysisStore::open(&db, &root).unwrap();
    assert_eq!(store.age_floor().unwrap(), None);
    assert_eq!(store.set_age_floor(7).unwrap(), 7);
}

/// Once a camera is removed, no writer adds rows for it again, on this connection or on one
/// opened before the removal (a replay's): its ops are skipped, other cameras' ops in the same batch are written, and
/// a picture for it creates neither rows nor directories.
#[test]
fn nothing_is_written_for_a_removed_camera_after_its_removal() {
    let (_dir, db, root, mut live) = setup();
    let mut replay = AnalysisStore::open(&db, &root).unwrap();
    let run = replay
        .start_replay(NewRun {
            kind: RunKind::Replay,
            model: "fake@1".to_owned(),
            model_sha256: "0".repeat(64),
            compute: "ane".to_owned(),
            label: None,
            started_us: 0,
        })
        .unwrap()
        .id;
    // The replay has an open track of the camera when it is removed.
    let open = Uuid::new_v4();
    replay
        .apply(vec![WriteOp::Track(track(open, run, GONE, false))])
        .unwrap();
    live.remove_camera(GONE).unwrap();
    assert_eq!(count(&db, "tracks", GONE), 0);

    let sample = |at_us| SampleRow {
        at_us,
        x: 1,
        y: 1,
        w: 10,
        h: 10,
        confidence: 50_000,
        measured: true,
        still: false,
    };
    let (new_track, new_incident, kept_track) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    replay
        .apply(vec![
            WriteOp::Samples {
                track: open,
                samples: vec![sample(11 * SEC), sample(12 * SEC)],
            },
            WriteOp::TrackZone {
                track: open,
                zone: "driveway".to_owned(),
                entered_us: 11 * SEC,
            },
            WriteOp::Track(track(open, run, GONE, true)),
            WriteOp::Track(track(new_track, run, GONE, true)),
            WriteOp::Incident(incident(new_incident, run, GONE, vec![new_track])),
            WriteOp::CameraSettings {
                camera: GONE.to_owned(),
                run,
                from_us: 0,
                settings: "{}".to_owned(),
            },
            WriteOp::Track(track(kept_track, run, KEPT, true)),
        ])
        .unwrap();
    for table in [
        "tracks",
        "incidents",
        "camera_settings",
        "previews",
        "packs",
    ] {
        assert_eq!(count(&db, table, GONE), 0, "{table}");
    }
    let kept: i64 = Connection::open(&db)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM tracks WHERE uuid = ?1",
            [kept_track.as_bytes().to_vec()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(kept, 1);
    // A late picture from the live writer: no rows, no directory.
    live.append_preview(GONE, 3_800 * SEC, picture(b"late"), "image/webp")
        .unwrap();
    assert_eq!(count(&db, "previews", GONE), 0);
    assert!(!root.join("preview").join(GONE).exists());
    // The record survives a new connection: a store opened after the removal skips the camera too.
    drop(replay);
    let mut later = AnalysisStore::open(&db, &root).unwrap();
    later
        .apply(vec![WriteOp::Track(track(Uuid::new_v4(), run, GONE, true))])
        .unwrap();
    assert_eq!(count(&db, "tracks", GONE), 0);
}

/// A retired camera (deleted while its footage is kept) keeps every row and picture it has, and from the record on
/// no writer adds any for it: not the connection that retired it, not a replay's opened before (whose open track of
/// the camera stays as it was), and not one opened after. Other cameras' writes in the same batch are stored. Its
/// removal, once its footage has expired, purges it as for any deleted camera.
#[test]
fn a_retired_camera_keeps_its_data_and_gets_no_new_rows() {
    let (_dir, db, root, mut live) = setup();
    let mut replay = AnalysisStore::open(&db, &root).unwrap();
    let run = replay
        .start_replay(NewRun {
            kind: RunKind::Replay,
            model: "fake@1".to_owned(),
            model_sha256: "0".repeat(64),
            compute: "ane".to_owned(),
            label: None,
            started_us: 0,
        })
        .unwrap()
        .id;
    // The replay has an open track of the camera when it is retired.
    let open = Uuid::new_v4();
    replay
        .apply(vec![WriteOp::Track(track(open, run, GONE, false))])
        .unwrap();
    let tables = [
        "incidents",
        "tracks",
        "snapshots",
        "previews",
        "packs",
        "camera_settings",
    ];
    let held = |db: &Path| tables.map(|t| count(db, t, GONE));
    let linked =
        |db: &Path| ["track_zones", "sample_chunks", "snapshot_images"].map(|t| all(db, t));
    let (before, links) = (held(&db), linked(&db));

    assert!(live.retire_camera(GONE).unwrap());
    assert!(
        !live.retire_camera(GONE).unwrap(),
        "a second record is no new one"
    );
    assert!(live.is_retired(GONE).unwrap());
    assert!(!live.is_removed(GONE).unwrap());
    assert!(!live.is_retired(KEPT).unwrap());
    assert_eq!(held(&db), before, "retiring deletes nothing");
    assert_eq!(live.cameras().unwrap(), vec![GONE, KEPT]);

    let sample = |at_us| SampleRow {
        at_us,
        x: 1,
        y: 1,
        w: 10,
        h: 10,
        confidence: 50_000,
        measured: true,
        still: false,
    };
    // Across two batches. The first skips the open track's samples and forgets the track; the
    // second, a zone entry alone, names a track the connection no longer knows, whose camera is read in the store.
    replay
        .apply(vec![WriteOp::Samples {
            track: open,
            samples: vec![sample(11 * SEC)],
        }])
        .unwrap();
    replay
        .apply(vec![WriteOp::TrackZone {
            track: open,
            zone: "porch".to_owned(),
            entered_us: 11 * SEC,
        }])
        .unwrap();
    assert_eq!(
        linked(&db),
        links,
        "a zone was added to a retired camera's track"
    );
    let (new_track, new_incident, kept_track) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    replay
        .apply(vec![
            WriteOp::Samples {
                track: open,
                samples: vec![sample(12 * SEC), sample(13 * SEC)],
            },
            WriteOp::TrackZone {
                track: open,
                zone: "driveway".to_owned(),
                entered_us: 11 * SEC,
            },
            WriteOp::Track(track(new_track, run, GONE, true)),
            WriteOp::Incident(incident(new_incident, run, GONE, vec![new_track])),
            WriteOp::CameraSettings {
                camera: GONE.to_owned(),
                run,
                from_us: 0,
                settings: "{}".to_owned(),
            },
            WriteOp::Track(track(kept_track, run, KEPT, true)),
        ])
        .unwrap();
    // Pictures from the live writer: no rows, no packs.
    live.append_preview(GONE, 3_800 * SEC, picture(b"late"), "image/webp")
        .unwrap();
    assert_eq!(
        held(&db),
        before,
        "a writer added rows for a retired camera"
    );
    assert_eq!(linked(&db), links);
    let kept: i64 = Connection::open(&db)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM tracks WHERE uuid = ?1",
            [kept_track.as_bytes().to_vec()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(kept, 1);
    // A store opened after the record skips the camera too.
    drop(replay);
    let mut later = AnalysisStore::open(&db, &root).unwrap();
    later
        .apply(vec![WriteOp::Track(track(Uuid::new_v4(), run, GONE, true))])
        .unwrap();
    assert_eq!(held(&db), before);
    // The data is still read as before.
    assert!(
        live.reader()
            .unwrap()
            .preview_at(GONE, 10 * SEC, SEC)
            .unwrap()
            .is_some()
    );

    // The footage expired: the removal purges it, rows and directories.
    live.remove_camera(GONE).unwrap();
    for table in tables {
        assert_eq!(count(&db, table, GONE), 0, "{table}");
    }
    assert!(!root.join("preview").join(GONE).exists());
    assert!(!root.join("snapshot").join(GONE).exists());
    assert!(live.is_removed(GONE).unwrap());
}

/// On the version 3 step: eight opens at once (twenty times over) of a schema 2 store that a
/// development build left with its own version of the removed cameras (without `files_pending`) all succeed: the upgrade runs under the write lock and reads the version again inside it, so the step
/// runs once. The removed camera is carried over with its files pending, and the index is made.
#[test]
fn opens_of_an_older_store_at_once_upgrade_it_once() {
    for _ in 0..20 {
        let (_dir, db, root, store) = temp_store();
        drop(store);
        rusqlite::Connection::open(&db)
            .unwrap()
            .execute_batch(
                "DROP TABLE removed_cameras;
                 CREATE TABLE removed_cameras(camera TEXT PRIMARY KEY) WITHOUT ROWID;
                 INSERT INTO removed_cameras(camera) VALUES ('old');
                 DROP TABLE store_identity;
                 DROP TABLE incident_left_objects;
                 DROP TABLE left_object_zones;
                 DROP INDEX camera_settings_by_run;
                 UPDATE meta SET schema_version = 2;",
            )
            .unwrap();
        let start = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            let opens: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        AnalysisStore::open(&db, &root).map(|_| ())
                    })
                })
                .collect();
            for open in opens {
                open.join().unwrap().unwrap();
            }
        });
        let store = AnalysisStore::open(&db, &root).unwrap();
        assert!(store.is_removed("old").unwrap());
        assert_eq!(store.removed_files_pending().unwrap(), ["old"]);
        let conn = rusqlite::Connection::open(&db).unwrap();
        let version: i64 = conn
            .query_row("SELECT schema_version FROM meta", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 11);
        let index: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name = 'camera_settings_by_run'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(index, 1);
    }
}

/// A camera removed while the image directory is away keeps files pending only when the
/// store's rows show it has files there. A camera that never stored a picture pins nothing, so it cannot keep the store
/// counted as holding pictures; one that did keeps its rows and files until the directory is back.
#[test]
fn a_camera_without_pictures_removed_while_the_directory_is_away_leaves_no_files_pending() {
    let (dir, _db, root, mut store) = setup();
    let aside = dir.path().join("aside");
    std::fs::rename(&root, &aside).unwrap();
    const NEVER: &str = "00000000-0000-4000-8000-0000000000a3";
    assert!(matches!(
        store.remove_camera(NEVER),
        Err(sw_analysis_store::StoreError::ImageVolumeAway(_)) | Ok(_)
    ));
    assert!(matches!(
        store.remove_camera(GONE),
        Err(sw_analysis_store::StoreError::ImageVolumeAway(_))
    ));
    assert_eq!(
        store.removed_files_pending().unwrap(),
        vec![GONE.to_owned()]
    );
}

/// On a store that has never held a picture, a camera removed while the image directory is
/// away pins nothing either: no files pending, so the store still holds no pictures and an offline move can go on.
#[test]
fn a_camera_removed_from_a_store_that_never_held_pictures_while_the_directory_is_away_pins_nothing()
{
    let dir = tempfile::TempDir::new().unwrap();
    let db = dir.path().join("analysis.sqlite");
    let away = sw_analysis_store::ImageRoot::location(&dir.path().join("away"), ".stamp", "tag");
    let mut store = AnalysisStore::open_images(&db, &away).unwrap();
    const NEVER: &str = "00000000-0000-4000-8000-0000000000a3";
    assert!(matches!(
        store.remove_camera(NEVER),
        Err(sw_analysis_store::StoreError::ImageVolumeAway(_))
    ));
    assert!(store.removed_files_pending().unwrap().is_empty());
    assert!(!store.holds_pictures().unwrap());
}
