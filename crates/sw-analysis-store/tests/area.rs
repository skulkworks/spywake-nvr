//! What reached an area drawn on the picture: which events, when, and the movement that became none.
use rusqlite::{Connection, params};
use std::time::Instant;
use sw_analysis_store::{
    ActivityQuery, AnalysisStore, Area, IncidentQuery, IncidentRow, NewRun, RunId, RunKind,
    SampleRow, StoreReader, Stretch, TrackRow, WriteOp, encode_chunk,
};
use sw_geom::{CellMask, Point, Polygon, Rect};
use tempfile::TempDir;
use uuid::Uuid;

const SEC: i64 = 1_000_000;
const MINUTE: i64 = 60 * SEC;
const DAY: i64 = 1_440 * MINUTE;
const T0: i64 = 28_000_000 * MINUTE;
const PERSON: u16 = 1;
const VEHICLE: u16 = 2;
const CYCLIST: u16 = 101;
const CAR: u16 = 201;

/// A read to time, giving how much it found.
type Read<'a> = &'a dyn Fn(&StoreReader) -> usize;

struct Fixture {
    dir: TempDir,
    store: AnalysisStore,
    run: RunId,
}

fn outline(x0: f32, y0: f32, x1: f32, y1: f32) -> Polygon {
    let corners = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)];
    Polygon::new(corners.map(|(x, y)| Point { x, y }).to_vec()).unwrap()
}

fn area(x0: f32, y0: f32, x1: f32, y1: f32) -> Area {
    Area::new(outline(x0, y0, x1, y1))
}

fn grid(set: &[(u16, u16)]) -> CellMask {
    let mut mask = CellMask::empty(20, 12);
    set.iter().for_each(|&(c, r)| mask.set(c, r, true));
    mask
}

/// Seconds after `T0`.
fn at(seconds: i64) -> i64 {
    T0 + seconds * SEC
}

impl Fixture {
    fn new() -> Fixture {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("analysis.sqlite");
        let mut store = AnalysisStore::open(&db, &dir.path().join("analysis")).unwrap();
        let run = store
            .live_run(NewRun {
                kind: RunKind::Live,
                model: "m@1".into(),
                model_sha256: "hash".into(),
                compute: "ane".into(),
                label: None,
                started_us: 0,
            })
            .unwrap()
            .id;
        Fixture { dir, store, run }
    }

    fn row(&self, kind: &str, from: i64, to: i64) -> IncidentRow {
        IncidentRow {
            uuid: Uuid::new_v4(),
            run: self.run,
            camera: "a".into(),
            kind: kind.into(),
            // Five seconds before and ten after, as the server's own.
            start_us: at(from - 5),
            end_us: Some(at(to + 10)),
            activity_start_us: at(from),
            activity_end_us: at(to),
            snapshot: None,
            motion_peak: None,
            motion_grid: None,
            detector_ran: None,
            camera_kind: None,
            topic: None,
            end_reason: Some("ended".into()),
            tracks: vec![],
            classes: vec![],
            zones: vec![],
            region: None,
            with_person: None,
        }
    }

    /// A track of `class` whose box stands with the middle of its foot at each `(second, x, y)`.
    fn track(&mut self, class: u16, feet: &[(i64, f32, f32)]) -> Uuid {
        let uuid = Uuid::new_v4();
        let last = feet.last().unwrap().0;
        let row = |ended: bool| TrackRow {
            uuid,
            run: self.run,
            camera: "a".into(),
            class,
            start_us: at(feet[0].0),
            last_us: at(last),
            end_us: ended.then_some(at(last)),
            end_reason: ended.then(|| "lost".into()),
            confirmed_us: Some(at(feet[0].0)),
            moved_us: Some(at(feet[0].0)),
            counted_us: None,
            stationary_since_us: None,
            max_confidence: 50_000,
            samples: 0,
        };
        let sample = |&(s, x, y): &(i64, f32, f32)| {
            let rect = Rect::new(x - 0.02, y - 0.1, 0.04, 0.1).unwrap();
            SampleRow::from_box(at(s), rect, 0.8, true, false)
        };
        let ops = vec![
            WriteOp::Track(row(false)),
            WriteOp::Samples {
                track: uuid,
                samples: feet.iter().map(sample).collect(),
            },
            WriteOp::Track(row(true)),
        ];
        self.store.apply(ops).unwrap();
        uuid
    }

