//! Events found later: they are events like the others, nothing that was there changes, and they can be taken away again
//! without a trace.
use rusqlite::{Connection, types::Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use sw_analysis_store::{
    AnalysisStore, FoundEvent, FoundTrack, Image, IncidentQuery, IncidentRow, NewRun, NewSnapshot,
    NewSubject, RetentionLimits, RunId, RunKind, SampleRow, SearchStore, StoreError, TrackRow,
    WriteOp,
};
use sw_geom::Rect;
use tempfile::TempDir;
use uuid::Uuid;

const SEC: i64 = 1_000_000;
const DAY: i64 = 86_400 * SEC;

struct Fixture {
    dir: TempDir,
    store: AnalysisStore,
    run: RunId,
}

fn paths(dir: &Path) -> (PathBuf, PathBuf) {
    (dir.join("analysis.sqlite"), dir.join("analysis"))
}

fn new_run(model: &str) -> NewRun {
    NewRun {
        kind: RunKind::Live,
        model: model.into(),
        model_sha256: format!("hash of {model}"),
        compute: "ane".into(),
        label: None,
        started_us: 0,
    }
}

fn image(width: u16, fill: u8) -> Image {
    Image {
        width,
        height: width / 2,
        bytes: vec![fill; 40],
    }
}

/// An event of ten seconds from `at_us` with one track, 300 samples and a picture with its subject.
fn event(camera: &str, at_us: i64) -> FoundEvent {
    let (id, track, snapshot) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let rect = Rect::new(0.1, 0.2, 0.3, 0.4).unwrap();
    let last_us = at_us + 299 * SEC / 30;
    FoundEvent {
        incident: IncidentRow {
            uuid: id,
            run: RunId(0),
            camera: camera.into(),
            kind: "object".into(),
            start_us: at_us - 5 * SEC,
            end_us: Some(at_us + 15 * SEC),
            activity_start_us: at_us,
            activity_end_us: last_us,
            snapshot: Some(snapshot),
            motion_peak: None,
            motion_grid: None,
            detector_ran: Some(true),
            camera_kind: None,
            topic: None,
            end_reason: Some("ended".into()),
            tracks: vec![track],
            classes: vec![(1, 1)],
            zones: vec!["porch".into()],
            region: None,
            with_person: None,
        },
        tracks: vec![FoundTrack {
            row: TrackRow {
                uuid: track,
                run: RunId(0),
                camera: camera.into(),
                class: 1,
                start_us: at_us,
                last_us,
                end_us: Some(last_us),
                end_reason: Some("lost".into()),
                confirmed_us: Some(at_us),
                moved_us: Some(at_us),
                counted_us: Some(at_us),
                stationary_since_us: None,
                max_confidence: 40_000,
                samples: 0,
            },
            zones: vec![("porch".into(), at_us)],
            samples: (0..300)
                .map(|n| SampleRow::from_box(at_us + n * SEC / 30, rect, 0.6, true, false))
                .collect(),
        }],
        snapshot: Some((
            NewSnapshot {
                uuid: snapshot,
                incident: id,
                camera: camera.into(),
                at_us,
                media_type: "image/webp".into(),
                boxes_json: "[]".into(),
                subject: Some(NewSubject {
                    region: rect,
                    image: image(200, 3),
                }),
            },
            vec![image(640, 1), image(320, 2)],
        )),
    }
}

/// Every row of every table, and every file under the pictures' folder with its bytes.
#[derive(Debug, PartialEq)]
struct Everything {
    rows: BTreeMap<String, Vec<Vec<Value>>>,
    files: BTreeMap<PathBuf, Vec<u8>>,
    folders: Vec<PathBuf>,
}

impl Everything {
    /// All of `self` still there in `later`, unchanged.
    fn is_in(&self, later: &Everything) -> bool {
        self.rows.iter().all(|(table, rows)| {
            let now = &later.rows[table];
            rows.iter().all(|row| now.contains(row))
        }) && self
            .files
            .iter()
            .all(|(path, bytes)| later.files.get(path) == Some(bytes))
    }
}

impl Fixture {
    /// A store with a live event of camera `a` at 100 s, with its picture.
    fn new() -> Fixture {
        let dir = TempDir::new().unwrap();
        let (db, images) = paths(dir.path());
        let mut store = AnalysisStore::open(&db, &images).unwrap();
        let run = store.live_run(new_run("m@1")).unwrap().id;
        let mut f = Fixture { dir, store, run };
        f.live("a", 100 * SEC);
        f
    }

    fn live(&mut self, camera: &str, at_us: i64) -> Uuid {
        let FoundEvent {
            mut incident,
            tracks,
            snapshot,
        } = event(camera, at_us);
        let picture = incident.snapshot.take();
        incident.run = self.run;
        let mut ops = vec![];
        for t in tracks {
            let mut open = t.row.clone();
            (open.run, open.end_us, open.end_reason) = (self.run, None, None);
            let ended = TrackRow {
                run: self.run,
                ..t.row
            };
            ops.push(WriteOp::Track(open));
            ops.push(WriteOp::Samples {
                track: ended.uuid,
                samples: t.samples,
            });
            ops.push(WriteOp::Track(ended));
        }
        ops.push(WriteOp::Incident(incident.clone()));
        self.store.apply(ops).unwrap();
        let (snapshot, images) = snapshot.unwrap();
        self.store.append_snapshot(snapshot, images).unwrap();
        incident.snapshot = picture;
        let id = incident.uuid;
        self.store.apply(vec![WriteOp::Incident(incident)]).unwrap();
        id
    }

    fn everything(&self) -> Everything {
        let (db, images) = paths(self.dir.path());
        let conn = Connection::open(db).unwrap();
        let names: Vec<String> = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let mut rows = BTreeMap::new();
        for name in names {
            let mut stmt = conn.prepare(&format!("SELECT * FROM {name}")).unwrap();
            let n = stmt.column_count();
            let all: Vec<Vec<Value>> = stmt
                .query_map([], |r| (0..n).map(|c| r.get(c)).collect())
                .unwrap()
                .map(Result::unwrap)
                .collect();
            rows.insert(name, all);
        }
        // Only how many looks there have been: no look may have the number of one that was forgotten.
        rows.remove("sqlite_sequence");
        let (mut files, mut folders) = (BTreeMap::new(), vec![]);
        let mut left = vec![images];
        while let Some(dir) = left.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    left.push(path);
                } else {
                    let bytes = std::fs::read(&path).unwrap();
                    files.insert(path, bytes);
                }
            }
            folders.push(dir);
        }
        folders.sort();
        Everything {
            rows,
            files,
            folders,
        }
    }

    fn add(&mut self, look: Uuid, events: Vec<FoundEvent>) -> Result<bool, StoreError> {
        let Some(mut ready) = self.store.prepare_found(events)? else {
            return Ok(false);
        };
        self.store
            .add_found(look, "{}", new_run("m@2"), &mut ready, 40 * DAY)
    }

    fn take_all(&mut self, look: Uuid) {
        while self.store.take_away(look).unwrap() {}
        self.store.forget_look(look).unwrap();
    }

    fn ids(&self) -> Vec<Uuid> {
        let query = IncidentQuery {
            ascending: true,
            limit: 500,
            ..IncidentQuery::default()
        };
        let reader = self.store.reader().unwrap();
        let (page, _) = reader.incidents(&query).unwrap();
        page.into_iter().map(|i| i.row.uuid).collect()
    }
}

