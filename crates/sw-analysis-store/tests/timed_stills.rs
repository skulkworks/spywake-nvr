use rusqlite::Connection;
use std::fs;
use sw_analysis_store::{
    AnalysisStore, Image, ImageRoot, RetainBudget, TimedAppendOutcome, TimedStillEntry,
    TimedStillsSummary, TimedStore,
};
use tempfile::TempDir;

const SEC: i64 = 1_000_000;
const HOUR: i64 = 3_600 * SEC;
const DAY: i64 = 86_400 * SEC;

fn img(width: u16, height: u16, bytes: &[u8]) -> Image {
    Image {
        width,
        height,
        bytes: bytes.to_vec(),
    }
}

/// The analysis database schema is exactly what its schema files build
/// (comparing `sqlite_master` directly against schema.sql..schema-N.sql) and holds no timed-still
/// tables; timed stills live in their own schema-1 database and `timed/` pack subtree. When a
/// package adds a schema file, add it here and raise the expected version.
#[test]
fn analysis_database_schema_matches_its_schema_files_and_holds_no_timed_stills() {
    let dir = TempDir::new().unwrap();
    let live_db = dir.path().join("analysis.sqlite");
    let ref_db = dir.path().join("ref-schema.sqlite");
    let root = dir.path().join("analysis");

    let store = AnalysisStore::open(&live_db, &root).unwrap();
    drop(store);

    // Build a reference database directly from schema.sql..schema-11.sql.
    let ref_conn = Connection::open(&ref_db).unwrap();
    ref_conn
        .execute_batch(include_str!("../src/schema.sql"))
        .unwrap();
    ref_conn
        .execute(
            "INSERT INTO meta(singleton, schema_version) VALUES (1, 1)",
            [],
        )
        .unwrap();
    ref_conn
        .execute_batch(include_str!("../src/schema-2.sql"))
        .unwrap();
    ref_conn
        .execute_batch(include_str!("../src/schema-3.sql"))
        .unwrap();
    ref_conn
        .execute_batch(include_str!("../src/schema-4.sql"))
        .unwrap();
    ref_conn
        .execute_batch(include_str!("../src/schema-5.sql"))
        .unwrap();
    ref_conn
        .execute_batch(include_str!("../src/schema-6.sql"))
        .unwrap();
    ref_conn
        .execute_batch(include_str!("../src/schema-7.sql"))
        .unwrap();
    ref_conn
        .execute_batch(include_str!("../src/schema-8.sql"))
        .unwrap();
    ref_conn
        .execute_batch(include_str!("../src/schema-9.sql"))
        .unwrap();
    ref_conn
        .execute_batch(include_str!("../src/schema-10.sql"))
        .unwrap();
    ref_conn
        .execute_batch(include_str!("../src/schema-11.sql"))
        .unwrap();
    // Additions that need no version.
    ref_conn
        .execute_batch(include_str!("../src/search.sql"))
        .unwrap();
    ref_conn
        .execute_batch(include_str!("../src/later.sql"))
        .unwrap();
    ref_conn
        .execute_batch(include_str!("../src/movement.sql"))
        .unwrap();
    ref_conn
        .execute(
            "UPDATE meta SET schema_version = 11 WHERE singleton = 1",
            [],
        )
        .unwrap();

    let dump = |conn: &Connection| -> Vec<(String, String, String, Option<String>)> {
        let mut stmt = conn
            .prepare(
                "SELECT type, name, tbl_name, sql
                 FROM sqlite_master
                 WHERE name NOT LIKE 'sqlite_%'
                 ORDER BY type, name",
            )
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };

    let live_conn = Connection::open(&live_db).unwrap();
    let live = dump(&live_conn);
    assert!(
        live.iter()
            .all(|(_, name, table, _)| !name.contains("timed") && !table.contains("timed")),
        "the analysis database must hold no timed-still objects: {live:?}"
    );
    assert_eq!(live, dump(&ref_conn));
    let version: i64 = live_conn
        .query_row(
            "SELECT schema_version FROM meta WHERE singleton = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(version, 11);
}

#[test]
fn append_read_nearest_range_and_summary_work_independently_of_analysis_store() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("timed-stills.sqlite");
    let root = dir.path().join("analysis");
    let mut store = TimedStore::open(&db, &root).unwrap();

    assert_eq!(
        store
            .append_timed_still(
                "cam-a",
                30 * SEC,
                img(1920, 1080, b"still-30"),
                "image/webp"
            )
            .unwrap(),
        TimedAppendOutcome::Stored
    );
    assert_eq!(
        store
            .append_timed_still(
                "cam-a",
                60 * SEC,
                img(1920, 1080, b"still-60!!"),
                "image/webp"
            )
            .unwrap(),
        TimedAppendOutcome::Stored
    );
    assert_eq!(
        store
            .append_timed_still("cam-a", 90 * SEC, img(1280, 720, b"still-90"), "image/webp")
            .unwrap(),
        TimedAppendOutcome::Stored
    );
    assert_eq!(
        store
            .append_timed_still("cam-b", 60 * SEC, img(1920, 1080, b"cam-b"), "image/webp")
            .unwrap(),
        TimedAppendOutcome::Stored
    );

    let reader = store.reader().unwrap();
    let s60 = reader.timed_still_at("cam-a", 60 * SEC).unwrap().unwrap();
    assert_eq!((s60.at_us, s60.width, s60.height), (60 * SEC, 1920, 1080));
    assert_eq!(s60.bytes, b"still-60!!");
    assert_eq!(reader.timed_still_at("cam-a", 61 * SEC).unwrap(), None);

    let tie = reader
        .timed_still_nearest("cam-a", 45 * SEC, 30 * SEC)
        .unwrap()
        .unwrap();
    assert_eq!(tie.at_us, 30 * SEC, "tie chooses earlier still");
    let closer_after = reader
        .timed_still_nearest("cam-a", 46 * SEC, 30 * SEC)
        .unwrap()
        .unwrap();
    assert_eq!(closer_after.at_us, 60 * SEC);
    assert_eq!(
        reader
            .timed_still_nearest("cam-a", 130 * SEC, 30 * SEC)
            .unwrap(),
        None
    );

    let (page1, more1) = reader
        .timed_stills_range("cam-a", 30 * SEC, 90 * SEC, 1)
        .unwrap();
    assert_eq!(
        page1,
        vec![TimedStillEntry {
            at_us: 30 * SEC,
            width: 1920,
            height: 1080,
        }]
    );
    assert!(more1);
    let (page2, more2) = reader
        .timed_stills_range("cam-a", 30 * SEC + 1, 90 * SEC, 10)
        .unwrap();
    assert_eq!(
        page2,
        vec![TimedStillEntry {
            at_us: 60 * SEC,
            width: 1920,
            height: 1080,
        }]
    );
    assert!(!more2);

    let summary = reader.timed_stills_summary().unwrap();
    assert_eq!(
        summary.get("cam-a"),
        Some(&TimedStillsSummary {
            count: 3,
            bytes: (b"still-30".len() + b"still-60!!".len() + b"still-90".len()) as u64,
            newest_us: Some(90 * SEC),
        })
    );
    assert_eq!(
        summary.get("cam-b"),
        Some(&TimedStillsSummary {
            count: 1,
            bytes: b"cam-b".len() as u64,
            newest_us: Some(60 * SEC),
        })
    );
    assert_eq!(
        reader.picture_bytes().unwrap(),
        (b"still-30".len() + b"still-60!!".len() + b"still-90".len() + b"cam-b".len()) as u64
    );
    assert_eq!(
        reader.camera_picture_bytes("cam-b").unwrap(),
        b"cam-b".len() as u64
    );
}

