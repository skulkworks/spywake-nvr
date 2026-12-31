//! The running record of movement: what is written is found again by where and when, it goes with its camera's events,
//! and a server that doesn't know it leaves it alone.
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};
use std::time::Instant;
use sw_analysis_store::{AnalysisStore, RetentionLimits, WriteOp};
use sw_geom::CellMask;
use tempfile::TempDir;

const SEC: i64 = 1_000_000;
const MINUTE: i64 = 60 * SEC;
const DAY: i64 = 1_440 * MINUTE;
/// A minute's start.
const T0: i64 = 28_000_000 * MINUTE;

fn open() -> (TempDir, PathBuf, AnalysisStore) {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("analysis.sqlite");
    let store = AnalysisStore::open(&db, &dir.path().join("analysis")).unwrap();
    (dir, db, store)
}

fn squares(set: &[(u16, u16)]) -> CellMask {
    let mut mask = CellMask::empty(20, 12);
    set.iter().for_each(|&(c, r)| mask.set(c, r, true));
    mask
}

fn moved(camera: &str, at_us: i64, set: &[(u16, u16)]) -> WriteOp {
    WriteOp::Movement {
        camera: camera.into(),
        at_us,
        squares: squares(set),
    }
}

/// The seconds from `T0` in which one of `set` moved on `camera`, newest first.
fn found(store: &AnalysisStore, camera: &str, set: &[(u16, u16)]) -> Vec<i64> {
    let reader = store.reader().unwrap();
    let seconds = reader.moved_seconds(camera, 0, i64::MAX, &squares(set), 1_000);
    seconds.unwrap().iter().map(|at| (at - T0) / SEC).collect()
}

