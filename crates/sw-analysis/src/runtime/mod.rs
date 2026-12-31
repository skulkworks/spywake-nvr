//! The analysis runtime around [`CameraStep`]: per camera a bus reader task and a camera
//! thread, detector workers on one [`DetectorQueue`], a [`TrackBus`], health, the stall watchdog and the detector
//! failure rule.
//!
//! Threads and their work:
//! - **Bus reader** (a tokio task per camera): reads the camera's analysis [`PacketBus`] and forwards each item
//!   into a `sync_channel(64)`. It never waits: when the channel is full it stops forwarding (each picture not
//!   forwarded counts in [`CameraCounters::skipped_full`]), and when there is room again sends `Discontinuity`
//!   and resumes at the next key.
//! - **Camera thread** (an OS thread per camera): decodes, runs [`CameraStep::picture`] under the camera's lock,
//!   hands the [`PictureOut`] to the [`Sink`] and its track ops to the [`TrackBus`], and offers the ticket to the
//!   queue; a ticket the queue gives back goes to [`CameraStep::discarded`] at once. It also runs the stall
//!   watchdog.
//! - **Detector workers** (`workers` OS threads): take tickets from the queue, call the blocking
//!   [`Detector::detect`] holding no lock, apply the class map, and run [`CameraStep::detections`] under the
//!   camera's lock, handing the [`StepOut`] to the sink and the bus. The queue keeps at most one ticket of a camera
//!   in flight, so a camera's results reach its step in picture order.
//!
//! Time: every time the runtime reads is from the injected wall clock ([`RuntimeConfig::clock`]), the clock that
//! stamps `wall_us`; threads wake at least every 20 ms of real time to look at it.
//!
//! Cameras: the runtime's camera list is indexed by the camera's [`DetectorQueue`] slot. [`Runtime::add_camera`]
//! appends a slot and [`Runtime::remove_camera`] leaves its entry empty; a slot is never reused, so a stale index
//! (a job, a sink's per-camera state) never reaches another camera. Other cameras' threads, steps, stagger and tracks
//! are untouched by either.
//!
//! Outputs: each camera's [`RecordingCue`](sw_incident::RecordingCue)s become its [`CueState`] watch
//! ([`Runtime::cues`]); everything else goes to the [`Sink`] ([`crate::outputs::Outputs`]). A sink that cannot
//! take a camera's lifecycle records ([`Sink::blocked`]) stops that camera with state `failed`, keeping its live
//! tracks and open incidents; the camera thread asks the sink every second ([`Sink::unblock`]) and, once it has room,
//! ends the kept tracks and incidents with `analysis_failed` and restarts the camera at its next key.
//!
//! Detector down: while the detector is failed, every camera's pictures are still decoded and stepped, so motion
//! is watched and published as motion incidents no detector looked at; only the tickets are let go unrun
//! ([`CameraShared::watching`] against [`CameraShared::detecting`]). A run that panics fails the detector as a load
//! error does, and its worker lives on.
//!
//! A camera that detects by itself ([`CameraSpec::boxes`]): its thread keeps each picture until the camera has said what is
//! on it, and answers the step's tickets itself. Nothing of it goes to the queue, and with no other camera to look for,
//! the workers load no detector.

mod camera_thread;
mod health;
mod sink;
mod worker;

#[cfg(test)]
mod tests;

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use sw_cadence::{
    Absorb, DetectorQueue, FULL_PACE_US, GiveWay, Load, Pace, QUIET_WAIT_US, QueueStats, Spare,
    Ticket,
};
use sw_geom::{CellMask, Polygon, Us};
use sw_incident::{IncidentSettings, PreviewPolicy};
use sw_ingest::PacketBus;
use sw_track::report::{EndReason, ZoneRule};
use sw_vision::{ClassMap, Decoder, Detector, Picture, VisionError};
use tokio::sync::watch;

use crate::boxes::{CameraBoxes, Feed};
use crate::camera::{CameraConfig, CameraStep, PictureOut, StepOut};

pub use health::{AnalysisState, Answer, CameraHealth};
pub use sink::{
    CameraRef, CountingSink, DECODER_PICTURES, HeldPicture, LivePictures, RUNTIME_PICTURES,
    SINK_PICTURES, Sink, SinkCounts, StoredSnapshot,
};
pub use sw_track_bus::{
    Seed, SeedSample, TrackBatch, TrackBus, TrackItem, TrackSeed, TrackSubscription,
};

use health::{HealthCell, Inputs};

/// The server's wall clock in µs, the clock that stamps `AccessUnit::wall_us`. Injected so tests run in
/// accelerated time.
pub type Clock = Arc<dyn Fn() -> Us + Send + Sync>;

/// The model epoch of the detector given to [`start`] ([`CameraRef::model`]).
pub const FIRST_MODEL: u64 = 1;

/// The system clock in µs since the Unix epoch (0 if the system clock is before 1970).
pub fn system_clock() -> Clock {
    Arc::new(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| Us::try_from(d.as_micros()).unwrap_or(Us::MAX))
    })
}

/// A loaded detector and the class map of its package.
pub struct LoadedDetector {
    /// The detector; one per worker.
    pub detector: Box<dyn Detector>,
    /// Its package's class map, applied to every run with the camera's `tracker.min_confidence`.
    pub classes: ClassMap,
}

/// Makes a detector: called once by each worker at start, by one worker for each retry after a failure (every
/// 60 s), and by each worker again after a recovery or a model change. An error is a load error.
pub type DetectorFactory = Arc<dyn Fn() -> Result<LoadedDetector, VisionError> + Send + Sync>;

/// Makes a camera's decoder, on its camera thread: once at start, and again 60 s after a call that failed. It is
/// handed the camera's [`LivePictures`] (which a decoder with its own pool, such as `VtDecoder`, can ignore).
pub type DecoderFactory =
    Box<dyn FnMut(&LivePictures) -> Result<Box<dyn Decoder>, VisionError> + Send>;

/// The process-wide count of unreadable picture reads (`sw_vision::apple::unreadable_reads` on macOS), logged when
/// it grows.
pub type UnreadableReads = Arc<dyn Fn() -> u64 + Send + Sync>;

/// What the runtime is started with, besides its cameras and sink.
pub struct RuntimeConfig {
    /// Detector worker threads (`detector.workers`, default 2); 0 is taken as 1.
    pub workers: usize,
    /// The wall clock in µs.
    pub clock: Clock,
    /// Makes the detector.
    pub detector: DetectorFactory,
    /// Read about once a second and logged when it grows; `None` where there is no such count.
    pub unreadable_reads: Option<UnreadableReads>,
}

/// One analysed camera.
pub struct CameraSpec {
    /// The camera's id (unique in the list).
    pub id: String,
    /// Its step's settings. `camera_index` and `cameras` are set by the runtime: at [`start`] from the camera's
    /// position and the list's length, and by [`Runtime::add_camera`] from the new queue slot and the slot count.
    pub config: CameraConfig,
    /// False starts the camera `paused` (analysis disabled for it by setting).
    pub enabled: bool,
    /// The camera's analysis bus (sub stream, or main by setting); the reader subscribes to it at start.
    pub bus: PacketBus,
    /// Makes the camera's decoder.
    pub decoder: DecoderFactory,
    /// What the camera itself says it sees, to use in place of the detector; `None` for a camera the detector looks at.
    pub boxes: Option<Arc<CameraBoxes>>,
}

/// Errors from starting or controlling the runtime.
#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    /// Two cameras in the list have this id, or [`Runtime::add_camera`] was given the id of a camera already
    /// analysed.
    #[error("camera {0} is listed twice")]
    DuplicateCamera(String),
    /// No analysed camera has this id.
    #[error("camera {0} is not analysed")]
    UnknownCamera(String),
    /// The camera's settings make no step (bad motion parameters or mask).
    #[error("camera {id}: {source}")]
    Settings {
        /// The camera.
        id: String,
        /// Why.
        source: sw_motion::MotionError,
    },
    /// A thread could not be started.
    #[error("could not start a thread: {0}")]
    Spawn(#[from] std::io::Error),
}

/// One camera's counts since start. Drops under load, in the order they are made: previews (counted by the sink),
/// routine tickets (`stale_routine`, and `merged_routine`: replaced by a newer ticket), urgent tickets older than
/// 1 s (`stale_urgent`), decoded pictures (`skipped_full`, `skipped_lagged`, `skipped_pool`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CameraCounters {
    /// Pictures that went through `CameraStep::picture`.
    pub pictures: u64,
    /// Pictures the reader did not forward because the camera thread's channel was full.
    pub skipped_full: u64,
    /// Bus items lost because the reader fell behind the bus (`Lagged`), counted as pictures.
    pub skipped_lagged: u64,
    /// Units the decoder decoded but could not output (`Ok(None)`, its pool full).
    pub skipped_pool: u64,
    /// Non-key units passed over while waiting for a key after a reset or a drop (not a drop of its own).
    pub waiting_key: u64,
    /// Units the decoder refused with an error other than `NeedKey`.
    pub decode_errors: u64,
    /// Pictures `CameraStep::picture` refused (bad luma geometry).
    pub picture_errors: u64,
    /// Tickets the step issued.
    pub tickets_issued: u64,
    /// Tickets the step did not issue because the cameras are slowed down ([`Runtime::slowed`]).
    pub tickets_held: u64,
    /// Tickets completed through `CameraStep::detections`.
    pub tickets_completed: u64,
    /// Tickets discarded unrun (through `CameraStep::discarded` when their step is still the camera's).
    pub tickets_discarded: u64,
    /// Tickets replaced in the queue by a newer ticket of the camera, which absorbed them (their run is dropped).
    pub tickets_merged: u64,
    /// Of the merged: routine tickets (the second thing dropped, with `stale_routine`).
    pub merged_routine: u64,
    /// Of the discarded: routine tickets older than 1 s.
    pub stale_routine: u64,
    /// Of the discarded: urgent tickets older than 1 s.
    pub stale_urgent: u64,
    /// Of the discarded: tickets the queue gave back on `offer` (closed, or camera out of range).
    pub refused: u64,
    /// Detector runs for this camera that returned an error (their tickets are discarded).
    pub detector_errors: u64,
    /// Detector calls on native tiles, besides the one on the full picture that every run makes.
    pub tile_calls: u64,
    /// Runs that had tiles to look at and left them out because the detector was short of time.
    pub tiles_dropped: u64,
    /// Calls of `CameraStep::stall` (none while the pictures are lost to the decoder, up to `LOST_GAP_US`).
    pub stall_ticks: u64,
    /// Decoded pictures of this camera alive now (runtime and sink).
    pub pictures_held: u64,
    /// The most decoded pictures of this camera alive at once.
    pub pictures_held_max: u64,
}

