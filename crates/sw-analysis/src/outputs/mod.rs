//! The runtime's outputs: the [`Sink`] that stores, publishes and announces what every camera's step produces.
//!
//! Threads, each with its own bounded input:
//! - **Writer** (one OS thread, owning the [`AnalysisStore`] through [`WriteStore`]): turns track lifecycle, samples
//!   and incident events into [`WriteOp`]s, batches them with [`WriteBatcher`] (500 ms or 2,000 ops) and applies
//!   them; appends encoded previews and snapshots to their packs; emits [`IncidentNotice`]s; seals due packs once a
//!   minute; and runs [`StoreTask`]s in order with the writes. Its input holds up to 65,536 lifecycle messages
//!   (track lifecycle and incident events of one step output each), 4,096 sample batches, 4,096 of where a camera's
//!   picture moved (the running record of movement) and 16 encoded images;
//!   past those, all but the lifecycle messages are dropped and counted, and a full lifecycle bound blocks the camera
//!   ([`Sink::blocked`]). A failed `apply` is handled by [`writer`]'s two paths and never stops analysis.
//! - **Image thread**: encodes preview pictures (320 wide, quality 60) and snapshots (640 and 320 wide, quality 70,
//!   with an object snapshot's subject crop at its own width up to 320) with a [`StillEncoder`], never enlarging. Its jobs hold a CPU copy of the analysis picture, so a decoder's
//!   picture is released as soon as the sink call returns: the sink holds no decoder picture. At most 32 jobs (24
//!   previews, 8 snapshots), at most 3 of one camera; previews are dropped first.
//! - **Mirror publisher** (with its own control connection): publishes confirmed tracks and incidents as
//!   [`AnalysisChange`]s with coalescing (see [`mirror`]).
//!
//! Every count the outputs keep is in [`OutputStats`]; the per-camera `dropped_writes` of health is
//! [`Sink::dropped_writes`].

pub(crate) mod convert;
mod images;
mod mirror;
mod notices;
pub(crate) mod subject;
mod writer;

#[cfg(test)]
mod retention_bench;
#[cfg(test)]
pub(crate) mod tests;

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use sw_analysis_store::{AnalysisStore, Image, NewSnapshot, RunRow, StoreError, WriteOp};
use sw_control::AnalysisChange;
use sw_geom::{CellMask, ClassCode, Rect, Us};
use sw_incident::IncidentEvent;
use sw_rules::IncidentNotice;
use sw_track::report::{Lifecycle, Op, Sample};
use sw_vision::{Picture, Still, StillEncoder};
use uuid::Uuid;

use crate::camera::{PictureOut, StepOut};
use crate::runtime::{CameraRef, Clock, HeldPicture, Sink, StoredSnapshot};
pub(crate) use images::{SNAPSHOT_QUALITY, SNAPSHOT_WIDTHS};

pub use sw_analysis_store::WriteBatcher;

/// A piece of work the server runs on the writer thread with the store, in order with the writes queued before it (for
/// example `live_run` on a model change, retention, or removing a deleted camera's data once its terminal records are
/// stored). It runs once every batch queued before it has been applied or dropped.
pub type StoreTask = Box<dyn FnOnce(&mut AnalysisStore) + Send>;

/// What the writer needs of the analysis store; [`AnalysisStore`] is the implementation, a test double the other.
pub trait WriteStore: Send {
    /// [`AnalysisStore::apply`].
    fn apply(&mut self, ops: Vec<WriteOp>) -> Result<(), StoreError>;
    /// [`AnalysisStore::append_preview`].
    fn append_preview(
        &mut self,
        camera: &str,
        at_us: Us,
        image: Image,
        media_type: &str,
    ) -> Result<(), StoreError>;
    /// [`AnalysisStore::append_snapshot`].
    fn append_snapshot(
        &mut self,
        snapshot: NewSnapshot,
        images: Vec<Image>,
    ) -> Result<(), StoreError>;
    /// [`AnalysisStore::append_late_snapshot`].
    fn append_late_snapshot(
        &mut self,
        snapshot: NewSnapshot,
        images: Vec<Image>,
    ) -> Result<(), StoreError>;
    /// [`AnalysisStore::seal_due`].
    fn seal_due(&mut self, now_us: Us) -> Result<(), StoreError>;
    /// [`AnalysisStore::set_busy_timeout`]; [`Outputs::start`] sets 250 ms.
    fn set_busy_timeout(&mut self, timeout: Duration) -> Result<(), StoreError>;
    /// Runs `task` with the store (a double without one drops it).
    fn run_task(&mut self, task: StoreTask);
}

impl WriteStore for AnalysisStore {
    fn apply(&mut self, ops: Vec<WriteOp>) -> Result<(), StoreError> {
        AnalysisStore::apply(self, ops)
    }

    fn append_preview(
        &mut self,
        camera: &str,
        at_us: Us,
        image: Image,
        media_type: &str,
    ) -> Result<(), StoreError> {
        AnalysisStore::append_preview(self, camera, at_us, image, media_type)
    }

    fn append_snapshot(
        &mut self,
        snapshot: NewSnapshot,
        images: Vec<Image>,
    ) -> Result<(), StoreError> {
        AnalysisStore::append_snapshot(self, snapshot, images)
    }

    fn append_late_snapshot(
        &mut self,
        snapshot: NewSnapshot,
        images: Vec<Image>,
    ) -> Result<(), StoreError> {
        AnalysisStore::append_late_snapshot(self, snapshot, images)
    }

    fn seal_due(&mut self, now_us: Us) -> Result<(), StoreError> {
        AnalysisStore::seal_due(self, now_us)
    }

    fn set_busy_timeout(&mut self, timeout: Duration) -> Result<(), StoreError> {
        AnalysisStore::set_busy_timeout(self, timeout)
    }

