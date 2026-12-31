//! The vectors of events' pictures: what still needs some, how they go, and what a search finds.
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};
use std::time::Instant;
use sw_analysis_store::{
    AnalysisStore, Image, IncidentQuery, IncidentRow, NewRun, NewSnapshot, Place, RetentionLimits,
    RunId, RunKind, SearchQuery, SearchStore, StoreReader, Want, WriteOp,
};
use tempfile::TempDir;
use uuid::Uuid;

const MINUTE: i64 = 60_000_000;

struct Fixture {
    dir: TempDir,
    store: AnalysisStore,
    run: RunId,
}

impl Fixture {
    fn new() -> Fixture {
        let dir = TempDir::new().unwrap();
        let (db, images) = paths(dir.path());
        let mut store = AnalysisStore::open(&db, &images).unwrap();
        let run = store
            .live_run(NewRun {
                kind: RunKind::Live,
                model: "m@1".into(),
                model_sha256: "h".into(),
                compute: "ane".into(),
                label: None,
                started_us: 0,
            })
            .unwrap()
            .id;
        Fixture { dir, store, run }
    }

    fn search(&self) -> SearchStore {
        SearchStore::open(&paths(self.dir.path()).0).unwrap()
    }

    fn reader(&self) -> StoreReader {
        self.store.reader().unwrap()
    }

    /// An event of `camera` that starts at `start_us`, ended unless `open`, with a new picture.
    fn event(&mut self, id: u128, camera: &str, start_us: i64, open: bool) -> Uuid {
        let uuid = Uuid::from_u128(id);
        let mut row = IncidentRow {
            uuid,
            run: self.run,
            camera: camera.into(),
            kind: "object".into(),
            start_us,
            end_us: (!open).then_some(start_us + 10),
            activity_start_us: start_us,
            activity_end_us: start_us + 10,
            snapshot: None,
            motion_peak: None,
            motion_grid: None,
            detector_ran: None,
            camera_kind: None,
            topic: None,
            end_reason: None,
            tracks: vec![],
            classes: vec![],
            zones: vec![],
            region: None,
            with_person: None,
        };
        self.store
            .apply(vec![WriteOp::Incident(row.clone())])
            .unwrap();
        let picture = Uuid::new_v4();
        let still = Image {
            width: 640,
            height: 360,
            bytes: vec![1, 2, 3],
        };
        self.store
            .append_snapshot(
                NewSnapshot {
                    uuid: picture,
                    incident: uuid,
                    camera: camera.into(),
                    at_us: start_us,
                    media_type: "image/webp".into(),
                    boxes_json: "[]".into(),
                    subject: None,
                },
                vec![still],
            )
            .unwrap();
        row.snapshot = Some(picture);
        self.store.apply(vec![WriteOp::Incident(row)]).unwrap();
        uuid
    }

    fn vectors(&self) -> i64 {
        Connection::open(paths(self.dir.path()).0)
            .unwrap()
            .query_row("SELECT count(*) FROM search_vectors", [], |r| r.get(0))
            .unwrap()
    }
}

fn paths(dir: &Path) -> (PathBuf, PathBuf) {
    (dir.join("analysis.sqlite"), dir.join("analysis"))
}

/// Gives every event that waits the vectors `of` makes for it, newest first; the events in that order.
fn fill(
    store: &mut SearchStore,
    model: i64,
    now_us: i64,
    of: impl Fn(Uuid) -> Vec<Vec<i8>>,
) -> Vec<Uuid> {
    let mut done = vec![];
    loop {
        let step = store.next(model, Place::NEWEST, i64::MIN, now_us).unwrap();
        let Some(event) = step.missing else {
            assert!(step.end);
            return done;
        };
        store.put(&event, model, &of(event.uuid)).unwrap();
        done.push(event.uuid);
    }
}

