//! The first retention pass on the server's own writer: how long the
//! writer is held, how deep its input grows meanwhile, and whether anything is dropped.
//!
//! The server runs retention as store tasks on this writer ([`Outputs::run_on_writer`]), in order with the writes, so
//! a long turn holds every write queued behind it. Here the writer, its image thread, its queue and its bounds are the
//! production ones ([`Outputs::start`]); only the step outputs are made up: one track per camera, a stored sample per
//! camera at 10 Hz through [`Sink::step`], and a preview picture per camera every 7.5 s through the image thread, as
//! the writer sees at its busiest. A driver stands for the analysis thread: the first turn is queued at once, and then,
//! every 250 ms, the next one when none is queued and the pass is not finished. The pass is built inside the first
//! turn, as the server builds it, so the time to build it counts in that turn. With [`RetainBudget::UNLIMITED`] the
//! pass is one turn, as it was before passes were split into turns.
//!
//! The month store comes from `tools/analysis-bench` (which cannot depend on this crate without changing the lock
//! file), built and described there; see [`the_first_pass_on_a_month`].

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sw_analysis_store::{
    AnalysisStore, NewRun, PhaseTimes, RetainBudget, RetainPass, RetentionLimits, RetentionReport,
    RunKind,
};
use sw_geom::{Rect, Us};
use sw_track::report::{Lifecycle, ReportOut, Sample, TrackState};
use uuid::Uuid;

use super::tests::{FakeEncoder, Names, TempDir};
use super::*;
use crate::camera::StepOut;
use crate::runtime::{CameraRef, FIRST_MODEL, LivePictures};

const DAY: Us = 86_400 * 1_000_000;

/// What one pass on the production writer measured.
#[derive(Debug)]
struct Figures {
    pass_s: f64,
    turns: u64,
    first_turn: Duration,
    longest_turn: Duration,
    /// The phase that took most of the longest turn: "begin" (building the pass, with the server's age floor lookup
    /// and image directory check), or one of [`PhaseTimes`]'s.
    longest_in: &'static str,
    /// Building the pass in the first turn, as the server's `begin` does.
    begin: Duration,
    /// Each phase's time over the whole pass.
    phases: PhaseTimes,
    /// The most messages in the writer's input at once, and of them sample batches and images (bounds 4,096 and 16).
    max_inbox: usize,
    max_sample_batches: usize,
    max_images: usize,
    /// The most batches the writer held for a retry or behind one.
    max_waiting: usize,
    steps: u64,
    stats: OutputStats,
    report: RetentionReport,
}

/// What a store to run the pass on holds and when.
struct Setup {
    cameras: Vec<String>,
    now_us: Us,
    floor_us: Us,
}

#[derive(Default)]
struct Turns {
    pass: Option<RetainPass>,
    first: Option<Duration>,
    longest: Duration,
    longest_in: &'static str,
    begin: Duration,
    done: bool,
    failed: Option<String>,
}

