//! Filling in vectors, with a stand-in model and a clock moved by hand.
use super::*;
use crate::background::Turn as Leave;
use std::collections::BTreeMap;
use sw_analysis_store::{
    AnalysisStore, Image, IncidentRow, NewRun, NewSnapshot, Place, RunId, RunKind, WriteOp,
};
use sw_cadence::GiveWay;
use sw_serve::search::Search as _;
use sw_vision::{Pictures, Rgb, VisionError};
use tempfile::TempDir;

const SECOND: i64 = 1_000_000;
/// The wall clock when each test begins.
const START: i64 = 1_000_000 * SECOND;
/// A WebP of one pixel.
const DOT: [u8; 34] = [
    0x52, 0x49, 0x46, 0x46, 0x1a, 0, 0, 0, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50, 0x38, 0x4c, 0x0d, 0,
    0, 0, 0x2f, 0, 0, 0, 0x10, 0x07, 0x10, 0x11, 0x11, 0x88, 0x88, 0xfe, 0x07, 0,
];

/// A model that gives every picture the same vector and counts them.
struct Same {
    vector: Vec<f32>,
    ran: Arc<Mutex<usize>>,
}

impl Pictures for Same {
    fn vector(&mut self, picture: &Rgb) -> Result<Vec<f32>, VisionError> {
        assert_eq!((picture.width(), picture.height()), (8, 8));
        *lock(&self.ran) += 1;
        Ok(self.vector.clone())
    }
}

impl Words for Same {
    fn vector(&mut self, _typed: &str) -> Result<Vec<f32>, VisionError> {
        Ok(self.vector.clone())
    }
}

struct Events {
    dir: TempDir,
    store: AnalysisStore,
    run: RunId,
    ran: Arc<Mutex<usize>>,
}

impl Events {
    fn new() -> Events {
        let dir = TempDir::new().unwrap();
        let (db, images) = crate::analysis_config::store_paths(dir.path());
        let mut store = AnalysisStore::open(&db, &images).unwrap();
        let new = NewRun {
            kind: RunKind::Live,
            model: "m@1".into(),
            model_sha256: "h".into(),
            compute: "ane".into(),
            label: None,
            started_us: 0,
        };
        let run = store.live_run(new).unwrap().id;
        Events {
            dir,
            store,
            run,
            ran: Arc::default(),
        }
    }

