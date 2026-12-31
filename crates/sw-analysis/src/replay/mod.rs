//! The replay: the analysis pipeline run over stored footage into a new `replay` run, at full speed and
//! dropping nothing, so a replay with the settings of a live run gives that run's tracks, samples and incidents.
//!
//! Threads and their work:
//! - **Camera threads** (one per camera): read the camera's [`Footage`] in order, decode, run
//!   [`CameraStep::picture`] at the picture's stored time, and for every ticket hand the picture to a detector
//!   worker and wait for its result before the next picture. So every ticket is run, the results reach the step in
//!   ticket order, and the step sees exactly the calls the live runtime makes when each run finishes before the next
//!   picture: the replay of a run is the same whatever the detector's speed or the number of workers.
//! - **Detector workers** (`workers` OS threads, each with its own detector from the factory): call the blocking
//!   [`sw_vision::Detector::detect`] and apply the package's class map with the camera's `tracker.min_confidence`.
//!   They serve the cameras' tickets in the order they come; nothing is stale and nothing is merged.
//! - **The writer** of the live [`Outputs`], with no mirror, no notices and no images: the replay's tracks, samples and
//!   incidents are written by the very code that writes the live run's, batched as it batches them (500 ms or 2,000
//!   ops, a 250 ms busy timeout, the retry path). A camera thread waits while the writer has a backlog, so the
//!   replay never outruns it into its drop paths.
//!
//! Time is the footage's: pictures go in at their stored time, a recording gap is a gap to the step, and the stall
//! watchdog is played on picture time (`CameraStep::stall` 2 s after the last picture and every 250 ms while the gap
//! lasts, before the next picture), as the live watchdog calls it on a server whose camera stopped sending. Pictures
//! lost to the decoder are no such gap, up to [`LOST_GAP_US`](crate::camera::LOST_GAP_US): the step is told, and not stalled, as in the live runtime.
//!
//! Not written for a replay: previews and snapshots (snapshot asks are dropped), mirror entries, notices and
//! recording cues. The run is ended when the replay ends, also when it is interrupted or fails, and every camera's
//! live tracks end with `server_restart` at its last picture (`analysis_failed` when the detector failed), as the
//! live runtime ends them at shutdown.

pub mod check;
pub mod compare;
mod feed;
pub mod gather;
pub mod options;

pub use options::SkippedCamera;

#[cfg(feature = "test-fixtures")]
pub mod fixture;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant};

use sw_analysis_store::{AnalysisStore, Image, NewRun, NewSnapshot, RunRow, StoreError, WriteOp};
use sw_geom::{ClassCode, Rect, Us};
use sw_incident::IncidentEvent;
use sw_media::AccessUnit;
use sw_motion::{Clutter, Luma, ZoneLeftStats};
use sw_track::report::{EndReason, Lifecycle};
use sw_vision::{Decoder, Picture, Still, StillEncoder, VisionError};
use uuid::Uuid;

use crate::camera::{CameraConfig, CameraStep, StepOut};
use crate::outputs::{NoticeNames, Outputs, OutputsConfig, StoreTask, WriteStore};
use crate::runtime::{CameraRef, Clock, DetectorFactory, FIRST_MODEL, LoadedDetector, Sink};
use crate::tiles;
use feed::{Feed, Watch};

/// No picture for this long (picture time) is a stall, as the live watchdog's 2 s.
const STALL_AFTER_US: Us = 2_000_000;
/// The period of stall ticks while a gap lasts, as the live watchdog's.
const STALL_TICK_US: Us = 250_000;
/// A camera waits while the writer's input holds more messages than this.
const BACKLOG_MESSAGES: usize = 1_024;
/// A camera waits while the writer keeps or holds more batches than this (it keeps one while the store refuses).
const BACKLOG_BATCHES: usize = 2;
/// The replay fails when the writer cannot take its outputs for this long (the store refuses every write).
const STORE_PATIENCE: Duration = Duration::from_secs(60);
/// How long the end of the replay waits for the writer to apply everything and end the run.
const FLUSH_WAIT: Duration = Duration::from_secs(120);

/// One item of a camera's stored footage, in recorded order.
#[derive(Clone, Debug)]
pub enum FootageItem {
    /// A recorded access unit, with its stored time as `wall_us`.
    Unit(AccessUnit),
    /// The decoder resets and waits for a key: new decoder parameters, or a source reset in the recording.
    Reset,
    /// No footage from `start_us` to `end_us`: a recording gap, or a segment retention removed during the replay.
    Gap {
        /// First missing microsecond.
        start_us: Us,
        /// First microsecond with footage again.
        end_us: Us,
    },
}

/// A camera's stored footage over the replayed hours, read in order. `sw-server` reads it from the archive with
/// `sw_store::ArchiveReader::open_read_only`; tests give a list.
pub trait Footage: Send {
    /// The next item, `None` at the end of the hours. An error stops the replay (as failed).
    fn next_item(&mut self) -> Result<Option<FootageItem>, String>;
}