#[test]
fn upkeep_batch_recomputes_totals_fresh_each_turn_and_never_over_prunes_when_footage_returns() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("timed-stills.sqlite");
    let root = dir.path().join("analysis");
    let mut store = TimedStore::open(&db, &root).unwrap();

    // Four sealed hourly packs of 100 bytes each (total 400 bytes), cap = 200 bytes.
    let payload = vec![7u8; 100];
    for hour in 0..4 {
        store
            .append_timed_still(
                "cam-a",
                hour * HOUR + 10 * SEC,
                img(640, 360, &payload),
                "image/webp",
            )
            .unwrap();
    }
    store.seal_due(10 * HOUR).unwrap();

    // First batch removes at most 1 pack (budget.packs = 1): hour 0 goes, total = 300 > 200.
    let more = store
        .upkeep_batch(
            10 * HOUR,
            &[],
            Some(200),
            RetainBudget {
                rows: 100,
                packs: 1,
            },
        )
        .unwrap();
    assert!(more, "still over cap after batch 1");

    // Between batches, footage returns and age deletion removes hour 1 (bringing total to 200 == cap).
    // Next batch with age floor at hour 2 removes hour 1; recomputing SUM(bytes) fresh sees 200 <= 200
    // and must NOT delete hour 2 or hour 3!
    let more2 = store
        .upkeep_batch(
            10 * HOUR,
            &[("cam-a".to_owned(), 2 * HOUR)],
            Some(200),
            RetainBudget {
                rows: 100,
                packs: 8,
            },
        )
        .unwrap();
    assert!(!more2);

    let reader = store.reader().unwrap();
    assert_eq!(reader.picture_bytes().unwrap(), 200);
    assert_eq!(reader.timed_still_at("cam-a", 10 * SEC).unwrap(), None);
    assert_eq!(
        reader.timed_still_at("cam-a", HOUR + 10 * SEC).unwrap(),
        None
    );
    assert!(
        reader
            .timed_still_at("cam-a", 2 * HOUR + 10 * SEC)
            .unwrap()
            .is_some()
    );
    assert!(
        reader
            .timed_still_at("cam-a", 3 * HOUR + 10 * SEC)
            .unwrap()
            .is_some()
    );
}