    fn run_task(&mut self, task: StoreTask) {
        task(self);
    }
}

/// Where the mirror publisher sends its changes: one call is one control transaction.
/// [`sw_control::Control`] (a connection made with `Control::reader()`, used only by the publisher) is the
/// implementation; a test double the other.
pub trait Mirror: Send {
    /// Publishes `changes` in order, in one transaction: all or nothing.
    fn publish(&mut self, changes: Vec<AnalysisChange>) -> Result<(), sw_control::Error>;
}

impl Mirror for sw_control::Control {
    fn publish(&mut self, changes: Vec<AnalysisChange>) -> Result<(), sw_control::Error> {
        self.authorized(sw_control::Credential::Owner, "analysis", |a| {
            a.publish_analysis(changes)
        })
    }
}

/// The names an [`IncidentNotice`] carries, from the configuration. Called on the writer thread; must not block.
pub trait NoticeNames: Send + Sync {
    /// The camera's name.
    fn camera(&self, camera_id: &str) -> String;
    /// A class's name (as `/info.classes` gives it).
    fn class(&self, code: ClassCode) -> String;
    /// A zone's name.
    fn zone(&self, camera_id: &str, zone: Uuid) -> String;
    /// Whether the camera's motion incidents notify (its `motion_notifies` setting). None do unless this says so.
    fn motion_notifies(&self, _camera_id: &str) -> bool {
        false
    }
}

/// What [`Outputs::start`] needs.
pub struct OutputsConfig {
    /// The writer's store: the [`AnalysisStore`], opened, repaired and recovered by the server before analysis starts.
    pub store: Box<dyn WriteStore>,
    /// The current live run (from `AnalysisStore::live_run`): every track and incident row and mirror entry is
    /// stamped with the run current when its step output reached the sink. Changed with [`Outputs::set_run`].
    pub run: RunRow,
    /// The mirror publisher's connection, or `None` to publish nothing.
    pub mirror: Option<Box<dyn Mirror>>,
    /// The still encoder (`sw_vision::WebpEncoder`), used on the image thread.
    pub encoder: Box<dyn StillEncoder>,
    /// Where incident notices go, or `None` to emit none. Sent with `try_send`; a full channel keeps them in
    /// order until it has room.
    pub notices: Option<tokio::sync::mpsc::Sender<IncidentNotice>>,
    /// Names for the notices.
    pub names: Arc<dyn NoticeNames>,
    /// The server's wall clock in µs (the runtime's clock).
    pub clock: Clock,
}

/// Errors from [`Outputs::start`].
#[derive(Debug, thiserror::Error)]
pub enum OutputsError {
    /// A thread could not be started (nothing is left running).
    #[error("could not start a thread: {0}")]
    Spawn(#[from] std::io::Error),
    /// The writer's store refused its busy timeout.
    #[error("could not set the store's busy timeout: {0}")]
    Store(#[from] StoreError),
}

/// The outputs' counts since start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OutputStats {
    /// Batches the store accepted (a batch the fault path split counts once).
    pub batches_applied: u64,
    /// `apply` calls that failed on the retry path (each later retry counts again).
    pub retries: u64,
    /// Batches the writer's queue of 120 dropped while the store was failing.
    pub batches_dropped: u64,
    /// Ops found faulty on the fault path.
    pub faulty_ops: u64,
    /// Every op lost before reaching the store (removed, discarded or dropped with a batch, and the `Samples` ops of
    /// sample batches dropped under load): the sum of every camera's `dropped_writes`.
    pub dropped_writes: u64,
    /// Preview pictures stored.
    pub previews_stored: u64,
    /// Preview pictures dropped: under load (image jobs or the writer's image bound), or a failed encode or append.
    pub previews_dropped: u64,
    /// Snapshots stored.
    pub snapshots_stored: u64,
    /// Snapshots dropped (as previews; also when their incident's row is not stored).
    pub snapshots_dropped: u64,
    /// Snapshots of motion intervals that ended as no incident (shorter than 2 s, or inside an object incident's
    /// span): held until then, never stored.
    pub snapshots_unwanted: u64,
    /// Of the previews and snapshots dropped, those the store refused because its image directory was not verified
    /// as the one it wrote its pictures to (the image volume away, say): nothing is written onto an empty mount point.
    pub images_skipped: u64,
    /// Mirror changes published.
    pub mirror_published: u64,
    /// Mirror changes dropped: refused by the control database, or past the publisher's bound of 4,096 entries.
    pub mirror_dropped: u64,
    /// Incident notices handed to the notice channel.
    pub notices_sent: u64,
    /// Incident notices dropped (past the outbox's bound while the channel stayed full).
    pub notices_dropped: u64,
    /// Store tasks run.
    pub tasks_run: u64,
}

/// What [`Outputs::shutdown`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputsShutdown {
    /// From the call to the return.
    pub elapsed: Duration,
    /// Ops still unwritten at the return (the store was failing), counted as dropped.
    pub unwritten: u64,
    /// Threads still running at the return (a store, encoder or mirror call that does not return), left detached.
    pub threads_left: usize,
}

/// Bounds of the outputs' queues. Fixed in the product; tests shrink them.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    /// Lifecycle messages in the writer's input.
    pub(crate) lifecycle: usize,
    /// Sample batches in the writer's input.
    pub(crate) samples: usize,
    /// Messages of movement in the writer's input.
    pub(crate) movement: usize,
    /// Encoded images in the writer's input.
    pub(crate) images: usize,
    /// Batches waiting behind a failing one.
    pub(crate) waiting_batches: usize,
    /// Image jobs: previews, snapshots, and per camera.
    pub(crate) preview_jobs: usize,
    pub(crate) snapshot_jobs: usize,
    pub(crate) camera_jobs: usize,
    /// Of `snapshot_jobs`, the most motion intervals' snapshots take, so object incidents' always have the rest
    /// (objects come first).
    pub(crate) motion_snapshot_jobs: usize,
    /// Mirror entries kept by the publisher.
    pub(crate) mirror_entries: usize,
    /// Notices waiting for room in the notice channel.
    pub(crate) notice_outbox: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            lifecycle: 65_536,
            samples: 4_096,
            movement: 4_096,
            images: 16,
            waiting_batches: 120,
            preview_jobs: 24,
            snapshot_jobs: 8,
            camera_jobs: 3,
            motion_snapshot_jobs: 4,
            mirror_entries: 4_096,
            notice_outbox: 4_096,
        }
    }
}