fn rows(db: &Path) -> i64 {
    let db = Connection::open(db).unwrap();
    db.query_row("SELECT count(*) FROM movement", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn a_second_is_whole_over_writes_minutes_restarts_and_a_clock_set_back() {
    let (dir, db, mut store) = open();
    store
        .apply(vec![
            moved("a", T0 + 58 * SEC, &[(1, 1)]),
            moved("a", T0 + 59 * SEC + 900_000, &[(2, 2)]),
            moved("a", T0 + 60 * SEC, &[(2, 2)]),
            // Nothing moved: no second, and no minute.
            moved("a", T0 + 200 * SEC, &[]),
        ])
        .unwrap();
    assert_eq!(rows(&db), 2);
    drop(store);
    // Another start of the server, its clock two seconds back: it adds to the seconds that are there.
    let mut store = AnalysisStore::open(&db, &dir.path().join("analysis")).unwrap();
    store
        .apply(vec![
            moved("a", T0 + 58 * SEC + 1, &[(3, 3)]),
            moved("a", T0 + 57 * SEC, &[(3, 3)]),
        ])
        .unwrap();
    assert_eq!(found(&store, "a", &[(1, 1)]), [58]);
    assert_eq!(found(&store, "a", &[(2, 2)]), [60, 59]);
    assert_eq!(found(&store, "a", &[(3, 3)]), [58, 57]);
    let all = [(1, 1), (2, 2), (3, 3)];
    assert_eq!(found(&store, "a", &all), [60, 59, 58, 57]);

    // A damaged minute is passed over, and begun again by the next write.
    Connection::open(&db)
        .unwrap()
        .execute(
            "UPDATE movement SET seconds = x'0102' WHERE minute_us = ?1",
            [T0],
        )
        .unwrap();
    assert_eq!(found(&store, "a", &all), [60]);
    store.apply(vec![moved("a", T0 + SEC, &[(1, 1)])]).unwrap();
    assert_eq!(found(&store, "a", &all), [60, 1]);
}

#[test]
fn the_read_keeps_to_the_squares_the_span_the_camera_and_the_limit() {
    let (_dir, _db, mut store) = open();
    // Every second of three minutes: the last row of squares on even ones, the first on odd ones.
    let ops = (0..180).map(|s| moved("a", T0 + s * SEC, &[(19, if s % 2 == 0 { 11 } else { 0 })]));
    store.apply(ops.collect()).unwrap();
    store.apply(vec![moved("b", T0, &[(5, 5)])]).unwrap();
    assert_eq!(found(&store, "a", &[(19, 11)]).len(), 90);
    assert_eq!(found(&store, "a", &[(18, 11), (0, 0), (5, 5)]), [0_i64; 0]);
    assert_eq!(found(&store, "b", &[(5, 5)]), [0]);
    assert_eq!(found(&store, "a", &[]), [0_i64; 0]);

    let reader = store.reader().unwrap();
    let last = squares(&[(19, 11)]);
    let read = |from: i64, to: i64, limit| -> Vec<i64> {
        let seconds = reader.moved_seconds("a", T0 + from, T0 + to, &last, limit);
        seconds.unwrap().iter().map(|at| (at - T0) / SEC).collect()
    };
    // A second any part of which is in the span counts; one that starts at its end doesn't.
    assert_eq!(read(56 * SEC + 1, 62 * SEC, 9), [60, 58, 56]);
    assert_eq!(read(57 * SEC, 62 * SEC + 1, 9), [62, 60, 58]);
    // A page at a time, each going on from the last one's oldest.
    assert_eq!(read(0, 180 * SEC, 3), [178, 176, 174]);
    assert_eq!(read(0, 174 * SEC, 3), [172, 170, 168]);
    assert_eq!(read(0, 180 * SEC, 0), [0_i64; 0]);
    assert!(
        reader
            .moved_seconds("a", 0, T0, &CellMask::empty(80, 45), 9)
            .is_err()
    );
}

#[test]
fn it_goes_with_the_cameras_events_and_with_the_camera() {
    let (_dir, db, mut store) = open();
    let every_minute = |camera| (0..10).map(move |m| moved(camera, T0 + m * MINUTE, &[(1, 1)]));
    store
        .apply(every_minute("a").chain(every_minute("b")).collect())
        .unwrap();
    assert_eq!(store.cameras().unwrap(), ["a", "b"]);
    assert_eq!(store.oldest_us().unwrap(), Some(T0));

    // The footage of a now starts in its fourth minute: that one is kept whole.
    let floor = |camera: &str| {
        Some(if camera == "a" {
            T0 + 3 * MINUTE + SEC
        } else {
            T0
        })
    };
    let limits = RetentionLimits {
        preview_max_bytes: u64::MAX,
        analysis_max_age_us: 31 * DAY,
        free_bytes: None,
        free_reserve_bytes: 0,
    };
    let cameras = ["a".to_owned(), "b".to_owned()];
    let report = store.retain(&cameras, &floor, T0 + DAY, limits).unwrap();
    assert_eq!(report.movement, 3);
    assert_eq!(found(&store, "a", &[(1, 1)]).last(), Some(&180));
    assert_eq!(found(&store, "b", &[(1, 1)]).len(), 10);

    store.remove_camera("a").unwrap();
    assert_eq!(rows(&db), 10);
    // Nothing more is written for it.
    store.apply(vec![moved("a", T0, &[(1, 1)])]).unwrap();
    assert_eq!(store.cameras().unwrap(), ["b"]);
}

/// What a server from before the record does to a store that has it: it finds its own schema version, makes the tables it
/// knows where they are missing, and writes and deletes its own rows.
#[test]
fn a_store_goes_to_a_server_that_doesnt_know_it_and_back() {
    let (dir, db, mut store) = open();
    store.apply(vec![moved("a", T0, &[(1, 1)])]).unwrap();
    drop(store);
    let older = Connection::open(&db).unwrap();
    let version: i64 = older
        .query_row("SELECT schema_version FROM meta", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 11, "the record needs no version of its own");
    older
        .execute_batch(include_str!("../src/search.sql"))
        .unwrap();
    older
        .execute_batch(include_str!("../src/later.sql"))
        .unwrap();
    older
        .execute_batch("DELETE FROM incidents; DELETE FROM tracks; DELETE FROM runs;")
        .unwrap();
    drop(older);
    let store = AnalysisStore::open(&db, &dir.path().join("analysis")).unwrap();
    assert_eq!(found(&store, "a", &[(1, 1)]), [0]);
    drop(store);

    // And a store that server made gets the table at the next start.
    Connection::open(&db)
        .unwrap()
        .execute_batch("DROP TABLE movement")
        .unwrap();
    let mut store = AnalysisStore::open(&db, &dir.path().join("analysis")).unwrap();
    store.apply(vec![moved("a", T0, &[(1, 1)])]).unwrap();
    assert_eq!(found(&store, "a", &[(1, 1)]), [0]);
}

/// How long a search takes over 3 and 30 days of a camera that moved a third of the time, beside eight others, and what a
/// write costs. By hand: `cargo test --profile trial -p sw-analysis-store --test movement -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement"]
fn thirty_days_of_nine_cameras() {
    let (_dir, path, mut store) = open();
    let mut db = Connection::open(&path).unwrap();
    // Movement comes in spells of 20 seconds in every 60, wandering over the picture, a block of 3x3 squares at a time.
    let square = |s: i64| ((s / 7 % 18) as u16, (s / 13 % 10) as u16);
    let tx = db.transaction().unwrap();
    for m in 0..30 * 1_440 {
        for camera in 0..9 {
            let mut seconds = Vec::new();
            for s in 0..20 {
                let (c, r) = square(m * 60 + s + camera * 1_000);
                let block: Vec<_> = (0..9).map(|n| (c + n % 3, r + n / 3)).collect();
                seconds.push((s + m % 40) as u8);
                seconds.extend(squares(&block).to_bytes());
            }
            tx.prepare_cached("INSERT INTO movement VALUES (?1, ?2, ?3)")
                .unwrap()
                .execute(params![format!("c{camera}"), T0 + m * MINUTE, seconds])
                .unwrap();
        }
    }
    tx.commit().unwrap();
    let size = |db: &Connection| -> i64 {
        db.query_row(
            "SELECT page_count * page_size FROM pragma_page_count, pragma_page_size",
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    println!("{:.1} MB for nine cameras, 30 days", size(&db) as f64 / 1e6);
    let end = T0 + 30 * DAY;
    let nowhere = CellMask::empty(20, 12);
    let cases = [
        ("a corner square", squares(&[(19, 11)])),
        (
            "a box of 4x4",
            squares(&(0..16).map(|n| (8 + n % 4, 4 + n / 4)).collect::<Vec<_>>()),
        ),
        ("nothing asked for", nowhere),
    ];
    for days in [3, 30] {
        for (name, mask) in &cases {
            let reader = store.reader().unwrap();
            let mut n = 0;
            let mut ms: Vec<f64> = (0..5)
                .map(|_| {
                    let started = Instant::now();
                    n = reader
                        .moved_seconds("c4", end - days * DAY, end, mask, usize::MAX)
                        .unwrap()
                        .len();
                    started.elapsed().as_secs_f64() * 1e3
                })
                .collect();
            let first = ms[0];
            ms.sort_by(f64::total_cmp);
            println!(
                "{days} days, {name}: {n} seconds found, first {first:.1} ms, median {:.1} ms",
                ms[2]
            );
        }
    }
    // Two commits a second for an hour of nine cameras that never stop: what the writer does when nothing else is written.
    let started = Instant::now();
    for n in 0..7_200 {
        let ops = (0..9).map(|c| moved(&format!("c{c}"), end + n * SEC / 2, &[square(n)]));
        store.apply(ops.collect()).unwrap();
    }
    println!(
        "a commit of nine cameras' movement: {:.3} ms on average",
        started.elapsed().as_secs_f64() * 1e3 / 7_200.0
    );
}