#[test]
fn it_only_adds_and_taking_away_puts_everything_back() {
    let mut f = Fixture::new();
    let before = f.everything();
    let (look, other) = (Uuid::new_v4(), Uuid::new_v4());
    // More than one turn of taking away, on two days and of two cameras.
    let mut found: Vec<FoundEvent> = (0..60)
        .map(|n| event("a", 1000 * SEC + n * 60 * SEC))
        .collect();
    found.push(event("a", DAY + 100 * SEC));
    let first = found[0].incident.uuid;
    assert!(f.add(look, found).unwrap());
    assert!(f.add(look, vec![event("b", 500 * SEC)]).unwrap());
    let after = f.everything();
    assert!(before.is_in(&after));
    assert_eq!(f.ids().len(), 63);

    // One like any other: with its track, samples and pictures, and it says when and by what it was found.
    let reader = f.store.reader().unwrap();
    let stored = reader.incident(first).unwrap().unwrap();
    let later = stored.found_later.clone().unwrap();
    assert_eq!((later.at_us, later.model.as_str()), (40 * DAY, "m@2"));
    assert_eq!(stored.snapshot_widths, [320, 640]);
    let picture = reader.snapshot_image(stored.row.snapshot.unwrap(), Some(640));
    assert_eq!(picture.unwrap().unwrap().bytes, vec![1; 40]);
    let track = reader.track_with_samples(stored.row.tracks[0], 0, 1000);
    assert_eq!(track.unwrap().unwrap().0.row.samples, 300);
    assert_eq!(reader.day("a", 0, DAY).unwrap().incidents.len(), 61);
    // The live event is none of it, and live analysis goes on with its own run.
    let live = f.ids()[0];
    assert!(
        reader
            .incident(live)
            .unwrap()
            .unwrap()
            .found_later
            .is_none()
    );
    assert_eq!(f.store.live_run(new_run("m@2")).unwrap().run.model, "m@2");
    assert!(reader.ran_on().unwrap().iter().any(|r| r.model == "m@1"));

    // The search's vectors go with it, and what another look added stays.
    let mut f2 = Fixture::new();
    let before = f2.everything();
    f2.add(other, vec![event("a", 900 * SEC)]).unwrap();
    let kept = f2.everything();
    f2.add(look, vec![event("a", 1900 * SEC)]).unwrap();
    let mut search = SearchStore::open(&paths(f2.dir.path()).0).unwrap();
    let model = search.model("one").unwrap();
    let step = search
        .next(model, sw_analysis_store::Place::NEWEST, i64::MIN, 50 * DAY)
        .unwrap();
    search
        .put(&step.missing.unwrap(), model, &[vec![1, 2]])
        .unwrap();
    f2.take_all(look);
    let mut now = f2.everything();
    now.rows.insert("search_models".into(), vec![]);
    assert_eq!(now, kept);
    f2.take_all(other);
    let mut now = f2.everything();
    now.rows.insert("search_models".into(), vec![]);
    assert_eq!(now, before);
}