/// Real-time wake period of an outputs' thread with something in hand that waits for its time.
const POLL: Duration = Duration::from_millis(20);
/// The same for one with nothing in hand: it is woken when there is something, so this only has to be often enough for
/// the writer's work by the minute.
const IDLE: Duration = Duration::from_secs(1);
/// Shutdown budget.
const SHUTDOWN_BUDGET: Duration = Duration::from_millis(1_000);
/// How long the writer's connection waits for a lock held by another connection (readers wait 5 s).
const WRITER_BUSY_TIMEOUT: Duration = Duration::from_millis(250);
/// Snapshot metadata kept for the mirror's `SnapshotRef`s.
const SNAPSHOT_METAS: usize = 1_024;

/// One step output for the writer, in the order the step produced it.
pub(crate) struct StepMsg {
    pub(crate) camera: Arc<str>,
    pub(crate) run: Arc<RunRow>,
    /// The wall clock when the sink received it.
    pub(crate) received_us: Us,
    /// The run's picture time.
    pub(crate) sample_us: Us,
    pub(crate) lifecycle: Vec<Lifecycle>,
    /// `(track, confidence)` of every track measured at this output (a sent sample at `sample_us`).
    pub(crate) measured: Vec<(Uuid, f32)>,
    /// Stored samples, ordered by track id.
    pub(crate) stored: Vec<(Uuid, Sample)>,
    pub(crate) incidents: Vec<IncidentEvent>,
    /// Persisted watched-zone states to write when due.
    pub(crate) left_states: Option<Vec<sw_analysis_store::LeftZoneStateRow>>,
}

impl StepMsg {
    fn has_lifecycle(&self) -> bool {
        !self.lifecycle.is_empty()
            || !self.measured.is_empty()
            || !self.incidents.is_empty()
            || self.left_states.is_some()
    }

    /// The `Samples` ops its stored samples make (one per track).
    fn sample_ops(&self) -> u64 {
        let mut tracks: Vec<Uuid> = self.stored.iter().map(|(id, _)| *id).collect();
        tracks.dedup();
        u64::try_from(tracks.len()).unwrap_or(u64::MAX)
    }
}

/// A snapshot encoded for the writer.
pub(crate) struct SnapshotMsg {
    pub(crate) camera_index: usize,
    pub(crate) camera: Arc<str>,
    pub(crate) incident: Uuid,
    pub(crate) snapshot: Uuid,
    pub(crate) at_us: Us,
    pub(crate) boxes_json: String,
    /// Widest first.
    pub(crate) stills: Vec<Still>,
    /// The subject crop's region (fractions of the analysis picture) and its still, if the snapshot has one.
    pub(crate) subject: Option<(Rect, Still)>,
    /// A motion interval's snapshot: its incident has no row until the interval is published, so the writer holds
    /// it until then, and discards it if the interval ends as no incident.
    pub(crate) motion: bool,
}

/// What reaches the writer, in order.
pub(crate) enum Msg {
    Step(StepMsg),
    Preview {
        camera: Arc<str>,
        at_us: Us,
        still: Still,
    },
    Snapshot(SnapshotMsg),
    /// The squares that moved so far in the second of `at_us`, for the running record of movement.
    Movement {
        camera: Arc<str>,
        at_us: Us,
        squares: CellMask,
    },
    Task(StoreTask),
    /// The camera was removed, its terminal records ahead of this: its motion incidents still waiting for snapshot
    /// encodes are published now, before anything queued after (a task that closes the camera to writes).
    CameraRemoved(Arc<str>),
}

/// The writer's input. Its counts are bounded.
#[derive(Default)]
pub(crate) struct Inbox {
    pub(crate) items: VecDeque<Msg>,
    pub(crate) lifecycle: usize,
    pub(crate) samples: usize,
    pub(crate) movement: usize,
    pub(crate) images: usize,
}

impl Inbox {
    fn push(&mut self, msg: Msg) {
        match &msg {
            Msg::Step(m) => {
                if m.has_lifecycle() {
                    self.lifecycle = self.lifecycle.saturating_add(1);
                }
                if !m.stored.is_empty() {
                    self.samples = self.samples.saturating_add(1);
                }
            }
            Msg::Preview { .. } | Msg::Snapshot(_) => self.images = self.images.saturating_add(1),
            Msg::Movement { .. } => self.movement = self.movement.saturating_add(1),
            Msg::Task(_) => self.lifecycle = self.lifecycle.saturating_add(1),
            Msg::CameraRemoved(_) => {}
        }
        self.items.push_back(msg);
    }

    /// Takes everything; the counts go back to zero.
    pub(crate) fn take(&mut self) -> VecDeque<Msg> {
        self.lifecycle = 0;
        self.samples = 0;
        self.movement = 0;
        self.images = 0;
        std::mem::take(&mut self.items)
    }
}

/// Runs by model ([`CameraRef::model`]): the first model's run is the one given at start; a newer model takes the
/// run given by [`Outputs::set_run`] (or, with none given, keeps the newest run).
struct RunBook {
    /// Newest last; the last [`RUNS_KEPT`].
    by_model: VecDeque<(u64, Arc<RunRow>)>,
    next: Option<Arc<RunRow>>,
}