/// Footage from a list of items, for tests and fixtures.
impl Footage for VecDeque<FootageItem> {
    fn next_item(&mut self) -> Result<Option<FootageItem>, String> {
        Ok(self.pop_front())
    }
}

/// One camera to replay.
pub struct ReplayCamera {
    /// The camera's id: the replay's rows carry it, as the live run's do.
    pub id: String,
    /// The step's settings: the camera's effective settings with the replay's overrides.
    pub config: CameraConfig,
    /// The settings document recorded for the camera in the run (`camera_settings`), so every track can
    /// be traced to the settings that produced it.
    pub settings: String,
    /// Stream replayed for this camera (`"main"` or `"sub"`), recorded in the run's options.
    pub source: Option<String>,
    /// Its stored footage over the hours.
    pub footage: Box<dyn Footage>,
    /// Its decoder (`VtDecoder` on macOS, `FakeDecoder` in tests).
    pub decoder: Box<dyn Decoder>,
}

/// What a replay runs with, besides its cameras and store.
pub struct ReplayConfig {
    /// Start of the replayed hours (inclusive), in µs: pictures before it are not analysed.
    pub start_us: Us,
    /// End of the replayed hours (exclusive), in µs.
    pub end_us: Us,
    /// Detector worker threads; 0 is taken as 1.
    pub workers: usize,
    /// Explicit `--source` override (`"main"` or `"sub"`), recorded in the run's options.
    pub source: Option<String>,
    /// Explicit `--schedule` override, recorded in the run's options.
    pub schedule: Option<String>,
    /// Cameras skipped before replay started, recorded in the run's options and report.
    pub skipped: Vec<SkippedCamera>,
    /// Makes each worker's detector and gives its package's class map.
    pub detector: DetectorFactory,
    /// The run to start (its kind is forced to `replay`): the model, its package hash, the compute policy and the
    /// label.
    pub run: NewRun,
    /// Set to stop the replay early (Ctrl-C): the cameras stop at their next picture and the run is ended with
    /// what was written.
    pub stop: Arc<AtomicBool>,
    /// The wall clock in µs, for the run's start and end and the writer's batching.
    pub clock: Clock,
}

/// How a replay ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Every camera's footage over the hours was analysed.
    Completed,
    /// Stopped early by [`ReplayConfig::stop`]: the run holds what was analysed until then.
    Interrupted,
    /// Stopped early by a failure (the detector, the footage or the store): the run holds what was analysed until
    /// then.
    Failed(String),
}

/// Per-zone left-object counters in a camera's replay report.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ZoneLeftReport {
    /// Watched zone identifier (hyphenated UUID).
    pub zone_id: String,
    /// Counts measured over the replayed hours.
    pub stats: ZoneLeftStats,
}

/// One camera's counts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CameraReport {
    /// The camera's id.
    pub id: String,
    /// Pictures analysed (through `CameraStep::picture`).
    pub pictures: u64,
    /// Tickets the step issued.
    pub tickets: u64,
    /// Detector runs completed (through `CameraStep::detections`). Equal to `tickets` unless the replay stopped.
    pub runs: u64,
    /// Full-picture detector calls completed.
    pub full_calls: u64,
    /// Native-resolution tile detector calls completed.
    pub tile_calls: u64,
    /// Detector `detect` calls that returned an error.
    pub failed_calls: u64,
    /// Detector tickets that failed before `detect` ran (model load, closed pool, or lost reply).
    pub ticket_errors: u64,
    /// Cumulative detector call time on full pictures, in microseconds.
    pub full_time_us: u64,
    /// Cumulative detector call time on native tiles, in microseconds.
    pub tile_time_us: u64,
    /// Analysis picture height in pixels (for example 360 for 16:9).
    pub analysis_height: u16,
    /// Tracks the replay stored (every one has ended by the end of the replay).
    pub tracks: u64,
    /// Of those, tracks that were confirmed.
    pub confirmed_tracks: u64,
    /// Incidents the replay closed, by kind (`object`, `motion`).
    pub incidents: BTreeMap<String, u64>,
    /// The clutter filter replayed (the camera's motion parameters).
    pub clutter: Clutter,
    /// The activity start of each plain motion incident the replay closed, in order: with the filter at `clutter`.
    pub motion_starts: Vec<Us>,
    /// The same with the filter off, counted beside the replay ([`CameraStep::count_unfiltered_motion`]); equal
    /// to `motion_starts` when `clutter` is off.
    pub unfiltered_motion_starts: Vec<Us>,
    /// Microseconds of footage actually read in the window (sum of consecutive picture spans, recording gaps left out).
    pub coverage_us: u64,
    /// Gaps in the footage.
    pub gaps: u64,
    /// Stall ticks played in gaps.
    pub stall_ticks: u64,
    /// Units the decoder refused (decoding then waited for a key).
    pub decode_errors: u64,
    /// Time of the first and the last analysed picture.
    pub first_us: Option<Us>,
    /// See `first_us`.
    pub last_us: Option<Us>,
    /// Per-watched-zone left-object summary counts (empty when no zones had `left_objects` on).
    pub left_objects: Vec<ZoneLeftReport>,
}