    fn object(&mut self, from: i64, to: i64, tracks: &[(u16, Uuid)]) -> Uuid {
        let row = IncidentRow {
            tracks: tracks.iter().map(|t| t.1).collect(),
            classes: tracks.iter().map(|t| (t.0, sw_geom::parent(t.0))).collect(),
            ..self.row("object", from, to)
        };
        self.add(row)
    }

    fn add(&mut self, row: IncidentRow) -> Uuid {
        let uuid = row.uuid;
        self.store.apply(vec![WriteOp::Incident(row)]).unwrap();
        uuid
    }

    fn motion(&mut self, from: i64, to: i64, set: &[(u16, u16)]) -> Uuid {
        let row = IncidentRow {
            motion_grid: Some(grid(set).to_bytes()),
            ..self.row("motion", from, to)
        };
        self.add(row)
    }

    fn moved(&mut self, seconds: impl IntoIterator<Item = i64>, set: &[(u16, u16)]) {
        let op = |s| WriteOp::Movement {
            camera: "a".into(),
            at_us: at(s),
            squares: grid(set),
        };
        self.store
            .apply(seconds.into_iter().map(op).collect())
            .unwrap();
    }

    fn reader(&self) -> StoreReader {
        self.store.reader().unwrap()
    }

    /// The events that reached `area`, oldest first, with the seconds after `T0` at which they did.
    fn found(&self, area: &Area, classes: &[u16], kinds: &[&str]) -> Vec<(Uuid, f64)> {
        let query = IncidentQuery {
            ascending: true,
            ..query(area, classes, kinds)
        };
        let (page, next) = self.reader().incidents(&query).unwrap();
        assert!(next.is_none());
        page.iter()
            .map(|r| (r.row.uuid, (r.area_us.unwrap() - T0) as f64 / 1e6))
            .collect()
    }
}

fn query(area: &Area, classes: &[u16], kinds: &[&str]) -> IncidentQuery {
    IncidentQuery {
        cameras: vec!["a".into()],
        classes: classes.to_vec(),
        kinds: kinds.iter().map(|k| (*k).into()).collect(),
        area: Some(area.clone()),
        ..IncidentQuery::default()
    }
}

#[test]
fn a_track_of_the_class_has_to_have_been_there() {
    let mut f = Fixture::new();
    let left = area(0.0, 0.0, 0.3, 1.0);
    let right = area(0.7, 0.0, 1.0, 1.0);
    let person = f.track(
        PERSON,
        &[(0, 0.5, 0.5), (1, 0.2, 0.5), (2, 0.2, 0.5), (3, 0.5, 0.5)],
    );
    let car = f.track(CAR, &[(0, 0.8, 0.5), (1, 0.8, 0.5), (2, 0.5, 0.5)]);
    let both = f.object(0, 3, &[(PERSON, person), (CAR, car)]);
    let rider = f.track(CYCLIST, &[(20, 0.2, 0.5), (21, 0.2, 0.5)]);
    let ridden = f.object(20, 21, &[(CYCLIST, rider)]);

    // The second box in it settles it, as for a zone.
    assert_eq!(f.found(&left, &[], &[]), [(both, 2.0), (ridden, 21.0)]);
    assert_eq!(f.found(&right, &[], &[]), [(both, 1.0)]);
    // The event has a car, but the car wasn't on the left; a rider is a person and a vehicle.
    assert_eq!(f.found(&left, &[VEHICLE], &[]), [(ridden, 21.0)]);
    assert_eq!(
        f.found(&left, &[PERSON], &[]),
        [(both, 2.0), (ridden, 21.0)]
    );
    assert_eq!(f.found(&right, &[VEHICLE], &[]), [(both, 1.0)]);
    assert_eq!(f.found(&right, &[PERSON], &[]), []);
}

#[test]
fn an_event_counts_when_it_reaches_the_area_only_at_its_end() {
    let mut f = Fixture::new();
    let there = area(0.7, 0.0, 1.0, 1.0);
    let mut feet: Vec<_> = (0..29).map(|s| (s, 0.3, 0.5)).collect();
    // One box alone in it is no visit.
    feet[10].1 = 0.8;
    feet.extend([(29, 0.8, 0.5), (30, 0.8, 0.5)]);
    // The track goes on into the next event, still there, and one before ended without having been there.
    feet.extend((100..110).map(|s| (s, 0.8, 0.5)));
    let track = f.track(PERSON, &feet);
    f.object(0, 8, &[(PERSON, track)]);
    let last = f.object(9, 30, &[(PERSON, track)]);
    let next = f.object(100, 109, &[(PERSON, track)]);
    assert_eq!(f.found(&there, &[], &[]), [(last, 30.0), (next, 100.0)]);
}