/// Models whose run the outputs remember (a step of an older model would take the oldest kept).
const RUNS_KEPT: usize = 8;

impl RunBook {
    fn new(run: RunRow) -> RunBook {
        RunBook {
            by_model: VecDeque::from([(crate::runtime::FIRST_MODEL, Arc::new(run))]),
            next: None,
        }
    }

    fn run_of(&mut self, model: u64) -> Arc<RunRow> {
        if let Some((_, run)) = self.by_model.iter().rev().find(|(m, _)| *m == model) {
            return Arc::clone(run);
        }
        let newest = self.by_model.back().map(|(m, r)| (*m, Arc::clone(r)));
        match newest {
            Some((newest_model, newest_run)) if model > newest_model => {
                let run = self.next.take().unwrap_or(newest_run);
                self.by_model.push_back((model, Arc::clone(&run)));
                while self.by_model.len() > RUNS_KEPT {
                    self.by_model.pop_front();
                }
                run
            }
            // Older than every model kept (never, with a step per camera): the oldest run kept.
            _ => self
                .by_model
                .iter()
                .find(|(m, _)| *m < model)
                .or(self.by_model.front())
                .map(|(_, r)| Arc::clone(r))
                .unwrap_or_else(|| Arc::new(placeholder_run())),
        }
    }
}

/// Never used: `by_model` is never empty.
fn placeholder_run() -> RunRow {
    RunRow {
        id: sw_analysis_store::RunId(0),
        uuid: Uuid::nil(),
        run: sw_analysis_store::NewRun {
            kind: sw_analysis_store::RunKind::Live,
            model: String::new(),
            model_sha256: String::new(),
            compute: String::new(),
            label: None,
            started_us: 0,
        },
        ended_us: None,
    }
}

/// The sink's state for one camera slot.
struct CamState {
    id: Arc<str>,
    /// The writer's lifecycle bound was full: the step outputs refused since, kept in order.
    blocked: bool,
    overflow: Vec<StepMsg>,
    /// Snapshots stored for the camera, for [`Sink::take_stored`].
    stored: Vec<StoredSnapshot>,
    /// The motion intervals whose snapshot asks the sink took or refused and that came to nothing, one entry per ask,
    /// since the camera's step was last told ([`Sink::take_lost_snapshots`]).
    lost: Vec<Uuid>,
    /// The second something last moved in, and the squares of it passed on ([`Inner::movement`]).
    moved: Option<(Us, CellMask)>,
}

/// A stored snapshot's time and widths, for the mirror's `SnapshotRef`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SnapshotMeta {
    pub(crate) at_us: Us,
    pub(crate) widths: Vec<u16>,
    /// The subject crop's region and width, if the snapshot has one.
    pub(crate) subject: Option<(Rect, u16)>,
}

#[derive(Default)]
pub(crate) struct Counts {
    pub(crate) batches_applied: AtomicU64,
    pub(crate) retries: AtomicU64,
    pub(crate) batches_dropped: AtomicU64,
    pub(crate) faulty_ops: AtomicU64,
    pub(crate) dropped_writes: AtomicU64,
    pub(crate) previews_stored: AtomicU64,
    pub(crate) previews_dropped: AtomicU64,
    pub(crate) snapshots_stored: AtomicU64,
    pub(crate) snapshots_dropped: AtomicU64,
    pub(crate) snapshots_unwanted: AtomicU64,
    pub(crate) images_skipped: AtomicU64,
    pub(crate) mirror_published: AtomicU64,
    pub(crate) mirror_dropped: AtomicU64,
    pub(crate) notices_sent: AtomicU64,
    pub(crate) notices_dropped: AtomicU64,
    pub(crate) tasks_run: AtomicU64,
}

