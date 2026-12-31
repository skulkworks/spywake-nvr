use super::*;
use bytes::Bytes;
use std::{
    os::unix::net::UnixStream,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use sw_analysis_store::{AnalysisStore, IncidentRow, NewRun, RunKind, WriteOp};
use sw_backup::{
    age::Identity,
    fake_store::{FakeStore, Shelf},
    fetch,
    queue::Event,
    s3::{Limit, Store},
};
use sw_media::{AccessUnit, Codec, Parameters, UnitSink};
use sw_store::{Archive, Config, Writer};
use uuid::Uuid;

const S: i64 = 1_000_000;
/// Ten pictures a second, a whole one every second.
const PICTURE_US: i64 = 100_000;
const WHOLE: i64 = 10;

/// A server's data with a camera that records, and an event store.
struct Bench {
    dir: tempfile::TempDir,
    archive: Archive,
    writers: [Writer; 2],
    recorder: sw_serve::Recorder,
    store: AnalysisStore,
    run: sw_analysis_store::RunId,
    home: Arc<Home>,
    key: Identity,
}

fn parameters() -> Arc<Parameters> {
    let init = include_bytes!("../../../../sw-store/tests/synthetic-avc.init");
    let at = init.windows(4).rposition(|b| b == b"avc1").unwrap() - 4;
    let size = u32::from_be_bytes(init[at..at + 4].try_into().unwrap()) as usize;
    Arc::new(Parameters {
        codec: Codec::H264,
        width: 640,
        height: 360,
        sample_entry: Bytes::from_static(&init[at..at + size]),
    })
}

impl Bench {
    fn new() -> Bench {
        let dir = tempfile::tempdir().unwrap();
        let footage = dir.path().join("footage");
        std::fs::create_dir(&footage).unwrap();
        let mut archive = Archive::open(Config {
            root: footage.clone(),
            volume: Some(sw_store::initialize(&footage).unwrap()),
            index: dir.path().join("index.db"),
            quota_bytes: None,
            segment_seconds: 60,
            retention: Default::default(),
            removing: Default::default(),
        })
        .unwrap();
        let writers = [StreamKind::Sub, StreamKind::Main].map(|kind| {
            let key = StreamKey::new("gate", kind).unwrap();
            archive.writer(&key, true).unwrap()
        });
        let recorder = sw_serve::Recorder::default();
        recorder.publish(BTreeMap::new(), vec![archive.reader()]);
        let (path, images) = (
            dir.path().join("analysis.sqlite"),
            dir.path().join("images"),
        );
        let mut store = AnalysisStore::open(&path, &images).unwrap();
        let run = NewRun {
            kind: RunKind::Live,
            model: "fake@1".into(),
            model_sha256: "0".repeat(64),
            compute: "ane".into(),
            label: None,
            started_us: 0,
        };
        let run = store.live_run(run).unwrap().id;
        Bench {
            home: Arc::new(Home::of_gate(&path, &images)),
            archive,
            writers,
            recorder,
            store,
            run,
            key: Identity::new().unwrap(),
            dir,
        }
    }

    /// Records the pictures `numbers`, counted from the time zero, of `sizes` bytes in the small and the full stream.
    fn record(&self, numbers: std::ops::Range<i64>, sizes: [usize; 2]) {
        let parameters = parameters();
        for n in numbers {
            for (writer, size) in self.writers.iter().zip(sizes) {
                let mut data = vec![0; size.max(8)];
                data[..8].copy_from_slice(&n.to_be_bytes());
                writer
                    .push(AccessUnit {
                        parameters: parameters.clone(),
                        key: n % WHOLE == 0,
                        wall_us: n * PICTURE_US,
                        arrival_us: n * PICTURE_US,
                        camera_tick: n * PICTURE_US * 9 / 100,
                        sequence: n.unsigned_abs() + 1,
                        nominal_ticks: 9_000,
                        data: data.into(),
                    })
                    .unwrap();
            }
        }
    }

    fn recorded_to(&self, end_us: i64) {
        let reader = &self.recorder.readable_archives().unwrap()[0];
        let key = StreamKey::new("gate", StreamKind::Main).unwrap();
        for _ in 0..500 {
            let there = reader.coverage(&key, 0, i64::MAX).unwrap();
            if there.last().is_some_and(|(_, end)| *end >= end_us) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("not recorded");
    }

    fn event(&mut self, id: Uuid, start_us: i64, end_us: Option<i64>) -> Event {
        let to = end_us.unwrap_or(start_us + S);
        let row = IncidentRow {
            uuid: id,
            run: self.run,
            camera: "gate".into(),
            kind: "object".into(),
            start_us,
            end_us,
            activity_start_us: start_us,
            activity_end_us: to,
            snapshot: None,
            motion_peak: None,
            motion_grid: None,
            detector_ran: Some(true),
            camera_kind: None,
            topic: None,
            end_reason: end_us.map(|_| "quiet".into()),
            tracks: vec![],
            classes: vec![(1, 1)],
            zones: vec![],
            region: None,
            with_person: None,
        };
        self.store.apply(vec![WriteOp::Incident(row)]).unwrap();
        Event {
            id: id.to_string(),
            camera: "gate".into(),
            start_us,
            end_us: to,
        }
    }

    fn queue(&self) -> Queue {
        Queue::open(&self.dir.path().join("backup.sqlite")).unwrap()
    }

    fn goal(&self, store: &Target) -> Goal {
        Goal {
            copying: true,
            keep_days: 90,
            target: Some(store.clone()),
            tried: "the store".into(),
            locks_to: Some(self.key.recipient().text()),
            full: true,
            limit_bps: 0,
        }
    }

    /// The pictures of each video that comes back, by their numbers.
    fn back(&self, store: &Target) -> Vec<Vec<i64>> {
        let out = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let from = fetch::From::Store(Store::new(store.clone(), Limit::new(0)).unwrap());
        let folder: PathBuf = runtime.block_on(async {
            let events = from.events(None).await.unwrap();
            let own = |f: &&String| !f.contains("setup-test");
            let folder = events.keys().find(own).unwrap();
            let got = from.get(folder, &events[folder], &self.key, out.path());
            match got.await.unwrap() {
                fetch::Got::Written(to) => to,
                other => panic!("{other:?}"),
            }
        });
        let said = std::fs::read_to_string(folder.join("details.json")).unwrap();
        let said: Value = serde_json::from_str(&said).unwrap();
        assert_eq!(
            (&said["camera"], &said["complete"]),
            (&json!("Gate"), &json!(true))
        );
        ["video.mp4", "video-small.mp4"]
            .iter()
            .filter_map(|name| std::fs::read(folder.join(name)).ok())
            .map(|mp4| {
                let number = |at| i64::from_be_bytes(mp4[at..at + 8].try_into().unwrap());
                let numbers: Vec<i64> = mp4
                    .windows(4)
                    .enumerate()
                    .filter(|(_, w)| *w == b"mdat")
                    .map(|(at, _)| number(at + 4))
                    .collect();
                numbers
            })
            .collect()
    }
}

/// A process that sends, in a thread.
fn process<'a>() -> io::Result<Box<dyn Link + 'a>> {
    let (ours, theirs) = UnixStream::pair()?;
    std::thread::spawn(move || sw_backup::online::serve(theirs));
    Ok(Box::new(ours))
}

/// Turns until there is nothing to do.
fn run(sender: &mut Sender<'_>, goal: &Goal, home: &Home) -> Result<(), Fault> {
    while sender.turn(goal, home)? != Turn::Idle {}
    Ok(())
}

#[test]
fn a_break_in_the_middle_leaves_no_picture_out_and_small_things_go_first() {
    let mut bench = Bench::new();
    // An hour ago: 20 s with 8 MB of full video, so it takes several parts.
    let zero = (sw_ingest::wall_clock_us() / S - 3600) * 10;
    bench.record(zero..zero + 250, [1_000, 40_000]);
    bench.recorded_to((zero + 250) * PICTURE_US);
    let start = (zero + 23) * PICTURE_US;
    let event = bench.event(Uuid::new_v4(), start, Some(start + 20 * S));
    let shelf = Shelf {
        locks: true,
        ..Default::default()
    };
    let store = FakeStore::open(shelf).unwrap();
    let (target, home) = (store.target(), bench.home.clone());
    let goal = bench.goal(&target);
    let watched = Watched::alone(Order::Online(Box::new(goal.clone())), home.clone());
    let mut queue = bench.queue();
    queue.add_online("cloud", &[(event, false)], 1).unwrap();

    let new = || {
        Sender::new(
            "cloud",
            bench.queue(),
            &watched,
            &bench.recorder,
            Box::new(process),
        )
    };
    let mut sender = new();
    // The line goes once a part of the full video is away.
    let full = |s: &Shelf| s.order.iter().filter(|n| n.contains("/full-")).count();
    while full(&store.shelf()) < 1 {
        sender.turn(&goal, &home).unwrap();
    }
    store.shelf().cuts = usize::MAX;
    let fault = run(&mut sender, &goal, &home).unwrap_err();
    assert_eq!(fault.code(), Some("connect"));
    assert_eq!(queue.figures("cloud", 2).unwrap().stored, 0);
    drop(sender);
    store.shelf().cuts = 0;
    run(&mut new(), &goal, &home).unwrap();

    let figures = queue.figures("cloud", 2).unwrap();
    assert_eq!((figures.stored, figures.waiting), (1, 0));
    assert_eq!(queue.unlocked("cloud").unwrap(), 0);
    let order: Vec<String> = store
        .shelf()
        .order
        .iter()
        .filter_map(|n| {
            Some(
                n.strip_prefix(EVENTS)?
                    .split_once("/")?
                    .1
                    .split_once("/")?
                    .1
                    .to_owned(),
            )
        })
        .collect();
    assert_eq!(order[0], "details-1.json.age");
    assert_eq!(order.last().unwrap(), "details-2.json.age");
    // From the whole picture before the event's start to its end.
    let wanted: Vec<i64> = (zero + 20..zero + 223).collect();
    assert_eq!(bench.back(&target), [wanted.clone(), wanted]);
}

#[test]
fn an_event_is_away_while_it_still_goes_on() {
    let mut bench = Bench::new();
    let store = FakeStore::open(Shelf::default()).unwrap();
    let (target, home) = (store.target(), bench.home.clone());
    let goal = bench.goal(&target);
    let watched = Watched::alone(Order::Online(Box::new(goal.clone())), home.clone());
    let zero = sw_ingest::wall_clock_us() / PICTURE_US;
    bench.record(zero - 35..zero, [1_000, 10_000]);
    let start = (zero - 22) * PICTURE_US;
    let id = Uuid::new_v4();
    let event = bench.event(id, start, None);
    let mut queue = bench.queue();
    queue.add_online("cloud", &[(event, true)], 1).unwrap();
    let recorder = bench.recorder.clone();
    let mut sender = Sender::new(
        "cloud",
        bench.queue(),
        &watched,
        &recorder,
        Box::new(process),
    );
    let count = |what: &str| {
        let shelf = store.shelf();
        shelf.order.iter().filter(|n| n.contains(what)).count()
    };
    let mut n = zero;
    let mut turn = |bench: &Bench, until: i64| {
        while n < until {
            let wait = n * PICTURE_US - sw_ingest::wall_clock_us();
            std::thread::sleep(Duration::from_micros(wait.max(0).unsigned_abs()));
            bench.record(n..n + 1, [1_000, 10_000]);
            n += 1;
            sender.turn(&goal, &home).unwrap();
        }
    };
    turn(&bench, zero + 35);
    // It goes on, and its data, its beginning and more of both videos are away.
    assert!(count("/details-1") == 1 && count("/small-") >= 2 && count("/full-") >= 2);
    assert_eq!(count("/details-2"), 0);
    let end = (zero + 40) * PICTURE_US;
    turn(&bench, zero + 45);
    bench.event(id, start, Some(end));
    turn(&bench, zero + 48);
    run(&mut sender, &goal, &bench.home).unwrap();
    assert_eq!(queue.figures("cloud", 2).unwrap().stored, 1);
    // This store takes no locks: the copy is there, and it is known that nothing holds it.
    assert_eq!(queue.unlocked("cloud").unwrap(), 1);
    assert_eq!(queue.found("cloud").unwrap().unwrap().lock, Lock::None);
    let first = (zero - 22).div_euclid(WHOLE) * WHOLE;
    for numbers in bench.back(&target) {
        // Every picture once, to the end; a part cut just before the event ended may go on past it.
        let last = *numbers.last().unwrap();
        assert_eq!(numbers, (first..=last).collect::<Vec<_>>());
        assert!((zero + 39..zero + 50).contains(&last));
    }
}

#[test]
fn an_event_that_was_partly_deleted_here_before_it_was_sent_is_never_called_complete() {
    let mut bench = Bench::new();
    let zero = (sw_ingest::wall_clock_us() / S - 3600) * 10;
    bench.record(zero..zero + 250, [1_000, 40_000]);
    bench.recorded_to((zero + 250) * PICTURE_US);
    let start = zero * PICTURE_US;
    let event = bench.event(Uuid::new_v4(), start, Some(start + 20 * S));
    // The same camera after a long break: only what it recorded from the 15th second on is still here.
    let later = Bench::new();
    later.record(zero + 150..zero + 250, [1_000, 40_000]);
    later.recorded_to((zero + 250) * PICTURE_US);

    let store = FakeStore::open(Shelf::default()).unwrap();
    let (target, home) = (store.target(), bench.home.clone());
    let goal = bench.goal(&target);
    let watched = Watched::alone(Order::Online(Box::new(goal.clone())), home.clone());
    let mut queue = bench.queue();
    queue.add_online("cloud", &[(event, false)], 1).unwrap();
    let new = |recorder| {
        Sender::new(
            "cloud",
            bench.queue(),
            &watched,
            recorder,
            Box::new(process),
        )
    };
    let mut sender = new(&bench.recorder);
    while !store.shelf().order.iter().any(|n| n.contains("/full-")) {
        sender.turn(&goal, &home).unwrap();
    }
    store.shelf().cuts = usize::MAX;
    run(&mut sender, &goal, &home).unwrap_err();
    drop(sender);
    store.shelf().cuts = 0;
    run(&mut new(&later.recorder), &goal, &home).unwrap();

    let figures = queue.figures("cloud", 2).unwrap();
    assert_eq!(
        (figures.stored, figures.partial, figures.waiting),
        (1, 1, 0)
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let out = tempfile::tempdir().unwrap();
    let got = runtime.block_on(async {
        let from = fetch::From::Store(Store::new(target, Limit::new(0)).unwrap());
        let events = from.events(None).await.unwrap();
        let folder = events.keys().find(|f| !f.contains("setup-test")).unwrap();
        let got = from.get(folder, &events[folder], &bench.key, out.path());
        got.await.unwrap()
    });
    let fetch::Got::Unfinished(to) = got else {
        panic!("{got:?}");
    };
    // The beginning that was sent, and the end that was still here.
    let video = std::fs::read(to.join("video.mp4")).unwrap();
    let has = |n: i64| video.windows(8).any(|w| w == n.to_be_bytes());
    assert!(has(zero) && !has(zero + 145) && has(zero + 150) && has(zero + 199));
}

#[test]
fn only_the_small_video_goes_when_that_is_chosen_and_nothing_goes_without_a_key() {
    let mut bench = Bench::new();
    let zero = (sw_ingest::wall_clock_us() / S - 3600) * 10;
    bench.record(zero..zero + 100, [1_000, 10_000]);
    bench.recorded_to((zero + 100) * PICTURE_US);
    let start = zero * PICTURE_US;
    let event = bench.event(Uuid::new_v4(), start, Some(start + 5 * S));
    // Its footage is gone from here: what comes after it is still there.
    let old = bench.event(Uuid::new_v4(), start - 50 * S, Some(start - 40 * S));
    let store = FakeStore::open(Shelf::default()).unwrap();
    let (target, home) = (store.target(), bench.home.clone());
    let mut goal = bench.goal(&target);
    goal.full = false;
    let watched = Watched::alone(Order::Online(Box::new(goal.clone())), home.clone());
    let mut queue = bench.queue();
    let events = [(event, false), (old, false)];
    queue.add_online("cloud", &events, 1).unwrap();
    let started = AtomicUsize::new(0);
    let start = || {
        started.fetch_add(1, Ordering::Relaxed);
        process()
    };
    let mut sender = Sender::new(
        "cloud",
        bench.queue(),
        &watched,
        &bench.recorder,
        Box::new(start),
    );
    for (locks_to, target, code) in [
        (None, goal.target.clone(), "needs_key"),
        (goal.locks_to.clone(), None, "needs_credential"),
    ] {
        let missing = Goal {
            locks_to,
            target,
            ..goal.clone()
        };
        let fault = sender.turn(&missing, &home).unwrap_err();
        assert_eq!(fault.code(), Some(code));
    }
    assert_eq!(started.load(Ordering::Relaxed), 0);
    run(&mut sender, &goal, &home).unwrap();
    let names = store.shelf().order.join(" ");
    assert!(names.contains("/small-01") && !names.contains("/full-"));
    let figures = queue.figures("cloud", sw_ingest::wall_clock_us()).unwrap();
    assert_eq!((figures.stored, figures.missed, figures.waiting), (1, 1, 0));
}

#[test]
fn old_events_and_full_video_wait_while_somebody_watches_from_away() {
    let mut bench = Bench::new();
    let now = sw_ingest::wall_clock_us() / S * 10;
    // The first is as old as the footage gets, so it is deleted next. The others are three hours and a minute old.
    let mut events = vec![];
    for ago_s in [10 * 3600, 3 * 3600, 60] {
        let from = now - ago_s * 10;
        for writer in &bench.writers {
            writer.discontinuity().unwrap();
        }
        bench.record(from..from + 50, [1_000, 4_000]);
        bench.recorded_to((from + 50) * PICTURE_US);
        let start = (from + 10) * PICTURE_US;
        events.push(bench.event(Uuid::new_v4(), start, Some(start + 3 * S)));
    }
    // The index knows its oldest footage once it is committed.
    bench.archive.shutdown().unwrap();
    let shelf = Shelf {
        locks: true,
        ..Default::default()
    };
    let store = FakeStore::open(shelf).unwrap();
    let (goal, home) = (bench.goal(&store.target()), bench.home.clone());
    let watched = Watched::alone(Order::Online(Box::new(goal.clone())), home.clone());
    let mut queue = bench.queue();
    let queued: Vec<_> = events.iter().map(|e| (e.clone(), false)).collect();
    queue.add_online("cloud", &queued, 1).unwrap();
    let start = Box::new(process);
    let mut sender = Sender::new("cloud", bench.queue(), &watched, &bench.recorder, start);
    // What the store has of each event, without the numbers.
    let there = || -> Vec<Vec<String>> {
        let order = store.shelf().order.clone();
        let of = |event: &Event| {
            let last: String = event.id.chars().rev().take(8).collect();
            let own = format!("-{last}/");
            let names = order.iter().filter_map(|n| n.split_once(&own));
            let mut names: Vec<_> = names
                .map(|(_, name)| name.split(['-', '.']).next().unwrap().to_owned())
                .collect();
            names.sort();
            names
        };
        events.iter().map(of).collect()
    };

    let away = bench.recorder.watching_from_away();
    while sender.turn(&goal, &home).unwrap() != Turn::MakingWay {}
    let all = ["details", "details", "full", "small"];
    assert_eq!(there(), [&all[..], &[], &["details", "small"]]);
    assert_eq!(queue.figures("cloud", 2).unwrap().stored, 1);

    drop(away);
    run(&mut sender, &goal, &home).unwrap();
    assert_eq!(there(), [&all[..], &all, &all]);
    assert_eq!(queue.figures("cloud", 2).unwrap().stored, 3);
}

/// 29 December 2026: resuming made the live view from away stop for a second at a time, at half the limit.
#[test]
fn copies_take_a_tenth_of_the_limit_beside_somebody_who_watches_from_away() {
    assert_eq!(beside_viewers(18_000_000), 1_800_000);
    // Never so little that nothing gets through, never more than was allowed, and no limit isn't one here.
    assert_eq!(beside_viewers(5_000_000), 1_000_000);
    assert_eq!(beside_viewers(500_000), 500_000);
    assert_eq!(beside_viewers(0), 2_000_000);
}

/// On 31 December 2026 the steps piled up until neither side could write any more.
#[test]
fn steps_that_were_waiting_dont_hold_up_what_matters() {
    let bench = Bench::new();
    let store = FakeStore::open(Shelf::default()).unwrap();
    let goal = bench.goal(&store.target());
    let watched = Watched::alone(Order::Online(Box::new(goal)), bench.home.clone());
    let start: Start<'_> = Box::new(process);
    let mut sender = Sender::new("cloud", bench.queue(), &watched, &bench.recorder, start);
    let (ours, mut theirs) = UnixStream::pair().unwrap();
    for _ in 0..200 {
        helper::send(&mut theirs, &Say::Step).unwrap();
    }
    helper::send(&mut theirs, &Say::Done(1, Err((&Fault::NeedsKey).into()))).unwrap();
    sender.link = Some(Box::new(ours));
    assert!(matches!(sender.newest().unwrap(), Say::Done(1, _)));
}