/// Runs the pass on the store in `dir` (`analysis.sqlite` and `images/`) on a production writer under load.
fn first_pass(dir: &Path, setup: &Setup, budget: RetainBudget) -> Figures {
    let mut store = AnalysisStore::open(&dir.join("analysis.sqlite"), &dir.join("images")).unwrap();
    let run = store
        .live_run(NewRun {
            kind: RunKind::Live,
            model: "bench@1".to_string(),
            model_sha256: "0".repeat(64),
            compute: "gpu".to_string(),
            label: None,
            started_us: setup.now_us,
        })
        .unwrap();
    let (now_us, floor_us) = (setup.now_us, setup.floor_us);
    let started = Instant::now();
    let clock: Clock = Arc::new(move || {
        now_us + i64::try_from(started.elapsed().as_micros()).unwrap_or(i64::MAX / 2)
    });
    let outputs = Arc::new(
        Outputs::start(OutputsConfig {
            store: Box::new(store),
            run,
            mirror: None,
            encoder: Box::new(FakeEncoder::default()),
            notices: None,
            names: Arc::new(Names),
            clock,
        })
        .unwrap(),
    );
    let stop = Arc::new(AtomicBool::new(false));

    let producer = {
        let (outputs, stop, cameras) = (outputs.clone(), stop.clone(), setup.cameras.clone());
        std::thread::spawn(move || produce(&outputs, &stop, &cameras, now_us))
    };
    let maxima = Arc::new(Mutex::new((0usize, 0usize, 0usize, 0usize)));
    let monitor = {
        let (outputs, stop, maxima) = (outputs.clone(), stop.clone(), maxima.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::Acquire) {
                let (items, samples, images) = {
                    let i = outputs.inner().lock_inbox();
                    (i.items.len(), i.samples, i.images)
                };
                let waiting = outputs.backlog().1;
                let mut m = maxima.lock().unwrap();
                *m = (
                    m.0.max(items),
                    m.1.max(samples),
                    m.2.max(images),
                    m.3.max(waiting),
                );
                drop(m);
                std::thread::sleep(Duration::from_millis(1));
            }
        })
    };

    let turns = Arc::new(Mutex::new(Turns::default()));
    let queued = Arc::new(AtomicBool::new(false));
    let cameras = setup.cameras.clone();
    let limits = RetentionLimits {
        preview_max_bytes: 20_000_000_000,
        analysis_max_age_us: i64::MAX,
        free_bytes: None,
        free_reserve_bytes: 0,
    };
    let pass_started = Instant::now();
    loop {
        {
            let t = turns.lock().unwrap();
            if t.done {
                break;
            }
            assert!(t.failed.is_none(), "{:?}", t.failed);
        }
        if !queued.swap(true, Ordering::AcqRel) {
            let (turns, queued, cameras) = (turns.clone(), queued.clone(), cameras.clone());
            outputs.run_on_writer(Box::new(move |store: &mut AnalysisStore| {
                let at = Instant::now();
                let mut t = turns.lock().unwrap();
                let mut begun = Duration::ZERO;
                let result = (|| {
                    let mut pass = match t.pass.take() {
                        Some(pass) => pass,
                        None => {
                            let pass = begin(store, &cameras, floor_us, now_us, limits)?;
                            begun = at.elapsed();
                            pass
                        }
                    };
                    let finished = store.retain_turn(&mut pass, budget)?;
                    t.pass = Some(pass);
                    Ok::<bool, sw_analysis_store::StoreError>(finished)
                })();
                let took = at.elapsed();
                t.first.get_or_insert(took);
                if begun > Duration::ZERO {
                    t.begin = begun;
                }
                if took > t.longest {
                    t.longest = took;
                    t.longest_in = match t.pass.as_ref().map(|p| p.turn_times().slowest()) {
                        Some((_, in_phase)) if begun > in_phase => "begin",
                        Some((phase, _)) => phase,
                        None => "begin",
                    };
                }
                match result {
                    Ok(finished) => t.done = finished,
                    Err(e) => t.failed = Some(e.to_string()),
                }
                queued.store(false, Ordering::Release);
            }));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let pass_s = pass_started.elapsed().as_secs_f64();
    // One more second of writes after the pass, then the writer applies what it holds.
    std::thread::sleep(Duration::from_secs(1));
    stop.store(true, Ordering::Release);
    let steps = producer.join().unwrap();
    monitor.join().unwrap();
    // The writes the producer made last are applied before shutdown counts anything as lost.
    while outputs.backlog() != (0, 0) {
        std::thread::sleep(Duration::from_millis(10));
    }
    let shutdown = outputs.shutdown();
    assert_eq!(shutdown.unwritten, 0, "{shutdown:?}");
    let stats = outputs.stats();
    let mut t = turns.lock().unwrap();
    let pass = t.pass.take().unwrap();
    let m = *maxima.lock().unwrap();
    Figures {
        pass_s,
        turns: pass.turns(),
        first_turn: t.first.unwrap_or_default(),
        longest_turn: t.longest,
        longest_in: t.longest_in,
        begin: t.begin,
        phases: pass.pass_times(),
        max_inbox: m.0,
        max_sample_batches: m.1,
        max_images: m.2,
        max_waiting: m.3,
        steps,
        stats,
        report: pass.report().clone(),
    }
}

/// Builds the pass as the server's `begin` does on a store's first pass: the age floor, seeded from the oldest data the
/// store holds when none is stored (the full lookup a first pass makes), the image directory's identity, then the pass.
fn begin(
    store: &mut AnalysisStore,
    cameras: &[String],
    floor_us: Us,
    now_us: Us,
    limits: RetentionLimits,
) -> Result<RetainPass, sw_analysis_store::StoreError> {
    let by_wall = now_us - 31 * DAY;
    let floor = match store.age_floor()? {
        Some(stored) => stored,
        None => store
            .oldest_us()?
            .map_or(by_wall, |oldest| oldest.min(by_wall)),
    };
    store.set_age_floor(floor)?;
    store.retain_pass(cameras, &|_| Some(floor_us), now_us, limits)
}

/// A stored sample per camera every 100 ms through [`Sink::step`] (its track started by the first), and a preview per
/// camera every 7.5 s, the cameras spread over it, through the image thread. Returns the step outputs made.
fn produce(outputs: &Outputs, stop: &AtomicBool, cameras: &[String], now_us: Us) -> u64 {
    let live = LivePictures::new();
    let tracks: Vec<Uuid> = (0..cameras.len())
        .map(|c| Uuid::from_u128(0xfeed << 64 | c as u128))
        .collect();
    let rect = Rect::new(0.1, 0.1, 0.2, 0.3).unwrap();
    let started = Instant::now();
    let mut steps = 0u64;
    let mut tick = 0u64;
    while !stop.load(Ordering::Acquire) {
        let at = now_us + i64::try_from(tick).unwrap() * 100_000;
        for (c, id) in cameras.iter().enumerate() {
            let camera = CameraRef {
                index: c,
                id,
                model: FIRST_MODEL,
            };
            let lifecycle = if tick == 0 {
                vec![Lifecycle::Started(TrackState {
                    id: tracks[c],
                    class: 1,
                    start_us: at,
                    last_us: at,
                    last_rect: rect,
                    max_confidence: 0.8,
                    confirmed_us: None,
                    moved_us: None,
                    counted_us: None,
                    stationary_since_us: None,
                    zones: Vec::new(),
                    samples: 1,
                    end: None,
                })]
            } else {
                Vec::new()
            };
            let report = ReportOut {
                sample_us: at,
                ops: Vec::new(),
                lifecycle,
                stored: vec![(
                    tracks[c],
                    Sample {
                        at_us: at,
                        rect,
                        confidence: 0.8,
                        measured: true,
                        still: false,
                    },
                )],
            };
            outputs.step(
                camera,
                StepOut {
                    report,
                    incidents: Vec::new(),
                    snapshot: None,
                    extra_snapshots: Vec::new(),
                    left_states: None,
                },
                None,
            );
            steps += 1;
            if (tick + c as u64 * 7).is_multiple_of(75) {
                let y = vec![16; 640 * 360];
                let uv = vec![128; 640 * 360 / 2];
                let picture =
                    sw_vision::Picture::from_nv12(at, 0, 640, 360, 16.0 / 9.0, y, uv).unwrap();
                let held = crate::runtime::HeldPicture::new(picture, &live);
                let cam: Arc<str> = Arc::from(id.as_str());
                images::offer_preview(&outputs.inner, c, &cam, &held);
            }
        }
        tick += 1;
        let due = started + Duration::from_millis(100 * tick);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
    }
    steps
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn print(name: &str, f: &Figures) {
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    let p = &f.phases;
    println!(
        "{name}: pass {:.1} s, {} turns, first turn {:.1} ms (begin {:.1} ms), longest turn {:.1} ms (most of it in \
         {}); phases over the pass: paths {:.1}, rows {:.1}, preview packs {:.1}, snapshot packs {:.1}, caps {:.1}, \
         runs {:.1} ms; most in the writer's input {} messages ({} sample batches of 4,096, {} images of 16), {} \
         batches held; {} step outputs; {:?}; removed {:?}",
        f.pass_s,
        f.turns,
        ms(f.first_turn),
        ms(f.begin),
        ms(f.longest_turn),
        f.longest_in,
        ms(p.paths),
        ms(p.rows),
        ms(p.preview_packs),
        ms(p.snapshot_packs),
        ms(p.caps),
        ms(p.runs),
        f.max_inbox,
        f.max_sample_batches,
        f.max_images,
        f.max_waiting,
        f.steps,
        f.stats,
        f.report,
    );
}

/// Nothing was lost on the writer while the pass ran.
fn assert_nothing_dropped(f: &Figures) {
    assert_eq!(f.stats.dropped_writes, 0, "{f:?}");
    assert_eq!(f.stats.batches_dropped, 0, "{f:?}");
    assert_eq!(f.stats.retries, 0, "{f:?}");
    assert_eq!(f.stats.previews_dropped, 0, "{f:?}");
}

/// A small store: three cameras, each with 40 ended tracks and 30 previews from two days ago.
fn small_store(dir: &Path) -> Setup {
    let now_us = super::tests::T0;
    let cameras: Vec<String> = (0..3).map(super::tests::camera_id).collect();
    let (mut store, run) = {
        std::fs::create_dir_all(dir.join("images")).unwrap();
        let mut store =
            AnalysisStore::open(&dir.join("analysis.sqlite"), &dir.join("images")).unwrap();
        let run = store
            .live_run(NewRun {
                kind: RunKind::Live,
                model: "old@1".to_string(),
                model_sha256: "0".repeat(64),
                compute: "gpu".to_string(),
                label: None,
                started_us: now_us - 3 * DAY,
            })
            .unwrap();
        (store, run)
    };
    let old = now_us - 2 * DAY;
    for (c, camera) in cameras.iter().enumerate() {
        let ops = (0..40u128)
            .map(|n| {
                let start = old + i64::try_from(n).unwrap() * 60_000_000;
                WriteOp::Track(sw_analysis_store::TrackRow {
                    uuid: Uuid::from_u128((c as u128) << 64 | n),
                    run: run.id,
                    camera: camera.clone(),
                    class: 1,
                    start_us: start,
                    last_us: start + 1_000_000,
                    end_us: Some(start + 1_000_000),
                    end_reason: Some("lost".to_string()),
                    confirmed_us: Some(start),
                    moved_us: None,
                    counted_us: None,
                    stationary_since_us: None,
                    max_confidence: 50_000,
                    samples: 0,
                })
            })
            .collect();
        store.apply(ops).unwrap();
        for n in 0..30 {
            store
                .append_preview(
                    camera,
                    old + n * 600_000_000,
                    sw_analysis_store::Image {
                        width: 320,
                        height: 180,
                        bytes: vec![3; 16],
                    },
                    "image/webp",
                )
                .unwrap();
        }
    }
    store.seal_due(now_us).unwrap();
    Setup {
        cameras,
        now_us,
        floor_us: now_us - DAY,
    }
}

/// The pass in turns on the production writer removes what one pass removes, and the writer drops nothing meanwhile.
#[test]
fn a_first_pass_in_turns_on_the_production_writer_drops_nothing() {
    let scratch = TempDir::new("retention-bench");
    let dir = scratch.path().join("store");
    let setup = small_store(&dir);
    let copy = scratch.path().join("copy");
    copy_dir(&dir, &copy);
    let turns = first_pass(&dir, &setup, RetainBudget { rows: 25, packs: 1 });
    let one = first_pass(&copy, &setup, RetainBudget::UNLIMITED);
    assert_eq!(turns.report, one.report);
    assert_eq!(one.report.tracks, 120, "{one:?}");
    assert!(one.report.previews > 0, "{one:?}");
    assert!(turns.turns > 1, "{turns:?}");
    assert_eq!(one.turns, 1, "{one:?}");
    for f in [&turns, &one] {
        assert_nothing_dropped(f);
        assert!(f.stats.batches_applied > 0, "{f:?}");
        assert!(f.stats.previews_stored > 0, "{f:?}");
    }
}

/// The measurement on the month store `tools/analysis-bench` builds (30 days of 10 cameras at
/// the usual rates), run in two steps, the store first:
///
/// ```text
/// SW_RETENTION_BENCH_DIR=<dir> cargo test -p analysis-bench --release -- --ignored --nocapture the_month_store_for_the_writer
/// SW_RETENTION_BENCH_STORE=<dir>/store-30 cargo test -p sw-analysis --release -- --ignored --nocapture the_first_pass_on_a_month
/// ```
///
/// Runs the pass in turns of 2,000 rows and 8 packs on the store, and as one unbounded turn on a copy; prints both.
#[test]
#[ignore]
fn the_first_pass_on_a_month() {
    let dir = std::path::PathBuf::from(
        std::env::var_os("SW_RETENTION_BENCH_STORE").expect("SW_RETENTION_BENCH_STORE"),
    );
    let described: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("bench.json")).unwrap()).unwrap();
    let setup = Setup {
        cameras: described["cameras"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c.as_str().unwrap().to_string())
            .collect(),
        now_us: described["now_us"].as_i64().unwrap(),
        floor_us: described["floor_us"].as_i64().unwrap(),
    };
    let copy = dir.with_file_name("copy");
    copy_dir(&dir, &copy);
    let turns = first_pass(
        &dir,
        &setup,
        RetainBudget {
            rows: 2_000,
            packs: 8,
        },
    );
    print("in turns", &turns);
    let one = first_pass(&copy, &setup, RetainBudget::UNLIMITED);
    print("one turn", &one);
    assert_eq!(turns.report, one.report);
}