pub(crate) fn bump(counter: &AtomicU64) {
    counter.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn add(counter: &AtomicU64, n: u64) {
    counter.fetch_add(n, Ordering::Relaxed);
}

/// State shared by the sink and the outputs' threads.
pub(crate) struct Inner {
    pub(crate) clock: Clock,
    pub(crate) limits: Limits,
    /// The run of each model the runtime's steps belong to ([`CameraRef::model`]).
    runs: Mutex<RunBook>,
    pub(crate) inbox: Mutex<Inbox>,
    pub(crate) inbox_wake: Condvar,
    pub(crate) images: Mutex<images::ImageQueue>,
    pub(crate) images_wake: Condvar,
    /// `None` when there is no mirror.
    pub(crate) mirror: Option<Mutex<mirror::MirrorQueue>>,
    pub(crate) mirror_wake: Condvar,
    cameras: Mutex<HashMap<usize, CamState>>,
    /// Each camera's `dropped_writes`, by id, since start.
    dropped: Mutex<HashMap<Arc<str>, u64>>,
    snapshots: Mutex<(HashMap<Uuid, SnapshotMeta>, VecDeque<Uuid>)>,
    pub(crate) counts: Counts,
    pub(crate) stop: AtomicBool,
    /// The writer has nothing queued, batched, kept or waiting (for the tests).
    pub(crate) writer_idle: AtomicBool,
    /// The writer thread has stopped (true while there is none): the mirror publisher, which takes the motion
    /// incidents the writer publishes, stops only after it.
    pub(crate) writer_done: AtomicBool,
    /// Entries in the writer's maps of live, stored and dropped tracks and incidents, and pending notices (for the
    /// tests: memory bounded).
    pub(crate) writer_held: AtomicUsize,
    /// Batches the writer keeps for a retry or holds waiting behind one (for the replay's backpressure).
    pub(crate) writer_waiting: AtomicUsize,
    /// Snapshot encodes accepted for each motion interval and not yet resolved: counted when the image thread takes
    /// the job, resolved when the writer has taken its encoded snapshot (in the inbox's order, so the snapshot is
    /// held before the count falls) or, for a job that ends without one (an encode that fails, a job replaced or
    /// let go), where it ends. The writer waits for them before it publishes the interval's incident.
    motion_jobs: Mutex<HashMap<Uuid, u32>>,
    /// Called once by the stopping mirror publisher when it finds its queue empty (for the tests: the writer's last
    /// change and its stop come in just then).
    #[cfg(test)]
    pub(crate) mirror_found_empty: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Inner {
    pub(crate) fn new(clock: Clock, limits: Limits, run: RunRow, mirror: bool) -> Arc<Inner> {
        Arc::new(Inner {
            clock,
            limits,
            runs: Mutex::new(RunBook::new(run)),
            inbox: Mutex::new(Inbox::default()),
            inbox_wake: Condvar::new(),
            images: Mutex::new(images::ImageQueue::default()),
            images_wake: Condvar::new(),
            mirror: mirror.then(|| Mutex::new(mirror::MirrorQueue::default())),
            mirror_wake: Condvar::new(),
            cameras: Mutex::new(HashMap::new()),
            dropped: Mutex::new(HashMap::new()),
            snapshots: Mutex::new((HashMap::new(), VecDeque::new())),
            counts: Counts::default(),
            stop: AtomicBool::new(false),
            writer_idle: AtomicBool::new(true),
            writer_done: AtomicBool::new(true),
            writer_held: AtomicUsize::new(0),
            writer_waiting: AtomicUsize::new(0),
            motion_jobs: Mutex::new(HashMap::new()),
            #[cfg(test)]
            mirror_found_empty: Mutex::new(None),
        })
    }

    pub(crate) fn now(&self) -> Us {
        (self.clock)()
    }

    fn lock_motion_jobs(&self) -> MutexGuard<'_, HashMap<Uuid, u32>> {
        self.motion_jobs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The image thread took a snapshot job of the motion interval.
    pub(crate) fn motion_job_accepted(&self, interval: Uuid) {
        let mut jobs = self.lock_motion_jobs();
        let n = jobs.entry(interval).or_insert(0);
        *n = n.saturating_add(1);
    }

    /// A snapshot job of the motion interval is over: its snapshot is with the writer, or it ended without one.
    pub(crate) fn motion_job_resolved(&self, interval: Uuid) {
        let mut jobs = self.lock_motion_jobs();
        if let Some(n) = jobs.get_mut(&interval) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                jobs.remove(&interval);
            }
        }
    }

    /// Whether any motion interval has a snapshot job waiting, being encoded, or encoded and not yet taken by the writer
    /// (for the tests, which hold their clock back from the writer's wait for encodes).
    #[cfg(test)]
    pub(crate) fn motion_jobs_in_flight(&self) -> bool {
        !self.lock_motion_jobs().is_empty()
    }

    /// Whether a snapshot job of the motion interval is still waiting or being encoded.
    pub(crate) fn motion_jobs_pending(&self, interval: Uuid) -> bool {
        self.lock_motion_jobs().contains_key(&interval)
    }

    pub(crate) fn stopping(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    pub(crate) fn lock_inbox(&self) -> MutexGuard<'_, Inbox> {
        self.inbox.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn lock_images(&self) -> MutexGuard<'_, images::ImageQueue> {
        self.images.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock_cameras(&self) -> MutexGuard<'_, HashMap<usize, CamState>> {
        self.cameras.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The run outputs of `model`'s steps are stamped with.
    fn run_of(&self, model: u64) -> Arc<RunRow> {
        self.runs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .run_of(model)
    }

    /// Counts `n` lost writes against the camera.
    pub(crate) fn count_dropped(&self, camera: &Arc<str>, n: u64) {
        if n == 0 {
            return;
        }
        add(&self.counts.dropped_writes, n);
        let mut dropped = self.dropped.lock().unwrap_or_else(PoisonError::into_inner);
        match dropped.get_mut(camera) {
            Some(count) => *count = count.saturating_add(n),
            None => {
                dropped.insert(Arc::clone(camera), n);
            }
        }
    }

    /// Hands a message to the writer and wakes it.
    pub(crate) fn send(&self, msg: Msg) {
        self.lock_inbox().push(msg);
        self.inbox_wake.notify_one();
    }

    /// An encoded image of the camera in slot `camera_index` for the writer, unless its image bound is full or the
    /// camera was removed (then dropped and counted by the caller). Checked holding `cameras` then `inbox`: since
    /// [`Sink::camera_removed`] takes the camera out before `remove_camera` returns, every image that gets in is ahead
    /// of a cleanup task queued after it.
    pub(crate) fn send_image(&self, camera_index: usize, msg: Msg) -> bool {
        let cameras = self.lock_cameras();
        if !cameras.contains_key(&camera_index) {
            return false;
        }
        let mut inbox = self.lock_inbox();
        if inbox.images >= self.limits.images {
            return false;
        }
        inbox.push(msg);
        drop(inbox);
        drop(cameras);
        self.inbox_wake.notify_one();
        true
    }

    /// The writer stored a snapshot: kept for the mirror's `SnapshotRef` and for [`Sink::take_stored`].
    pub(crate) fn snapshot_stored(
        &self,
        camera_index: usize,
        stored: StoredSnapshot,
        meta: SnapshotMeta,
    ) {
        {
            let mut metas = self
                .snapshots
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let (map, order) = &mut *metas;
            map.insert(stored.snapshot, meta);
            order.push_back(stored.snapshot);
            while order.len() > SNAPSHOT_METAS {
                if let Some(old) = order.pop_front() {
                    map.remove(&old);
                }
            }
        }
        if let Some(cam) = self.lock_cameras().get_mut(&camera_index) {
            cam.stored.push(stored);
        }
    }

    pub(crate) fn snapshot_meta(&self, snapshot: Uuid) -> Option<SnapshotMeta> {
        self.snapshots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .0
            .get(&snapshot)
            .cloned()
    }

    /// The camera's id as the outputs share it, creating its state on first sight.
    fn camera_id(&self, camera: CameraRef<'_>) -> Arc<str> {
        let mut cameras = self.lock_cameras();
        let cam = cameras.entry(camera.index).or_insert_with(|| CamState {
            id: Arc::from(camera.id),
            blocked: false,
            overflow: Vec::new(),
            stored: Vec::new(),
            lost: Vec::new(),
            moved: None,
        });
        Arc::clone(&cam.id)
    }

    /// One step output from the sink: to the writer (and from there to the store and the notices) and to the mirror,
    /// unless the camera is blocked or the writer's lifecycle bound is full (then kept, and the camera blocked).
    fn admit(&self, camera: CameraRef<'_>, msg: StepMsg) {
        let mut cameras = self.lock_cameras();
        let Some(cam) = cameras.get_mut(&camera.index) else {
            return;
        };
        if cam.blocked {
            cam.overflow.push(msg);
            return;
        }
        let mut inbox = self.lock_inbox();
        if msg.has_lifecycle() && inbox.lifecycle >= self.limits.lifecycle {
            cam.blocked = true;
            cam.overflow.push(msg);
            return;
        }
        drop(cameras);
        self.forward(&mut inbox, msg);
        drop(inbox);
        self.inbox_wake.notify_one();
    }

    /// Passes a step output on: its samples dropped (counted) when the writer's sample bound is full, its changes to
    /// the mirror, and the rest to the writer.
    fn forward(&self, inbox: &mut Inbox, msg: StepMsg) {
        let msg = self.limit_samples(inbox, msg);
        if let Some(mirror) = &self.mirror {
            let now = self.now();
            mirror::push_step(
                &mut mirror.lock().unwrap_or_else(PoisonError::into_inner),
                self,
                &msg,
                now,
            );
        }
        if msg.has_lifecycle() || !msg.stored.is_empty() {
            inbox.push(Msg::Step(msg));
        }
    }

    /// Drops the message's samples (counted) when the writer's sample bound is full.
    fn limit_samples(&self, inbox: &Inbox, mut msg: StepMsg) -> StepMsg {
        if !msg.stored.is_empty() && inbox.samples >= self.limits.samples {
            let n = msg.sample_ops();
            msg.stored.clear();
            self.count_dropped(&msg.camera, n);
        }
        msg
    }

    /// The camera was removed: its waiting image jobs go, and its kept outputs (a blocked camera) are passed on as
    /// they are, since they hold the camera's last records. Then the writer is told, so its motion incidents still
    /// waiting for an encode go through before whatever is queued after `remove_camera` returns.
    pub(crate) fn camera_removed(&self, index: usize, id: &str) {
        images::forget_camera(self, index);
        let kept = self
            .lock_cameras()
            .remove(&index)
            .map(|c| c.overflow)
            .unwrap_or_default();
        let mut inbox = self.lock_inbox();
        for msg in kept {
            self.forward(&mut inbox, msg);
        }
        inbox.push(Msg::CameraRemoved(Arc::from(id)));
        drop(inbox);
        self.inbox_wake.notify_one();
    }

    /// Passes every camera's kept step outputs on, whatever the bound (shutdown).
    fn release_kept(&self) {
        let mut cameras = self.lock_cameras();
        let mut inbox = self.lock_inbox();
        for cam in cameras.values_mut() {
            cam.blocked = false;
            for msg in std::mem::take(&mut cam.overflow) {
                self.forward(&mut inbox, msg);
            }
        }
        drop(inbox);
        drop(cameras);
        self.inbox_wake.notify_one();
    }

    /// Passes the camera's kept step outputs on once the writer's lifecycle bound has room for all of them.
    fn unblock(&self, camera: CameraRef<'_>) -> bool {
        let mut cameras = self.lock_cameras();
        let Some(cam) = cameras.get_mut(&camera.index) else {
            return true;
        };
        if !cam.blocked {
            return true;
        }
        let mut inbox = self.lock_inbox();
        let needed = cam.overflow.iter().filter(|m| m.has_lifecycle()).count();
        if inbox.lifecycle.saturating_add(needed) > self.limits.lifecycle {
            return false;
        }
        let kept = std::mem::take(&mut cam.overflow);
        cam.blocked = false;
        for msg in kept {
            self.forward(&mut inbox, msg);
        }
        drop(inbox);
        self.inbox_wake.notify_one();
        true
    }

    /// Where one picture moved, for the running record of movement: passed on as soon as it adds a square to its second,
    /// so nothing waits here for the second to end (a camera that goes silent has its last one stored). Past the writer's
    /// bound it is dropped and counted; the second is whole again if more of it moves.
    fn movement(&self, camera: CameraRef<'_>, at_us: Us, squares: &CellMask) {
        if squares.count() == 0 {
            return;
        }
        let id = self.camera_id(camera);
        let second = at_us.div_euclid(1_000_000);
        let mut cameras = self.lock_cameras();
        let Some(cam) = cameras.get_mut(&camera.index) else {
            return;
        };
        let all = match cam.moved.take() {
            Some((of, mut seen)) if of == second => {
                let before = seen.count();
                seen.union_with(squares);
                if seen.count() == before {
                    cam.moved = Some((of, seen));
                    return;
                }
                seen
            }
            _ => squares.clone(),
        };
        cam.moved = Some((second, all.clone()));
        let mut inbox = self.lock_inbox();
        if inbox.movement >= self.limits.movement {
            drop(inbox);
            drop(cameras);
            self.count_dropped(&id, 1);
            return;
        }
        inbox.push(Msg::Movement {
            camera: id,
            at_us,
            squares: all,
        });
        drop(inbox);
        drop(cameras);
        self.inbox_wake.notify_one();
    }

    fn step_msg(&self, camera: CameraRef<'_>, out: &StepOut) -> StepMsg {
        let measured = out
            .report
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Measured { id, confidence, .. } => Some((*id, *confidence)),
                Op::End { .. } => None,
            })
            .collect();
        StepMsg {
            camera: self.camera_id(camera),
            run: self.run_of(camera.model),
            received_us: self.now(),
            sample_us: out.report.sample_us,
            lifecycle: out.report.lifecycle.clone(),
            measured,
            stored: out.report.stored.clone(),
            incidents: out.incidents.clone(),
            left_states: out.left_states.clone(),
        }
    }

    /// The camera's share of a step output: the writer, the mirror and, with its picture, a snapshot job.
    fn take_step(&self, camera: CameraRef<'_>, out: &StepOut, picture: Option<&HeldPicture>) {
        let msg = self.step_msg(camera, out);
        let id = Arc::clone(&msg.camera);
        if !out.extra_snapshots.is_empty() {
            if let Some(picture) = picture {
                images::offer_shared_snapshots(
                    self,
                    camera.index,
                    &id,
                    &out.extra_snapshots,
                    picture,
                );
            } else {
                add(
                    &self.counts.snapshots_dropped,
                    u64::try_from(out.extra_snapshots.len()).unwrap_or(u64::MAX),
                );
            }
        }
        self.admit(camera, msg);
        let refused = match (&out.snapshot, picture) {
            (Some(ask), Some(picture)) => {
                !images::offer_snapshot(self, camera.index, &id, ask, picture)
            }
            (Some(_), None) => true,
            (None, _) => false,
        };
        if refused && let Some(ask) = out.snapshot.as_ref().filter(|ask| ask.motion.is_some()) {
            self.motion_snapshot_lost(camera.index, ask.incident);
        }
    }

    /// A motion interval's snapshot ask came to nothing: refused, or its job displaced by an object's, replaced by a
    /// newer of the interval, or failed to encode or to reach the writer. Kept for the camera's step
    /// ([`Sink::take_lost_snapshots`]), which asks again until one of the interval's asks is not lost.
    pub(crate) fn motion_snapshot_lost(&self, camera_index: usize, interval: Uuid) {
        if let Some(cam) = self.lock_cameras().get_mut(&camera_index) {
            cam.lost.push(interval);
        }
    }
}