#[test]
fn remove_camera_purges_timed_stills_and_relocate_moves_them_cleanly() {
    let dir = TempDir::new().unwrap();
    let analysis_db = dir.path().join("analysis.sqlite");
    let timed_db = dir.path().join("timed-stills.sqlite");
    let root = dir.path().join("analysis");
    let mut analysis = AnalysisStore::open(&analysis_db, &root).unwrap();
    let mut timed = TimedStore::open(&timed_db, &root).unwrap();

    analysis
        .append_preview("cam-b", 30 * SEC, img(320, 180, b"prev-b"), "image/webp")
        .unwrap();
    timed
        .append_timed_still("cam-a", 30 * SEC, img(1920, 1080, b"still-a"), "image/webp")
        .unwrap();
    timed
        .append_timed_still("cam-b", 30 * SEC, img(1920, 1080, b"still-b"), "image/webp")
        .unwrap();
    assert!(root.join("timed/cam-a/1970-01-01/00.pack").is_file());
    assert!(root.join("timed/cam-b/1970-01-01/00.pack").is_file());

    // AnalysisStore repair never touches timed/ and TimedStore repair never touches preview/.
    let analysis_repair = analysis.repair_packs().unwrap();
    assert_eq!(analysis_repair.orphan_files, 0);
    assert!(root.join("timed/cam-a/1970-01-01/00.pack").is_file());
    let timed_repair = timed.repair_packs().unwrap();
    assert_eq!(timed_repair.orphan_files, 0);
    assert!(root.join("preview/cam-b/1970-01-01/00.pack").is_file());

    // Removing cam-a purges its rows and directory, leaving cam-b intact.
    let removed = timed.remove_camera("cam-a").unwrap();
    assert_eq!(removed.timed_stills, 1);
    assert_eq!(removed.packs, 1);
    assert!(!root.join("timed/cam-a").exists());
    assert!(root.join("timed/cam-b/1970-01-01/00.pack").is_file());

    // Further appends for removed cam-a are ignored.
    assert_eq!(
        timed
            .append_timed_still("cam-a", 60 * SEC, img(1920, 1080, b"late"), "image/webp")
            .unwrap(),
        TimedAppendOutcome::Closed
    );
    assert!(!root.join("timed/cam-a").exists());

    // Relocate both analysis and timed packs to a new images directory.
    let dest = dir.path().join("images");
    assert!(analysis.unsound_packs().unwrap().is_empty());
    assert!(timed.unsound_packs().unwrap().is_empty());
    analysis.stage_move(&dest, None).unwrap();
    let a_copied = analysis.copy_images(&dest, None).unwrap();
    let t_copied = timed.copy_images(&dest, None).unwrap();
    assert_eq!(a_copied.packs, 1);
    assert_eq!(t_copied.packs, 1);
    drop(analysis);
    drop(timed);

    let mut moved_timed = TimedStore::open_images(&timed_db, &ImageRoot::data(&dest)).unwrap();
    let mut moved_analysis =
        AnalysisStore::open_images(&analysis_db, &ImageRoot::data(&dest)).unwrap();
    assert!(moved_timed.check_image_volume().unwrap());
    assert!(moved_analysis.check_image_volume().unwrap());
    let t_clean = moved_timed.remove_images_from(&root).unwrap();
    let a_clean = moved_analysis.remove_images_from(&root).unwrap();
    assert_eq!(t_clean.packs, 1);
    assert_eq!(a_clean.packs, 1);
    assert_eq!(a_clean.left, 0);
    assert!(!root.join("timed").exists());
    assert_eq!(
        moved_timed
            .reader()
            .unwrap()
            .timed_still_at("cam-b", 30 * SEC)
            .unwrap()
            .unwrap()
            .bytes,
        b"still-b"
    );
    assert_eq!(
        moved_analysis
            .reader()
            .unwrap()
            .preview_at("cam-b", 30 * SEC, 0)
            .unwrap()
            .unwrap()
            .bytes,
        b"prev-b"
    );
}