/// What a replay did.
#[derive(Clone, Debug, PartialEq)]
pub struct ReplayReport {
    /// The replay's run, as started.
    pub run: RunRow,
    /// The replayed hours, as given.
    pub start_us: Us,
    /// See `start_us`.
    pub end_us: Us,
    /// The most native tiles any camera's detector runs used ([`CameraConfig::tiles`]).
    pub tiles: u8,
    /// How it ended.
    pub outcome: Outcome,
    /// Per camera, in the order given.
    pub cameras: Vec<CameraReport>,
    /// Cameras skipped before replay started.
    pub skipped: Vec<SkippedCamera>,
    /// Writes lost before reaching the store (the writer's `dropped_writes`); 0 unless the store faulted.
    pub dropped_writes: u64,
    /// Whether the run's end was written. False when the store refused it within the flush's wait.
    pub run_ended: bool,
}

/// Fakes the replay command uses in its own tests instead of VideoToolbox and Core ML.
pub struct TestFixture {
    /// Makes each camera's decoder.
    pub decoder: fn() -> Box<dyn Decoder>,
    /// Makes the detectors.
    pub detector: DetectorFactory,
}

/// The fakes, when a test asks for them in a build with the `test-fixtures` feature (which only test builds enable);
/// `None` in every other build, which holds no fake.
pub fn test_fixture() -> Option<TestFixture> {
    #[cfg(feature = "test-fixtures")]
    {
        fixture::from_env()
    }
    #[cfg(not(feature = "test-fixtures"))]
    {
        None
    }
}