impl CameraCounters {
    /// Pictures skipped under load (`analysis_skipped_pictures`): not forwarded, lost to lag, or not output by the
    /// decoder.
    pub fn skipped_pictures(&self) -> u64 {
        self.skipped_full
            .saturating_add(self.skipped_lagged)
            .saturating_add(self.skipped_pool)
    }
}

/// Every camera looked at less often, because the detector can't keep up ([`Runtime::slowed`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slowed {
    /// The interval kept between a busy camera's detector runs, over the usual 100 ms.
    pub interval_us: Us,
    /// Wall clock (µs) when it began.
    pub since_us: Us,
    /// Detector runs a second the cameras would have between them at full pace.
    pub wanted_per_s: f64,
    /// How many of those they get, always fewer.
    pub managed_per_s: f64,
}

/// What [`Runtime::shutdown`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShutdownReport {
    /// From the call to the return.
    pub elapsed: Duration,
    /// Threads still running at the return (a decoder or detector call that does not return), left detached; they
    /// exit, touching nothing, when their call returns.
    pub threads_left: usize,
    /// Cameras whose step could not be ended because its lock stayed held (0 unless a sink blocks).
    pub cameras_not_ended: usize,
}

/// Real-time wake period of the camera threads and workers while something waits for its time.
const POLL: Duration = Duration::from_millis(20);
/// The same for a worker with nothing to wait for: it is woken when there is a job, a model or an end.
const IDLE: Duration = Duration::from_secs(1);
/// How long a camera thread waits for the next picture before it starts to look every [`POLL`]: a camera sends one
/// sooner, so its thread wakes for its pictures alone.
const NEXT_PICTURE: Duration = Duration::from_millis(250);
/// Watchdog: no picture for this long (wall clock) is a stall.
const STALL_AFTER_US: Us = health::LATE_US;
/// Watchdog: the period of `stall` calls while a stall lasts.
const STALL_TICK_US: Us = 250_000;
/// Detector failure: retry period of the factory.
const RETRY_US: Us = 60_000_000;
/// Detector failure: consecutive failed runs that stop the workers.
const FAILED_RUNS: u32 = 3;
/// The camera thread's input channel.
const CHANNEL: usize = 64;
/// Tickets older than this are discarded unrun.
const STALE_US: Us = 1_000_000;
/// A run of a picture older than this looks at the full picture alone, as does one that replaced an older ticket of its
/// camera in the queue: the detector is behind, and tiles are what it can best do without. Half of [`STALE_US`], so tiles go
/// well before any ticket does.
const TILES_LATE_US: Us = STALE_US / 2;
/// Shutdown: how long to wait for threads before ending the steps.
const JOIN_WAIT: Duration = Duration::from_millis(600);
/// Shutdown: the last moment to take a camera's lock.
const END_WAIT: Duration = Duration::from_millis(900);
/// A camera stopped by a blocked sink asks the sink again this often (wall clock).
const UNBLOCK_EVERY_US: Us = 1_000_000;

/// A camera's wanted state of incident-mode recording, from its step's recording cues: `active` is true
/// from a `Cue::Start` to the next `Cue::End`, and `starts` counts every `Cue::Start`, so a reader that missed a short
/// activity between two wake-ups still sees `starts` grow. `from_us` and `until_us` are the window the latest cues
/// stand for, on the picture time axis, so the recording matches the ranges incidents advertise. Read through
/// [`Runtime::cues`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CueState {
    /// Recording wanted now.
    pub active: bool,
    /// `Cue::Start`s since the camera was added.
    pub starts: u64,
    /// The latest `Cue::Start`'s window start (`RecordingCue::Start::from_us`): where the recording starts.
    pub from_us: Option<Us>,
    /// The latest `Cue::End`'s window end (`RecordingCue::End::until_us`): where the recording ends.
    pub until_us: Option<Us>,
    /// The window starts of the newest [`CUE_STARTS_KEPT`] `Cue::Start`s, the `n`th start's at `n %`
    /// [`CUE_STARTS_KEPT`]: a reader that was not recording and missed a whole window (its start and its end) and the
    /// next start records from the earliest one it missed ([`CueState::from_after`]).
    pub recent_from_us: [Option<Us>; CUE_STARTS_KEPT],
}

/// The `Cue::Start` window starts a [`CueState`] keeps.
pub const CUE_STARTS_KEPT: usize = 4;

impl CueState {
    /// The earliest window start of the starts after the first `seen` (those a reader that saw `seen` missed), among
    /// the newest [`CUE_STARTS_KEPT`]; the latest start's (`from_us`) when none of them is kept.
    pub fn from_after(&self, seen: u64) -> Option<Us> {
        let kept = CUE_STARTS_KEPT as u64;
        let first = seen
            .saturating_add(1)
            .max(self.starts.saturating_sub(kept - 1))
            .max(1);
        (first..=self.starts)
            .filter_map(|n| self.recent_from_us[(n % kept) as usize])
            .min()
            .or(self.from_us)
    }
}

#[derive(Default)]
pub(crate) struct Counters {
    pictures: AtomicU64,
    skipped_full: AtomicU64,
    skipped_lagged: AtomicU64,
    skipped_pool: AtomicU64,
    waiting_key: AtomicU64,
    decode_errors: AtomicU64,
    picture_errors: AtomicU64,
    issued: AtomicU64,
    held: AtomicU64,
    completed: AtomicU64,
    discarded: AtomicU64,
    merged: AtomicU64,
    merged_routine: AtomicU64,
    stale_routine: AtomicU64,
    stale_urgent: AtomicU64,
    refused: AtomicU64,
    detector_errors: AtomicU64,
    stall_ticks: AtomicU64,
    tile_calls: AtomicU64,
    tiles_dropped: AtomicU64,
    /// Items in the camera thread's channel.
    queued: AtomicUsize,
    /// Bus items the reader received (a `Lagged(n)` counts n).
    pub(crate) received: AtomicU64,
    /// Items the reader put in the channel.
    pub(crate) forwarded: AtomicU64,
    /// Items the camera thread finished with.
    pub(crate) handled: AtomicU64,
    /// Lines the camera thread logged (for the tests).
    pub(crate) logs: AtomicU64,
}

pub(crate) fn bump(counter: &AtomicU64) {
    counter.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn add(counter: &AtomicU64, n: u64) {
    counter.fetch_add(n, Ordering::Relaxed);
}

/// Why a ticket was discarded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Discard {
    StaleRoutine,
    StaleUrgent,
    Refused,
    Closed,
    Unwanted,
    DetectorError,
}

/// The camera's step and what belongs with it, behind the camera's lock.
pub(crate) struct Slot {
    pub(crate) step: CameraStep,
    pub(crate) config: CameraConfig,
    /// Counts step rebuilds; a job of an older step is discarded without reaching the new one.
    pub(crate) rebuilds: u64,
    /// Set at shutdown once the step has ended; after it the step only counts discarded tickets.
    pub(crate) closed: bool,
    pub(crate) last_picture_us: Option<Us>,
}

pub(crate) struct CameraShared {
    pub(crate) index: usize,
    pub(crate) id: String,
    pub(crate) slot: Mutex<Slot>,
    pub(crate) health: Mutex<HealthCell>,
    pub(crate) counters: Counters,
    pub(crate) live: LivePictures,
    pub(crate) bus: TrackBus,
    pub(crate) enabled: AtomicBool,
    /// The camera thread must reset its decoder and wait for a key (a re-enable, or the end of a blocked sink).
    pub(crate) restart: AtomicBool,
    /// The picture of the camera's newest job, keyed by the job's `key`. A job in the queue holds no picture: the
    /// worker that takes it takes its picture from here, and a newer job's picture replaces (and releases) an older
    /// one. So a camera holds at most three pictures whatever the number of workers: the one being analysed, this
    /// one, and the one in detection (the queue runs one job of a camera at a time). For a camera with tiles the native
    /// picture goes with it, so at most three of those are held as well.
    pending: Mutex<Option<(u64, JobPicture)>>,
    /// The last job key handed out (camera thread only).
    pub(crate) last_key: AtomicU64,
    /// A worker holds one of this camera's jobs (for the test harness).
    pub(crate) in_flight: AtomicBool,
    /// Set by [`Runtime::remove_camera`]: the camera thread leaves, and nothing more of the camera is analysed.
    pub(crate) removed: AtomicBool,
    /// The sink could not take this camera's lifecycle records: the camera is stopped (`failed`) until
    /// [`Sink::unblock`] says the sink has room.
    pub(crate) blocked: AtomicBool,
    /// The camera's recording cues.
    pub(crate) cues: watch::Sender<CueState>,
    /// The model its step belongs to ([`CameraRef::model`]): written under the camera's lock when
    /// [`Runtime::set_detector`] rebuilds the step, so every output carries the model of the step that produced it.
    pub(crate) model: AtomicU64,
    /// See [`CameraSpec::boxes`].
    pub(crate) boxes: Option<Arc<CameraBoxes>>,
}