#[test]
fn duplicate_append_at_same_time_keeps_first_image_and_pack_length() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("timed-stills.sqlite");
    let root = dir.path().join("analysis");
    let mut store = TimedStore::open(&db, &root).unwrap();

    assert_eq!(
        store
            .append_timed_still("cam-a", 30 * SEC, img(1920, 1080, b"first"), "image/webp")
            .unwrap(),
        TimedAppendOutcome::Stored
    );
    let pack = root.join("timed/cam-a/1970-01-01/00.pack");
    assert_eq!(fs::metadata(&pack).unwrap().len(), 5);

    assert_eq!(
        store
            .append_timed_still(
                "cam-a",
                30 * SEC,
                img(1280, 720, b"second-different-bytes"),
                "image/webp",
            )
            .unwrap(),
        TimedAppendOutcome::Duplicate
    );
    assert_eq!(fs::metadata(&pack).unwrap().len(), 5);
    let reader = store.reader().unwrap();
    let exact = reader.timed_still_at("cam-a", 30 * SEC).unwrap().unwrap();
    assert_eq!(exact.bytes, b"first");
    assert_eq!((exact.width, exact.height), (1920, 1080));
    assert_eq!(reader.picture_bytes().unwrap(), 5);
}

#[test]
fn repair_packs_handles_orphans_tails_and_pack_truncated_inside_last_committed_image() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("timed-stills.sqlite");
    let root = dir.path().join("analysis");
    let mut store = TimedStore::open(&db, &root).unwrap();

    let first = b"first-still-data"; // 16 bytes
    let second = b"second-still-payload"; // 20 bytes
    store
        .append_timed_still("cam-a", 30 * SEC, img(1920, 1080, first), "image/webp")
        .unwrap();
    store
        .append_timed_still("cam-a", 60 * SEC, img(1920, 1080, second), "image/webp")
        .unwrap();
    let pack = root.join("timed/cam-a/1970-01-01/00.pack");
    assert_eq!(fs::metadata(&pack).unwrap().len(), 36);

    // Cut the pack file inside the second committed image (16 + 8 = 24 bytes) and drop an orphan.
    let file = fs::OpenOptions::new().write(true).open(&pack).unwrap();
    file.set_len(24).unwrap();
    drop(file);
    let orphan = root.join("timed/cam-a/1970-01-01/01.pack");
    fs::write(&orphan, b"orphan").unwrap();

    let report = store.repair_packs().unwrap();
    assert_eq!(report.rows_past_end, 1);
    assert_eq!(report.tail_bytes, 8);
    assert_eq!(report.orphan_files, 1);
    assert_eq!(fs::metadata(&pack).unwrap().len(), 16);
    assert!(!orphan.exists());

    let reader = store.reader().unwrap();
    assert_eq!(
        reader
            .timed_still_at("cam-a", 30 * SEC)
            .unwrap()
            .unwrap()
            .bytes,
        first
    );
    assert_eq!(reader.timed_still_at("cam-a", 60 * SEC).unwrap(), None);
    assert_eq!(reader.picture_bytes().unwrap(), 16);

    // A subsequent append lands cleanly after the trimmed end.
    assert_eq!(
        store
            .append_timed_still("cam-a", 90 * SEC, img(1920, 1080, b"third"), "image/webp")
            .unwrap(),
        TimedAppendOutcome::Stored
    );
    assert_eq!(fs::metadata(&pack).unwrap().len(), 21);
    assert_eq!(
        store
            .reader()
            .unwrap()
            .timed_still_at("cam-a", 90 * SEC)
            .unwrap()
            .unwrap()
            .bytes,
        b"third"
    );
    let _ = DAY;
}