/// Errors before the replay's run was started (nothing was written).
#[derive(Debug, thiserror::Error)]
pub enum ReplayError {
    /// The replayed hours are empty.
    #[error("the replayed hours are empty")]
    EmptyRange,
    /// No camera to replay.
    #[error("no camera to replay")]
    NoCameras,
    /// Tile count exceeds [`tiles::MAX_TILES`].
    #[error("tile count {0} exceeds the maximum of 4")]
    InvalidTiles(u8),
    /// A camera's settings make no step.
    #[error("camera {id}: {source}")]
    Settings {
        /// The camera.
        id: String,
        /// Why.
        source: sw_motion::MotionError,
    },
    /// The store refused to start the run or record its settings.
    #[error("the analysis store refused the replay's run: {0}")]
    Store(#[from] StoreError),
    /// The writer's threads could not start.
    #[error("could not start the writer: {0}")]
    Outputs(#[from] crate::outputs::OutputsError),
}

/// Replays `cameras` over the hours into a new `replay` run of `store`, and returns what it did. Blocks until the
/// replay has ended (completed, interrupted or failed) and its run is ended.
pub fn replay(
    config: ReplayConfig,
    mut store: AnalysisStore,
    cameras: Vec<ReplayCamera>,
) -> Result<ReplayReport, ReplayError> {
    if config.start_us >= config.end_us {
        return Err(ReplayError::EmptyRange);
    }
    if cameras.is_empty() {
        return Err(ReplayError::NoCameras);
    }
    // What the run records for the whole replay: the most any camera uses (each camera's own is in its settings).
    let tiles = cameras.iter().map(|c| c.config.tiles).max().unwrap_or(0);
    if tiles > tiles::MAX_TILES {
        return Err(ReplayError::InvalidTiles(tiles));
    }
    let workers = config.workers.max(1);
    let mut prepared = Vec::with_capacity(cameras.len());
    let mut initial_cameras = Vec::with_capacity(cameras.len());
    for camera in cameras {
        let step =
            CameraStep::new(camera.config.clone()).map_err(|source| ReplayError::Settings {
                id: camera.id.clone(),
                source,
            })?;
        initial_cameras.push(options::CameraRunStats {
            id: camera.id.clone(),
            source: camera.source.clone(),
            analysis_height: default_analysis_height(camera.config.aspect),
            ..options::CameraRunStats::default()
        });
        prepared.push((camera, step));
    }
    let initial_options = options::ReplayOptionsRecord {
        from_us: config.start_us,
        to_us: config.end_us,
        source: config.source.clone(),
        tiles,
        schedule: config.schedule.clone(),
        workers,
        outcome: None,
        dropped_writes: 0,
        cameras: initial_cameras,
        skipped: config.skipped.clone(),
    };
    let run =
        store.start_replay_with_options(config.run.clone(), Some(&initial_options.to_json()))?;
    let settings: Vec<WriteOp> = prepared
        .iter()
        .map(|(camera, _)| WriteOp::CameraSettings {
            camera: camera.id.clone(),
            run: run.id,
            from_us: config.start_us,
            settings: camera.settings.clone(),
        })
        .collect();
    if let Err(e) = store.apply(settings) {
        let mut failed_opts = initial_options;
        failed_opts.outcome = Some("failed".to_string());
        let _ = store.end_run_with_options(run.id, (config.clock)(), &failed_opts.to_json());
        return Err(e.into());
    }
    // The replay keeps a handle on the store, to end the run if the outputs cannot start.
    let store = Arc::new(Mutex::new(store));
    let started = Outputs::start(OutputsConfig {
        store: Box::new(ReplayStore(Arc::clone(&store))),
        run: run.clone(),
        mirror: None,
        encoder: Box::new(NoStills),
        notices: None,
        names: Arc::new(NoNames),
        clock: Arc::clone(&config.clock),
    });
    let outputs = match started {
        Ok(outputs) => outputs,
        Err(e) => {
            let mut failed_opts = initial_options;
            failed_opts.outcome = Some("failed".to_string());
            let _ = lock_store(&store).end_run_with_options(
                run.id,
                (config.clock)(),
                &failed_opts.to_json(),
            );
            return Err(e.into());
        }
    };
    drop(store);

    let pool = Pool::default();
    let shared = Shared {
        outputs: &outputs,
        pool: &pool,
        stop: &config.stop,
        failure: Mutex::new(None),
        start_us: config.start_us,
        end_us: config.end_us,
    };
    let mut reports = Vec::with_capacity(prepared.len());
    let camera_sources: Vec<Option<String>> =
        prepared.iter().map(|(c, _)| c.source.clone()).collect();
    std::thread::scope(|scope| {
        let mut worker_threads = Vec::with_capacity(workers);
        for n in 0..workers {
            let pool = &pool;
            let factory = Arc::clone(&config.detector);
            // Taken here, so a worker that never starts gives its seat back when its closure is dropped.
            let seat = pool.seat();
            let spawned = std::thread::Builder::new()
                .name(format!("sw-replay-detector-{n}"))
                .spawn_scoped(scope, move || {
                    let _seat = seat;
                    worker(pool, &factory)
                });
            match spawned {
                Ok(thread) => worker_threads.push(thread),
                Err(e) => shared.fail(format!("could not start a detector worker: {e}")),
            }
        }
        let mut camera_threads = Vec::with_capacity(prepared.len());
        for (index, (camera, step)) in prepared.into_iter().enumerate() {
            let shared = &shared;
            let id = camera.id.clone();
            let default_h = default_analysis_height(camera.config.aspect);
            let spawned = std::thread::Builder::new()
                .name(format!("sw-replay-camera-{index}"))
                .spawn_scoped(scope, move || CameraRun::run(shared, index, camera, step));
            match spawned {
                Ok(thread) => camera_threads.push((index, id, default_h, thread)),
                Err(e) => {
                    shared.fail(format!("could not start camera {id}'s thread: {e}"));
                    reports.push((
                        index,
                        CameraReport {
                            id,
                            analysis_height: default_h,
                            ..CameraReport::default()
                        },
                    ));
                }
            }
        }
        for (index, id, default_h, thread) in camera_threads {
            match thread.join() {
                Ok(report) => reports.push((index, report)),
                Err(_) => {
                    shared.fail(format!("camera {id}'s thread panicked"));
                    reports.push((
                        index,
                        CameraReport {
                            id,
                            analysis_height: default_h,
                            ..CameraReport::default()
                        },
                    ));
                }
            }
        }
        pool.close();
        for thread in worker_threads {
            if thread.join().is_err() {
                shared.fail("a detector worker panicked".to_string());
            }
        }
    });

    reports.sort_by_key(|(index, _)| *index);
    let reports: Vec<CameraReport> = reports.into_iter().map(|(_, report)| report).collect();
    let failure = shared.failure();
    let outcome = match failure {
        Some(why) => Outcome::Failed(why),
        None if config.stop.load(Ordering::Acquire) => Outcome::Interrupted,
        None => Outcome::Completed,
    };
    let outcome_str = match &outcome {
        Outcome::Completed => "completed",
        Outcome::Interrupted => "interrupted",
        Outcome::Failed(_) => "failed",
    };
    // Wait until the writer has applied or dropped every batch queued by the cameras, so `dropped_writes` is exact
    // before we commit the final options and `ended_us` together in one atomic SQLite statement.
    let flushed = flush_writer(&outputs);
    let dropped_before_end = outputs.stats().dropped_writes;
    let final_options = options::ReplayOptionsRecord {
        from_us: config.start_us,
        to_us: config.end_us,
        source: config.source,
        tiles,
        schedule: config.schedule,
        workers,
        outcome: Some(outcome_str.to_string()),
        dropped_writes: dropped_before_end,
        cameras: reports
            .iter()
            .zip(camera_sources)
            .map(|(r, source)| options::CameraRunStats {
                id: r.id.clone(),
                source,
                analysis_height: if r.analysis_height > 0 {
                    r.analysis_height
                } else {
                    360
                },
                pictures: r.pictures,
                tickets: r.tickets,
                runs: r.runs,
                full_calls: r.full_calls,
                tile_calls: r.tile_calls,
                failed_calls: r.failed_calls,
                ticket_errors: r.ticket_errors,
                full_time_us: r.full_time_us,
                tile_time_us: r.tile_time_us,
                coverage_us: r.coverage_us,
                gaps: r.gaps,
                decode_errors: r.decode_errors,
            })
            .collect(),
        skipped: config.skipped.clone(),
    };
    let run_ended =
        flushed && end_run_atomic(&outputs, &run, &config.clock, final_options.to_json());
    let dropped_writes = outputs.stats().dropped_writes;
    let shutdown = outputs.shutdown();
    Ok(ReplayReport {
        run,
        start_us: config.start_us,
        end_us: config.end_us,
        tiles,
        outcome,
        cameras: reports,
        skipped: config.skipped,
        dropped_writes: dropped_writes.saturating_add(shutdown.unwritten),
        run_ended,
    })
}

fn default_analysis_height(aspect: f32) -> u16 {
    if !aspect.is_finite() || aspect <= 0.0 {
        return 360;
    }
    let half = (640.0 / aspect / 2.0).round().clamp(1.0, 10_000.0) as u16;
    half.saturating_mul(2)
}

/// Waits until the writer has applied or dropped every batch queued before this call.
fn flush_writer(outputs: &Outputs) -> bool {
    let (tx, rx) = mpsc::sync_channel(1);
    outputs.run_on_writer(Box::new(move |_| {
        let _ = tx.send(());
    }));
    rx.recv_timeout(FLUSH_WAIT).is_ok()
}

/// Atomically stores `final_options` and `ended_us` on `run` in one SQLite statement on the writer thread.
fn end_run_atomic(outputs: &Outputs, run: &RunRow, clock: &Clock, final_options: String) -> bool {
    let (tx, rx) = mpsc::sync_channel(1);
    let id = run.id;
    let clock = Arc::clone(clock);
    outputs.run_on_writer(Box::new(move |store: &mut AnalysisStore| {
        // The store may be busy for a moment (the live writer holds the lock): a few tries.
        let mut ended = false;
        for attempt in 0..10u64 {
            if store
                .end_run_with_options(id, clock(), &final_options)
                .is_ok()
            {
                ended = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100u64.saturating_mul(attempt + 1)));
        }
        let _ = tx.send(ended);
    }));
    rx.recv_timeout(FLUSH_WAIT).unwrap_or(false)
}

/// What the camera threads share.
struct Shared<'a> {
    outputs: &'a Outputs,
    pool: &'a Pool,
    stop: &'a AtomicBool,
    /// The first failure; every camera stops at its next picture once it is set.
    failure: Mutex<Option<String>>,
    start_us: Us,
    end_us: Us,
}