impl CameraShared {
    #[allow(clippy::too_many_arguments)]
    fn new(
        index: usize,
        id: String,
        step: CameraStep,
        config: CameraConfig,
        enabled: bool,
        now: Us,
        model: u64,
        boxes: Option<Arc<CameraBoxes>>,
    ) -> CameraShared {
        CameraShared {
            index,
            id,
            slot: Mutex::new(Slot {
                step,
                config,
                rebuilds: 0,
                closed: false,
                last_picture_us: None,
            }),
            health: Mutex::new(HealthCell::new(now, enabled)),
            counters: Counters::default(),
            live: LivePictures::new(),
            bus: TrackBus::default(),
            enabled: AtomicBool::new(enabled),
            restart: AtomicBool::new(false),
            pending: Mutex::new(None),
            last_key: AtomicU64::new(0),
            in_flight: AtomicBool::new(false),
            removed: AtomicBool::new(false),
            blocked: AtomicBool::new(false),
            cues: watch::Sender::new(CueState::default()),
            model: AtomicU64::new(model),
            boxes,
        }
    }

    /// The camera's pictures are watched now: decoded and stepped (motion, cadence, incidents, preview), and the
    /// stall watchdog runs. True while it is enabled, the sink not blocked for it, and not removed, whether or not the
    /// detector runs: with the detector failed, motion is still watched and published.
    pub(crate) fn watching(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
            && !self.blocked.load(Ordering::Acquire)
            && !self.removed.load(Ordering::Acquire)
    }

    /// The camera's tickets are wanted now: it is watched and the detector is not failed, or the camera itself says what
    /// it sees.
    pub(crate) fn detecting(&self, shared: &Shared) -> bool {
        self.watching()
            && match &self.boxes {
                Some(boxes) => boxes.feed() == Feed::Working,
                None => !shared.det_failed.load(Ordering::Acquire),
            }
    }

    pub(crate) fn camera_ref(&self) -> CameraRef<'_> {
        CameraRef {
            index: self.index,
            id: &self.id,
            model: self.model.load(Ordering::Acquire),
        }
    }

    pub(crate) fn lock_slot(&self) -> MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn lock_health(&self) -> MutexGuard<'_, HealthCell> {
        self.health.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock_pending(&self) -> MutexGuard<'_, Option<(u64, JobPicture)>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Makes `picture` the newest job's, releasing the previous one.
    pub(crate) fn put_pending(&self, key: u64, picture: JobPicture) {
        let old = self.lock_pending().replace((key, picture));
        drop(old);
    }

    /// Releases the picture in the pending slot, whatever job it belongs to.
    fn clear_pending(&self) {
        let old = self.lock_pending().take();
        drop(old);
    }

    /// Whether a job's picture waits in the pending slot (for the test harness).
    #[cfg(test)]
    pub(crate) fn has_pending(&self) -> bool {
        self.lock_pending().is_some()
    }

    /// The picture of job `key`, if it is still the newest job's; `None` once a newer job replaced it.
    pub(crate) fn take_pending(&self, key: u64) -> Option<JobPicture> {
        let mut pending = self.lock_pending();
        match pending.as_ref() {
            Some((k, _)) if *k == key => pending.take().map(|(_, picture)| picture),
            _ => None,
        }
    }

    fn snapshot(&self) -> CameraCounters {
        let c = &self.counters;
        let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
        CameraCounters {
            pictures: get(&c.pictures),
            skipped_full: get(&c.skipped_full),
            skipped_lagged: get(&c.skipped_lagged),
            skipped_pool: get(&c.skipped_pool),
            waiting_key: get(&c.waiting_key),
            decode_errors: get(&c.decode_errors),
            picture_errors: get(&c.picture_errors),
            tickets_issued: get(&c.issued),
            tickets_held: get(&c.held),
            tickets_completed: get(&c.completed),
            tickets_discarded: get(&c.discarded),
            tickets_merged: get(&c.merged),
            merged_routine: get(&c.merged_routine),
            stale_routine: get(&c.stale_routine),
            stale_urgent: get(&c.stale_urgent),
            refused: get(&c.refused),
            detector_errors: get(&c.detector_errors),
            tile_calls: get(&c.tile_calls),
            tiles_dropped: get(&c.tiles_dropped),
            stall_ticks: get(&c.stall_ticks),
            pictures_held: u64::try_from(self.live.now()).unwrap_or(u64::MAX),
            pictures_held_max: u64::try_from(self.live.max()).unwrap_or(u64::MAX),
        }
    }
}

/// What a detector run looks at: the analysis picture and, for a camera with tiles, the native picture they are cut from.
pub(crate) struct JobPicture {
    pub(crate) held: HeldPicture,
    pub(crate) native: Option<Picture>,
}

/// A detector ticket queued for the workers. Its picture waits in the camera's pending slot under `key`.
pub(crate) struct Job {
    pub(crate) ticket: Ticket,
    /// Wall clock when it was offered to the queue.
    pub(crate) asked_us: Us,
    /// Finds the job's picture in `CameraShared::pending`.
    pub(crate) key: u64,
    /// The camera's `Slot::rebuilds` when the ticket was issued.
    pub(crate) rebuilds: u64,
    /// Older tickets this job absorbed in the queue.
    pub(crate) merged: u64,
    /// Of those, routine tickets.
    pub(crate) merged_routine: u64,
}

impl Job {
    /// Counts the tickets this job absorbed, once it is completed or discarded.
    pub(crate) fn count_merged(&self, counters: &Counters) {
        add(&counters.merged, self.merged);
        add(&counters.merged_routine, self.merged_routine);
    }
}

impl Absorb for Job {
    fn absorb(&mut self, older: Job) {
        // A ticket of a step that has since been rebuilt is not merged into the new step's ticket; it is dropped
        // here (counted as merged). The older job's picture was already replaced in the camera's pending slot.
        let routine = u64::from(!older.ticket.urgent());
        if older.rebuilds == self.rebuilds {
            self.ticket.absorb(older.ticket);
        }
        self.merged = self.merged.saturating_add(older.merged).saturating_add(1);
        self.merged_routine = self
            .merged_routine
            .saturating_add(older.merged_routine)
            .saturating_add(routine);
    }
}

struct DetState {
    factory: DetectorFactory,
    /// Advances on every recovery and model change; a worker whose detector is older reloads.
    generation: u64,
    /// Advances on every model change only ([`CameraRef::model`]): a worker's detections reach only a step of the
    /// same model.
    model_epoch: u64,
    failed: bool,
    consecutive: u32,
    retry_at_us: Us,
    retrying: bool,
    model: Option<String>,
}

pub(crate) struct Shared {
    pub(crate) clock: Clock,
    pub(crate) queue: DetectorQueue<Job>,
    /// Indexed by queue slot; a removed camera's entry is `None`, and slots are never reused.
    cameras: RwLock<Vec<Option<Arc<CameraShared>>>>,
    pub(crate) sink: Arc<dyn Sink>,
    det: Mutex<DetState>,
    pub(crate) det_failed: AtomicBool,
    pub(crate) model_loaded: AtomicBool,
    pub(crate) stop: AtomicBool,
    /// Set just before the runtime closes the queue (`close_queue`). `QueueStats::closed` cannot stand in for it:
    /// it also counts the job a camera removed from the queue held.
    queue_closed: AtomicBool,
    /// Jobs workers took from the queue and finished with (run or discarded), for the test harness.
    pub(crate) finished: AtomicU64,
    /// Bumped on every offer and at stop; idle workers wait for it to move.
    wake: Mutex<u64>,
    woken: Condvar,
    changes: watch::Sender<u64>,
    /// How far apart the cameras' runs are kept, worked out in `pace` from what the queue lost.
    pub(crate) pace_us: AtomicI64,
    pace: Mutex<Pace>,
    /// When work that can wait may use what the detector runs on.
    spare: Mutex<Spare>,
    /// Tickets held back because of it, over every camera.
    pub(crate) held: AtomicU64,
    /// Wall clock when the cameras were slowed down, 0 while they aren't.
    slowed_since_us: AtomicI64,
    /// See [`Runtime::hold_pace`].
    pace_held: AtomicBool,
    unreadable: Option<UnreadableReads>,
    unreadable_seen: AtomicU64,
    /// Times the unreadable-read count was logged (for the tests).
    pub(crate) unreadable_logs: AtomicU64,
    unreadable_next_us: AtomicI64,
    /// Test hook: real µs a worker waits after the queue handed it stale jobs, before it handles them.
    #[cfg(test)]
    pub(crate) hold_after_next_us: AtomicU64,
    /// Test hook: the step's answer to every picture is replaced by an error (a valid `Picture` is never refused).
    #[cfg(test)]
    pub(crate) refuse_pictures: AtomicBool,
    /// Test hook: `fail_detector` counts its calls here, then waits for this lock before it reads the detector.
    #[cfg(test)]
    pub(crate) fail_gate: Mutex<()>,
    #[cfg(test)]
    pub(crate) fail_entered: AtomicU64,
    /// Test hook: workers that left their loop.
    #[cfg(test)]
    pub(crate) workers_done: AtomicU64,
}