#[test]
fn what_retention_and_the_pack_check_do_to_events_found_later() {
    let mut f = Fixture::new();
    let look = Uuid::new_v4();
    f.add(look, vec![event("a", 1000 * SEC), event("a", 3 * DAY)])
        .unwrap();
    // The check at a start finds nothing amiss.
    let repaired = f.store.repair_packs().unwrap();
    assert_eq!((repaired.orphan_files, repaired.bad_rows), (0, 0));

    // They go with their day's video, with their pictures, however lately they were found.
    let limits = RetentionLimits {
        preview_max_bytes: u64::MAX,
        analysis_max_age_us: 31 * DAY,
        free_bytes: None,
        free_reserve_bytes: 0,
    };
    f.store.seal_due(40 * DAY).unwrap();
    let floor = |_: &str| Some(2 * DAY);
    f.store
        .retain(&["a".into()], &floor, 40 * DAY, limits)
        .unwrap();
    assert_eq!(f.ids().len(), 1);
    let left = f.everything();
    let packs = left.files.keys().filter(|p| p.ends_with("1970-01-04.pack"));
    assert_eq!(packs.count(), 1);
    assert_eq!(left.rows["packs"].len(), 1);
    // What is left of the look can still be taken away.
    f.take_all(look);
    assert!(f.ids().is_empty());
    assert!(f.everything().rows["packs"].is_empty());
}