/// Schema 2 counts a pack's stills in its row: an older database is counted once as it is opened, and the counts follow
/// the stills added and removed after that.
#[test]
fn a_schema_1_database_is_upgraded_with_its_stills_counted() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("timed-stills.sqlite");
    let old = Connection::open(&db).unwrap();
    old.execute_batch(include_str!("../src/timed-schema.sql"))
        .unwrap();
    old.execute_batch(
        "INSERT INTO meta(singleton, schema_version) VALUES (1, 1);
         INSERT INTO timed_identity(singleton, id) VALUES (1, 'store');
         INSERT INTO timed_packs(id, camera, path, first_us, last_us, bytes)
             VALUES (1, 'cam-a', 'timed/cam-a/1970-01-01/01.pack', 3600000000, 3601000000, 20);
         INSERT INTO timed_stills VALUES ('cam-a', 3600000000, 1, 0, 10, 640, 360, 'image/webp'),
             ('cam-a', 3601000000, 1, 10, 10, 640, 360, 'image/webp');",
    )
    .unwrap();
    drop(old);

    let mut store = TimedStore::open(&db, &dir.path().join("analysis")).unwrap();
    let reader = store.reader().unwrap();
    let summary = |count, bytes, newest_us| TimedStillsSummary {
        count,
        bytes,
        newest_us,
    };
    let of = |camera: &str| reader.timed_stills_summary().unwrap().get(camera).copied();
    assert_eq!(of("cam-a"), Some(summary(2, 20, Some(3_601 * SEC))));

    for at in [10 * SEC, 20 * SEC, 30 * SEC] {
        store
            .append_timed_still("cam-b", at, img(640, 360, b"still"), "image/webp")
            .unwrap();
    }
    let budget = RetainBudget { rows: 9, packs: 9 };
    store
        .upkeep_batch(40 * SEC, &[("cam-b".to_owned(), 25 * SEC)], None, budget)
        .unwrap();
    assert_eq!(of("cam-b"), Some(summary(1, 15, Some(30 * SEC))));
}