impl Shared<'_> {
    fn lock_failure(&self) -> MutexGuard<'_, Option<String>> {
        self.failure.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records a failure (the first one is kept).
    fn fail(&self, why: String) {
        let mut failure = self.lock_failure();
        if failure.is_none() {
            *failure = Some(why);
        }
    }

    fn failed(&self) -> bool {
        self.lock_failure().is_some()
    }

    fn failure(&self) -> Option<String> {
        self.lock_failure().clone()
    }

    fn stopping(&self) -> bool {
        self.stop.load(Ordering::Acquire) || self.failed()
    }
}

/// One camera's replay, on its own thread.
struct CameraRun<'a, 's> {
    shared: &'a Shared<'s>,
    index: usize,
    id: String,
    min_confidence: f32,
    /// Native tiles in each detector run ([`CameraConfig::tiles`]).
    tiles: u8,
    step: CameraStep,
    report: CameraReport,
    /// Previous analysed picture time in the current contiguous segment (cleared on gaps), for `coverage_us`.
    prev_coverage_us: Option<Us>,
}

impl<'a, 's> CameraRun<'a, 's> {
    /// Replays `camera` through `step`.
    fn run(
        shared: &'a Shared<'s>,
        index: usize,
        camera: ReplayCamera,
        mut step: CameraStep,
    ) -> CameraReport {
        let clutter = camera.config.motion.clutter;
        if clutter != Clutter::Off {
            step.count_unfiltered_motion();
        }
        let tiles = camera.config.tiles;
        let mut feed = Feed::new(
            camera.footage,
            camera.decoder,
            tiles > 0,
            shared.start_us,
            shared.end_us,
        );
        let mut run = CameraRun {
            shared,
            index,
            min_confidence: camera.config.tracker.min_confidence,
            tiles,
            report: CameraReport {
                id: camera.id.clone(),
                clutter,
                analysis_height: default_analysis_height(camera.config.aspect),
                ..CameraReport::default()
            },
            id: camera.id,
            step,
            prev_coverage_us: None,
        };
        while !shared.stopping() {
            match feed.step(&mut run) {
                Ok(true) => {}
                Ok(false) => break,
                Err(e) => {
                    shared.fail(format!("camera {}: reading footage: {e}", run.id));
                    break;
                }
            }
        }
        let reason = if shared.failed() {
            EndReason::AnalysisFailed
        } else {
            if !shared.stop.load(Ordering::Acquire) {
                feed.run_out(&mut run);
            }
            EndReason::ServerRestart
        };
        run.end(feed.last_us().unwrap_or(shared.start_us), reason)
    }