#[test]
fn a_forgotten_looks_events_are_no_other_looks() {
    let mut f = Fixture::new();
    let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
    f.add(first, vec![event("a", 1000 * SEC)]).unwrap();
    f.store.forget_look(first).unwrap();
    let kept = f.everything();
    f.add(second, vec![event("a", 2000 * SEC)]).unwrap();
    f.take_all(second);
    assert_eq!(f.everything(), kept);
    // They stay marked, and the first can't be taken away any more either.
    f.take_all(first);
    let reader = f.store.reader().unwrap();
    let stored = reader.incident(f.ids()[1]).unwrap().unwrap();
    let later = stored.found_later.unwrap();
    assert_eq!((later.model.as_str(), later.look), ("m@2", None));
}

#[test]
fn the_sweep_leaves_what_a_look_is_adding() {
    let mut f = Fixture::new();
    let mut live = AnalysisStore::open(&paths(f.dir.path()).0, &paths(f.dir.path()).1).unwrap();
    let ready = f.store.prepare_found(vec![event("a", 1000 * SEC)]);
    let mut ready = ready.unwrap().unwrap();
    assert_eq!(live.repair_packs().unwrap().orphan_files, 0);
    let run = new_run("m@2");
    let added = f
        .store
        .add_found(Uuid::new_v4(), "{}", run, &mut ready, 40 * DAY);
    assert!(added.unwrap());
    drop(ready);
    let after = f.everything();
    assert_eq!(live.repair_packs().unwrap().missing_files, 0);
    assert_eq!(f.everything(), after);
    // One that was left behind goes once it is old.
    let left = f.store.prepare_found(vec![event("a", 2000 * SEC)]).unwrap();
    std::mem::forget(left);
    let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    for path in f.everything().files.keys() {
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(long_ago).unwrap();
    }
    assert_eq!(live.repair_packs().unwrap().orphan_files, 1);
    assert_eq!(f.everything(), after);
}

#[test]
fn a_removed_camera_gets_none_and_takes_its_own_with_it() {
    let mut f = Fixture::new();
    let look = Uuid::new_v4();
    f.add(look, vec![event("a", 1000 * SEC)]).unwrap();
    f.add(look, vec![event("b", 1000 * SEC)]).unwrap();
    // Its pictures were written when it was removed.
    let ready = f.store.prepare_found(vec![event("a", 3000 * SEC)]);
    let mut ready = ready.unwrap().unwrap();
    f.store.remove_camera("a").unwrap();
    let (doc, run) = ("other notes", new_run("m@2"));
    assert!(!f.store.add_found(look, doc, run, &mut ready, 0).unwrap());
    drop(ready);
    assert_eq!(f.store.looks().unwrap(), [(look, "{}".to_owned())]);
    assert!(!f.add(look, vec![event("a", 2000 * SEC)]).unwrap());
    assert_eq!(f.ids().len(), 1);
    let left = f.everything();
    let of_a = |p: &&PathBuf| p.to_string_lossy().contains("/snapshot/a");
    assert_eq!(left.files.keys().filter(of_a).count(), 0);
    assert_eq!(left.folders.iter().filter(of_a).count(), 0);
}

#[test]
fn nothing_half_is_stored() {
    let mut f = Fixture::new();
    let look = Uuid::new_v4();
    let one = event("a", 1000 * SEC);
    f.add(look, vec![one.clone()]).unwrap();
    let before = f.everything();
    // The second is there already: neither is stored, nor its picture.
    let refused = f.add(look, vec![event("a", 2000 * SEC), one]);
    assert!(matches!(refused, Err(StoreError::InvalidInput(_))));
    let mut open = event("a", 3000 * SEC);
    open.incident.end_us = None;
    assert!(f.add(look, vec![open]).is_err());
    assert_eq!(f.everything(), before);
}