    /// An ended event `n` that began `ago` seconds before the start, with a new picture and `boxes`.
    fn add(&mut self, n: u128, ago: i64, boxes: &str) {
        let (uuid, picture) = (Uuid::from_u128(n), Uuid::new_v4());
        let start_us = START - ago * SECOND;
        let mut row = IncidentRow {
            uuid,
            run: self.run,
            camera: "c".into(),
            kind: "object".into(),
            start_us,
            end_us: Some(start_us + 1),
            activity_start_us: start_us,
            activity_end_us: start_us + 1,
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
        let new = NewSnapshot {
            uuid: picture,
            incident: uuid,
            camera: "c".into(),
            at_us: start_us,
            media_type: "image/webp".into(),
            boxes_json: boxes.into(),
            subject: None,
        };
        let still = Image {
            width: 640,
            height: 360,
            bytes: DOT.to_vec(),
        };
        let incident = WriteOp::Incident(row.clone());
        self.store.apply(vec![incident]).unwrap();
        self.store.append_snapshot(new, vec![still]).unwrap();
        row.snapshot = Some(picture);
        self.store.apply(vec![WriteOp::Incident(row)]).unwrap();
    }

    fn search(&self) -> SearchStore {
        SearchStore::open(&crate::analysis_config::store_paths(self.dir.path()).0).unwrap()
    }

    fn model(&self, id: i64) -> Model {
        let vector = vec![1.0, 0.5];
        let ran = self.ran.clone();
        Model {
            id,
            side: 8,
            pictures: Box::new(Same { vector, ran }),
        }
    }

    fn worker(&self, id: i64, complete: bool) -> Worker {
        let reader = self.store.reader().unwrap();
        Worker::new(self.search(), reader, self.model(id), complete, None, START).unwrap()
    }

    fn ran(&self) -> usize {
        *lock(&self.ran)
    }

    /// How many vectors of `model` event `n` has.
    fn vectors(&self, n: u128, model: i64) -> usize {
        let reader = self.store.reader().unwrap();
        let event = reader.searched_event(Uuid::from_u128(n), model).unwrap();
        event.unwrap().wants.len()
    }
}

/// Turns `worker` from `up` until `until` is so, and gives the times it gave the model a picture.
fn drive(
    worker: &mut Worker,
    up: &mut Duration,
    mut until: impl FnMut(&Turn) -> bool,
) -> Vec<Duration> {
    let mut runs = vec![];
    for _ in 0..10_000 {
        let turn = worker.turn(START, *up, &|| Ok(Leave::default())).unwrap();
        match turn {
            Turn::Ran => runs.push(*up),
            // Asked too soon now and then: that must not make it faster.
            Turn::Wait(wait) => *up += wait.min(Duration::from_millis(70)),
            Turn::Finished => {}
        }
        if until(&turn) {
            return runs;
        }
    }
    panic!("it never came to that");
}

#[test]
fn newest_first_and_never_over_the_pace() {
    assert_eq!(PER_SECOND_LIMIT, 5);
    let mut events = Events::new();
    for n in 1..=12 {
        events.add(n, n as i64 * 3600 * 24, "[]");
    }
    let id = events.search().model("one").unwrap();
    let mut worker = events.worker(id, false);
    let mut up = Duration::ZERO;
    let mut runs = drive(&mut worker, &mut up, |_| events.ran() == 4);
    let done = |events: &Events| -> Vec<u128> {
        (1..=20)
            .filter(|n| *n <= 12 || *n == 20)
            .filter(|n| {
                let reader = events.store.reader().unwrap();
                let event = reader.searched_event(Uuid::from_u128(*n), id).unwrap();
                event.is_some_and(|e| !e.wants.is_empty())
            })
            .collect()
    };
    assert_eq!(done(&events), [1, 2, 3, 4]);
    assert_eq!(
        worker.filled_from(START),
        Some(START - 4 * 24 * 3600 * SECOND)
    );

    // A new event goes before the old ones that are left.
    events.add(20, 5, "[]");
    up += Duration::from_secs(1);
    runs.extend(drive(&mut worker, &mut up, |_| events.ran() == 5));
    assert_eq!(done(&events), [1, 2, 3, 4, 20]);
    runs.extend(drive(&mut worker, &mut up, |t| *t == Turn::Finished));
    assert_eq!((events.ran(), worker.filled_from(START)), (13, None));
    assert!(events.search().models().unwrap()[0].complete);
    for five in runs.windows(PER_SECOND_LIMIT + 1) {
        assert!(five[PER_SECOND_LIMIT] - five[0] >= Duration::from_secs(1));
    }
}

const PER_SECOND_LIMIT: usize = worker::PER_SECOND as usize;

#[test]
fn nothing_runs_while_detection_has_no_room() {
    let mut events = Events::new();
    events.add(1, 100, "[]");
    let id = events.search().model("one").unwrap();
    let mut worker = events.worker(id, false);
    for k in 0..200 {
        let turn = worker.turn(START, Duration::from_millis(k * 100), &|| {
            Err(GiveWay::Moment)
        });
        assert!(matches!(turn.unwrap(), Turn::Wait(_)));
    }
    // Nor when it became busy while the picture was being read.
    let asked = std::cell::Cell::new(0);
    let once = || match asked.replace(asked.get() + 1) {
        0 => Ok(Leave::default()),
        _ => Err(GiveWay::Moment),
    };
    let up = Duration::from_secs(30);
    assert!(matches!(
        worker.turn(START, up, &once).unwrap(),
        Turn::Wait(_)
    ));
    assert_eq!((asked.get(), events.ran()), (2, 0));
    assert_eq!(
        worker.turn(START, up, &|| Ok(Leave::default())).unwrap(),
        Turn::Ran
    );
}

#[test]
fn it_goes_on_after_a_restart_and_does_a_new_picture_again() {
    let mut events = Events::new();
    for n in 1..=4 {
        events.add(n, n as i64 * 60, "[]");
    }
    let id = events.search().model("one").unwrap();
    let mut up = Duration::ZERO;
    drive(&mut events.worker(id, false), &mut up, |_| {
        events.ran() == 2
    });
    let mut worker = events.worker(id, false);
    drive(&mut worker, &mut up, |t| *t == Turn::Finished);
    assert_eq!(events.ran(), 4);

    // A better picture, now with six objects, one of them no longer there: the whole and four cuts.
    let object =
        |active| format!(r#"{{"x":1000,"y":1000,"width":9000,"height":9000,"active":{active}}}"#);
    let boxes: Vec<String> = [false, true, true, true, true, true].map(object).into();
    events.add(3, 180, &format!("[{}]", boxes.join(",")));
    let before = events.vectors(3, id);
    drive(&mut worker, &mut up, |_| events.ran() == 9);
    assert_eq!((before, events.vectors(3, id)), (1, 5));
    let waiting = events.search().waiting(id, Place::NEWEST, START).unwrap();
    assert_eq!(waiting, 0);
}

/// Made-up packages, by their directories.
#[derive(Default)]
struct Made {
    packages: Mutex<BTreeMap<PathBuf, Package>>,
    ran: Arc<Mutex<usize>>,
    /// Versions whose files aren't what the manifest says, and ones whose picture half can't be loaded.
    broken: Mutex<Vec<&'static str>>,
    failing: Mutex<Vec<&'static str>>,
    /// How often a picture half was loaded.
    loads: Mutex<usize>,
}

impl Made {
    fn add(&self, version: &str) {
        let dir = PathBuf::from(version);
        let package = Package {
            dir: dir.clone(),
            key: format!("s@{version}"),
            version: version.into(),
            sha256: format!("hash of {version}"),
            side: 8,
            cut_off: 0.1,
            similar_cut_off: 0.8,
        };
        lock(&self.packages).insert(dir, package);
    }

    fn same(&self) -> Same {
        Same {
            vector: vec![1.0, 0.5],
            ran: self.ran.clone(),
        }
    }
}

impl Models for Made {
    fn packages(&self) -> Vec<Package> {
        lock(&self.packages).values().cloned().collect()
    }

    fn check(&self, dir: &Path) -> Result<(), VisionError> {
        if lock(&self.broken).iter().any(|v| dir == Path::new(v)) {
            return Err(VisionError::HashMismatch);
        }
        Ok(())
    }

    fn pictures(&self, dir: &Path) -> Result<Box<dyn Pictures>, VisionError> {
        *lock(&self.loads) += 1;
        if lock(&self.failing).iter().any(|v| dir == Path::new(v)) {
            return Err(VisionError::Failed("not on this Mac".into()));
        }
        Ok(Box::new(self.same()))
    }

    fn words(&self, dir: &Path) -> Result<Box<dyn Words>, VisionError> {
        assert!(lock(&self.packages).contains_key(dir));
        Ok(Box::new(self.same()))
    }

    fn remove(&self, dir: &Path) -> std::io::Result<()> {
        lock(&self.packages).remove(dir);
        Ok(())
    }
}

/// Searches go on with the old model, and new events get its vectors, until the new one has gone through every event; then
/// the old one's vectors and package go.
#[test]
fn a_model_is_changed_without_a_gap() {
    let mut events = Events::new();
    for n in 1..=8 {
        events.add(n, n as i64 * 60, "[]");
    }
    let made = Arc::new(Made::default());
    let shared = Arc::new(Shared::new(made.clone()));
    let (db, images) = crate::analysis_config::store_paths(events.dir.path());
    let pull = ServerPull::for_search(events.dir.path().to_owned());
    let mut runner = Runner::new(db, images, pull, shared.clone());
    let mut up = Duration::ZERO;
    let mut turn = |up: &mut Duration| {
        *up += runner
            .turn(*up, START, &|| Ok(Leave::default()))
            .max(Duration::from_millis(1));
        shared.status()
    };
    let state = |status: Option<SearchStatus>| status.map(|s| s.state);
    assert_eq!(state(turn(&mut up)), None);
    lock(&shared.state).enabled = Some(true);
    // The tests' catalogue is empty.
    assert_eq!(state(turn(&mut up)), Some("unavailable".into()));
    assert!(shared.serving().is_none());

    // Installed by hand, which nobody tells the thread: it is found within seconds.
    made.add("1");
    let installed = up;
    while state(turn(&mut up)) != Some("filling".into()) {
        assert!(up - installed < Duration::from_secs(10));
    }
    while state(turn(&mut up)) != Some("ready".into()) {}
    let old = shared.serving().unwrap();
    assert!(shared.words(old.model, "van").is_some());

    made.add("2");
    lock(&shared.state).look = true;
    turn(&mut up);
    events.add(9, 3, "[]");
    let new = events.search().models().unwrap()[1].id;
    while events.vectors(8, new) == 0 {
        let status = turn(&mut up).unwrap();
        assert_eq!(
            (status.state.as_str(), status.model.as_deref()),
            ("ready", Some("s@1"))
        );
        assert_eq!(shared.serving(), Some(old));
    }
    assert_eq!(
        (events.vectors(9, old.model), events.vectors(9, new)),
        (1, 1)
    );
    while shared.serving() == Some(old) {
        turn(&mut up);
    }
    assert_eq!(shared.serving().map(|s| s.model), Some(new));
    // A search that began before can still end.
    assert!(shared.words(old.model, "van").is_some());
    while made.packages().len() > 1 {
        turn(&mut up);
    }
    assert_eq!(
        (events.vectors(1, old.model), events.vectors(1, new)),
        (0, 1)
    );
    assert!(shared.words(new, "van").is_some());

    // Switched off, nothing is served and nothing lost.
    lock(&shared.state).enabled = Some(false);
    assert_eq!(state(turn(&mut up)), Some("off".into()));
    assert!(shared.serving().is_none() && shared.words(new, "van").is_none());
    assert_eq!(events.vectors(1, new), 1);
}

/// A runner over made-up packages, with search switched on.
fn runner(events: &Events) -> (Arc<Made>, Arc<Shared>, Runner) {
    let made = Arc::new(Made::default());
    let shared = Arc::new(Shared::new(made.clone()));
    lock(&shared.state).enabled = Some(true);
    let (db, images) = crate::analysis_config::store_paths(events.dir.path());
    let pull = ServerPull::for_search(events.dir.path().to_owned());
    (made, shared.clone(), Runner::new(db, images, pull, shared))
}

/// Turns `runner` for `time`, and gives the state it ends in.
fn run(runner: &mut Runner, up: &mut Duration, time: Duration, room: bool) -> String {
    let until = *up + time;
    while *up < until {
        let rest = runner.turn(*up, START, &|| {
            if room {
                Ok(Leave::default())
            } else {
                Err(GiveWay::Moment)
            }
        });
        *up += rest.max(Duration::from_millis(1));
    }
    runner.shared.status().unwrap().state
}

#[test]
fn a_package_that_cannot_run_is_not_served_and_costs_nothing_that_works() {
    const LONG: Duration = Duration::from_secs(600);
    let mut events = Events::new();
    events.add(1, 100, "[]");
    let (made, shared, mut runner) = runner(&events);
    let mut up = Duration::ZERO;
    made.add("1");
    lock(&made.failing).push("1");
    assert_eq!(run(&mut runner, &mut up, LONG, true), "failed");
    assert!(shared.serving().is_none() && lock(&shared.state).dirs.is_empty());
    // It runs after all: tried again within the hour, but not while detection has no room.
    lock(&made.failing).clear();
    let tried = *lock(&made.loads);
    run(&mut runner, &mut up, LONG * 6, false);
    assert!(shared.serving().is_none() && *lock(&made.loads) == tried);
    assert_eq!(run(&mut runner, &mut up, LONG, true), "ready");
    let old = shared.serving().unwrap();

    // Asked to look again with nothing changed, it loads nothing.
    let loads = *lock(&made.loads);
    lock(&shared.state).look = true;
    run(&mut runner, &mut up, LONG, true);
    assert_eq!(*lock(&made.loads), loads);

    // A newer one that can't run here, even with all its vectors there: the older one stays.
    made.add("2");
    lock(&made.failing).push("2");
    let store = events.search();
    let new = store.model("hash of 2").unwrap();
    run(&mut runner, &mut up, LONG, true);
    assert_eq!(shared.serving(), Some(old));
    store.set_complete(new).unwrap();
    lock(&shared.state).look = true;
    run(&mut runner, &mut up, LONG * 6, true);
    assert_eq!(made.packages().len(), 2);
    assert_eq!(events.vectors(1, old.model), 1);
    assert_eq!(lock(&shared.state).dirs.len(), 2);
}

#[test]
fn only_the_catalogue_s_model_in_good_order_counts_as_here() {
    let events = Events::new();
    let (made, _, mut runner) = runner(&events);
    for version in ["1", "2", "3"] {
        made.add(version);
    }
    lock(&made.broken).push("3");
    runner.list();
    let good = runner.good.clone();
    assert_eq!(good.len(), 2);
    assert!(here("s@1", &good) && here("s@2", &good));
    // The one there is broken, and the others are older or of another name.
    assert!(!here("s@3", &good) && !here("t@1", &good));

    // The catalogue's model goes before a newer one of another name.
    let none = BTreeSet::new();
    let mut other = good[1].clone();
    other.key = "t@9".into();
    other.version = "9".into();
    let all = [good.clone(), vec![other]].concat();
    let new = |wanted| choose(&all, wanted, &none).unwrap().0.key.clone();
    assert_eq!((new(Some("s@2")), new(None)), ("s@2".into(), "t@9".into()));
}