#[test]
fn the_newest_event_comes_first_and_a_new_picture_makes_it_wait_again() {
    let mut f = Fixture::new();
    let old = f.event(1, "a", 10 * MINUTE, false);
    let young = f.event(2, "a", 20 * MINUTE, true);
    let new = f.event(3, "b", 15 * MINUTE, false);
    let mut s = f.search();
    let m = s.model("one").unwrap();
    assert_eq!(s.model("one").unwrap(), m);
    // The open one waits until it has been open for a minute.
    let soon = 20 * MINUTE + 1;
    assert_eq!(s.waiting(m, Place::NEWEST, soon).unwrap(), 2);
    let one = |_| vec![vec![1, 2, 3]];
    assert_eq!(fill(&mut s, m, soon, one), [new, old]);
    let later = 21 * MINUTE;
    // A picture that can't be read counts as done, and gives nothing to find.
    assert_eq!(fill(&mut s, m, later, |_| vec![]), [young]);
    let event = f.reader().searched_event(young, m).unwrap().unwrap();
    assert!(event.camera == "a" && event.wants.is_empty());
    assert_eq!(s.waiting(m, Place::NEWEST, later).unwrap(), 0);

    // A better picture: its vectors take the place of the old one's.
    f.event(1, "a", 10 * MINUTE, false);
    assert_eq!(s.waiting(m, Place::NEWEST, later).unwrap(), 1);
    let two = |_| vec![vec![3, 2, 1], vec![1, 1, 1]];
    assert_eq!(fill(&mut s, m, later, two), [old]);
    let event = f.reader().searched_event(old, m).unwrap().unwrap();
    assert_eq!(event.wants.len(), 2);
    // Not looked for before a floor, or from a place on.
    let step = s.next(9, Place::NEWEST, 16 * MINUTE, later).unwrap();
    assert_eq!(step.missing.unwrap().uuid, young);
    let step = s.next(9, step.at, 16 * MINUTE, later).unwrap();
    assert!(step.missing.is_none() && step.end);

    // Another model's are kept apart, and go without the first's.
    let other = s.model("two").unwrap();
    assert_eq!(fill(&mut s, other, later, one).len(), 3);
    s.set_complete(other).unwrap();
    let mut after = Some(0);
    while let Some(from) = after {
        after = s.drop_model(m, from).unwrap();
    }
    let left = s.models().unwrap();
    assert_eq!((left.len(), left[0].id, left[0].complete), (1, other, true));
    assert_eq!(f.vectors(), 3);
}

/// Vectors go with their event, whoever deletes it: a camera's removal, retention, and a server from before there were
/// any, which opens the store because its version is the one it knows.
#[test]
fn vectors_go_with_their_event() {
    let mut f = Fixture::new();
    for k in 0..6u8 {
        let camera = if k < 2 { "gone" } else { "kept" };
        f.event(u128::from(k) + 1, camera, i64::from(k) * MINUTE, false);
    }
    let mut s = f.search();
    let m = s.model("one").unwrap();
    fill(&mut s, m, 10 * MINUTE, |_| vec![vec![1, 2], vec![2, 1]]);
    assert_eq!(f.vectors(), 12);
    f.store.repair_packs().unwrap();
    f.store.remove_camera("gone").unwrap();
    assert_eq!(f.vectors(), 8);
    let limits = RetentionLimits {
        preview_max_bytes: u64::MAX,
        analysis_max_age_us: i64::MAX,
        free_bytes: None,
        free_reserve_bytes: 0,
    };
    let report = f
        .store
        .retain(&["kept".into()], &|_| Some(3 * MINUTE), 10 * MINUTE, limits)
        .unwrap();
    assert_eq!(report.incidents, 1);
    assert_eq!(f.vectors(), 6);

    let db = Connection::open(paths(f.dir.path()).0).unwrap();
    let version: i64 = db
        .query_row("SELECT schema_version FROM meta", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 10);
    db.execute_batch("PRAGMA foreign_keys = ON; DELETE FROM incidents;")
        .unwrap();
    assert_eq!(f.vectors(), 0);
}

/// Numbers that look random and are the same every time.
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn vector(&mut self, length: usize) -> Vec<i8> {
        (0..length)
            .map(|_| ((self.next() >> 20) % 255) as i8)
            .collect()
    }
}

fn cosine(a: &[i8], b: &[i8]) -> f64 {
    let dot = |a: &[i8], b: &[i8]| -> f64 {
        a.iter()
            .zip(b)
            .map(|(a, b)| f64::from(*a) * f64::from(*b))
            .sum()
    };
    dot(a, b) / (dot(a, a) * dot(b, b)).sqrt()
}

fn want(v: &[i8]) -> Want {
    Want::new(&v.iter().map(|n| f32::from(*n)).collect::<Vec<_>>()).unwrap()
}