    fn end(mut self, at_us: Us, reason: EndReason) -> CameraReport {
        let out = self.step.end(at_us, reason);
        self.emit(out);
        self.report.left_objects = self
            .step
            .left_object_stats()
            .into_iter()
            .map(|(zone, stats)| ZoneLeftReport {
                zone_id: zone.hyphenated().to_string(),
                stats,
            })
            .collect();
        self.report
    }

    /// A step output to the writer (its snapshot ask dropped), once the writer has room.
    fn emit(&mut self, mut out: StepOut) {
        out.snapshot = None;
        out.extra_snapshots.clear();
        out.left_states = None;
        let off = self.report.clutter == Clutter::Off;
        for event in &out.incidents {
            if let IncidentEvent::Motion(incident) = event {
                self.report.motion_starts.push(incident.activity_start_us);
                if off {
                    self.report
                        .unfiltered_motion_starts
                        .push(incident.activity_start_us);
                }
            }
        }
        let unfiltered = self.step.take_unfiltered_motion();
        self.report.unfiltered_motion_starts.extend(unfiltered);
        if out.report.ops.is_empty()
            && out.report.lifecycle.is_empty()
            && out.report.stored.is_empty()
            && out.incidents.is_empty()
        {
            return;
        }
        for record in &out.report.lifecycle {
            if let Lifecycle::Ended(track) = record {
                self.report.tracks = self.report.tracks.saturating_add(1);
                if track.confirmed_us.is_some() {
                    self.report.confirmed_tracks = self.report.confirmed_tracks.saturating_add(1);
                }
            }
        }
        for event in &out.incidents {
            if let IncidentEvent::Closed(incident)
            | IncidentEvent::Motion(incident)
            | IncidentEvent::LeftObject(incident) = event
            {
                let count = self
                    .report
                    .incidents
                    .entry(incident.kind.as_str().to_string())
                    .or_default();
                *count = count.saturating_add(1);
            }
        }
        self.wait_for_writer();
        let camera = CameraRef {
            index: self.index,
            id: &self.id,
            model: FIRST_MODEL,
        };
        self.shared.outputs.step(camera, out, None);
    }