#[test]
fn motion_goes_by_its_grid_and_the_record_says_when() {
    let mut f = Fixture::new();
    // Before the record: the event's start, five seconds before the motion.
    let before = f.motion(0, 20, &[(0, 11), (5, 5)]);
    f.moved(100..110, &[(5, 5)]);
    f.moved(107..109, &[(0, 11)]);
    let after = f.motion(100, 110, &[(0, 11), (5, 5)]);
    f.motion(200, 210, &[(5, 5)]);

    // The last row of squares is a forty-fifth of the picture tall.
    let foot = area(0.0, 0.98, 0.05, 1.0);
    assert_eq!(f.found(&foot, &[], &[]), [(before, -5.0), (after, 107.0)]);
    assert_eq!(f.found(&area(0.0, 0.92, 0.05, 0.97), &[], &[]), []);
    let middle = f.found(&area(0.25, 0.45, 0.3, 0.5), &[], &[]);
    assert_eq!(
        middle.iter().map(|f| f.1).collect::<Vec<_>>(),
        [-5.0, 100.0, 195.0]
    );
    // Classes leave plain motion out, with an area as without.
    assert_eq!(f.found(&foot, &[PERSON], &[]), []);
}

#[test]
fn left_objects_go_by_their_box_and_the_cameras_own_events_are_left_out() {
    let mut f = Fixture::new();
    let left = IncidentRow {
        region: Some(Rect::new(0.4, 0.4, 0.1, 0.1).unwrap()),
        with_person: Some(false),
        ..f.row("left_object", 10, 20)
    };
    let left = f.add(left);
    let own = IncidentRow {
        camera_kind: Some("person".into()),
        ..f.row("camera", 10, 20)
    };
    f.add(own);
    let kinds = ["object", "motion", "left_object", "camera"];
    // Its corner is enough, as part of it is what is there.
    assert_eq!(
        f.found(&area(0.2, 0.2, 0.42, 0.42), &[], &kinds),
        [(left, 10.0)]
    );
    assert_eq!(f.found(&area(0.55, 0.4, 0.8, 0.6), &[], &kinds), []);
    assert_eq!(f.found(&area(0.0, 0.0, 1.0, 1.0), &[], &["camera"]), []);
}

/// Pages of any size give what one big page does, and the counts agree with it.
#[test]
fn pages_and_counts_agree_with_the_whole() {
    let mut f = Fixture::new();
    let there = area(0.0, 0.0, 0.5, 1.0);
    for n in 0..60 {
        // Some at the same time, and every third in the area.
        let from = n / 2 * 40;
        let x = if n % 3 == 0 { 0.2 } else { 0.8 };
        let track = f.track(PERSON, &[(from, x, 0.5), (from + 1, x, 0.5)]);
        f.object(from, from + 1, &[(PERSON, track)]);
    }
    let whole = f.found(&there, &[], &[]);
    assert_eq!(whole.len(), 20);
    for limit in [1, 3, 7, 20] {
        for ascending in [true, false] {
            let mut query = IncidentQuery {
                ascending,
                limit,
                ..query(&there, &[], &[])
            };
            let mut paged = Vec::new();
            loop {
                let (page, next) = f.reader().incidents(&query).unwrap();
                paged.extend(page.iter().map(|r| r.row.uuid));
                query.cursor = next;
                if next.is_none() {
                    break;
                }
                assert_eq!(page.len(), limit as usize);
            }
            if !ascending {
                paged.reverse();
            }
            assert_eq!(paged, whole.iter().map(|f| f.0).collect::<Vec<_>>());
        }
    }
    let activity = f
        .reader()
        .activity(&ActivityQuery {
            cameras: vec!["a".into()],
            classes: vec![],
            zones: vec![],
            kinds: vec![],
            start_us: at(-60),
            end_us: at(1_800),
            resolution_us: 1_860 * SEC,
            now_us: at(1_800),
            area: Some(there.clone()),
        })
        .unwrap();
    assert_eq!(activity[0].1[0].count, 20);
    let day = jiff::Timestamp::from_microsecond(T0).unwrap();
    let day = jiff::tz::TimeZone::UTC.to_datetime(day).date();
    let (from, to) = (day.yesterday().unwrap(), day.tomorrow().unwrap());
    let utc = jiff::tz::TimeZone::UTC;
    let cameras = ["a".to_owned()];
    let days = f
        .reader()
        .activity_days(&cameras, &[], &[], &[], from, to, &utc, Some(&there))
        .unwrap();
    assert_eq!(days.iter().map(|d| d.count).sum::<u32>(), 20);
}

