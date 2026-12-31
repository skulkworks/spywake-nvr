//! A file missing from the image directory is evidence only when the directory is the one the
//! store wrote its pictures to. With the image volume away and an empty mount point in its place, startup repair and a
//! removed camera's file cleanup change nothing and wait; once the volume is back they run.
use rusqlite::Connection;
use std::fs;
use std::path::{Path, PathBuf};
use sw_analysis_store::{
    AnalysisStore, Image, ImageDirectory, IncidentRow, NewRun, NewSnapshot, RetainBudget,
    RetentionLimits, RunKind, Standing, StoreError, WriteOp,
};
use sw_geom::Us;
use tempfile::TempDir;
use uuid::Uuid;

const SEC: Us = 1_000_000;
const HOUR: Us = 3_600 * SEC;

fn temp_store() -> (TempDir, PathBuf, PathBuf, AnalysisStore) {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("analysis.sqlite");
    let root = dir.path().join("analysis");
    let store = AnalysisStore::open(&db, &root).unwrap();
    (dir, db, root, store)
}

fn preview(store: &mut AnalysisStore, camera: &str, at: Us) {
    store
        .append_preview(
            camera,
            at,
            Image {
                width: 64,
                height: 36,
                bytes: b"picture".to_vec(),
            },
            "image/webp",
        )
        .unwrap();
}