/// The outputs' sink: the writer, the image thread and the mirror publisher (see the module's text). Give it to
/// [`crate::runtime::start`] as `Arc<dyn Sink>` and keep a clone to call [`Outputs::shutdown`] after the runtime's
/// shutdown, so the ends the runtime sends at shutdown are stored and published.
pub struct Outputs {
    inner: Arc<Inner>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl Outputs {
    /// Starts the writer, image and (with a mirror) publisher threads.
    pub fn start(config: OutputsConfig) -> Result<Outputs, OutputsError> {
        Outputs::start_with(config, Limits::default())
    }

    pub(crate) fn start_with(
        config: OutputsConfig,
        limits: Limits,
    ) -> Result<Outputs, OutputsError> {
        let mut store = config.store;
        // Short, so a locked database sends the writer to its retry path instead of holding it in one call.
        store.set_busy_timeout(WRITER_BUSY_TIMEOUT)?;
        let inner = Inner::new(config.clock, limits, config.run, config.mirror.is_some());
        let outputs = Outputs {
            inner: Arc::clone(&inner),
            threads: Mutex::new(Vec::new()),
        };
        let notices = notices::Notices::new(config.notices, config.names, limits.notice_outbox);
        let writer = writer::Writer::new(Arc::clone(&inner), store, notices);
        outputs.spawn("sw-analysis-writer", move || writer.run())?;
        let image_inner = Arc::clone(&inner);
        let encoder = config.encoder;
        outputs.spawn("sw-analysis-images", move || {
            images::run(&image_inner, encoder);
        })?;
        if let Some(target) = config.mirror {
            let mirror_inner = Arc::clone(&inner);
            outputs.spawn("sw-analysis-mirror", move || {
                mirror::run(&mirror_inner, target);
            })?;
        }
        Ok(outputs)
    }

    fn spawn(&self, name: &str, f: impl FnOnce() + Send + 'static) -> Result<(), OutputsError> {
        match std::thread::Builder::new().name(name.to_string()).spawn(f) {
            Ok(thread) => {
                self.lock_threads().push(thread);
                Ok(())
            }
            Err(e) => {
                self.stop_threads();
                Err(OutputsError::Spawn(e))
            }
        }
    }

    fn lock_threads(&self) -> MutexGuard<'_, Vec<JoinHandle<()>>> {
        self.threads.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn stop_threads(&self) {
        self.inner.stop.store(true, Ordering::Release);
        // Each lock taken once, so no thread is between seeing no stop and waiting when it is told.
        drop(self.inner.lock_inbox());
        self.inner.inbox_wake.notify_all();
        drop(self.inner.lock_images());
        self.inner.images_wake.notify_all();
        if let Some(mirror) = &self.inner.mirror {
            drop(mirror.lock());
            self.inner.mirror_wake.notify_all();
        }
    }

    /// The live run of the next model (from `AnalysisStore::live_run`, run with [`Outputs::run_on_writer`]). Call it
    /// before the [`crate::runtime::Runtime::set_detector`] that changes the model, once per change: the outputs of
    /// the steps that call rebuilds ([`CameraRef::model`] one more than any seen) are stamped with it, while the old
    /// steps' outputs (their ends included) keep the run they had. A track or incident keeps the run it was born in
    /// whatever comes later.
    pub fn set_run(&self, run: RunRow) {
        self.inner
            .runs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .next = Some(Arc::new(run));
    }

    /// Runs `task` on the writer thread with the store, after every write queued before it.
    pub fn run_on_writer(&self, task: StoreTask) {
        self.inner.send(Msg::Task(task));
    }

    #[cfg(test)]
    pub(crate) fn inner(&self) -> &Arc<Inner> {
        &self.inner
    }

    /// What waits to be written: messages in the writer's input, and batches the writer keeps for a retry or holds
    /// behind one. The replay waits while either is large, so it never outruns the writer into its drop paths.
    pub(crate) fn backlog(&self) -> (usize, usize) {
        let inbox = self.inner.lock_inbox().items.len();
        (inbox, self.inner.writer_waiting.load(Ordering::Acquire))
    }

    /// The counts since start.
    pub fn stats(&self) -> OutputStats {
        let c = &self.inner.counts;
        let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
        OutputStats {
            batches_applied: get(&c.batches_applied),
            retries: get(&c.retries),
            batches_dropped: get(&c.batches_dropped),
            faulty_ops: get(&c.faulty_ops),
            dropped_writes: get(&c.dropped_writes),
            previews_stored: get(&c.previews_stored),
            previews_dropped: get(&c.previews_dropped),
            snapshots_stored: get(&c.snapshots_stored),
            snapshots_dropped: get(&c.snapshots_dropped),
            snapshots_unwanted: get(&c.snapshots_unwanted),
            images_skipped: get(&c.images_skipped),
            mirror_published: get(&c.mirror_published),
            mirror_dropped: get(&c.mirror_dropped),
            notices_sent: get(&c.notices_sent),
            notices_dropped: get(&c.notices_dropped),
            tasks_run: get(&c.tasks_run),
        }
    }

    /// Stops within 1 s: the writer applies what it holds (giving up at the budget if the store keeps failing, the
    /// rest counted as dropped) and sends the notices due, the mirror publisher publishes what it holds, and the
    /// image thread drops its jobs. Call it after the runtime's shutdown.
    pub fn shutdown(&self) -> OutputsShutdown {
        let started = Instant::now();
        let before = self.inner.counts.dropped_writes.load(Ordering::Relaxed);
        // A camera still blocked holds its last records (the runtime's `server_restart` ends among them): they go to
        // the writer and the mirror now, so they are written within the budget or counted as unwritten.
        self.inner.release_kept();
        self.stop_threads();
        let threads: Vec<JoinHandle<()>> = self.lock_threads().drain(..).collect();
        while threads.iter().any(|t| !t.is_finished()) && started.elapsed() < SHUTDOWN_BUDGET {
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut threads_left: usize = 0;
        for thread in threads {
            if thread.is_finished() {
                let _ = thread.join();
            } else {
                threads_left = threads_left.saturating_add(1);
            }
        }
        OutputsShutdown {
            elapsed: started.elapsed(),
            unwritten: self
                .inner
                .counts
                .dropped_writes
                .load(Ordering::Relaxed)
                .saturating_sub(before),
            threads_left,
        }
    }
}

impl Drop for Outputs {
    fn drop(&mut self) {
        if !self.lock_threads().is_empty() {
            let _ = self.shutdown();
        }
    }
}

impl Sink for Outputs {
    // Called by live analysis alone, whatever its detector does: a replay hands over its steps only, so it writes no
    // record of movement.
    fn picture(&self, camera: CameraRef<'_>, out: PictureOut, picture: &HeldPicture) {
        self.inner
            .movement(camera, out.motion.at_us, &out.motion.grid);
        if out.preview_due {
            let id = self.inner.camera_id(camera);
            images::offer_preview(&self.inner, camera.index, &id, picture);
        }
        let step = &out.step;
        if !(step.report.ops.is_empty()
            && step.report.lifecycle.is_empty()
            && step.report.stored.is_empty()
            && step.incidents.is_empty()
            && step.snapshot.is_none()
            && step.extra_snapshots.is_empty()
            && step.left_states.is_none())
        {
            self.inner.take_step(camera, step, Some(picture));
        }
    }

    fn step(&self, camera: CameraRef<'_>, out: StepOut, picture: Option<&HeldPicture>) {
        self.inner.take_step(camera, &out, picture);
    }

    fn dropped_writes(&self, camera: CameraRef<'_>) -> u64 {
        let dropped = self
            .inner
            .dropped
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        dropped.get(camera.id).copied().unwrap_or(0)
    }

    fn blocked(&self, camera: CameraRef<'_>) -> bool {
        self.inner
            .lock_cameras()
            .get(&camera.index)
            .is_some_and(|c| c.blocked)
    }

    fn take_lost_snapshots(&self, camera: CameraRef<'_>) -> Vec<Uuid> {
        self.inner
            .lock_cameras()
            .get_mut(&camera.index)
            .map(|c| std::mem::take(&mut c.lost))
            .unwrap_or_default()
    }

    fn unblock(&self, camera: CameraRef<'_>) -> bool {
        self.inner.unblock(camera)
    }

    fn take_stored(&self, camera: CameraRef<'_>) -> Vec<StoredSnapshot> {
        self.inner
            .lock_cameras()
            .get_mut(&camera.index)
            .map(|c| std::mem::take(&mut c.stored))
            .unwrap_or_default()
    }

    fn camera_removed(&self, camera: CameraRef<'_>) {
        self.inner.camera_removed(camera.index, camera.id);
    }
}

/// A CPU copy of a decoder picture: the copy the image jobs hold, so the decoder's picture is freed at once.
fn copy_picture(picture: &Picture) -> Option<Picture> {
    let (y, uv) = picture.to_nv12();
    Picture::from_nv12(
        picture.at_us(),
        picture.sequence(),
        picture.width(),
        picture.height(),
        picture.aspect(),
        y,
        uv,
    )
    .ok()
}