#[test]
fn movement_is_told_in_stretches_that_say_whether_an_event_has_them() {
    let mut f = Fixture::new();
    let there = area(0.0, 0.0, 0.2, 0.3);
    assert_eq!(f.reader().movement_from("a").unwrap(), None);
    let all = |f: &Fixture, limit| f.reader().movement("a", &there, i64::MIN, i64::MAX, limit);
    assert_eq!(all(&f, 9).unwrap(), (vec![], false));

    // Thirty seconds' pause is one stretch, 31 are two; elsewhere is nowhere.
    f.moved([10, 11, 42, 74], &[(1, 1)]);
    f.moved(0..100, &[(10, 10)]);
    // Movement on both sides of an event that reached the area, and in one that didn't.
    f.moved(DAY / SEC - 60..DAY / SEC + 60, &[(1, 1)]);
    f.motion(DAY / SEC - 10, DAY / SEC + 10, &[(1, 1)]);
    f.motion(DAY / SEC + 40, DAY / SEC + 50, &[(10, 10)]);
    let stretch = |from, to, in_event| Stretch {
        start_us: at(from),
        end_us: at(to),
        in_event,
    };
    let d = DAY / SEC;
    let whole = [
        stretch(d + 20, d + 60, false),
        stretch(d - 15, d + 20, true),
        stretch(d - 60, d - 15, false),
        stretch(74, 75, false),
        stretch(10, 43, false),
    ];
    assert_eq!(all(&f, 9).unwrap(), (whole.to_vec(), false));
    assert_eq!(all(&f, 5).unwrap(), (whole.to_vec(), false));
    assert_eq!(f.reader().movement_from("a").unwrap(), Some(T0));

    for limit in 1..5 {
        let (mut paged, mut until) = (Vec::new(), i64::MAX);
        loop {
            let page = f.reader().movement("a", &there, i64::MIN, until, limit);
            let (page, more) = page.unwrap();
            until = page.last().unwrap().start_us;
            paged.extend(page);
            if !more {
                break;
            }
        }
        assert_eq!(paged, whole);
    }
    // A second belongs to the range it starts in.
    let some = f
        .reader()
        .movement("a", &there, at(11), at(d - 58), 9)
        .unwrap()
        .0;
    assert_eq!(
        some,
        [
            stretch(d - 60, d - 58, false),
            whole[3],
            stretch(11, 43, false)
        ]
    );
}