fn rows(db: &Path, table: &str) -> i64 {
    Connection::open(db)
        .unwrap()
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

/// The image volume goes away: its contents move aside and an empty directory, the bare mount point, takes its place.
fn volume_away(root: &Path) -> PathBuf {
    let away = root.with_file_name("away");
    fs::rename(root, &away).unwrap();
    fs::create_dir(root).unwrap();
    away
}

/// The image volume is back over the mount point.
fn volume_back(root: &Path, away: &Path) {
    fs::remove_dir_all(root).unwrap();
    fs::rename(away, root).unwrap();
}

fn away(result: Result<impl std::fmt::Debug, StoreError>) -> bool {
    matches!(result, Err(StoreError::ImageVolumeAway(_)))
}

#[test]
fn startup_repair_changes_nothing_while_the_image_volume_is_away() {
    let (_dir, db, root, mut store) = temp_store();
    preview(&mut store, "front", 10 * SEC);
    preview(&mut store, "front", HOUR + 10 * SEC);
    drop(store);
    let away_dir = volume_away(&root);
    // A pack written to the mount point while the volume was away: the sweep must not run on it either.
    let stray = root.join("preview/front/1970-01-01/05.pack");
    fs::create_dir_all(stray.parent().unwrap()).unwrap();
    fs::write(&stray, b"stray").unwrap();

    let mut store = AnalysisStore::open(&db, &root).unwrap();
    assert!(!store.check_image_volume().unwrap());
    assert!(
        away(store.repair_packs()),
        "repair ran on an empty mount point"
    );
    assert_eq!(
        rows(&db, "packs"),
        2,
        "pack rows deleted while the volume was away"
    );
    assert_eq!(rows(&db, "previews"), 2);
    assert!(stray.is_file(), "the sweep ran while the volume was away");

    drop(store);
    volume_back(&root, &away_dir);
    let mut store = AnalysisStore::open(&db, &root).unwrap();
    let repair = store.repair_packs().unwrap();
    assert_eq!(repair.missing_files, 0);
    assert_eq!(rows(&db, "packs"), 2);
    let reader = store.reader().unwrap();
    assert!(reader.preview_at("front", 10 * SEC, SEC).unwrap().is_some());
}

#[test]
fn a_removed_cameras_directories_stay_pending_while_the_image_volume_is_away() {
    let (_dir, db, root, mut store) = temp_store();
    preview(&mut store, "gone", 10 * SEC);
    preview(&mut store, "kept", 10 * SEC);
    let away_dir = volume_away(&root);

    assert!(
        away(store.remove_camera("gone")),
        "the removal reported its files gone from an empty mount point"
    );
    // The rows stay with the files while the store is unverified; the camera is recorded removed.
    assert_eq!(store.cameras().unwrap(), vec!["gone", "kept"]);
    assert!(store.is_removed("gone").unwrap());
    assert_eq!(rows(&db, "packs"), 2);
    assert_eq!(store.removed_files_pending().unwrap(), vec!["gone"]);
    assert!(away_dir.join("preview/gone").is_dir());

    volume_back(&root, &away_dir);
    let removed = store.remove_camera("gone").unwrap();
    assert_eq!(removed.directories, 1);
    assert_eq!(store.removed_files_pending().unwrap(), Vec::<String>::new());
    assert!(!root.join("preview/gone").exists());
    assert!(root.join("preview/kept").is_dir());
    assert_eq!(rows(&db, "packs"), 1);
}

/// A store made before the marker existed is marked only on evidence: not on an empty mount point while every pack is
/// missing from it, and at the first check that finds one of its packs once the volume is back.
#[test]
fn a_store_from_before_the_marker_is_marked_only_when_its_packs_are_there() {
    let (_dir, db, root, mut store) = temp_store();
    preview(&mut store, "front", 10 * SEC);
    drop(store);
    fs::remove_file(root.join(".sw-images")).unwrap();
    Connection::open(&db)
        .unwrap()
        .execute_batch("DROP TABLE store_identity; UPDATE meta SET schema_version = 2;")
        .unwrap();
    let away_dir = volume_away(&root);

    let mut store = AnalysisStore::open(&db, &root).unwrap();
    assert!(store.held_pictures().unwrap());
    assert!(store.images_unverified().unwrap());
    assert!(away(store.repair_packs()));
    assert!(
        !root.join(".sw-images").exists(),
        "the empty mount point was marked"
    );
    assert_eq!(rows(&db, "packs"), 1);

    drop(store);
    volume_back(&root, &away_dir);
    let mut store = AnalysisStore::open(&db, &root).unwrap();
    assert_eq!(store.repair_packs().unwrap().missing_files, 0);
    assert!(root.join(".sw-images").is_file());
    assert!(store.image_volume().unwrap().is_present());
}

/// A new store marks its image directory when opened; a marker with another tag (another store's directory) is not
/// the store's.
#[test]
fn a_new_store_marks_its_image_directory_and_knows_another_stores_marker() {
    let (_dir, _db, root, mut store) = temp_store();
    let volume = store.image_volume().unwrap();
    assert!(volume.is_present());
    assert_eq!(volume.root(), root);
    assert!(store.check_image_volume().unwrap());
    fs::write(root.join(".sw-images"), format!("{}\n", "0".repeat(32))).unwrap();
    assert!(!volume.is_present());
    assert!(!store.check_image_volume().unwrap());
    assert!(away(store.repair_packs()));
}

/// A snapshot of one picture for a new incident of `camera` at `at`; the incident is stored first.
fn snapshot(store: &mut AnalysisStore, camera: &str, at: Us) -> Result<(), StoreError> {
    let run = store
        .live_run(NewRun {
            kind: RunKind::Live,
            model: "fake@1".to_owned(),
            model_sha256: "0".repeat(64),
            compute: "ane".to_owned(),
            label: None,
            started_us: 0,
        })?
        .id;
    let incident = Uuid::new_v4();
    store.apply(vec![WriteOp::Incident(IncidentRow {
        uuid: incident,
        run,
        camera: camera.to_owned(),
        kind: "object".to_owned(),
        start_us: at,
        end_us: Some(at + SEC),
        activity_start_us: at,
        activity_end_us: at + SEC,
        snapshot: None,
        motion_peak: None,
        motion_grid: None,
        detector_ran: None,
        camera_kind: None,
        topic: None,
        end_reason: Some("quiet".to_owned()),
        tracks: vec![],
        classes: vec![],
        zones: vec![],
        region: None,
        with_person: None,
    })])?;
    store.append_snapshot(
        NewSnapshot {
            uuid: Uuid::new_v4(),
            incident,
            camera: camera.to_owned(),
            at_us: at,
            media_type: "image/webp".to_owned(),
            boxes_json: "[]".to_owned(),
            subject: None,
        },
        vec![Image {
            width: 64,
            height: 36,
            bytes: b"snapshot".to_vec(),
        }],
    )
}

/// Turns the store into one made before the marker existed: its directory unmarked and never verified, with its
/// pictures.
fn unmark(root: &Path, db: &Path) {
    fs::remove_file(root.join(".sw-images")).unwrap();
    Connection::open(db)
        .unwrap()
        .execute("UPDATE store_identity SET verified_once = 0", [])
        .unwrap();
}

/// An unmarked store with one preview pack, its volume moved aside and an
/// empty directory in its place. A live append in a new hour is refused before any file is written, so the mount point
/// gets no pack, and the next repair still waits with the old rows kept. Once the volume is back, repair finds the old
/// pack, marks the directory, and pictures are written again.
#[test]
fn an_unmarked_store_writes_no_picture_onto_an_empty_mount_point() {
    let (_dir, db, root, mut store) = temp_store();
    preview(&mut store, "front", 10 * SEC);
    drop(store);
    unmark(&root, &db);
    let away_dir = volume_away(&root);

    let mut store = AnalysisStore::open(&db, &root).unwrap();
    assert!(away(store.repair_packs()));
    let refused = store.append_preview(
        "front",
        2 * HOUR + 10 * SEC,
        Image {
            width: 64,
            height: 36,
            bytes: b"live".to_vec(),
        },
        "image/webp",
    );
    assert!(
        away(refused),
        "a picture was stored on the empty mount point"
    );
    assert!(
        away(snapshot(&mut store, "front", 2 * HOUR + 20 * SEC)),
        "a snapshot was stored on the empty mount point"
    );
    assert!(
        !root.join("preview").exists() && !root.join("snapshot").exists(),
        "a pack was written to the empty mount point"
    );
    assert!(away(store.repair_packs()), "repair adopted the mount point");
    assert!(!root.join(".sw-images").exists());
    assert_eq!(rows(&db, "packs"), 1);
    assert_eq!(rows(&db, "previews"), 1);

    drop(store);
    volume_back(&root, &away_dir);
    let mut store = AnalysisStore::open(&db, &root).unwrap();
    assert_eq!(store.repair_packs().unwrap().missing_files, 0);
    assert!(store.image_volume().unwrap().is_present());
    preview(&mut store, "front", 2 * HOUR + 10 * SEC);
    snapshot(&mut store, "front", 2 * HOUR + 20 * SEC).unwrap();
    assert_eq!(rows(&db, "previews"), 2);
    assert_eq!(rows(&db, "snapshot_images"), 1);
}

/// Only a pack whose row was there when the store was opened is evidence that an unmarked image
/// directory is the store's. A pack row and its file that appear after the open, as one this process wrote would,
/// prove nothing: repair still waits and deletes nothing.
#[test]
fn only_a_pack_from_before_the_open_is_evidence_for_an_unmarked_store() {
    let (_dir, db, root, mut store) = temp_store();
    preview(&mut store, "front", 10 * SEC);
    drop(store);
    unmark(&root, &db);
    let _away_dir = volume_away(&root);

    let mut store = AnalysisStore::open(&db, &root).unwrap();
    let newer = "preview/front/1970-01-01/02.pack";
    Connection::open(&db)
        .unwrap()
        .execute(
            "INSERT INTO packs(kind, camera, path, first_us, last_us, bytes, sealed)
             VALUES ('preview', 'front', ?1, ?2, ?2, 5, 0)",
            rusqlite::params![newer, 2 * HOUR + 10 * SEC],
        )
        .unwrap();
    fs::create_dir_all(root.join(newer).parent().unwrap()).unwrap();
    fs::write(root.join(newer), b"newer").unwrap();

    assert!(
        away(store.repair_packs()),
        "repair took a new pack as evidence"
    );
    assert!(!root.join(".sw-images").exists());
    assert_eq!(rows(&db, "packs"), 2);
    assert_eq!(rows(&db, "previews"), 1);
}

/// An unmarked store that has held pictures, its volume moved
/// aside and another store's marked directory, with a pack of its own, put in its place. The marker is the other
/// store's ID, so it is never taken over: repair waits, the first store's pack row stays, and the second store's pack
/// is not swept.
#[test]
fn an_unmarked_store_never_takes_over_another_stores_directory() {
    let (_dir, db, root, mut store) = temp_store();
    preview(&mut store, "front", 10 * SEC);
    drop(store);
    unmark(&root, &db);
    let away_dir = volume_away(&root);
    let other = TempDir::new_in(root.parent().unwrap()).unwrap();
    let other_root = other.path().join("analysis");
    let mut second =
        AnalysisStore::open(&other.path().join("analysis.sqlite"), &other_root).unwrap();
    preview(&mut second, "back", 10 * SEC);
    drop(second);
    fs::remove_dir(&root).unwrap();
    fs::rename(&other_root, &root).unwrap();

    let mut store = AnalysisStore::open(&db, &root).unwrap();
    assert!(!store.check_image_volume().unwrap());
    assert!(
        away(store.repair_packs()),
        "repair ran on another store's directory"
    );
    assert_eq!(rows(&db, "packs"), 1);
    assert!(
        root.join("preview/back/1970-01-01/00.pack").is_file(),
        "the other store's pack was swept"
    );
    assert!(away_dir.join("preview/front/1970-01-01/00.pack").is_file());
}

/// An unverified store (it has held pictures, and its volume is away) deletes nothing in
/// retention, not even its last pack past every floor, so the next append still finds a store that has held pictures
/// and writes nothing onto the empty mount point.
#[test]
fn an_unverified_stores_retention_deletes_nothing_and_its_next_append_writes_nothing() {
    let (_dir, db, root, mut store) = temp_store();
    preview(&mut store, "front", 10 * SEC);
    store.seal_due(2 * HOUR).unwrap();
    drop(store);
    unmark(&root, &db);
    let _away_dir = volume_away(&root);

    let mut store = AnalysisStore::open(&db, &root).unwrap();
    let limits = RetentionLimits {
        preview_max_bytes: u64::MAX,
        analysis_max_age_us: i64::MAX,
        free_bytes: None,
        free_reserve_bytes: 0,
    };
    let floor = |_: &str| Some(10 * HOUR);
    assert!(away(store.retain(
        &["front".to_owned()],
        &floor,
        10 * HOUR,
        limits
    )));
    assert_eq!(rows(&db, "packs"), 1);
    assert_eq!(rows(&db, "previews"), 1);
    let refused = store.append_preview(
        "front",
        10 * HOUR,
        Image {
            width: 64,
            height: 36,
            bytes: b"live".to_vec(),
        },
        "image/webp",
    );
    assert!(away(refused));
    assert!(
        !root.join(".sw-images").exists(),
        "the empty mount point was marked"
    );
    assert!(!root.join("preview").exists());
}

/// The purge case: a legacy store's only camera is removed while its volume is away. The rows
/// stay while the store is unverified (its pack row is the evidence), so once the volume is back the next purge marks
/// the directory from that pack and removes the rows and the files.
#[test]
fn a_purge_keeps_the_evidence_until_the_volume_is_verified() {
    let (_dir, db, root, mut store) = temp_store();
    preview(&mut store, "front", 10 * SEC);
    drop(store);
    unmark(&root, &db);
    let away_dir = volume_away(&root);

    let mut store = AnalysisStore::open(&db, &root).unwrap();
    assert!(away(store.remove_camera("front")));
    assert!(store.is_removed("front").unwrap());
    assert_eq!(rows(&db, "packs"), 1, "the evidence went with the purge");
    assert_eq!(store.removed_files_pending().unwrap(), vec!["front"]);

    volume_back(&root, &away_dir);
    let removed = store.remove_camera("front").unwrap();
    assert_eq!((removed.packs, removed.directories), (1, 1));
    assert_eq!(rows(&db, "packs"), 0);
    assert_eq!(store.removed_files_pending().unwrap(), Vec::<String>::new());
    assert!(!root.join("preview/front").exists());
    assert!(store.image_volume().unwrap().is_present());
}

/// Retention limits that delete only by the floors.
fn by_floor() -> RetentionLimits {
    RetentionLimits {
        preview_max_bytes: u64::MAX,
        analysis_max_age_us: i64::MAX,
        free_bytes: None,
        free_reserve_bytes: 0,
    }
}

/// A store opened with pack 1 expires it while verified, appends a
/// pack for a new hour (which takes the freed ID 1 again), and then loses its marker. It was verified before, so it
/// stays unverified: the new pack, whose ID is no older than the open, is not taken as evidence, and nothing is marked
/// or deleted.
#[test]
fn a_store_verified_before_stays_unverified_when_its_marker_goes() {
    let (_dir, db, root, mut store) = temp_store();
    preview(&mut store, "front", 10 * SEC);
    store.seal_due(2 * HOUR).unwrap();
    drop(store);
    let mut store = AnalysisStore::open(&db, &root).unwrap();
    let report = store
        .retain(
            &["front".to_owned()],
            &|_| Some(10 * HOUR),
            10 * HOUR,
            by_floor(),
        )
        .unwrap();
    assert_eq!(report.packs_removed, 1);
    preview(&mut store, "front", 10 * HOUR + 10 * SEC);
    let id: i64 = Connection::open(&db)
        .unwrap()
        .query_row("SELECT id FROM packs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(id, 1, "the new pack did not take the freed ID");
    fs::remove_file(root.join(".sw-images")).unwrap();

    assert!(!store.check_image_volume().unwrap());
    assert!(store.images_unverified().unwrap());
    assert!(
        !root.join(".sw-images").exists(),
        "the directory was marked"
    );
    assert!(away(store.repair_packs()));
    assert_eq!(rows(&db, "packs"), 1);
}

/// An empty marker (a marker write interrupted before the ID went in) counts as no marker, so a
/// new store replaces it and stores its first picture.
#[test]
fn an_empty_marker_does_not_block_a_new_stores_first_append() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("analysis.sqlite");
    let root = dir.path().join("analysis");
    fs::create_dir(&root).unwrap();
    fs::write(root.join(".sw-images"), b"").unwrap();

    let mut store = AnalysisStore::open(&db, &root).unwrap();
    preview(&mut store, "front", 10 * SEC);
    assert!(store.image_volume().unwrap().is_present());
    assert_eq!(rows(&db, "previews"), 1);
}

/// Evidence that stands, but the image volume goes while it is held: the marker is removed (a detach) after the turn
/// read it and before its transaction commits. Records whether each commit run under the hold succeeded.
struct DetachBeforeCommit(PathBuf, std::cell::RefCell<Vec<bool>>);

impl Standing for DetachBeforeCommit {
    fn commit(
        &self,
        commit: &mut dyn FnMut() -> Result<(), StoreError>,
    ) -> Option<Result<(), StoreError>> {
        let _ = fs::remove_file(self.0.join(".sw-images"));
        let result = commit();
        self.1.borrow_mut().push(result.is_ok());
        Some(result)
    }
}

/// With a slow or absent images drive: a retention turn reads the marker again right before it commits,
/// outside the engine's hold (so a drive that does not answer never holds the engine's lock), and again before each
/// unlink. The marker removed while the hold is held does not fail the commit under it (no read of the drive there);
/// the next transaction, which reads it first, rolls back, and no file is deleted: the pack stays for the startup sweep.
#[test]
fn a_retention_commit_reads_the_marker_before_the_hold_and_deletes_no_file_once_it_is_gone() {
    let (_dir, db, root, mut store) = temp_store();
    preview(&mut store, "front", 10 * SEC);
    store.seal_due(2 * HOUR).unwrap();
    let mut pass = store
        .retain_pass(
            &["front".to_owned()],
            &|_| Some(10 * HOUR),
            10 * HOUR,
            by_floor(),
        )
        .unwrap();
    let standing = DetachBeforeCommit(root.clone(), std::cell::RefCell::default());
    let turn = store.retain_turn_standing(&mut pass, RetainBudget::UNLIMITED, &standing);
    assert!(away(turn), "the turn went on with the marker gone");
    assert_eq!(
        standing.1.into_inner(),
        [true],
        "the marker was read under the hold"
    );
    assert_eq!(rows(&db, "packs"), 1);
    assert!(root.join("preview/front/1970-01-01/00.pack").is_file());
}

/// The two waits are told apart, an empty mount point (not mounted) from a mounted directory
/// with none of a never-verified store's pictures, and the owner's trust ends the second: the survey counts the
/// store's packs there, missing and short, and trusting writes the marker, after which repair runs.
#[test]
fn a_stuck_store_is_told_apart_from_an_unmounted_one_and_trust_resolves_it() {
    let (_dir, db, root, mut store) = temp_store();
    preview(&mut store, "front", 10 * SEC);
    preview(&mut store, "front", HOUR + 10 * SEC);
    preview(&mut store, "back", 10 * SEC);
    drop(store);
    unmark(&root, &db);
    let away_dir = volume_away(&root);
    let mut store = AnalysisStore::open(&db, &root).unwrap();
    assert!(!store.check_image_volume().unwrap());
    assert_eq!(
        store.image_directory_state().unwrap(),
        ImageDirectory::NotMounted
    );
    drop(store);

    // Mounted, with one pack gone and the others cut short: no evidence, so the store is stuck.
    volume_back(&root, &away_dir);
    fs::remove_file(root.join("preview/front/1970-01-01/00.pack")).unwrap();
    for pack in [
        "preview/front/1970-01-01/01.pack",
        "preview/back/1970-01-01/00.pack",
    ] {
        fs::write(root.join(pack), b"x").unwrap();
    }
    let mut store = AnalysisStore::open(&db, &root).unwrap();
    assert!(!store.check_image_volume().unwrap());
    let state = store.image_directory_state().unwrap();
    assert_eq!(
        state,
        ImageDirectory::NotVerified {
            verified_once: false
        }
    );
    assert!(state.explain(&root).unwrap().contains("images trust"));
    let survey = store.survey_image_directory().unwrap();
    assert_eq!(
        (survey.marker, survey.present, survey.missing, survey.short),
        (None, 0, 1, 2)
    );

    store.trust_image_directory().unwrap();
    assert!(store.image_volume().unwrap().is_present());
    assert_eq!(
        store.image_directory_state().unwrap(),
        ImageDirectory::Verified
    );
    let repaired = store.repair_packs().unwrap();
    assert_eq!(repaired.missing_files, 1);
}