/// A search gives what sorting every event by its best score would, over the events its filters allow, whether those are
/// most of the table or a few in it.
#[test]
fn a_search_finds_what_sorting_every_score_would() {
    let mut f = Fixture::new();
    let mut dice = Dice(0x9e37_79b9_7f4a_7c15);
    let mut all = std::collections::HashMap::new();
    for k in 1..=120i64 {
        let camera = if k % 40 == 0 { "rare" } else { "often" };
        let id = f.event(k as u128, camera, k * MINUTE, false);
        let vectors: Vec<_> = (0..1 + k % 3).map(|_| dice.vector(16)).collect();
        all.insert(id, (camera, vectors));
    }
    let mut s = f.search();
    let (other, m) = (s.model("other").unwrap(), s.model("one").unwrap());
    fill(&mut s, m, 200 * MINUTE, |id| all[&id].1.clone());
    fill(&mut s, other, 200 * MINUTE, |_| vec![vec![1; 16]]);
    let wants = [dice.vector(16), dice.vector(16)];
    let but = Uuid::from_u128(80);
    for cameras in [&[][..], &["rare"], &["often"], &["none"]] {
        let mut expected: Vec<(f64, Uuid)> = all
            .iter()
            .filter(|(id, (c, _))| (cameras.is_empty() || cameras.contains(c)) && **id != but)
            .map(|(id, (_, vectors))| {
                let scores = vectors
                    .iter()
                    .flat_map(|v| wants.iter().map(|w| cosine(v, w)));
                (scores.max_by(f64::total_cmp).unwrap(), *id)
            })
            .filter(|(score, _)| *score >= 0.05)
            .collect();
        expected.sort_by(|a, b| b.0.total_cmp(&a.0));
        let query = SearchQuery {
            events: IncidentQuery {
                cameras: cameras.iter().map(|c| (*c).to_owned()).collect(),
                ..IncidentQuery::default()
            },
            model: m,
            wants: wants.iter().map(|w| want(w)).collect(),
            but: Some(but),
            cut_off: 0.05,
            most: 30,
        };
        let found = f.reader().search(&query).unwrap();
        let expected: Vec<Uuid> = expected.iter().map(|e| e.1).take(30).collect();
        let found: Vec<Uuid> = found.iter().map(|e| e.0).collect();
        assert_eq!(found, expected, "{cameras:?}");
    }
    assert!(Want::new(&[0.0; 4]).is_none());
}

/// How long a search takes over 500,000 vectors of 250,000 events. By hand:
/// `cargo test --profile trial -p sw-analysis-store --test search -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement"]
fn half_a_million_vectors() {
    let f = Fixture::new();
    let mut db = Connection::open(paths(f.dir.path()).0).unwrap();
    let mut dice = Dice(42);
    let m = f.search().model("one").unwrap();
    let tx = db.transaction().unwrap();
    for id in 1..=250_000i64 {
        tx.prepare_cached(
            "INSERT INTO incidents(id, uuid, run, camera, kind, start_us, end_us, activity_start_us, activity_end_us)
             VALUES (?1, ?2, 1, ?3, 'object', ?4, ?4 + 10, ?4, ?4 + 10)",
        )
        .unwrap()
        .execute(params![id, Uuid::from_u128(id as u128).as_bytes().as_slice(), format!("c{}", id % 9), id * MINUTE])
        .unwrap();
        for part in 0..2 {
            let v = dice.vector(768);
            let norm: i64 = v.iter().map(|n| i64::from(*n).pow(2)).sum();
            let bytes: Vec<u8> = v.iter().map(|n| *n as u8).collect();
            tx.prepare_cached("INSERT INTO search_vectors VALUES (?1, ?2, ?3, 1, ?4, ?5)")
                .unwrap()
                .execute(params![id, m, part, norm, bytes])
                .unwrap();
        }
    }
    tx.commit().unwrap();
    let size: i64 = db
        .query_row(
            "SELECT sum(pgsize) FROM dbstat WHERE name = 'search_vectors'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    println!("{} bytes a vector", size / 500_000);
    let day = 1440 * MINUTE;
    let cases: [(&str, IncidentQuery); 4] = [
        ("everything", IncidentQuery::default()),
        (
            "one camera of nine",
            IncidentQuery {
                cameras: vec!["c3".into()],
                ..IncidentQuery::default()
            },
        ),
        (
            "the newest 30 days of 174",
            IncidentQuery {
                start_us: Some(250_000 * MINUTE - 30 * day),
                ..IncidentQuery::default()
            },
        ),
        (
            "one camera, one day",
            IncidentQuery {
                cameras: vec!["c3".into()],
                start_us: Some(100 * day),
                end_us: Some(101 * day),
                ..IncidentQuery::default()
            },
        ),
    ];
    let wants = vec![want(&dice.vector(768))];
    for (name, events) in cases {
        for wants in [wants.clone(), vec![wants[0].clone(); 4]] {
            let query = SearchQuery {
                events: events.clone(),
                model: m,
                wants,
                but: None,
                cut_off: 0.0,
                most: 1000,
            };
            let reader = f.reader();
            let mut ms: Vec<f64> = (0..5)
                .map(|_| {
                    let started = Instant::now();
                    reader.search(&query).unwrap();
                    started.elapsed().as_secs_f64() * 1e3
                })
                .collect();
            let first = ms[0];
            ms.sort_by(f64::total_cmp);
            let n = query.wants.len();
            println!(
                "{name}, {n} to be near: first {first:.0} ms, median {:.0} ms",
                ms[2]
            );
        }
    }
    let mut s = f.search();
    let started = Instant::now();
    println!("waiting {:?}", s.waiting(m, Place::NEWEST, i64::MAX));
    println!("counted in {:?}", started.elapsed());
    let started = Instant::now();
    let after = s.drop_model(m, 0).unwrap();
    println!("a batch dropped in {:?}", started.elapsed());
    assert!(after.is_some());
}