impl Shared {
    pub(crate) fn now(&self) -> Us {
        (self.clock)()
    }

    pub(crate) fn stopping(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    /// The camera at queue slot `index`, unless it was removed.
    pub(crate) fn camera_at(&self, index: usize) -> Option<Arc<CameraShared>> {
        self.cameras
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(index)
            .and_then(Clone::clone)
    }

    /// Every camera analysed now, in slot order.
    pub(crate) fn live_cameras(&self) -> Vec<Arc<CameraShared>> {
        self.cameras
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .flatten()
            .cloned()
            .collect()
    }

    /// Every camera the detector looks at.
    fn detector_cameras(&self) -> impl Iterator<Item = Arc<CameraShared>> {
        self.live_cameras()
            .into_iter()
            .filter(|c| c.boxes.is_none())
    }

    /// The analysed camera with this id.
    fn camera_by_id(&self, id: &str) -> Option<Arc<CameraShared>> {
        self.cameras
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .flatten()
            .find(|c| c.id == id)
            .cloned()
    }

    /// The camera at slot `index` (test harness; panics for a removed camera).
    #[cfg(test)]
    pub(crate) fn cam(&self, index: usize) -> Arc<CameraShared> {
        self.camera_at(index).expect("camera not removed")
    }

    /// Closes the detector queue, marking it closed first so a worker that sees the queue hand back every job also
    /// sees the mark.
    pub(crate) fn close_queue(&self) {
        self.queue_closed.store(true, Ordering::Release);
        self.queue.close();
    }

    /// The runtime closed the queue: every job it hands back from now on comes back because of the close.
    pub(crate) fn queue_closed(&self) -> bool {
        self.queue_closed.load(Ordering::Acquire)
    }

    pub(crate) fn wake_seq(&self) -> u64 {
        *self.wake.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wakes an idle worker (after an offer) or all of them (`all`, at stop).
    pub(crate) fn wake_workers(&self, all: bool) {
        let mut seq = self.wake.lock().unwrap_or_else(PoisonError::into_inner);
        *seq = seq.wrapping_add(1);
        drop(seq);
        if all {
            self.woken.notify_all();
        } else {
            self.woken.notify_one();
        }
    }

    /// Waits up to `timeout` for a wake after `seen`.
    pub(crate) fn wait_wake(&self, seen: u64, timeout: Duration) {
        let seq = self.wake.lock().unwrap_or_else(PoisonError::into_inner);
        if *seq != seen || self.stopping() {
            return;
        }
        let _ = self
            .woken
            .wait_timeout_while(seq, timeout, |seq| *seq == seen)
            .unwrap_or_else(PoisonError::into_inner);
    }

    fn lock_spare(&self) -> MutexGuard<'_, Spare> {
        self.spare.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A live picture was answered: work that can wait goes by how long that took.
    pub(crate) fn answered(&self, now_us: Us, waited_us: Us) {
        let lost = Load::new(&self.queue.stats(), 0).lost;
        self.lock_spare().answered(now_us, waited_us, lost);
    }

    fn lock_det(&self) -> MutexGuard<'_, DetState> {
        self.det.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Recomputes a camera's state at `now_us` and announces a change.
    pub(crate) fn refresh(&self, cam: &CameraShared, now_us: Us) {
        let (detector_failed, model_loaded) = match cam.boxes.as_ref().map(|b| b.feed()) {
            Some(feed) => (feed == Feed::Failed, feed == Feed::Working),
            None => (
                self.det_failed.load(Ordering::Acquire),
                self.model_loaded.load(Ordering::Acquire),
            ),
        };
        let inputs = Inputs {
            blocked: cam.blocked.load(Ordering::Acquire),
            enabled: cam.enabled.load(Ordering::Acquire),
            detector_failed,
            model_loaded,
        };
        let changed = cam.lock_health().evaluate(now_us, inputs);
        if changed {
            self.changes.send_modify(|n| *n = n.wrapping_add(1));
        }
    }

    fn refresh_all(&self) {
        let now = self.now();
        for cam in self.live_cameras() {
            self.refresh(&cam, now);
        }
    }

    /// Hands a step output to the bus, the cues and the sink. Called with the camera's lock held.
    pub(crate) fn emit_step(
        &self,
        cam: &CameraShared,
        out: StepOut,
        picture: Option<&HeldPicture>,
    ) {
        if out.report.ops.is_empty()
            && out.report.lifecycle.is_empty()
            && out.report.stored.is_empty()
            && out.incidents.is_empty()
            && out.snapshot.is_none()
            && out.extra_snapshots.is_empty()
            && out.left_states.is_none()
        {
            return;
        }
        cam.bus
            .publish(out.report.sample_us, out.report.ops.clone());
        update_cues(cam, &out.incidents);
        self.sink.step(cam.camera_ref(), out, picture);
        self.check_blocked(cam);
    }

    /// Hands a picture output to the bus, the cues and the sink. Called with the camera's lock held.
    pub(crate) fn emit_picture(&self, cam: &CameraShared, out: PictureOut, picture: &HeldPicture) {
        cam.bus
            .publish(out.step.report.sample_us, out.step.report.ops.clone());
        update_cues(cam, &out.step.incidents);
        self.sink.picture(cam.camera_ref(), out, picture);
        self.check_blocked(cam);
    }

    /// After a sink call, under the camera's lock: a sink that could not take the camera's lifecycle records stops
    /// the camera (`failed`); its live tracks and open incidents stay in its step, unsent.
    fn check_blocked(&self, cam: &CameraShared) {
        if !cam.blocked.load(Ordering::Acquire) && self.sink.blocked(cam.camera_ref()) {
            cam.blocked.store(true, Ordering::Release);
            bump(&cam.counters.logs);
            eprintln!(
                "analysis: camera {}: the writer cannot take its records; stopped until it can",
                cam.id
            );
        }
    }

    /// A camera stopped by a blocked sink: once the sink has room again, its kept tracks end with `analysis_failed`
    /// and its kept incidents close, their records sent first, and the camera restarts at its next key.
    /// Called by the camera thread about once a second while the camera is blocked.
    pub(crate) fn try_unblock(&self, cam: &CameraShared) {
        if self.stopping() || cam.removed.load(Ordering::Acquire) {
            return;
        }
        if !self.sink.unblock(cam.camera_ref()) {
            return;
        }
        {
            let mut slot = cam.lock_slot();
            if slot.closed {
                return;
            }
            cam.blocked.store(false, Ordering::Release);
            self.end_camera(cam, &mut slot, EndReason::AnalysisFailed);
        }
        if cam.blocked.load(Ordering::Acquire) {
            // The ends did not fit either: still stopped; asked again in a second.
            return;
        }
        cam.lock_health().restart();
        cam.restart.store(true, Ordering::Release);
        self.refresh(cam, self.now());
    }

    /// Passes the sink's newly stored snapshots to the camera's step (`CameraStep::snapshot_stored`), and the
    /// incident events that gives (a new snapshot of the open incident) back to the sink. A snapshot of an incident
    /// that has closed gives nothing: the sink stored it as a row already.
    pub(crate) fn pass_stored_snapshots(&self, cam: &CameraShared) {
        if self.stopping() || cam.removed.load(Ordering::Acquire) {
            return;
        }
        let stored = self.sink.take_stored(cam.camera_ref());
        if stored.is_empty() {
            return;
        }
        let mut slot = cam.lock_slot();
        if slot.closed || cam.blocked.load(Ordering::Acquire) {
            return;
        }
        let mut incidents = Vec::new();
        for s in stored {
            incidents.extend(slot.step.snapshot_stored(s.incident, s.snapshot));
        }
        if !incidents.is_empty() {
            let out = StepOut {
                report: sw_track::report::ReportOut {
                    sample_us: slot.last_picture_us.unwrap_or_else(|| self.now()),
                    ..Default::default()
                },
                incidents,
                snapshot: None,
                extra_snapshots: Vec::new(),
                left_states: None,
            };
            self.emit_step(cam, out, None);
        }
    }

    /// Ends the camera's live tracks and open incidents with `reason` (unless the camera is closed).
    pub(crate) fn end_camera(&self, cam: &CameraShared, slot: &mut Slot, reason: EndReason) {
        if slot.closed {
            return;
        }
        let at_us = slot.last_picture_us.unwrap_or_else(|| self.now());
        let out = slot.step.end(at_us, reason);
        self.emit_step(cam, out, None);
    }

    /// Completes a job's accounting as discarded, through `CameraStep::discarded` when its step is current.
    pub(crate) fn discard_job(&self, cam: &CameraShared, job: Job, why: Discard) {
        // The picture goes first (if the job's is still the pending one): the camera's lock can be held for a
        // while by the picture being analysed.
        drop(cam.take_pending(job.key));
        {
            let mut slot = cam.lock_slot();
            if slot.rebuilds == job.rebuilds {
                slot.step.discarded(&job.ticket);
            }
        }
        Self::count_discard(cam, &job, why);
    }

    /// Counts a discarded job.
    fn count_discard(cam: &CameraShared, job: &Job, why: Discard) {
        let c = &cam.counters;
        bump(&c.discarded);
        job.count_merged(c);
        match why {
            Discard::StaleRoutine => bump(&c.stale_routine),
            Discard::StaleUrgent => bump(&c.stale_urgent),
            Discard::Refused => bump(&c.refused),
            Discard::DetectorError => bump(&c.detector_errors),
            Discard::Closed | Discard::Unwanted => {}
        }
    }

    /// Whether some camera needs the detector: none does while every camera whose analysis is on detects by itself.
    pub(crate) fn needs_detector(&self) -> bool {
        let cameras = self.live_cameras();
        !cameras.iter().any(|c| c.boxes.is_some())
            || cameras
                .iter()
                .any(|c| c.boxes.is_none() && c.enabled.load(Ordering::Acquire))
    }

    /// The workers let the detector go: no camera needs it. It is loaded again as at the start.
    pub(crate) fn detector_let_go(&self) {
        let mut det = self.lock_det();
        if !det.failed {
            det.model = None;
            self.model_loaded.store(false, Ordering::Release);
        }
    }

    /// `(failed, generation, model epoch, factory)` of the detector, read together so a factory is never tagged with
    /// another model's generation or epoch.
    pub(crate) fn detector_view(&self) -> (bool, u64, u64, DetectorFactory) {
        let det = self.lock_det();
        (
            det.failed,
            det.generation,
            det.model_epoch,
            Arc::clone(&det.factory),
        )
    }

    /// A worker loaded a detector of `generation`. Returns whether that is still the current model; it is not after a
    /// model change or a failure during the load, or after shutdown (a worker left detached), and then the worker
    /// drops the detector.
    pub(crate) fn detector_loaded(&self, generation: u64, model: String) -> bool {
        if self.stopping() {
            return false;
        }
        {
            let mut det = self.lock_det();
            if det.generation != generation || det.failed {
                return false;
            }
            det.model = Some(model);
            self.model_loaded.store(true, Ordering::Release);
        }
        self.refresh_all();
        true
    }

    /// A run of the detector of `generation` succeeded (a run of an older model is ignored).
    pub(crate) fn run_ok(&self, generation: u64) {
        let mut det = self.lock_det();
        if det.generation == generation {
            det.consecutive = 0;
        }
    }

    /// A run of the detector of `generation` failed; the third in a row fails the detector. A run of an older model,
    /// or of a worker left detached by shutdown, is ignored.
    pub(crate) fn run_failed(&self, generation: u64, reason: &VisionError) {
        if self.stopping() {
            return;
        }
        let fail = {
            let mut det = self.lock_det();
            if det.generation != generation || det.failed {
                return;
            }
            det.consecutive = det.consecutive.saturating_add(1);
            det.consecutive >= FAILED_RUNS
        };
        if fail {
            self.fail_detector(
                generation,
                &format!("{FAILED_RUNS} detector runs failed in a row: {reason}"),
            );
        }
    }

    /// The detector failure rule: workers stop taking tickets, every camera ends its live tracks and
    /// closes its open object incident with `analysis_failed` and becomes `failed`, and the factory is retried every
    /// 60 s. Its pictures are still watched, so its motion is still published, as motion incidents no detector looked
    /// at: a running motion interval carries on through the failure, with its snapshot choice and the recording it
    /// wants (`CameraStep::detector_failed`). A failure of a model other than
    /// the current one (a model change came in between) is ignored, checked under the same lock that sets `failed`.
    pub(crate) fn fail_detector(&self, generation: u64, reason: &str) {
        if self.stopping() {
            return;
        }
        #[cfg(test)]
        {
            self.fail_entered.fetch_add(1, Ordering::Release);
            drop(
                self.fail_gate
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner),
            );
        }
        let now = self.now();
        {
            let mut det = self.lock_det();
            if det.generation != generation || det.failed {
                return;
            }
            det.failed = true;
            det.consecutive = 0;
            det.retrying = false;
            det.retry_at_us = now.saturating_add(RETRY_US);
            det.model = None;
            self.det_failed.store(true, Ordering::Release);
            self.model_loaded.store(false, Ordering::Release);
        }
        eprintln!("analysis: detector failed, retrying every 60 s: {reason}");
        for cam in self.detector_cameras() {
            let mut slot = cam.lock_slot();
            if !slot.closed {
                let at_us = slot.last_picture_us.unwrap_or(now);
                let out = slot.step.detector_failed(at_us);
                self.emit_step(&cam, out, None);
            }
            drop(slot);
            self.refresh(&cam, now);
        }
    }

    /// While failed: the factory to retry with, if a retry is due and no other worker is retrying.
    pub(crate) fn claim_retry(&self, now_us: Us) -> Option<(DetectorFactory, u64, u64)> {
        let mut det = self.lock_det();
        if !det.failed || det.retrying || now_us < det.retry_at_us {
            return None;
        }
        det.retrying = true;
        Some((Arc::clone(&det.factory), det.generation, det.model_epoch))
    }

    /// The retry claimed at `generation` failed. Ignored after shutdown (a worker left detached).
    pub(crate) fn retry_failed(&self, generation: u64, now_us: Us, reason: &VisionError) {
        if self.stopping() {
            return;
        }
        let mut det = self.lock_det();
        if det.generation == generation && det.failed {
            det.retrying = false;
            det.retry_at_us = now_us.saturating_add(RETRY_US);
            drop(det);
            eprintln!("analysis: detector still failing, next try in 60 s: {reason}");
        }
    }

    /// The retry claimed at `generation` loaded `model`. Returns the new generation, or `None` when the state moved
    /// on meanwhile (a model change, or shutdown for a worker left detached) and the loaded detector must be dropped.
    pub(crate) fn recovered(&self, generation: u64, model: String) -> Option<u64> {
        if self.stopping() {
            return None;
        }
        let new_generation = {
            let mut det = self.lock_det();
            if det.generation != generation || !det.failed {
                return None;
            }
            det.failed = false;
            det.retrying = false;
            det.consecutive = 0;
            det.generation = det.generation.wrapping_add(1);
            det.model = Some(model);
            self.det_failed.store(false, Ordering::Release);
            self.model_loaded.store(true, Ordering::Release);
            det.generation
        };
        eprintln!("analysis: detector loaded again");
        let now = self.now();
        for cam in self.detector_cameras() {
            // The camera's pictures were watched all along: its decoder keeps going, and it is `starting` until its
            // next picture (a stalled camera stays `waiting`).
            cam.lock_health().new_model();
            self.refresh(&cam, now);
        }
        // The other workers load the model at once rather than at their next poll.
        self.wake_workers(true);
        Some(new_generation)
    }

    /// Logs the unreadable-read count when it grew (checked about once a second, by any camera thread).
    pub(crate) fn check_unreadable(&self, now_us: Us) {
        let Some(read) = &self.unreadable else {
            return;
        };
        let due = self.unreadable_next_us.load(Ordering::Acquire);
        if now_us < due
            || self
                .unreadable_next_us
                .compare_exchange(
                    due,
                    now_us.saturating_add(1_000_000),
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_err()
        {
            return;
        }
        let count = read();
        let before = self.unreadable_seen.swap(count, Ordering::AcqRel);
        if count > before {
            bump(&self.unreadable_logs);
            eprintln!("analysis: {count} unreadable picture reads so far ({before} before)");
        }
    }

    /// Lets the cameras run at full pace until the load is seen again: a camera has just stopped asking.
    fn restart_pace(&self) {
        let mut pace = self.pace.lock().unwrap_or_else(PoisonError::into_inner);
        pace.restart();
        self.set_pace(FULL_PACE_US, self.now());
    }

    /// Works out how far apart the cameras' detector runs must be kept (about once a second, by any camera thread). A
    /// detector still loading, or failed, loses tickets for a reason a slower pace doesn't help.
    pub(crate) fn check_pace(&self, now_us: Us) {
        let Ok(mut pace) = self.pace.try_lock() else {
            return;
        };
        if self.model_loaded.load(Ordering::Acquire)
            && !self.det_failed.load(Ordering::Acquire)
            && !self.pace_held.load(Ordering::Acquire)
        {
            let load = Load::new(&self.queue.stats(), self.held.load(Ordering::Relaxed));
            if !pace.observe(now_us, load) {
                return;
            }
        } else {
            pace.restart();
        }
        self.set_pace(pace.interval_us(), now_us);
    }

    fn slowed(&self) -> Option<Slowed> {
        let pace = self.pace.lock().unwrap_or_else(PoisonError::into_inner);
        let since_us = self.slowed_since_us.load(Ordering::Acquire);
        let (wanted_per_s, managed_per_s) = pace.figures()?;
        (since_us > 0).then_some(Slowed {
            interval_us: pace.interval_us(),
            since_us,
            wanted_per_s,
            managed_per_s,
        })
    }

    /// Call with `pace` locked, so what the cameras keep to and what is said about it change together.
    fn set_pace(&self, interval_us: Us, now_us: Us) {
        let before = self.pace_us.swap(interval_us, Ordering::AcqRel);
        let slowed = interval_us > FULL_PACE_US;
        if (before > FULL_PACE_US) == slowed {
            return;
        }
        self.queue.set_patience(slowed.then_some(QUIET_WAIT_US));
        if slowed {
            self.slowed_since_us.store(now_us, Ordering::Release);
            eprintln!(
                "analysis: the detector can't keep up with every camera; each is looked at less often until it can"
            );
        } else {
            self.slowed_since_us.store(0, Ordering::Release);
            eprintln!("analysis: the detector keeps up with every camera again");
        }
        self.changes.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// Sizes of every queue, map and window the runtime keeps, for the soak.
    #[cfg(test)]
    pub(crate) fn sizes(&self, now_us: Us) -> Sizes {
        let mut sizes = Sizes {
            queue_pending: self.queue.pending(),
            ..Sizes::default()
        };
        for cam in self.live_cameras() {
            sizes.channel_items = sizes
                .channel_items
                .max(cam.counters.queued.load(Ordering::Relaxed));
            sizes.pictures_held = sizes.pictures_held.max(cam.live.now());
            sizes.seed_tracks = sizes.seed_tracks.max(cam.bus.active());
            sizes.delay_window = sizes.delay_window.max(cam.lock_health().window_len(now_us));
            sizes.live_tracks = sizes
                .live_tracks
                .max(cam.lock_slot().step.live_tracks().len());
        }
        sizes
    }
}

/// Largest per-camera size of each thing the runtime keeps (the queue's is its total).
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Sizes {
    pub(crate) channel_items: usize,
    pub(crate) queue_pending: usize,
    pub(crate) pictures_held: usize,
    pub(crate) seed_tracks: usize,
    pub(crate) delay_window: usize,
    pub(crate) live_tracks: usize,
}

/// A running analysis runtime. Dropping it shuts it down as [`Runtime::shutdown`] does.
pub struct Runtime {
    shared: Arc<Shared>,
    threads: Mutex<Vec<JoinHandle<()>>>,
    /// Each camera's bus reader, with its slot.
    readers: Mutex<Vec<(usize, tokio::task::JoinHandle<()>)>>,
    stopped: bool,
}

/// Starts the runtime: one reader task per camera on `tokio`, one camera thread per camera and `config.workers`
/// detector workers. Each worker loads its detector on its own thread; until one has, cameras are `starting`, and
/// a load error starts the failure rule. Fails when two cameras share an id, a camera's settings
/// make no step, or a thread cannot be started (then nothing is left running).
pub fn start(
    tokio: &tokio::runtime::Handle,
    config: RuntimeConfig,
    cameras: Vec<CameraSpec>,
    sink: Arc<dyn Sink>,
) -> Result<Runtime, RuntimeError> {
    let count = cameras.len();
    let now = (config.clock)();
    let mut shared_cameras: Vec<Option<Arc<CameraShared>>> = Vec::with_capacity(count);
    let mut inputs = Vec::with_capacity(count);
    for (index, spec) in cameras.into_iter().enumerate() {
        if shared_cameras.iter().flatten().any(|c| c.id == spec.id) {
            return Err(RuntimeError::DuplicateCamera(spec.id));
        }
        let mut camera_config = spec.config;
        camera_config.camera_index = index;
        camera_config.cameras = count;
        let step =
            CameraStep::new(camera_config.clone()).map_err(|source| RuntimeError::Settings {
                id: spec.id.clone(),
                source,
            })?;
        shared_cameras.push(Some(Arc::new(CameraShared::new(
            index,
            spec.id,
            step,
            camera_config,
            spec.enabled,
            now,
            FIRST_MODEL,
            spec.boxes,
        ))));
        inputs.push((spec.bus, spec.decoder));
    }
    let shared = Arc::new(Shared {
        clock: Arc::clone(&config.clock),
        queue: DetectorQueue::new(count, STALE_US),
        cameras: RwLock::new(shared_cameras),
        sink,
        det: Mutex::new(DetState {
            factory: config.detector,
            generation: 1,
            model_epoch: FIRST_MODEL,
            failed: false,
            consecutive: 0,
            retry_at_us: now,
            retrying: false,
            model: None,
        }),
        det_failed: AtomicBool::new(false),
        model_loaded: AtomicBool::new(false),
        stop: AtomicBool::new(false),
        queue_closed: AtomicBool::new(false),
        finished: AtomicU64::new(0),
        wake: Mutex::new(0),
        woken: Condvar::new(),
        changes: watch::Sender::new(0),
        pace_us: AtomicI64::new(FULL_PACE_US),
        pace: Mutex::new(Pace::new()),
        spare: Mutex::new(Spare::new()),
        held: AtomicU64::new(0),
        slowed_since_us: AtomicI64::new(0),
        pace_held: AtomicBool::new(false),
        unreadable_seen: AtomicU64::new(config.unreadable_reads.as_ref().map_or(0, |f| f())),
        unreadable_logs: AtomicU64::new(0),
        unreadable: config.unreadable_reads,
        unreadable_next_us: AtomicI64::new(now),
        #[cfg(test)]
        hold_after_next_us: AtomicU64::new(0),
        #[cfg(test)]
        refuse_pictures: AtomicBool::new(false),
        #[cfg(test)]
        fail_gate: Mutex::new(()),
        #[cfg(test)]
        fail_entered: AtomicU64::new(0),
        #[cfg(test)]
        workers_done: AtomicU64::new(0),
    });
    let runtime = Runtime {
        shared: Arc::clone(&shared),
        threads: Mutex::new(Vec::new()),
        readers: Mutex::new(Vec::new()),
        stopped: false,
    };
    for (cam, (bus, decoder)) in shared.live_cameras().into_iter().zip(inputs) {
        runtime.spawn_camera(tokio, &cam, &bus, decoder)?;
    }
    for n in 0..config.workers.max(1) {
        let thread_shared = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name(format!("sw-analysis-det-{n}"))
            .spawn(move || worker::run(&thread_shared))?;
        runtime.lock_threads().push(thread);
    }
    Ok(runtime)
}

/// Updates the camera's cue state from its step's incident events.
fn update_cues(cam: &CameraShared, events: &[sw_incident::IncidentEvent]) {
    use sw_incident::{IncidentEvent, RecordingCue};
    for event in events {
        if let IncidentEvent::Cue(cue) = event {
            cam.cues.send_modify(|state| match cue {
                RecordingCue::Start { from_us, .. } => {
                    state.active = true;
                    state.starts = state.starts.saturating_add(1);
                    state.from_us = Some(*from_us);
                    state.recent_from_us[(state.starts % CUE_STARTS_KEPT as u64) as usize] =
                        Some(*from_us);
                }
                RecordingCue::End { until_us, .. } => {
                    state.active = false;
                    state.until_us = Some(*until_us);
                }
            });
        }
    }
}

impl Runtime {
    fn camera(&self, id: &str) -> Result<Arc<CameraShared>, RuntimeError> {
        self.shared
            .camera_by_id(id)
            .ok_or_else(|| RuntimeError::UnknownCamera(id.to_string()))
    }

    fn lock_threads(&self) -> MutexGuard<'_, Vec<JoinHandle<()>>> {
        self.threads.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock_readers(&self) -> MutexGuard<'_, Vec<(usize, tokio::task::JoinHandle<()>)>> {
        self.readers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts the camera's bus reader on `tokio` and its camera thread.
    fn spawn_camera(
        &self,
        tokio: &tokio::runtime::Handle,
        cam: &Arc<CameraShared>,
        bus: &PacketBus,
        decoder: DecoderFactory,
    ) -> Result<(), RuntimeError> {
        let (tx, rx) = std::sync::mpsc::sync_channel(CHANNEL);
        let thread_shared = Arc::clone(&self.shared);
        let thread_cam = Arc::clone(cam);
        let thread = std::thread::Builder::new()
            .name(format!("sw-analysis-cam-{}", cam.index))
            .spawn(move || camera_thread::run(&thread_shared, &thread_cam, &rx, decoder))?;
        {
            // Threads of removed cameras that have ended are let go here and in `remove_camera`.
            let mut threads = self.lock_threads();
            threads.retain(|t| !t.is_finished());
            threads.push(thread);
        }
        let reader = tokio.spawn(camera_thread::read_bus(
            bus.announcements(),
            tx,
            Arc::clone(cam),
            Arc::clone(&self.shared),
        ));
        self.lock_readers().push((cam.index, reader));
        Ok(())
    }

    /// Starts analysing a camera added to the configuration, without touching the others: a new
    /// queue slot ([`DetectorQueue::add_camera`]), a step built with `camera_index` that slot and `cameras` the slot
    /// count, a new [`TrackBus`], its reader task on `tokio` and its camera thread. Fails with `DuplicateCamera` for
    /// an id already analysed, `Settings` when its settings make no step and `Spawn` when its thread cannot start;
    /// a slot taken by a failed call stays empty (slots are never reused).
    pub fn add_camera(
        &self,
        tokio: &tokio::runtime::Handle,
        spec: CameraSpec,
    ) -> Result<(), RuntimeError> {
        let now = self.shared.now();
        let cam = {
            let mut list = self
                .shared
                .cameras
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            if list.iter().flatten().any(|c| c.id == spec.id) {
                return Err(RuntimeError::DuplicateCamera(spec.id));
            }
            // Taken under the list's lock, so list positions and queue slots grow together.
            let index = self.shared.queue.add_camera();
            if list.len() < index {
                list.resize(index, None);
            }
            let mut config = spec.config;
            config.camera_index = index;
            config.cameras = index.saturating_add(1);
            let step = match CameraStep::new(config.clone()) {
                Ok(step) => step,
                Err(source) => {
                    list.push(None);
                    drop(self.shared.queue.remove_camera(index));
                    return Err(RuntimeError::Settings {
                        id: spec.id,
                        source,
                    });
                }
            };
            // Read under the list's lock: a model change bumps the epoch before it walks the list, so a camera added
            // meanwhile either has the new epoch or is rebuilt by the change.
            let model = self.shared.lock_det().model_epoch;
            let cam = Arc::new(CameraShared::new(
                index,
                spec.id,
                step,
                config,
                spec.enabled,
                now,
                model,
                spec.boxes,
            ));
            list.push(Some(Arc::clone(&cam)));
            cam
        };
        if let Err(e) = self.spawn_camera(tokio, &cam, &spec.bus, spec.decoder) {
            cam.removed.store(true, Ordering::Release);
            self.forget_camera(&cam);
            drop(self.shared.queue.remove_camera(cam.index));
            return Err(e);
        }
        self.shared.refresh(&cam, now);
        self.shared.changes.send_modify(|n| *n = n.wrapping_add(1));
        // Idle workers have a detector to load if this is the first camera to need one.
        self.shared.wake_workers(true);
        Ok(())
    }

    /// Stops analysing a camera removed from the configuration, without touching the others: its
    /// reader and thread stop; its pending ticket comes back from the queue ([`DetectorQueue::remove_camera`]) and
    /// is discarded as `Unwanted` (the runtime's `queue_closed` mark is not touched, so no other camera's discards
    /// change reason); the picture in its pending slot is released; its live tracks end and its open incidents
    /// close with `settings_changed`, through the sink; and its [`TrackBus`] closes, so its lanes see the end. A
    /// ticket of it still in detection is discarded when it finishes. Returns within 1 s, once the terminal records
    /// are with the sink (a camera whose lock stays held past that, which only a blocking sink can cause, is left
    /// unended and closed by recovery at the next start). Its slot is never reused. `UnknownCamera` for an id not
    /// analysed.
    pub fn remove_camera(&self, id: &str) -> Result<(), RuntimeError> {
        let started = Instant::now();
        let cam = self.camera(id)?;
        // Claimed once: a second call for the same camera, racing this one, finds it gone.
        if cam.removed.swap(true, Ordering::AcqRel) {
            return Err(RuntimeError::UnknownCamera(id.to_string()));
        }
        for (_, reader) in self.lock_readers().iter().filter(|(i, _)| *i == cam.index) {
            reader.abort();
        }
        let taken = self.shared.queue.remove_camera(cam.index);
        // Its picture goes with the pending slot; the lock is taken once, within the budget, for the discard and the
        // ends together.
        cam.clear_pending();
        match lock_within(&cam, started, END_WAIT) {
            Some(mut slot) => {
                if let Some(taken) = &taken
                    && slot.rebuilds == taken.job.rebuilds
                {
                    slot.step.discarded(&taken.job.ticket);
                }
                self.shared
                    .end_camera(&cam, &mut slot, EndReason::SettingsChanged);
                slot.closed = true;
            }
            None => eprintln!(
                "analysis: camera {id}: removed without ending its tracks (its lock stayed held)"
            ),
        }
        if let Some(taken) = taken {
            Shared::count_discard(&cam, &taken.job, Discard::Unwanted);
        }
        self.forget_camera(&cam);
        self.shared.restart_pace();
        self.shared.sink.camera_removed(cam.camera_ref());
        self.lock_threads().retain(|t| !t.is_finished());
        self.shared.changes.send_modify(|n| *n = n.wrapping_add(1));
        Ok(())
    }

    /// Leaves the camera's list entry empty, closes its track bus and forgets its reader.
    fn forget_camera(&self, cam: &CameraShared) {
        {
            let mut list = self
                .shared
                .cameras
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = list.get_mut(cam.index) {
                *entry = None;
            }
        }
        cam.bus.close();
        self.lock_readers().retain(|(i, reader)| {
            if *i == cam.index {
                reader.abort();
            }
            *i != cam.index
        });
    }

    /// The camera's recording cues: a watch whose value changes on every `Cue::Start` and `Cue::End`
    /// of the camera's step. It holds only the newest value and never fills. Its sender is dropped when the camera is
    /// removed (after the removal's `Cue::End`, if recording was wanted), which ends `changed()` for its receivers.
    pub fn cues(&self, id: &str) -> Option<watch::Receiver<CueState>> {
        self.camera(id).ok().map(|cam| cam.cues.subscribe())
    }

    /// Ids of the cameras analysed now, in slot order.
    pub fn cameras(&self) -> Vec<String> {
        self.shared
            .live_cameras()
            .iter()
            .map(|c| c.id.clone())
            .collect()
    }

    /// The camera's health now. Takes the camera's health lock for microseconds; never waits for a camera thread
    /// or worker.
    pub fn health(&self, id: &str) -> Option<CameraHealth> {
        let cam = self.camera(id).ok()?;
        let now = self.shared.now();
        self.shared.refresh(&cam, now);
        let (state, since_us, (delay_p95_us, runs_per_s)) = {
            let mut health = cam.lock_health();
            (health.state(), health.since_us(), health.figures(now))
        };
        // Of the detector, a camera that detects by itself has nothing to say.
        let looked_at = cam.boxes.is_none();
        let model = || self.shared.lock_det().model.clone();
        Some(CameraHealth {
            state,
            since_us,
            delay_p95_us,
            runs_per_s: if looked_at { runs_per_s } else { 0.0 },
            model: looked_at.then(model).flatten(),
            dropped_writes: self.shared.sink.dropped_writes(cam.camera_ref()),
            slowed: self.shared.slowed().filter(|_| looked_at),
        })
    }

    /// A receiver whose value changes every time any camera's state changes, so the server can publish health at
    /// once; read every camera's [`Runtime::health`] when it does.
    pub fn health_changes(&self) -> watch::Receiver<u64> {
        self.shared.changes.subscribe()
    }

    /// The camera's counts since start.
    pub fn counters(&self, id: &str) -> Option<CameraCounters> {
        self.camera(id).ok().map(|cam| cam.snapshot())
    }

    /// The camera's track bus, for live lanes.
    pub fn track_bus(&self, id: &str) -> Option<TrackBus> {
        self.camera(id).ok().map(|cam| cam.bus.clone())
    }

    /// Whether the detector can't keep up and every camera is looked at less often, and since when (wall clock, µs);
    /// `None` while it keeps up.
    pub fn slowed(&self) -> Option<Slowed> {
        self.shared.slowed()
    }

    /// Leaves the cameras at full pace whatever the detector loses, while something else is known to be using what it
    /// runs on (the server timing it), or goes back to judging the load.
    pub fn hold_pace(&self, held: bool) {
        self.shared.pace_held.store(held, Ordering::Release);
        if held {
            self.shared.restart_pace();
        }
    }

    /// Whether a worker has loaded the detector.
    pub fn detector_ready(&self) -> bool {
        self.shared.model_loaded.load(Ordering::Acquire)
    }

    /// The detector queue's counts.
    pub fn queue_stats(&self) -> QueueStats {
        self.shared.queue.stats()
    }

    /// Whether work that can wait may give what the detector runs on one picture now ([`Spare`]): not while a live picture
    /// is there or was a moment ago, nor while the cameras are slowed down, wait longer than usual, or wait for the
    /// detector to load. With the detector failed nobody waits for it.
    pub fn spare(&self) -> Result<(), GiveWay> {
        let shared = &self.shared;
        let loading = !shared.model_loaded.load(Ordering::Acquire)
            && !shared.det_failed.load(Ordering::Acquire)
            && shared.needs_detector();
        if loading || shared.pace_us.load(Ordering::Acquire) > FULL_PACE_US {
            return Err(GiveWay::Cameras);
        }
        shared
            .lock_spare()
            .may_begin(shared.now(), shared.queue.quiet_since())
    }

    /// The detector's answers since `since_us` (wall clock, the last minute at most), every camera's, for measuring.
    pub fn answers(&self, since_us: Us) -> Vec<Answer> {
        let cameras = self.shared.live_cameras();
        cameras
            .iter()
            .flat_map(|cam| cam.lock_health().answers(since_us))
            .collect()
    }

    /// An analysis settings change for the camera: between two pictures, the old step ends its live
    /// tracks and open incidents (`settings_changed`, under the old settings), and a new step built from `config`
    /// analyses the next picture. `camera_index` and `cameras` are set by the runtime (the camera's slot, and the
    /// slot count the camera was started with, so its stagger does not move). A ticket of the old step still queued
    /// or in detection is discarded without reaching the new step.
    pub fn update_settings(&self, id: &str, config: CameraConfig) -> Result<(), RuntimeError> {
        let cam = self.camera(id)?;
        let mut config = config;
        config.camera_index = cam.index;
        let now = self.shared.now();
        let mut slot = cam.lock_slot();
        config.cameras = slot.config.cameras;
        if config.saved_left_states.is_empty() {
            config.saved_left_states = slot.step.snapshot_left_states(now);
        }
        let step = CameraStep::new(config.clone()).map_err(|source| RuntimeError::Settings {
            id: id.to_string(),
            source,
        })?;
        rebuild(&self.shared, &cam, &mut slot, step, config);
        Ok(())
    }

    /// A recording policy change (the main stream's pre-roll or post-roll): `CameraStep::set_incident_settings`,
    /// no rebuild; an open incident stays open and closes with the settings in force when it closes.
    pub fn set_incident_settings(
        &self,
        id: &str,
        settings: IncidentSettings,
    ) -> Result<(), RuntimeError> {
        let cam = self.camera(id)?;
        let mut slot = cam.lock_slot();
        slot.step.set_incident_settings(settings);
        slot.config.incidents = settings;
        Ok(())
    }

    /// A stills cadence change: `CameraStep::set_preview`, no rebuild; open tracks and incidents stay open, and the
    /// next still follows the new interval from the last one taken. `None` is stills off: no still at all.
    pub fn set_preview(&self, id: &str, policy: Option<PreviewPolicy>) -> Result<(), RuntimeError> {
        let cam = self.camera(id)?;
        let mut slot = cam.lock_slot();
        slot.step.set_preview(policy);
        slot.config.preview = policy;
        Ok(())
    }

    /// New zones for the camera: `CameraStep::set_zones`, no rebuild.
    pub fn set_zones(&self, id: &str, zones: Vec<ZoneRule>) -> Result<(), RuntimeError> {
        let cam = self.camera(id)?;
        let mut slot = cam.lock_slot();
        slot.step.set_zones(zones.clone());
        slot.config.zones = zones;
        Ok(())
    }

    /// New watched left-object zones for the camera: `CameraStep::set_left_zones`, no rebuild.
    pub fn set_left_zones(
        &self,
        id: &str,
        zones: Vec<sw_motion::WatchedZone>,
    ) -> Result<(), RuntimeError> {
        let cam = self.camera(id)?;
        let mut slot = cam.lock_slot();
        slot.step.set_left_zones(zones.clone());
        slot.config.left_zones = zones;
        Ok(())
    }

    /// Replaces zones, watched left-object zones, motion mask, and detection masks atomically under
    /// one camera lock so no picture ever sees a mix of old and new settings.
    pub fn set_zones_and_masks(
        &self,
        id: &str,
        zones: Vec<ZoneRule>,
        left_zones: Vec<sw_motion::WatchedZone>,
        motion_mask: CellMask,
        detection_masks: Vec<Polygon>,
    ) -> Result<(), RuntimeError> {
        let cam = self.camera(id)?;
        let mut slot = cam.lock_slot();
        let valid_mask = motion_mask.cols() == slot.config.motion_mask.cols()
            && motion_mask.rows() == slot.config.motion_mask.rows();
        let out = slot.step.set_zones_and_masks(
            zones.clone(),
            left_zones.clone(),
            motion_mask.clone(),
            detection_masks.clone(),
        );
        slot.config.zones = zones;
        slot.config.left_zones = left_zones;
        if valid_mask {
            slot.config.motion_mask = motion_mask;
        }
        slot.config.detection_masks = detection_masks;
        self.shared.emit_step(&cam, out, None);
        Ok(())
    }

    /// New masks for the camera: `CameraStep::set_masks`, no rebuild (a motion mask that is not 80×45 is ignored
    /// and the old one kept, as the step does).
    pub fn set_masks(
        &self,
        id: &str,
        motion_mask: CellMask,
        detection_masks: Vec<Polygon>,
    ) -> Result<(), RuntimeError> {
        let cam = self.camera(id)?;
        let mut slot = cam.lock_slot();
        if motion_mask.cols() == slot.config.motion_mask.cols()
            && motion_mask.rows() == slot.config.motion_mask.rows()
        {
            slot.config.motion_mask = motion_mask.clone();
        }
        slot.step.set_masks(motion_mask, detection_masks.clone());
        slot.config.detection_masks = detection_masks;
        Ok(())
    }

    /// Delivers a camera-event wake hint to the camera's cadence (no-op while the camera is paused
    /// or not analysed). Returns `Ok(false)` when the hint is already past the boost window and
    /// not applied. May raise the camera's detector cadence, never lowers it, and never starts
    /// recording by itself.
    pub fn hint(&self, id: &str, at_us: Us, now_us: Us) -> Result<bool, RuntimeError> {
        let cam = self.camera(id)?;
        if !cam.enabled.load(Ordering::Acquire) {
            return Ok(
                i128::from(now_us) < i128::from(at_us) + i128::from(sw_cadence::HINT_WINDOW_US)
            );
        }
        let mut slot = cam.lock_slot();
        Ok(slot.step.hint(at_us, now_us))
    }

    /// Analysis on or off for the camera by setting. Off ends its live tracks and open incidents
    /// (`settings_changed`) and makes it `paused`: its pictures are read and dropped, not decoded. On makes it
    /// `starting` until its next key is analysed.
    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<(), RuntimeError> {
        let cam = self.camera(id)?;
        let was = cam.enabled.swap(enabled, Ordering::AcqRel);
        if was != enabled {
            if enabled {
                cam.lock_health().restart();
                cam.restart.store(true, Ordering::Release);
            } else {
                let mut slot = cam.lock_slot();
                self.shared
                    .end_camera(&cam, &mut slot, EndReason::SettingsChanged);
                drop(slot);
                self.shared.restart_pace();
            }
            self.shared.refresh(&cam, self.shared.now());
            // It may be the first camera to need the detector, or the last that did.
            self.shared.wake_workers(true);
        }
        Ok(())
    }

    /// A model change: every worker loads from `detector` (and a failed detector is no longer failed), and every
    /// camera's step is rebuilt as for a settings change. Cameras are `starting` until a worker has loaded the new
    /// model and they analyse a picture (a stalled camera stays `waiting`); a load error starts the failure rule.
    /// Decoders keep running, a camera coming out of `failed` included (its pictures were watched for motion).
    pub fn set_detector(&self, detector: DetectorFactory) {
        let model = {
            let mut det = self.shared.lock_det();
            det.factory = detector;
            det.generation = det.generation.wrapping_add(1);
            det.model_epoch = det.model_epoch.wrapping_add(1);
            det.failed = false;
            det.consecutive = 0;
            det.retrying = false;
            det.model = None;
            self.shared.det_failed.store(false, Ordering::Release);
            self.shared.model_loaded.store(false, Ordering::Release);
            det.model_epoch
        };
        self.shared.restart_pace();
        for cam in self.shared.live_cameras() {
            let mut slot = cam.lock_slot();
            let mut config = slot.config.clone();
            config.saved_left_states = slot.step.snapshot_left_states(self.shared.now());
            if let Ok(step) = CameraStep::new(config.clone()) {
                // The old step's ends go out with the old model; everything after with the new one.
                rebuild(&self.shared, &cam, &mut slot, step, config);
                if !slot.closed {
                    cam.model.store(model, Ordering::Release);
                }
            }
            drop(slot);
            // Its pictures were watched even while the detector was failed, so its decoder keeps going.
            cam.lock_health().new_model();
            self.shared.refresh(&cam, self.shared.now());
        }
        // Idle workers load the new model at once rather than at their next poll.
        self.shared.wake_workers(true);
    }

    /// Stops everything within 1 s: readers stop, the queue closes, camera threads and workers stop, pending
    /// tickets are discarded through `CameraStep::discarded`, and every camera's step ends its live tracks and open
    /// incidents with `server_restart` (the step's reason for a shutdown), which the sink and the track bus receive.
    pub fn shutdown(mut self) -> ShutdownReport {
        self.stop_all()
    }

    fn stop_all(&mut self) -> ShutdownReport {
        let started = Instant::now();
        if self.stopped {
            return ShutdownReport {
                elapsed: Duration::ZERO,
                threads_left: 0,
                cameras_not_ended: 0,
            };
        }
        self.stopped = true;
        let shared = &self.shared;
        shared.stop.store(true, Ordering::Release);
        shared.close_queue();
        shared.wake_workers(true);
        for (_, reader) in self.lock_readers().iter() {
            reader.abort();
        }
        while self.lock_threads().iter().any(|t| !t.is_finished()) && started.elapsed() < JOIN_WAIT
        {
            std::thread::sleep(Duration::from_millis(2));
        }
        let mut cameras_not_ended: usize = 0;
        for cam in shared.live_cameras() {
            match lock_within(&cam, started, END_WAIT).as_deref_mut() {
                Some(slot) => {
                    shared.end_camera(&cam, slot, EndReason::ServerRestart);
                    slot.closed = true;
                }
                None => cameras_not_ended = cameras_not_ended.saturating_add(1),
            }
        }
        // Whatever the workers did not drain after the close; never waiting for a camera's lock past the budget (a
        // camera whose lock is held, by a sink that does not return, keeps that ticket without `discarded`).
        let left = shared.queue.next(shared.now());
        for taken in left.discarded {
            if let Some(cam) = shared.camera_at(taken.camera) {
                let job = taken.job;
                drop(cam.take_pending(job.key));
                if let Some(mut slot) = lock_within(&cam, started, END_WAIT)
                    && slot.rebuilds == job.rebuilds
                {
                    slot.step.discarded(&job.ticket);
                }
                Shared::count_discard(&cam, &job, Discard::Closed);
            }
        }
        let mut threads_left: usize = 0;
        let threads: Vec<JoinHandle<()>> = self.lock_threads().drain(..).collect();
        for thread in threads {
            if thread.is_finished() {
                let _ = thread.join();
            } else {
                threads_left = threads_left.saturating_add(1);
            }
        }
        ShutdownReport {
            elapsed: started.elapsed(),
            threads_left,
            cameras_not_ended,
        }
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        let _ = self.stop_all();
    }
}

/// The camera's lock, trying until `limit` after `started`; `None` if it is still held then.
fn lock_within(
    cam: &CameraShared,
    started: Instant,
    limit: Duration,
) -> Option<MutexGuard<'_, Slot>> {
    loop {
        match cam.slot.try_lock() {
            Ok(slot) => return Some(slot),
            Err(std::sync::TryLockError::Poisoned(e)) => return Some(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) if started.elapsed() < limit => {
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(std::sync::TryLockError::WouldBlock) => return None,
        }
    }
}

/// Ends the camera's step with `settings_changed` and puts `step` in its place.
fn rebuild(
    shared: &Shared,
    cam: &CameraShared,
    slot: &mut Slot,
    step: CameraStep,
    config: CameraConfig,
) {
    shared.end_camera(cam, slot, EndReason::SettingsChanged);
    if slot.closed {
        return;
    }
    slot.step = step;
    slot.config = config;
    slot.rebuilds = slot.rebuilds.wrapping_add(1);
}