/// How long the reads take on a store the size the search plan measures: nine cameras, 30 days and 250,000 events, a
/// third of all seconds with movement, three parked cars on the camera asked about. By hand:
/// `cargo test --profile trial -p sw-analysis-store --test area -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement"]
fn a_month_of_nine_cameras() {
    let f = Fixture::new();
    let mut db = Connection::open(f.dir.path().join("analysis.sqlite")).unwrap();
    let mut n: u64 = 7;
    let mut dice = move || {
        n = n
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (n >> 40) as f32 / (1u64 << 24) as f32
    };
    let mut place = move || (0.05 + 0.9 * dice(), 0.15 + 0.8 * dice(), dice(), dice());
    let tx = db.transaction().unwrap();
    let mut id = 0i64;
    let track = |id: i64, camera: &str, from: i64, boxes: &[(i64, f32, f32)]| {
        tx.prepare_cached(
            "INSERT INTO tracks(id, uuid, run, camera, class, start_us, last_us, end_us, max_confidence, samples)
             VALUES (?1, ?2, 1, ?3, 1, ?4, ?5, ?5, 1, 0)",
        )
        .unwrap()
        .execute(params![id, Uuid::new_v4().as_bytes().as_slice(), camera, from, boxes.last().unwrap().0])
        .unwrap();
        for chunk in boxes.chunks(256) {
            let rows: Vec<SampleRow> = chunk
                .iter()
                .map(|&(t, x, y)| {
                    let rect = Rect::new(x - 0.02, y - 0.1, 0.04, 0.1).unwrap();
                    SampleRow::from_box(t, rect, 0.8, true, false)
                })
                .collect();
            tx.prepare_cached("INSERT INTO sample_chunks VALUES (?1, ?2, ?3, ?4, ?5)")
                .unwrap()
                .execute(params![
                    id,
                    chunk[0].0,
                    chunk.last().unwrap().0,
                    chunk.len() as i64,
                    encode_chunk(chunk[0].0, &rows).unwrap()
                ])
                .unwrap();
        }
    };
    for c in 0..9 {
        let camera = format!("c{c}");
        for e in 0..27_780 {
            id += 1;
            // Every 93 seconds, a third of them object events with two tracks of 12 seconds at 10 a second.
            let from = T0 + e * 30 * DAY / 27_780;
            let object = e % 3 == 0;
            let (x, y, _, _) = place();
            let col = (x * 20.0) as u16;
            let row = (y * 11.0) as u16;
            let moved = grid(&[(col, row), (col.saturating_sub(1), row), (col, row + 1)]);
            tx.prepare_cached(
                "INSERT INTO incidents(id, uuid, run, camera, kind, start_us, end_us, activity_start_us, activity_end_us, motion_grid)
                 VALUES (?1, ?2, 1, ?3, ?4, ?5 - 5000000, ?5 + 22000000, ?5, ?5 + 12000000, ?6)",
            )
            .unwrap()
            .execute(params![id, Uuid::new_v4().as_bytes().as_slice(), camera, if object { "object" } else { "motion" }, from, (!object).then(|| moved.to_bytes())])
            .unwrap();
            if object {
                for t in 0..2 {
                    let (x0, y0, x1, y1) = place();
                    let (x1, y1) = (0.05 + 0.9 * x1, 0.15 + 0.8 * y1);
                    let step = |i: i64| {
                        let p = i as f32 / 120.0;
                        (from + i * SEC / 10, x0 + (x1 - x0) * p, y0 + (y1 - y0) * p)
                    };
                    let boxes: Vec<_> = (0..120).map(step).collect();
                    track(id * 4 + t, &camera, from, &boxes);
                    tx.prepare_cached("INSERT INTO incident_tracks VALUES (?1, ?2)")
                        .unwrap()
                        .execute([id, id * 4 + t])
                        .unwrap();
                }
            }
        }
        for m in 0..30 * 1_440 {
            let (x, y, _, _) = place();
            let mut seconds = Vec::new();
            for s in 0..20 {
                seconds.push(s + (m % 40) as u8);
                seconds.extend(grid(&[((x * 20.0) as u16, (y * 11.0) as u16)]).to_bytes());
            }
            tx.prepare_cached("INSERT INTO movement VALUES (?1, ?2, ?3)")
                .unwrap()
                .execute(params![camera, T0 + m * MINUTE, seconds])
                .unwrap();
        }
    }
    // Three cars parked for the month on one camera, each in an event a day.
    for car in 0..3 {
        let track_id = 10_000_000 + car;
        let boxes: Vec<_> = (0..30 * 17_280)
            .map(|i| (T0 + i * 5 * SEC, 0.3 + 0.2 * car as f32, 0.6))
            .collect();
        track(track_id, "c4", T0, &boxes);
        tx.prepare_cached(
            "INSERT INTO incident_tracks SELECT id, ?1 FROM incidents WHERE camera = 'c4' AND kind = 'object' AND id % 309 = ?2",
        )
        .unwrap()
        .execute([track_id, car])
        .unwrap();
    }
    tx.commit().unwrap();
    let plan: Vec<String> = db
        .prepare("EXPLAIN QUERY PLAN SELECT i.id FROM incidents i JOIN runs r ON r.id = i.run WHERE r.kind = 'live' AND i.camera IN ('c4') AND i.kind IN ('object', 'motion') ORDER BY i.start_us DESC, i.id DESC LIMIT -1")
        .unwrap()
        .query_map([], |r| r.get(3))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    println!("{plan:?}");
    let mb = std::fs::metadata(f.dir.path().join("analysis.sqlite"))
        .unwrap()
        .len()
        / 1_000_000;
    println!("{mb} MB");
    let end = T0 + 30 * DAY;
    let round: Vec<Point> = (0..64)
        .map(|n| f64::from(n) / 64.0 * std::f64::consts::TAU)
        .map(|a| Point {
            x: (0.8 + 0.1 * a.cos()) as f32,
            y: (0.3 + 0.1 * a.sin()) as f32,
        })
        .collect();
    let areas = [
        ("a box of a fifth each way", area(0.4, 0.4, 0.6, 0.6)),
        ("a corner nothing walks in", area(0.0, 0.0, 0.04, 0.1)),
        ("64 points", Area::new(Polygon::new(round).unwrap())),
    ];
    for (name, there) in &areas {
        for days in [1, 30] {
            let from = end - days * DAY;
            let list = IncidentQuery {
                cameras: vec!["c4".into()],
                start_us: Some(from),
                end_us: Some(end),
                limit: 500,
                area: Some(there.clone()),
                ..IncidentQuery::default()
            };
            let counts = ActivityQuery {
                cameras: vec!["c4".into()],
                classes: vec![],
                zones: vec![],
                kinds: vec![],
                start_us: from,
                end_us: end,
                resolution_us: days * 60 * MINUTE,
                now_us: end,
                area: Some(there.clone()),
            };
            let reads: [(&str, Read<'_>); 4] = [
                ("first page of 50", &|r| {
                    r.incidents(&IncidentQuery {
                        limit: 50,
                        ..list.clone()
                    })
                    .unwrap()
                    .0
                    .len()
                }),
                ("every event counted", &|r| {
                    r.activity(&counts).unwrap()[0]
                        .1
                        .iter()
                        .map(|b| b.count as usize)
                        .sum()
                }),
                ("first 50 stretches", &|r| {
                    r.movement("c4", there, from, end, 50).unwrap().0.len()
                }),
                ("every stretch", &|r| {
                    r.movement("c4", there, from, end, usize::MAX)
                        .unwrap()
                        .0
                        .len()
                }),
            ];
            for (what, read) in reads {
                let mut found = 0;
                let mut ms: Vec<f64> = (0..3)
                    .map(|_| {
                        let reader = f.reader();
                        let started = Instant::now();
                        found = read(&reader);
                        started.elapsed().as_secs_f64() * 1e3
                    })
                    .collect();
                ms.sort_by(f64::total_cmp);
                println!(
                    "{name}, {days} days, {what}: {found}, {:.1} to {:.1} ms",
                    ms[0], ms[2]
                );
            }
        }
    }
}

/// What the list of an area search costs when hardly anything was there: 3,000 events in 30 days, two in three of them
/// a person and a car of 600 boxes each, three cars parked for the month, and five events that reached the area. The
/// apps ask for the month at once, the web a day at a time. By hand, as the one above.
#[test]
#[ignore = "a measurement"]
fn a_month_in_which_five_events_reached_the_area() {
    let mut f = Fixture::new();
    let there = area(0.0, 0.0, 0.1, 0.2);
    let parked: Vec<Uuid> = (0..3)
        .map(|car| {
            let x = 0.3 + 0.2 * car as f32;
            let feet: Vec<_> = (0..30 * 17_280).map(|i| (i * 5, x, 0.6)).collect();
            f.track(CAR, &feet)
        })
        .collect();
    let every = 30 * DAY / SEC / 3_000;
    for e in 0..3_000 {
        let from = e * every;
        if e % 3 == 2 {
            f.motion(from, from + 20, &[(9, 9), (10, 9)]);
            continue;
        }
        let reaches = e % 600 == 0;
        let walk: Vec<_> = (0..600)
            .map(|s| {
                let near = reaches && s > 500;
                (
                    from + s,
                    if near { 0.05 } else { 0.5 },
                    if near { 0.15 } else { 0.8 },
                )
            })
            .collect();
        let drive: Vec<_> = (0..600).map(|s| (from + s, 0.8, 0.9)).collect();
        let mut tracks = vec![
            (PERSON, f.track(PERSON, &walk)),
            (CAR, f.track(CAR, &drive)),
        ];
        if e % 100 == 0 {
            tracks.extend(parked.iter().map(|&car| (CAR, car)));
        }
        f.object(from, from + 600, &tracks);
    }
    let end = T0 + 30 * DAY;
    let page = |from: i64, end: i64| IncidentQuery {
        start_us: Some(from),
        end_us: Some(end),
        limit: 100,
        ..query(&there, &[], &["object", "motion"])
    };
    for what in ["the month at once", "a day at a time"] {
        for _ in 0..3 {
            let reader = f.reader();
            let started = Instant::now();
            let found: usize = if what == "the month at once" {
                reader.incidents(&page(T0, end)).unwrap().0.len()
            } else {
                let day = |d| reader.incidents(&page(T0 + d * DAY, T0 + (d + 1) * DAY));
                (0..30).map(|d| day(d).unwrap().0.len()).sum()
            };
            let ms = started.elapsed().as_secs_f64() * 1e3;
            println!("{what}: {found} events, {ms:.1} ms");
        }
    }
}