    /// Waits while the writer has a backlog; fails the replay when it has had one for [`STORE_PATIENCE`]. The output
    /// is still passed on (and written once the store takes it, or counted as dropped).
    fn wait_for_writer(&self) {
        let started = Instant::now();
        loop {
            // Stopping (interrupted or failed): never wait on a store that may be what failed.
            if self.shared.stopping() {
                return;
            }
            let (messages, batches) = self.shared.outputs.backlog();
            if messages <= BACKLOG_MESSAGES && batches <= BACKLOG_BATCHES {
                return;
            }
            if started.elapsed() > STORE_PATIENCE {
                self.shared.fail(format!(
                    "the analysis store took no writes for {} s",
                    STORE_PATIENCE.as_secs()
                ));
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

impl Watch for CameraRun<'_, '_> {
    fn picture(&mut self, picture: Picture, native: Option<Picture>, lost: bool) -> bool {
        let at_us = picture.at_us();
        let step = &mut self.step;
        if lost {
            step.pictures_lost();
        }
        let mut new_id = Uuid::new_v4;
        let out = picture.with_luma(|data, width, height, stride| {
            step.picture(
                at_us,
                Luma {
                    data,
                    width,
                    height,
                    stride,
                },
                &mut new_id,
            )
        });
        let Ok(out) = out else {
            self.report.decode_errors = self.report.decode_errors.saturating_add(1);
            self.prev_coverage_us = None;
            return false;
        };
        self.report.pictures = self.report.pictures.saturating_add(1);
        if let Some(prev) = self.prev_coverage_us {
            let span = at_us.saturating_sub(prev);
            if span > 0 && span < STALL_AFTER_US {
                self.report.coverage_us = self.report.coverage_us.saturating_add(span as u64);
            }
        }
        self.prev_coverage_us = Some(at_us);
        self.report.analysis_height = picture.height();
        self.report.first_us.get_or_insert(at_us);
        self.report.last_us = Some(at_us);
        let ticket = out.ticket;
        self.emit(out.step);
        let Some(ticket) = ticket else {
            return true;
        };
        self.report.tickets = self.report.tickets.saturating_add(1);
        let tile_crops = match &native {
            Some(native) if self.tiles > 0 => {
                let placements = self
                    .step
                    .plan_tiles(&ticket, native.width(), native.height());
                tiles::cut(native, &placements)
            }
            _ => Vec::new(),
        };
        let outcome = self
            .shared
            .pool
            .detect(picture, tile_crops, self.min_confidence);
        self.report.full_calls = self.report.full_calls.saturating_add(outcome.full_calls);
        self.report.tile_calls = self.report.tile_calls.saturating_add(outcome.tile_calls);
        self.report.failed_calls = self
            .report
            .failed_calls
            .saturating_add(outcome.failed_calls);
        self.report.ticket_errors = self
            .report
            .ticket_errors
            .saturating_add(outcome.ticket_errors);
        self.report.full_time_us = self
            .report
            .full_time_us
            .saturating_add(outcome.full_time_us);
        self.report.tile_time_us = self
            .report
            .tile_time_us
            .saturating_add(outcome.tile_time_us);
        match outcome.result {
            Ok(detections) => {
                self.report.runs = self.report.runs.saturating_add(1);
                let out = self.step.detections(&ticket, detections, &mut new_id);
                self.emit(out);
            }
            Err(why) => {
                self.step.discarded(&ticket);
                self.shared.fail(format!("detector: {why}"));
            }
        }
        true
    }

    fn stall(&mut self, at_us: Us) {
        let out = self.step.stall(at_us);
        self.emit(out);
        self.report.stall_ticks = self.report.stall_ticks.saturating_add(1);
    }

    fn source_boundary(&mut self) {
        self.step.source_boundary();
    }

    fn broke(&mut self) {
        self.prev_coverage_us = None;
    }

    fn gap(&mut self) {
        self.report.gaps = self.report.gaps.saturating_add(1);
    }

    fn refused(&mut self) {
        self.report.decode_errors = self.report.decode_errors.saturating_add(1);
    }
}

/// One detector run's boxes: where, how sure, and the class.
type Detections = Vec<(Rect, f32, ClassCode)>;

/// Result and call/time counts for one detector ticket, preserving prior succeeded calls if a later tile fails.
struct DetectOutcome {
    result: Result<Detections, String>,
    full_calls: u64,
    tile_calls: u64,
    failed_calls: u64,
    ticket_errors: u64,
    full_time_us: u64,
    tile_time_us: u64,
}

impl DetectOutcome {
    /// A ticket that failed before `detect` ran (model load failure, closed pool, or lost worker reply).
    fn ticket_error(why: String) -> Self {
        Self {
            result: Err(why),
            full_calls: 0,
            tile_calls: 0,
            failed_calls: 0,
            ticket_errors: 1,
            full_time_us: 0,
            tile_time_us: 0,
        }
    }
}

/// A detector run asked of the workers.
struct DetectJob {
    picture: Picture,
    tiles: Vec<tiles::TileCrop>,
    min_confidence: f32,
    reply: mpsc::SyncSender<DetectOutcome>,
}

/// The detector workers' queue: every job is run, in the order it came.
#[derive(Default)]
struct Pool {
    state: Mutex<PoolState>,
    wake: Condvar,
}

#[derive(Default)]
struct PoolState {
    jobs: VecDeque<DetectJob>,
    closed: bool,
    /// Workers that have not gone (returned or panicked).
    workers: usize,
}

/// A worker's place in the pool. When the last worker goes, the pool closes and every queued job is answered with
/// an error (its reply dropped), so no camera waits for a run no worker will make.
struct Seat<'a>(&'a Pool);

impl Drop for Seat<'_> {
    fn drop(&mut self) {
        let jobs = {
            let mut state = self.0.lock();
            state.workers = state.workers.saturating_sub(1);
            if state.workers > 0 {
                return;
            }
            state.closed = true;
            std::mem::take(&mut state.jobs)
        };
        drop(jobs);
        self.0.wake.notify_all();
    }
}

impl Pool {
    fn lock(&self) -> MutexGuard<'_, PoolState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A seat for one more worker.
    fn seat(&self) -> Seat<'_> {
        let mut state = self.lock();
        state.workers = state.workers.saturating_add(1);
        Seat(self)
    }

    /// Runs `picture` and any `tiles` on one worker and waits for the merged, class-mapped detections and call counts.
    fn detect(
        &self,
        picture: Picture,
        tiles: Vec<tiles::TileCrop>,
        min_confidence: f32,
    ) -> DetectOutcome {
        let (reply, result) = mpsc::sync_channel(1);
        {
            let mut state = self.lock();
            if state.closed {
                return DetectOutcome::ticket_error(
                    "the detector workers have stopped".to_string(),
                );
            }
            state.jobs.push_back(DetectJob {
                picture,
                tiles,
                min_confidence,
                reply,
            });
        }
        self.wake.notify_one();
        result.recv().unwrap_or_else(|_| {
            DetectOutcome::ticket_error("the detector workers have stopped".to_string())
        })
    }

    /// The next job, or `None` once the pool is closed and empty.
    fn next(&self) -> Option<DetectJob> {
        let mut state = self.lock();
        loop {
            if let Some(job) = state.jobs.pop_front() {
                return Some(job);
            }
            if state.closed {
                return None;
            }
            state = self
                .wake
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn close(&self) {
        self.lock().closed = true;
        self.wake.notify_all();
    }
}

/// A detector worker: loads its detector at its first job, then runs jobs until the pool closes. A load error is
/// every job's answer (the replay fails at the first).
fn worker(pool: &Pool, factory: &DetectorFactory) {
    let mut loaded: Option<Result<LoadedDetector, String>> = None;
    while let Some(job) = pool.next() {
        let detector = loaded.get_or_insert_with(|| factory().map_err(|e| format!("load: {e}")));
        let outcome = match detector {
            Ok(d) => run_detect_job(d, &job.picture, &job.tiles, job.min_confidence),
            Err(e) => DetectOutcome::ticket_error(e.clone()),
        };
        // Both the scaled picture and any native tile buffers go back before the camera is told.
        drop(job.tiles);
        drop(job.picture);
        let _ = job.reply.send(outcome);
    }
}

fn run_detect_job(
    loaded: &mut LoadedDetector,
    picture: &Picture,
    tile_crops: &[tiles::TileCrop],
    min_confidence: f32,
) -> DetectOutcome {
    let run = tiles::detect(
        loaded.detector.as_mut(),
        picture,
        tile_crops,
        &loaded.classes,
        min_confidence,
    );
    let failed_calls = u64::from(run.result.is_err());
    DetectOutcome {
        result: run
            .result
            .map(|raw| loaded.classes.apply(&raw, min_confidence))
            .map_err(|e| e.to_string()),
        full_calls: run.full_calls,
        tile_calls: run.tile_calls,
        failed_calls,
        ticket_errors: 0,
        full_time_us: run.full_time_us,
        tile_time_us: run.tile_time_us,
    }
}

/// The replay's store for the writer: its rows go to the store, and every image pack call does nothing. Image packs
/// belong to the live writer (they are per camera and hour, not per run): a replay never appends a preview or a
/// snapshot, and never seals a pack, which the writer otherwise does every 60 s with whatever store it holds.
struct ReplayStore(Arc<Mutex<AnalysisStore>>);

fn lock_store(store: &Mutex<AnalysisStore>) -> MutexGuard<'_, AnalysisStore> {
    store.lock().unwrap_or_else(PoisonError::into_inner)
}

impl WriteStore for ReplayStore {
    fn apply(&mut self, ops: Vec<WriteOp>) -> Result<(), StoreError> {
        lock_store(&self.0).apply(ops)
    }

    fn append_preview(
        &mut self,
        _camera: &str,
        _at_us: Us,
        _image: Image,
        _media_type: &str,
    ) -> Result<(), StoreError> {
        Ok(())
    }

    fn append_snapshot(
        &mut self,
        _snapshot: NewSnapshot,
        _images: Vec<Image>,
    ) -> Result<(), StoreError> {
        Ok(())
    }

    fn append_late_snapshot(
        &mut self,
        _snapshot: NewSnapshot,
        _images: Vec<Image>,
    ) -> Result<(), StoreError> {
        Ok(())
    }

    fn seal_due(&mut self, _now_us: Us) -> Result<(), StoreError> {
        Ok(())
    }

    fn set_busy_timeout(&mut self, timeout: Duration) -> Result<(), StoreError> {
        lock_store(&self.0).set_busy_timeout(timeout)
    }

    fn run_task(&mut self, task: StoreTask) {
        task(&mut lock_store(&self.0));
    }
}

/// The replay stores no stills: snapshot asks are dropped before the outputs see them, so this is never called.
struct NoStills;

impl StillEncoder for NoStills {
    fn encode(
        &mut self,
        _picture: &Picture,
        _width: u16,
        _quality: u8,
    ) -> Result<Still, VisionError> {
        Err(VisionError::Unsupported(
            "a replay stores no stills".to_string(),
        ))
    }
}

/// The replay sends no notices: these names are never asked for.
struct NoNames;

impl NoticeNames for NoNames {
    fn camera(&self, camera_id: &str) -> String {
        camera_id.to_string()
    }
    fn class(&self, code: ClassCode) -> String {
        code.to_string()
    }
    fn zone(&self, _camera_id: &str, zone: Uuid) -> String {
        zone.to_string()
    }
}
