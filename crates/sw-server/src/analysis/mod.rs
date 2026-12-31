//! Analysis inside the server: the store at start, the analysis runtime and its outputs, and their changes while
//! the server runs.
//!
//! - **Start** ([`Analysis::prepare`], before the first configuration is applied): open the analysis store, check its
//!   packs, close what the last run left open and end the matching mirror entries; then attach the read routes,
//!   scan the installed models and record the list. Analysis then runs on its own thread ([`AnalysisHandle`]), so
//!   nothing it does holds up the engine; the runtime starts once `Engine::poll` hands it the recorder's lanes (and so
//!   the cameras' packet buses).
//! - **Changes** (`Analysis::poll`, on the analysis thread, with the newest lanes `Engine::poll` offered without
//!   waiting, or every 250 ms to look at the installed models): when the recorder applied a new configuration
//!   (every resource change bumps it: cameras, policies, zones, masks, analysis settings) or the `analysis` item's
//!   version moved (the installed models, which do not bump it), the wanted state is read again and the runtime is
//!   brought to it: cameras added or removed (a change of the analysed stream, of the lane its bus comes from, or of the
//!   display aspect its decoder is built with, is a remove and an add), settings rebuilt, zones, masks, pre-roll and post-roll set without a rebuild, analysis turned
//!   on or off per camera, and the model changed in the outputs' order.
//! - **Runs only with a model installed.** With no model installed, or before any camera has analysis on, nothing runs
//!   and every camera's health has no `analysis`, exactly as before analysis existed. The runtime starts with the
//!   cameras whose analysis is on; one turned on later joins it, one turned off pauses, and the runtime stops when the
//!   last model is removed. With a model installed but none that can run (the chosen one is not installed, or cannot
//!   run on this platform), the runtime runs motion only: its detector never loads, every camera is `failed`,
//!   and motion is still published, as motion incidents no detector looked at; the live run's model is `none`.
//! - **A missing model is pulled** ([`pulling`]): when the effective model (`detector.model`, or the built-in
//!   catalogue's default for this platform when that is null) is not installed and the catalogue holds it, it is
//!   downloaded on a thread of its own and installed through `models install`'s end, then the models are scanned again;
//!   meanwhile every analysed camera is `starting` (`failed` after a failed try, tried again from 1 minute doubling to
//!   1 hour), with `model` null. With the catalogue empty, as shipped until a package is published, nothing changes.
//! - **A camera may detect by itself** (`detected_by = camera`, [`crate::camera_boxes`]): the runtime is given what it says
//!   it sees ([`CameraSpec::boxes`]) and asks the detector nothing for it. While every camera that is analysed does, no
//!   model is needed: none is pulled, loaded or timed, analysis runs without one installed, and the live run's model is
//!   `camera`. One whose
//!   connection fails is `failed`, one that has never sent anything it detected is `starting`, and the detector never takes
//!   its place.
//! - **Settings** come from [`crate::analysis_config`], shared with the replay, and the store is where
//!   [`crate::analysis_config::store_paths`] says.
//! - **Stop** ([`AnalysisHandle::shutdown`], first in the server's shutdown): the thread runs `Runtime::shutdown`, then
//!   `Outputs::shutdown`, each within 1 s, and ends.

mod capacity;
mod config;
pub(crate) mod cues;
pub(crate) mod equipment;
mod floors;
pub(crate) mod hand;
mod handle;
pub mod hook;
pub(crate) mod live;
pub mod models;
mod notices;
pub mod probe;
pub(crate) mod pulling;
pub(crate) mod store;
mod trial;
mod upkeep;
pub(crate) mod written;

use crate::analysis_config::{self, Overrides};
use crate::record::Recording;
use anyhow::{Context, Result, anyhow};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use sw_analysis::CameraConfig;
use sw_analysis::outputs::{Outputs, OutputsConfig};
use sw_analysis::runtime::{
    self, CameraSpec, Clock, DecoderFactory, DetectorFactory, RuntimeConfig, Sink,
};
use sw_analysis_store::{NewRun, RunKind, RunRow};
use sw_api::{AnalysisSettings, Id, Item};
use sw_control::{Control, Credential, ResourceKind};
use sw_media::StreamKind;
use sw_vision::VisionError;
use uuid::Uuid;

use equipment::Equipment;
pub use floors::{Checked, FloorBook, Floors, LocationState, StorageState};
use handle::Feed;
pub use handle::{AnalysisHandle, OverlayRects};
use live::{LiveView, SharedRuntime};
use models::Installed;
use notices::Names;

/// Detector worker threads (`detector.workers`; not a setting). On an M4 one detector nearly fills its one
/// Neural Engine, so two should do for two engines (untested: no Mac with two was at hand).
/// On the GPU, and on the M5 Max's one engine, the second gains some; on the M4 it costs a little, and only flat out.
///
/// On Linux one: a second gains nothing on a card and takes its memory twice, and on the
/// processor it takes from the recording.
const WORKERS: usize = if cfg!(target_os = "linux") { 1 } else { 2 };
/// How long a failed start or model change waits before it is tried again.
const RETRY: Duration = Duration::from_secs(60);
/// How long a model change waits for the writer to start the new run.
const RUN_WAIT: Duration = Duration::from_secs(10);
/// How often the analysis thread looks at the installed models and its retry when the recorder offers nothing new.
const TICK: Duration = Duration::from_millis(250);
/// The slices a model change waits in, looking for the server's shutdown between them.
const WAIT_SLICE: Duration = Duration::from_millis(100);
/// How long a cue task being replaced, or stopped with the runtime, gets to end the recording it started.
const CUE_END_WAIT: Duration = Duration::from_millis(500);
/// A removal of deleted cameras' data committed.
const PURGE_DONE: u64 = 1;
/// A removal of deleted cameras' data failed, and is tried again.
const PURGE_FAILED: u64 = 2;

/// A sweep's outcome as [`Analysis::purge_outcome`] holds it: the sweep's number above its outcome, so the newest
/// sweep's outcome is the largest and an older sweep that ends later never replaces it.
fn purge_tagged(sweep: u64, outcome: u64) -> u64 {
    (sweep << 2) | outcome
}
/// A retention turn ran on the store.
const TURN_RAN: u8 = 1;
/// A retention turn never ran: the store could not be opened, or the writer dropped it. It is tried again.
const TURN_UNRUN: u8 = 2;

/// Reports a store task that never ran ([`Analysis::on_store`]): the store could not be opened, or the writer
/// dropped the task. `unrun` runs when this is dropped before [`Unrun::ran`].
struct Unrun(Option<Box<dyn FnOnce() + Send>>);

impl Unrun {
    fn new(unrun: impl FnOnce() + Send + 'static) -> Self {
        Self(Some(Box::new(unrun)))
    }

    /// The task is running: nothing to report.
    fn ran(mut self) {
        self.0 = None;
    }
}

impl Drop for Unrun {
    fn drop(&mut self) {
        if let Some(unrun) = self.0.take() {
            unrun();
        }
    }
}

/// The time zone the server uses when the Mac's own has no IANA name.
const FALLBACK_TIMEZONE: &str = "Etc/UTC";

/// The server's time zone: the Mac's own, by its IANA name, which `/v0/info` reports and `GET /activity/days` counts
/// days in when the request names no `tz`. When the system zone has no IANA name it is `Etc/UTC`, with one log line
/// saying so. A test build may fix it through the test hook ([`hook::timezone`]); a shipped build has no setting.
pub fn timezone() -> Result<String> {
    if let Some(name) = hook::timezone()? {
        return Ok(name);
    }
    let system = jiff::tz::TimeZone::system();
    match system.iana_name() {
        Some(name) => Ok(name.to_owned()),
        None => {
            eprintln!("the system time zone has no IANA name; the server uses {FALLBACK_TIMEZONE}");
            Ok(FALLBACK_TIMEZONE.to_owned())
        }
    }
}

/// The zone named by the server's IANA time zone name `name` (from [`timezone`]), to write times in; UTC when the zone
/// database does not know the name.
pub fn zone(name: &str) -> jiff::tz::TimeZone {
    jiff::tz::TimeZone::get(name).unwrap_or(jiff::tz::TimeZone::UTC)
}

/// One recorder lane of a camera, as analysis needs it.
#[derive(Clone)]
pub struct LaneRef {
    /// The lane's recording, whose packet bus analysis reads and which incident recording triggers.
    pub recording: Arc<Mutex<Recording>>,
    /// The lane records in incident mode.
    pub incidents: bool,
}

/// A configured camera's lanes, by kind.
#[derive(Clone, Default)]
pub struct CameraLanes {
    /// The main stream's lane.
    pub main: Option<LaneRef>,
    /// The sub stream's lane.
    pub sub: Option<LaneRef>,
    /// What the camera itself says it sees, if it is asked.
    pub feed: Option<Arc<crate::camera_boxes::CameraFeed>>,
}

/// The server's analysis.
pub struct Analysis {
    data: PathBuf,
    /// The server's settings, which recording plans are read with.
    settings: crate::config::Settings,
    control: Control,
    api: Arc<sw_serve::Server>,
    /// The store was prepared; without it analysis stays off (recording is untouched).
    ready: bool,
    models: Vec<Installed>,
    /// Some analysed camera detects by itself, so analysis runs without a model too.
    own_detection: bool,
    /// The pull of the effective model when it is not installed.
    pull: pulling::ServerPull,
    /// The `analysis` item's version last read, which moves when the installed models are recorded.
    analysis_version: Option<u64>,
    runtime: SharedRuntime,
    view: Arc<LiveView>,
    view_installed: bool,
    names: Arc<Names>,
    /// Notification delivery: the outputs hand it their incident notices.
    delivery: crate::notify::Delivery,
    live: Option<Live>,
    /// Cue tasks by camera and stream: one for each stream of an analysed camera that records in incident mode.
    cues: BTreeMap<(String, String), CueTask>,
    /// Each analysed camera's cue watch and the lanes it was given to ([`Recording::attach_cues`]), so they let go of
    /// it when the camera's analysis ends.
    attached: BTreeMap<String, Attached>,
    retry: Option<Instant>,
    /// Adds so far: each camera's cue watch is told apart by the add that made it.
    adds: u64,
    default_post_us: i64,
    /// The last reason analysis could not run, logged once.
    blocked: Option<String>,
    /// The server's tokio runtime, for the analysis runtime's tasks and the cue tasks.
    tokio: tokio::runtime::Handle,
    /// What the engine hands the analysis thread, and the server's stop.
    feed: Arc<Feed>,
    /// The configured and deleted cameras, as the last read of the configuration found them; `None` before the first.
    membership: Option<upkeep::Membership>,
    /// What the last removal of deleted cameras' data went by.
    swept: Option<upkeep::Membership>,
    /// What the deleted cameras' last closing to the writers went by: sent for each new membership, apart from the
    /// purge and its backoff.
    fenced: Option<upkeep::Membership>,
    /// The last closing to the writers did not commit: it is sent again at the next turn.
    fence_failed: Arc<std::sync::atomic::AtomicBool>,
    /// The number of the last removal of deleted cameras' data sent out: only its outcome counts.
    sweep: u64,
    /// Unknown cameras whose kept data was logged.
    unknown_logged: Arc<Mutex<BTreeSet<String>>>,
    /// How the newest removal of deleted cameras' data to end ended ([`purge_tagged`]: its number with
    /// [`PURGE_DONE`] or [`PURGE_FAILED`]): a failed one is tried again after `purge_wait`.
    purge_outcome: Arc<std::sync::atomic::AtomicU64>,
    /// When a failed removal is tried again.
    purge_retry_at: Option<Instant>,
    /// The wait before the next try after a failure, doubling from [`upkeep::PURGE_RETRY_FIRST`].
    purge_wait: Duration,
    /// When retention is next due; `None` until it first runs, as soon as the engine has handed over floors.
    retention_at: Option<Instant>,
    /// A queued retention pass found its floors stale: retention is due again at the next complete read.
    retention_again: Arc<std::sync::atomic::AtomicBool>,
    /// The epoch whose incomplete evidence retention logged it waits for.
    retention_waits: Option<u64>,
    /// The retention pass in progress, run a turn at a time on the store. Its turn holds it across drive calls, so
    /// this thread only ever tries it, never waits for it.
    retention: Arc<Mutex<Option<RetentionRun>>>,
    /// A retention pass is in progress: set here as one starts, cleared by the turn that ends it, so this thread reads
    /// whether one runs without the lock.
    retention_running: Arc<std::sync::atomic::AtomicBool>,
    /// Start-up pack repair and orphan sweep owed on the dedicated timed-stills store.
    timed_repair_owed: Arc<std::sync::atomic::AtomicBool>,
    /// A timed-stills repair job is currently queued on the timed hand.
    timed_repair_queued: Arc<std::sync::atomic::AtomicBool>,
    /// When a waiting timed-stills repair is tried again.
    timed_repair_retry_at: Option<Instant>,
    /// The single timer for timed-stills upkeep (sealing, age retention, byte cap); advances only
    /// when a timed upkeep job actually runs and finishes its pass.
    timed_upkeep_at: Arc<Mutex<Option<Instant>>>,
    /// A timed-stills upkeep batch is currently queued on the timed hand.
    timed_upkeep_queued: Arc<std::sync::atomic::AtomicBool>,
    /// What the last timed-stills camera removal/retirement sweep went by.
    timed_swept: Option<upkeep::Membership>,
    /// A timed-stills camera removal/retirement sweep is currently queued on the timed hand.
    timed_purge_queued: Arc<std::sync::atomic::AtomicBool>,
    /// The last timed-stills camera removal/retirement sweep did not complete; retry later.
    timed_purge_failed: Arc<std::sync::atomic::AtomicBool>,
    /// When a failed timed-stills camera removal/retirement sweep is tried again.
    timed_purge_retry_at: Option<Instant>,
    /// A turn of it is queued and has not finished.
    turn_queued: Arc<std::sync::atomic::AtomicBool>,
    /// Whether the last queued turn ran ([`TURN_RAN`], [`TURN_UNRUN`]): one that never ran is tried again after
    /// `turn_wait`.
    turn_outcome: Arc<std::sync::atomic::AtomicU8>,
    /// When a turn that never ran is tried again.
    turn_retry_at: Option<Instant>,
    /// The wait before the next try after a turn that never ran, doubling from [`upkeep::PURGE_RETRY_FIRST`] as a
    /// failed purge's does.
    turn_wait: Duration,
    /// When this process last advanced the stored age floor ([`upkeep::AgeClock`]).
    age: Arc<Mutex<upkeep::AgeClock>>,
    /// The startup pack check waits for the image directory the store wrote to (its volume away).
    repair_owed: Arc<std::sync::atomic::AtomicBool>,
    /// Why the image directory waits, as last found by the pack check or retention (for the diagnostics).
    image_waits: store::ImageWaits,
    /// When the waiting pack check is tried again.
    repair_retry_at: Option<Instant>,
    /// Where the stills live, read from the configuration once, at start (it changes only
    /// with the server stopped).
    images: analysis_config::Images,
    /// The stills' location, for the server's status ([`AnalysisHandle::images`]).
    images_state: Arc<Mutex<ImagesState>>,
    /// The image directory probe's last answer, which the picture reads' gate reads ([`probe::ImagesProbe`]).
    probe_cache: probe::ProbeCache,
    /// The stills' hand: every store call that writes or deletes in the image directory runs on it.
    images_hand: hand::ImagesHand,
    /// Whether this machine has a Neural Engine.
    neural_engine: bool,
    /// How much detection the Neural Engine manages with each model.
    timer: capacity::Timer,
    /// The package and the number of cameras last warned about.
    warned: Option<(String, usize)>,
    /// Loads the package to move to while the cameras stay on the one they have.
    trial: trial::Trial,
    /// The package of the last live run, this server's or the one's before it: what the cameras go on with at a start.
    last_run: Option<ModelKey>,
    /// The package that would run instead of the one running but could not be loaded, for the engine's handle.
    failed_update: SharedFailedUpdate,
    /// On Linux, what the detector runs on or why none does, for the engine's handle.
    place: SharedPlace,
    /// When work that can wait may use what the detector runs on.
    room: Arc<crate::background::Room>,
    /// Search in words; `None` where this kind of computer has no model for it, or the store could not be prepared.
    search: Option<crate::search::Search>,
}

/// What the running detector was found to run on when it was last loaded, or why it wasn't; `None` before that, and on a
/// Mac.
type SharedPlace = Arc<Mutex<Option<sw_api::DetectorPlace>>>;

/// `name@version` of a package that would run instead of the running one but could not be loaded.
type SharedFailedUpdate = Arc<Mutex<Option<String>>>;

/// The stills' storage location as the analysis thread last found it, for the server's status.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImagesState {
    /// The configured `images` location; `None` while the stills are in the data directory.
    pub location: Option<Id>,
    /// The image directory.
    pub root: PathBuf,
}

use upkeep::RetentionRun;

struct Live {
    outputs: Arc<Outputs>,
    model: ModelKey,
    cameras: BTreeMap<String, Applied>,
    reader: Option<sw_analysis_store::StoreReader>,
    /// What this Mac manages with the running package; `None` until it is timed, and on the GPU.
    capacity: Option<capacity::Capacity>,
    /// The settings written for each camera since this run of the analysis began.
    written: written::Written,
}

/// What identifies a model change: a new run starts when any of these changes.
#[derive(Clone, Debug, PartialEq)]
struct ModelKey {
    key: String,
    sha256: String,
    compute: String,
}

impl ModelKey {
    fn of(package: &Installed, compute: &str) -> ModelKey {
        ModelKey {
            key: package.key(),
            sha256: package.model.package_sha256.clone(),
            compute: compute.to_owned(),
        }
    }

    /// Whether both are the same package, whatever they run on.
    fn same_package(&self, other: &ModelKey) -> bool {
        self.key == other.key && self.sha256 == other.sha256
    }
}

/// A camera as the runtime has it.
struct Applied {
    config: CameraConfig,
    enabled: bool,
    analysed: StreamKind,
    /// The display aspect its decoder was built with: a change rebuilds the decoder, by a remove and an add.
    display_aspect: Option<f32>,
    /// The analysed lane's recording, by address: a new one is a new packet bus.
    lane: usize,
    /// What the camera says it sees, by address, for one that detects by itself.
    feed: Option<usize>,
    /// The add that started it.
    add: u64,
    /// The motion cells its burned-in overlays take out of its mask.
    overlay_cells: usize,
}

/// A cue task of one of a camera's streams, with the stream's lane (its recording, and that by address) and the add it
/// follows.
/// A camera's cue watch and the lanes it was given to.
type Attached = (
    tokio::sync::watch::Receiver<sw_analysis::runtime::CueState>,
    Vec<Arc<Mutex<Recording>>>,
);

struct CueTask {
    recording: cues::Target,
    lane: usize,
    add: u64,
    task: tokio::task::JoinHandle<()>,
}

/// The wanted state, read from the configuration.
struct Wanted {
    /// The installed packages of the effective model, the one to run first ([`models::packages`]); the ones after it stand
    /// in while that one is loaded, or if it can't be.
    packages: Vec<(Installed, &'static str)>,
    /// The effective model: the one the settings name, or the catalogue's default for this platform (`None`: neither,
    /// so the first installed). Always a plain package where the GPU is to run it.
    chosen: Option<String>,
    /// The model the settings themselves name.
    named: Option<String>,
    /// The package to download because it would run instead of what is installed: a newer one the effective model names, or
    /// the model's own for the Neural Engine while a plain one stands in for it.
    better: Option<String>,
    /// The compute units the settings ask for, as far as this machine has them.
    compute: &'static str,
    cameras: BTreeMap<String, WantedCamera>,
}

struct WantedCamera {
    config: CameraConfig,
    display_aspect: Option<f32>,
    enabled: bool,
    analysed: StreamKind,
    same_view: bool,
    lane: Arc<Mutex<Recording>>,
    /// What the camera says it sees, for one that detects by itself.
    feed: Option<Arc<crate::camera_boxes::CameraFeed>>,
    /// The lanes that record in incident mode, main and sub, by stream.
    incident_lanes: Vec<(StreamKind, Arc<Mutex<Recording>>)>,
    /// Every lane of the camera, whatever its mode, each given the camera's cue watch.
    lanes: Vec<Arc<Mutex<Recording>>>,
    /// The motion cells its burned-in overlays take out of its mask (none with `mask_overlays` off).
    overlay_cells: usize,
    /// What is written of its settings ([`written`]), without the model.
    settings: written::Settings,
}

impl WantedCamera {
    /// Its feed, by address.
    fn feed_address(&self) -> Option<usize> {
        self.feed.as_ref().map(|f| Arc::as_ptr(f) as usize)
    }
}

impl Wanted {
    /// Whether some analysed camera detects by itself.
    fn own_detection(&self) -> bool {
        self.cameras.values().any(|c| c.enabled && c.feed.is_some())
    }

    fn needs_detector(&self) -> bool {
        detector_needed((self.cameras.values()).map(|c| (c.enabled, c.feed.is_some())))
    }

    /// The analysed cameras the detector looks at.
    fn asks_detector(&self) -> impl Iterator<Item = &String> {
        self.cameras
            .iter()
            .filter(|(_, c)| c.enabled && c.feed.is_none())
            .map(|(id, _)| id)
    }
}

/// Whether the detector is needed for these cameras, each with whether it is analysed and whether it detects by itself: not
/// while every analysed one does. With none analysed it is, so that its model is there for the first.
fn detector_needed(cameras: impl Iterator<Item = (bool, bool)>) -> bool {
    let (mut own, mut asks) = (false, false);
    for (_, itself) in cameras.filter(|(analysed, _)| *analysed) {
        own |= itself;
        asks |= !itself;
    }
    asks || !own
}

fn address(lane: &Arc<Mutex<Recording>>) -> usize {
    Arc::as_ptr(lane) as usize
}

fn clock() -> Clock {
    Arc::new(sw_ingest::wall_clock_us)
}

impl Analysis {
    /// Prepares analysis at start, before analysis runs: the store (open, pack check, recovery, mirror reconcile), the
    /// read routes with `timezone` (already checked by [`timezone`]), the installed-model scan and its record. A store
    /// that cannot be prepared is logged and leaves analysis off (its routes answer `unavailable`); recording is not
    /// affected. Fails only when the control database cannot be opened.
    pub fn prepare(
        data: &Path,
        settings: &crate::config::Settings,
        api: Arc<sw_serve::Server>,
        timezone: String,
        delivery: crate::notify::Delivery,
    ) -> Result<Analysis> {
        let mut control = Control::open(data)?;
        control.busy_timeout(Duration::from_secs(2))?;
        let neural_engine = hook::neural_engine().unwrap_or_else(sw_vision::has_neural_engine);
        if control.authorized(Credential::Owner, "unix", |a| {
            let compute = a.settle_compute(neural_engine)?;
            // Search has no model for another kind of computer, so there is nothing to switch off there.
            Ok((cfg!(target_os = "macos") && a.settle_search(neural_engine)?) || compute)
        })? {
            api.recorder().journal_grew();
        }
        let default_post_us =
            i64::from(settings.defaults.post_seconds.unwrap_or(10)).saturating_mul(1_000_000);
        // The pack check waits for the analysis thread's first tick: the image directory is never looked at on
        // the start path, so a slow or absent volume does not hold up the cameras.
        let repair_owed = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let image_waits = store::ImageWaits::default();
        let images = control.read(Credential::Owner, "unix", |a| {
            analysis_config::images(data, a)
        })?;
        let probe_cache = probe::ProbeCache::default();
        let images_hand = hand::ImagesHand::spawn(data, &images.root)
            .context("starting the image directory's writer")?;
        let mut last_run = None;
        let ready = match Self::prepare_store(
            data,
            settings,
            &mut control,
            &api.recorder(),
            default_post_us,
            &images.root,
        ) {
            Ok(run) => {
                last_run = run;
                // Initialize the dedicated timed-stills database on the timed hand's sole writer
                // connection (never touching the image directory here) so read-only HTTP readers
                // can open it immediately.
                if let Err(error) = images_hand.timed_task(|_| ()) {
                    eprintln!("timed stills store init: {error}");
                }
                let (db, _) = analysis_config::store_paths(data);
                let timed_db = analysis_config::timed_store_path(data);
                let root = images.root.dir.clone();
                let root_for_timed = images.root.dir.clone();
                let probed = probe_cache.clone();
                api.set_analysis(sw_serve::AnalysisRoutes {
                    reader: Arc::new(move || sw_analysis_store::StoreReader::open(&db, &root)),
                    timed_reader: Some(Arc::new(move || {
                        sw_analysis_store::TimedReader::open(&timed_db, &root_for_timed)
                    })),
                    timezone,
                    images_ready: Arc::new(move || {
                        probe::health(&probed) == probe::ImagesHealth::Verified
                    }),
                });
                // A snapshot's main-stream rendition is written on the stills' hand, as every picture is, into
                // the pack of the day it is made; past its deadline it is not stored, even when the hand runs it late.
                // Once accepted by the hand, the rendition worker waits until the append actually
                // returns rather than stopping at IMAGE_WAIT, while the HTTP ask stays bounded.
                let hand = images_hand.clone();
                api.set_rendition_store(Arc::new(
                    move |id, image: sw_serve::FrameImage, deadline| {
                        let now = sw_ingest::wall_clock_us();
                        hand.run_to_completion(move |store| {
                            store.append_rendition(
                                id,
                                sw_analysis_store::Image {
                                    width: image.width,
                                    height: image.height,
                                    bytes: image.bytes,
                                },
                                now,
                                deadline,
                            )
                        })
                        .map_err(|e| e.to_string())?
                        .map_err(|e| e.to_string())
                    },
                ));
                true
            }
            Err(error) => {
                eprintln!("analysis is off: {error:#}");
                false
            }
        };
        let runtime = SharedRuntime::default();
        let room = crate::background::Room::new(runtime.clone());
        if let Some(maker) = crate::enhance::maker(data, room.clone(), neural_engine) {
            api.set_enhance_maker(maker);
        }
        let search = if ready {
            let images = &images.root.dir;
            crate::search::Search::start(data, images, room.clone(), neural_engine, &api)?
        } else {
            None
        };
        let mut analysis = Analysis {
            data: data.to_owned(),
            settings: settings.clone(),
            control,
            api,
            ready,
            models: vec![],
            own_detection: false,
            pull: pulling::ServerPull::new(data.to_owned()),
            analysis_version: None,
            view: Arc::new(LiveView::new(runtime.clone())),
            runtime,
            view_installed: false,
            names: Arc::new(Names::new()),
            delivery,
            live: None,
            cues: BTreeMap::new(),
            attached: BTreeMap::new(),
            retry: None,
            adds: 0,
            default_post_us,
            blocked: None,
            tokio: tokio::runtime::Handle::current(),
            feed: Arc::new(Feed::new()),
            membership: None,
            swept: None,
            fenced: None,
            fence_failed: Arc::default(),
            sweep: 0,
            unknown_logged: Arc::default(),
            purge_outcome: Arc::default(),
            purge_retry_at: None,
            purge_wait: upkeep::PURGE_RETRY_FIRST,
            retention_at: None,
            retention_again: Arc::default(),
            retention_waits: None,
            retention: Arc::default(),
            retention_running: Arc::default(),
            timed_repair_owed: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            timed_repair_queued: Arc::default(),
            timed_repair_retry_at: None,
            timed_upkeep_at: Arc::default(),
            timed_upkeep_queued: Arc::default(),
            timed_swept: None,
            timed_purge_queued: Arc::default(),
            timed_purge_failed: Arc::default(),
            timed_purge_retry_at: None,
            turn_queued: Arc::default(),
            turn_outcome: Arc::default(),
            turn_retry_at: None,
            turn_wait: upkeep::PURGE_RETRY_FIRST,
            age: Arc::default(),
            repair_owed,
            image_waits,
            repair_retry_at: None,
            images_state: Arc::new(Mutex::new(ImagesState {
                location: images.location.clone(),
                root: images.root.dir.clone(),
            })),
            images,
            probe_cache,
            images_hand,
            neural_engine,
            timer: capacity::Timer::new(data),
            warned: None,
            trial: trial::Trial::default(),
            last_run,
            failed_update: SharedFailedUpdate::default(),
            place: SharedPlace::default(),
            room,
            search,
        };
        // Leftovers of pulls this start finds; a `models pull` running now keeps its files.
        crate::model_pull::pull::clean_staging(data);
        analysis.rescan();
        Ok(analysis)
    }

    /// Opens the store (its database only: nothing in the image directory is touched) and recovers it with the
    /// mirror. The pack check runs at the analysis thread's first tick. Returns the package of the last live run.
    fn prepare_store(
        data: &Path,
        settings: &crate::config::Settings,
        control: &mut Control,
        recorder: &sw_serve::Recorder,
        default_post_us: i64,
        images: &sw_analysis_store::ImageRoot,
    ) -> Result<Option<ModelKey>> {
        let mut store = store::open_at(data, images)?;
        // Each camera's post-roll by the rule its step uses ([`analysis_config::cameras`]).
        let post_roll = control.read(Credential::Owner, "unix", |a| {
            Ok(match a.recording_plan(None, settings)? {
                Some(plan) => analysis_config::cameras(a, &plan)?
                    .into_iter()
                    .map(|c| (c.id.as_str().to_owned(), c.post_us))
                    .collect(),
                None => BTreeMap::new(),
            })
        })?;
        store::recover(&mut store, control, recorder, &post_roll, default_post_us)?;
        // Only what a day is worked out again from later: a start goes on without it.
        if let Err(error) = store.note_start(sw_ingest::wall_clock_us()) {
            eprintln!("analysis: the start could not be noted: {error}");
        }
        Ok(store.current_live_run()?.map(|row| ModelKey {
            key: row.run.model,
            sha256: row.run.model_sha256,
            compute: row.run.compute,
        }))
    }

    /// What a video check borrows.
    pub(crate) fn equipment(&self) -> Equipment {
        Equipment {
            data: self.data.clone(),
            neural_engine: self.neural_engine,
            runtime: self.runtime.clone(),
            room: self.room.clone(),
            feed: self.feed.clone(),
            default_model: self.pull.default_model(),
            search: self.search.as_ref().map(|s| s.shared()),
        }
    }

    /// Scans the installed models, updates whether `/info` lists `analysis.v1` ([`Self::tell_available`]), and
    /// records the list in the `analysis` item (a no-op when it is unchanged).
    fn rescan(&mut self) {
        let control = &mut self.control;
        let (found, recorded) = models::rescan(&self.data, |found| {
            let list = found.iter().map(|m| m.model.clone()).collect();
            control.authorized(Credential::Owner, "unix", |a| a.set_installed_models(list))
        });
        self.models = found;
        if let Some(search) = &self.search {
            search.look_again();
        }
        self.tell_available();
        match recorded {
            Ok(true) => self.api.recorder().journal_grew(),
            Ok(false) => {}
            Err(error) => eprintln!("recording the installed models: {error:#}"),
        }
    }

    /// Whether `/info` lists `analysis.v1`: with a model installed, or a camera that detects by itself.
    fn tell_available(&self) {
        self.api
            .set_analysis_available(self.ready && (!self.models.is_empty() || self.own_detection));
    }

    /// Counts for the local status.
    fn diagnostics(&self) -> serde_json::Value {
        let mut counts = serde_json::json!({
            "running": self.live.is_some(),
            "model": self.live.as_ref().map(|l| l.model.key.clone()),
            "cameras": self.live.as_ref().map_or(0, |l| l.cameras.len()),
            // Where each camera's video is decoded and why not on a graphics card; null on a Mac, which has one way.
            "decoding": crate::decoding::status(),
            // What the Neural Engine manages with the running model, once timed; null before that and on the GPU.
            "capacity": self.live.as_ref().and_then(|l| l.capacity),
            "notices_received": self.delivery.received(),
            // Pictures not written while the image directory was not verified as the store's.
            "images_skipped": self.live.as_ref().map(|l| l.outputs.stats().images_skipped),
            // Why the image directory waits: its volume not mounted, or mounted but not verified as the store's;
            // null while it is verified.
            "image_directory": self
                .image_waits
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map(|w| serde_json::json!({"state": w.state, "message": w.message})),
            // Where the stills live; their directory's health at the probe's last look (`pending` until its
            // first look answers, then `verified` or `away`); and whether this start's pack check
            // has passed (it waits while the directory is not verified).
            "images": {
                "location_id": self.images.location.as_ref().map(Id::as_str),
                "directory": self.images.root.dir,
                "state": probe::health(&self.probe_cache).code(),
                "checked": !self.repair_owed.load(std::sync::atomic::Ordering::Acquire),
                // Calls on the image directory refused or late because it did not answer: pictures skipped,
                // and seals, checks, retention turns or removals tried again later.
                "not_answered": self.images_hand.not_answered(),
            },
        });
        // On Linux: what the detector runs on, or why none does.
        if let Some(place) = &*self.place.lock().unwrap_or_else(|e| e.into_inner()) {
            counts["detector"] = serde_json::json!(place);
        }
        counts
    }

    /// The analysis thread: takes the newest lanes the engine offers (or wakes every [`TICK`] for its
    /// retry and upkeep), brings analysis to the configuration, and keeps the counts the engine samples
    /// current; at the server's stop, stops the runtime and then the outputs, and ends.
    fn run(mut self, diagnostics: &Mutex<serde_json::Value>) {
        // In the server's runtime context, so what spawns tokio tasks from here (the notice drain, the analysis
        // runtime's readers) finds it; this thread is no runtime worker, so it may block.
        let tokio = self.tokio.clone();
        let _context = tokio.enter();
        let mut lanes = BTreeMap::new();
        let (mut applied, mut changed) = (false, false);
        loop {
            let (offered, now, moved) = self.feed.take(TICK);
            if self.feed.stopping() {
                break;
            }
            if let Some(offered) = offered {
                lanes = offered;
            }
            applied |= now;
            changed |= moved;
            sw_serve::test_hooks! {
                if store::held() {
                    continue;
                }
            }
            match self.pull.tick() {
                // Installed through the same scan `Admin::ModelsRescan` runs, then a pass brings analysis to it.
                pulling::Tick::Installed => {
                    self.rescan();
                    self.retry = Some(Instant::now());
                }
                pulling::Tick::Due => self.retry = Some(Instant::now()),
                pulling::Tick::Idle => {}
            }
            self.poll(
                std::mem::take(&mut applied),
                std::mem::take(&mut changed),
                &lanes,
            );
            // Not beside a timing, which it would spoil. The next turn's pass goes by what it found.
            if self.trial.tick(!self.timer.timing()) {
                self.retry = Some(Instant::now());
            }
            self.time_model();
            self.room.hold(self.timer.timing() || self.trial.busy());
            self.upkeep();
            *diagnostics.lock().unwrap_or_else(|e| e.into_inner()) = self.diagnostics();
        }
        // A pull running is told to stop first, with 1 s to do so. Its part file is left on the disk, and the next start's
        // clean-up removes it.
        if let Some(search) = &self.search {
            search.end();
        }
        self.pull.stop();
        self.timer.stop();
        self.trial.stop();
        self.stop();
        if let Some(search) = &mut self.search {
            search.stop();
        }
        *diagnostics.lock().unwrap_or_else(|e| e.into_inner()) = self.diagnostics();
    }

    /// Brings analysis to the configuration when the recorder applied a new one (`applied`: every resource change
    /// bumps it), when the `analysis` item's version moved (the installed models, which do not bump it; looked at when
    /// the configuration database `changed` at all), or when a failed pass is due again.
    fn poll(&mut self, applied: bool, changed: bool, lanes: &BTreeMap<Id, CameraLanes>) {
        if !self.ready {
            return;
        }
        let retry = self.retry.is_some_and(|t| Instant::now() >= t);
        // Read only when it may have moved; one that could not be read is read again.
        let version = if applied || changed || retry || self.analysis_version.is_none() {
            let installation = self.control.installation().clone();
            self.control
                .read(Credential::Owner, "unix", |a| {
                    a.resource(ResourceKind::Analysis, &installation)
                        .map(|i| u64::from(i.version))
                })
                .ok()
        } else {
            self.analysis_version
        };
        // A list recorded by another connection (`models install` through the admin handler) does not wake the event
        // sockets; the analysis thread does, once it sees the version move.
        if self.analysis_version.is_some() && version.is_some() && version != self.analysis_version
        {
            self.api.recorder().journal_grew();
        }
        let changed = applied || version != self.analysis_version;
        if !changed && !retry {
            return;
        }
        self.analysis_version = version;
        self.retry = None;
        if let Err(error) = self.reconcile(lanes, changed) {
            self.retry = Some(Instant::now() + RETRY);
            self.block(format!("{error:#}"));
        }
        self.detach_unanalysed(lanes);
    }

    /// Times the running package on the Neural Engine if this Mac hasn't yet, and warns when it is too slow for the
    /// cameras. Waits for the runtime to load it first: a package's first load on a Mac takes seconds, and is kept.
    fn time_model(&mut self) {
        // On Linux what is timed is whatever the detector was found to run on.
        if cfg!(target_os = "linux") {
            let place = self.place.lock().unwrap_or_else(|e| e.into_inner());
            self.timer
                .runs_on(place.as_ref().and_then(|p| p.name.clone()));
        }
        let on_engine = self
            .live
            .as_ref()
            .filter(|l| cfg!(target_os = "linux") || l.model.compute == models::ANE);
        let package = on_engine.and_then(|live| {
            let runs = |m: &&Installed| m.model.package_sha256 == live.model.sha256;
            let installed = self.models.iter().filter(|m| m.dir.is_some());
            installed.filter(|_| !hook::enabled()).find(runs)
        });
        // Before a finished one is collected: the change may have come while it ran.
        self.timer.only(package);
        self.timer.tick();
        let guard = self.runtime.read().unwrap_or_else(|e| e.into_inner());
        let (Some(live), Some(runtime)) = (self.live.as_mut(), guard.as_ref()) else {
            return;
        };
        // Whatever is timed uses what the cameras' detections need, so they say nothing about the load until it ends.
        runtime.hold_pace(self.timer.timing() || self.trial.running());
        live.capacity = package.and_then(|p| self.timer.of(p));
        let Some(package) = package else { return };
        if let Some(capacity) = live.capacity {
            let asks = |c: &&Applied| c.enabled && c.feed.is_none();
            let cameras = live.cameras.values().filter(asks).count();
            let now = Some((live.model.key.clone(), cameras));
            if !capacity.enough_for(cameras) && self.warned != now {
                eprintln!(
                    "{cameras} cameras can ask for {:.0} detections a second when all are busy, and {} manages {:.0} with {}, too few to be sure of keeping up: they may then be checked less often",
                    capacity::busiest_per_s(cameras),
                    self.timer.engine(),
                    capacity.per_s,
                    live.model.key
                );
                self.warned = now;
            }
            return;
        }
        let slowed = runtime.slowed().is_some();
        if !self.timer.may_start(package, slowed) || self.trial.busy() || !runtime.detector_ready()
        {
            return;
        }
        let Some(load) = package
            .dir
            .clone()
            .and_then(|dir| platform_detector(dir, models::ANE.to_owned()))
        else {
            return;
        };
        runtime.hold_pace(true);
        let runs = self.runtime.clone();
        self.timer.start(package, WORKERS, load, move || {
            runs.read()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map_or(0, |r| r.queue_stats().taken)
        });
    }

    /// Lets the lanes of every camera not analysed now go of any cue watch. The engine gives a
    /// lane it builds the camera's watch as the runtime has it then ([`AnalysisHandle::cues`]), and that may be the
    /// watch of an analysis about to stop, which no pass of this thread gave out and so none would take back. The
    /// engine offers every lane it builds, so the pass that offer brings sees it here.
    fn detach_unanalysed(&self, lanes: &BTreeMap<Id, CameraLanes>) {
        let guard = self.runtime.read().unwrap_or_else(|e| e.into_inner());
        for (id, camera) in lanes {
            let analysed = self
                .live
                .as_ref()
                .is_some_and(|live| live.cameras.contains_key(id.as_str()))
                && guard.as_ref().and_then(|rt| rt.cues(id.as_str())).is_some();
            if !analysed {
                let lanes: Vec<_> = [camera.main.as_ref(), camera.sub.as_ref()]
                    .into_iter()
                    .flatten()
                    .map(|l| l.recording.clone())
                    .collect();
                cues::detach(None, &lanes);
            }
        }
    }

    /// Removes a deleted camera's data when the configured or deleted cameras changed (and at the first read), and runs
    /// retention when it is due ([`upkeep`]).
    fn upkeep(&mut self) {
        if !self.ready {
            return;
        }
        // The startup pack check that waits for the image volume, tried again every minute until it runs.
        if self.repair_owed.load(std::sync::atomic::Ordering::Acquire)
            && self.repair_retry_at.is_none_or(|t| Instant::now() >= t)
        {
            self.repair_retry_at = Some(Instant::now() + upkeep::repair_retry());
            let owed = self.repair_owed.clone();
            let waits = self.image_waits.clone();
            self.on_store(Box::new(move |store| match store::repair(store) {
                Ok(true) => {
                    owed.store(false, std::sync::atomic::Ordering::Release);
                    if store::note_image_wait(&waits, None) {
                        eprintln!("analysis image packs checked: the image directory is back");
                    }
                }
                Ok(false) => {
                    // Logged again only when the reason changes (mounted now, say, but not the store's).
                    let wait = store::image_wait(store);
                    if let Some(w) = wait.clone()
                        && store::note_image_wait(&waits, wait)
                    {
                        eprintln!(
                            "analysis image packs are not checked: {}; pictures are not stored until it is there, and the check is tried again every {} s",
                            w.message,
                            upkeep::repair_retry().as_secs()
                        );
                    }
                }
                Err(error) => eprintln!("analysis: {error:#}"),
            }));
        }
        // Each new set of deleted cameras is closed to the writers at once, on the outputs writer's own connection,
        // whatever the backoff of a purge that keeps failing. With analysis off no writer adds
        // rows, and the purge closes them first.
        if self
            .fence_failed
            .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            self.fenced = None;
        }
        if let Some(live) = self.live.as_ref()
            && self.fenced != self.membership
            && let Some(membership) = self.membership.clone()
        {
            self.fenced = Some(membership.clone());
            let failed = self.fence_failed.clone();
            live.outputs.run_on_writer(Box::new(move |store| {
                if !upkeep::close_deleted(store, &membership) {
                    failed.store(true, std::sync::atomic::Ordering::Release);
                }
            }));
        }
        // A failed removal stays pending: tried again with a doubling wait until it commits. Only the outcome of the
        // newest sweep sent out counts: an older one ending later says nothing of the membership now.
        let tagged = self
            .purge_outcome
            .swap(0, std::sync::atomic::Ordering::AcqRel);
        let outcome = if tagged >> 2 == self.sweep {
            tagged & 3
        } else {
            0
        };
        if outcome == PURGE_DONE {
            self.purge_wait = upkeep::PURGE_RETRY_FIRST;
        }
        if outcome == PURGE_FAILED {
            let wait = self.purge_wait;
            self.purge_wait = (wait * 2).min(upkeep::PURGE_RETRY_MAX);
            self.purge_retry_at = Some(Instant::now() + wait);
            eprintln!(
                "analysis: removing a deleted camera's data is tried again in {} s",
                wait.as_secs()
            );
        }
        if self.purge_retry_at.is_some_and(|t| Instant::now() >= t) {
            self.purge_retry_at = None;
            self.swept = None;
        }
        if self.swept != self.membership
            && let Some(membership) = self.membership.clone()
            && self.purge_retry_at.is_none()
        {
            self.swept = Some(membership.clone());
            self.sweep += 1;
            let sweep = self.sweep;
            let (logged, outcome) = (self.unknown_logged.clone(), self.purge_outcome.clone());
            let unrun = Unrun::new({
                let outcome = outcome.clone();
                move || {
                    outcome.fetch_max(
                        purge_tagged(sweep, PURGE_FAILED),
                        std::sync::atomic::Ordering::AcqRel,
                    );
                }
            });
            let fence = membership.clone();
            let purge: sw_analysis::outputs::StoreTask = Box::new(move |store| {
                unrun.ran();
                let mut logged = logged.lock().unwrap_or_else(|e| e.into_inner());
                let done = upkeep::remove_deleted(store, &membership, &mut logged);
                outcome.fetch_max(
                    purge_tagged(sweep, if done { PURGE_DONE } else { PURGE_FAILED }),
                    std::sync::atomic::Ordering::AcqRel,
                );
            });
            // The deleted cameras are closed to every writer first, on the outputs writer's own connection (the
            // database only), so no batch for one is written after this, even while the stills' worker is held by a
            // drive that does not answer; their rows and pictures go after, on the stills' hand, and a removal it
            // refuses stays pending and is tried again. With analysis off no writer adds rows, and
            // both run on the hand.
            let hand = self.images_hand.clone();
            match self.live.as_ref() {
                Some(live) => live.outputs.run_on_writer(Box::new(move |store| {
                    if upkeep::close_deleted(store, &fence) {
                        hand.task(false, purge);
                    }
                })),
                None => hand.task(
                    true,
                    Box::new(move |store| {
                        if upkeep::close_deleted(store, &fence) {
                            purge(store);
                        }
                    }),
                ),
            }
        }
        // A turn that never ran (the store could not be opened) is tried again, waiting as a failed purge does.
        match self
            .turn_outcome
            .swap(0, std::sync::atomic::Ordering::AcqRel)
        {
            TURN_RAN => self.turn_wait = upkeep::PURGE_RETRY_FIRST,
            TURN_UNRUN => {
                let wait = self.turn_wait;
                self.turn_wait = (wait * 2).min(upkeep::PURGE_RETRY_MAX);
                self.turn_retry_at = Some(Instant::now() + wait);
                eprintln!(
                    "analysis retention could not reach the store; its pass is tried again in {} s",
                    wait.as_secs()
                );
            }
            _ => {}
        }
        if self.turn_retry_at.is_some_and(|t| Instant::now() >= t) {
            self.turn_retry_at = None;
        }
        if self
            .retention_again
            .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            self.retention_at = None;
        }
        if self.retention_at.is_none_or(|t| Instant::now() >= t)
            && let Some(handover) = self.feed.floors()
        {
            if let Some(floors) = handover.floors {
                self.retention_waits = None;
                if self
                    .retention_running
                    .load(std::sync::atomic::Ordering::Acquire)
                {
                    self.retention_at = Some(Instant::now() + upkeep::retention_every());
                } else {
                    let images_reserve = self.images_reserve();
                    let preview_max_bytes = self.preview_max_bytes();
                    // Only tried: a turn that has just ended the last pass may still hold it, and then the pass starts
                    // at the next tick.
                    let slot = match self.retention.try_lock() {
                        Ok(slot) => Some(slot),
                        Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
                        Err(std::sync::TryLockError::WouldBlock) => None,
                    };
                    if let Some(mut run) = slot {
                        self.retention_at = Some(Instant::now() + upkeep::retention_every());
                        *run = Some(RetentionRun {
                            epoch: handover.epoch,
                            floors,
                            footage_cap: handover.footage_cap,
                            images_reserve,
                            preview_max_bytes,
                            pass: None,
                            started: Instant::now(),
                            longest: Duration::ZERO,
                            longest_in: "none",
                        });
                        self.retention_running
                            .store(true, std::sync::atomic::Ordering::Release);
                    }
                }
            } else if self.retention_waits != Some(handover.epoch) {
                self.retention_waits = Some(handover.epoch);
                eprintln!(
                    "analysis retention waits: a storage location is away, cannot be read or is still being checked"
                );
            }
        }
        self.retention_turn();
        self.timed_upkeep();
    }

    /// Schedules all timed-stills maintenance jobs on the timed hand (the sole owner of the
    /// timed-stills database and `<image_root>/timed/`): start-up repair + orphan sweep, camera
    /// retirement/removal, and fresh per-batch sealing + age/cap retention on its own timer.
    fn timed_upkeep(&mut self) {
        // 1. Start-up pack repair and orphan sweep of `<image_root>/timed/`.
        if self
            .timed_repair_owed
            .load(std::sync::atomic::Ordering::Acquire)
            && self
                .timed_repair_retry_at
                .is_none_or(|t| Instant::now() >= t)
            && !self
                .timed_repair_queued
                .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            self.timed_repair_retry_at = Some(Instant::now() + upkeep::repair_retry());
            let hand = self.images_hand.clone();
            let owed = self.timed_repair_owed.clone();
            let queued = self.timed_repair_queued.clone();
            self.tokio.spawn_blocking(move || {
                match hand.timed_task(|store| store.repair_packs()) {
                    Ok(Ok(_)) => {
                        owed.store(false, std::sync::atomic::Ordering::Release);
                    }
                    Ok(Err(sw_analysis_store::StoreError::ImageVolumeAway(_))) => {}
                    Ok(Err(error)) => eprintln!("timed stills repair: {error}"),
                    Err(_) => {}
                }
                queued.store(false, std::sync::atomic::Ordering::Release);
            });
        }

        // 2. Camera retirement and permanent removal on the timed hand.
        if self
            .timed_purge_failed
            .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            self.timed_purge_retry_at = Some(Instant::now() + upkeep::PURGE_RETRY_FIRST);
        }
        if self
            .timed_purge_retry_at
            .is_some_and(|t| Instant::now() >= t)
        {
            self.timed_purge_retry_at = None;
            self.timed_swept = None;
        }
        if self.timed_swept != self.membership
            && let Some(membership) = self.membership.clone()
            && self.timed_purge_retry_at.is_none()
            && !self
                .timed_purge_queued
                .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            self.timed_swept = Some(membership.clone());
            let hand = self.images_hand.clone();
            let failed = self.timed_purge_failed.clone();
            let queued = self.timed_purge_queued.clone();
            self.tokio.spawn_blocking(move || {
                let ok = matches!(
                    hand.timed_task(move |store| {
                        let mut all_ok = true;
                        for camera in &membership.deleted {
                            if store.remove_camera(camera).is_err() {
                                all_ok = false;
                            }
                        }
                        match store.remove_pending_camera_files() {
                            Ok(true) => {}
                            Ok(false) | Err(_) => all_ok = false,
                        }
                        all_ok
                    }),
                    Ok(true)
                );
                if !ok {
                    failed.store(true, std::sync::atomic::Ordering::Release);
                }
                queued.store(false, std::sync::atomic::Ordering::Release);
            });
        }

        // 3. Timed sealing + age/cap retention: one fresh bounded batch per turn, on one timer
        // that advances only when timed upkeep actually runs and completes.
        let due = {
            let slot = self
                .timed_upkeep_at
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            slot.is_none_or(|t| Instant::now() >= t)
        };
        if !due
            || self
                .timed_upkeep_queued
                .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            return;
        }
        let now_us = sw_ingest::wall_clock_us();
        let max_bytes = self.timed_stills_max_bytes();
        // Timed age retention uses ONLY the cameras whose read completed in the current footage
        // sample (`current_read`), and only while that handover still stands.
        let current_read = self
            .feed
            .floors()
            .filter(|h| h.stands(h.epoch))
            .and_then(|h| h.current_read);
        let policies = current_read
            .as_ref()
            .and_then(|_| self.timed_stills_max_age_us());
        let age_floors = upkeep::timed_age_floors(current_read.as_ref(), policies.as_ref(), now_us);
        let hand = self.images_hand.clone();
        let next_at = self.timed_upkeep_at.clone();
        let queued = self.timed_upkeep_queued.clone();
        self.tokio.spawn_blocking(move || {
            let res = hand.timed_task(move |store| {
                store.upkeep_batch(now_us, &age_floors, max_bytes, upkeep::RETAIN_TURN)
            });
            match res {
                Ok(Ok(more)) => {
                    let mut slot = next_at.lock().unwrap_or_else(|e| e.into_inner());
                    if more {
                        *slot = None;
                    } else {
                        *slot = Some(Instant::now() + upkeep::retention_every());
                    }
                }
                Ok(Err(sw_analysis_store::StoreError::ImageVolumeAway(_))) => {
                    let mut slot = next_at.lock().unwrap_or_else(|e| e.into_inner());
                    *slot = Some(Instant::now() + upkeep::repair_retry());
                }
                Ok(Err(error)) => {
                    eprintln!("timed stills upkeep: {error}");
                    let mut slot = next_at.lock().unwrap_or_else(|e| e.into_inner());
                    *slot = Some(Instant::now() + upkeep::repair_retry());
                }
                Err(_) => {
                    let mut slot = next_at.lock().unwrap_or_else(|e| e.into_inner());
                    *slot = Some(Instant::now() + upkeep::PURGE_RETRY_FIRST);
                }
            }
            queued.store(false, std::sync::atomic::Ordering::Release);
        });
    }

    /// The images location's free-space reserve as the configuration says now, read for each retention pass
    /// ([`crate::analysis_config::reserve_now`]); the reserve the start read when the configuration cannot be read or
    /// names another location.
    fn images_reserve(&mut self) -> u64 {
        self.control
            .read(Credential::Owner, "unix", |a| {
                crate::analysis_config::reserve_now(&self.data, a, &self.images)
            })
            .ok()
            .flatten()
            .unwrap_or(self.images.reserve)
    }

    /// The stills space cap as the configuration says now, read for each retention pass
    /// ([`crate::analysis_config::preview_max_bytes`]). `None` when the configuration cannot be read: that pass prunes
    /// nothing by the cap, and the next pass reads it again.
    fn preview_max_bytes(&mut self) -> Option<u64> {
        upkeep::cap_for_pass(self.control.read(
            Credential::Owner,
            "unix",
            crate::analysis_config::preview_max_bytes,
        ))
    }

    fn timed_stills_max_bytes(&mut self) -> Option<u64> {
        upkeep::cap_for_pass(self.control.read(
            Credential::Owner,
            "unix",
            crate::analysis_config::timed_stills_max_bytes,
        ))
    }

    fn timed_stills_max_age_us(&mut self) -> Option<BTreeMap<String, Option<i64>>> {
        let settings = self.settings.clone();
        match self.control.read(Credential::Owner, "unix", |a| {
            crate::analysis_config::timed_stills_max_age_us(a, &settings)
        }) {
            Ok(policies) => policies,
            Err(error) => {
                eprintln!(
                    "analysis retention: the recording policy could not be read ({error}); this pass removes no timed stills by age"
                );
                None
            }
        }
    }

    /// Queues the next turn of the retention pass in progress, unless one is queued already: one turn at a time, so
    /// the writes queued behind a turn are applied before the next. A turn whose floors went
    /// stale meanwhile ends the pass, and retention runs again with the next complete read.
    fn retention_turn(&mut self) {
        let running = self
            .retention_running
            .load(std::sync::atomic::Ordering::Acquire);
        if !running
            || self.turn_retry_at.is_some()
            || self
                .turn_queued
                .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            return;
        }
        let (feed, again, age, retention, queued, outcome) = (
            self.feed.clone(),
            self.retention_again.clone(),
            self.age.clone(),
            self.retention.clone(),
            self.turn_queued.clone(),
            self.turn_outcome.clone(),
        );
        let running = self.retention_running.clone();
        let waits = self.image_waits.clone();
        // Without the outputs' writer nothing seals the image packs: the turn that begins a pass does.
        // Decided with the route `on_store` takes, so a turn through the writer leaves sealing to it.
        let seal = self.live.is_none();
        // A turn that never runs leaves its pass in place and is queued again after a wait.
        let unrun = Unrun::new({
            let (queued, outcome) = (queued.clone(), outcome.clone());
            move || {
                outcome.store(TURN_UNRUN, std::sync::atomic::Ordering::Release);
                queued.store(false, std::sync::atomic::Ordering::Release);
            }
        });
        self.on_store(Box::new(move |store| {
            unrun.ran();
            outcome.store(TURN_RAN, std::sync::atomic::Ordering::Release);
            let mut slot = retention.lock().unwrap_or_else(|e| e.into_inner());
            let finished = match slot.as_mut() {
                None => false,
                Some(run) => match upkeep::turn(store, run, &feed, &age, &waits, seal) {
                    upkeep::TurnEnd::More => false,
                    upkeep::TurnEnd::Over => true,
                    // The floors were read before a storage change that came while the pass waited or ran: they no
                    // longer stand.
                    upkeep::TurnEnd::Stale => {
                        eprintln!(
                            "analysis retention: the storage changed while the pass waited; it waits for a fresh footage read"
                        );
                        again.store(true, std::sync::atomic::Ordering::Release);
                        true
                    }
                },
            };
            if finished {
                *slot = None;
                running.store(false, std::sync::atomic::Ordering::Release);
            }
            queued.store(false, std::sync::atomic::Ordering::Release);
        }));
    }

    /// Runs `task` with the store on the stills' hand, with its connection: while analysis runs, from the outputs'
    /// writer, after the writes queued before it, the writer waiting for it at most [`hand::IMAGE_WAIT`]; otherwise
    /// from here, waiting as long. A task that never runs (the store cannot be opened, the writer drops it, or the hand
    /// refuses it while a call on a drive that does not answer runs) is dropped unrun, which a task reports through its
    /// [`Unrun`]; one that runs late carries on alone.
    fn on_store(&self, task: sw_analysis::outputs::StoreTask) {
        let hand = self.images_hand.clone();
        match self.live.as_ref() {
            Some(live) => live
                .outputs
                .run_on_writer(Box::new(move |_| hand.task(false, task))),
            // Opened again for each task while analysis is off, as before the hand.
            None => hand.task(true, task),
        }
    }

    /// Logs why analysis cannot run, once per reason.
    fn block(&mut self, reason: String) {
        if self.blocked.as_ref() != Some(&reason) {
            eprintln!("analysis: {reason}");
            self.blocked = Some(reason);
        }
    }

    /// One pass. A model change that fails does not hold back the camera changes and cue updates of the same pass;
    /// its error is returned after them, so the pass is tried again.
    /// `changed` says the configuration changed since the last pass.
    fn reconcile(&mut self, lanes: &BTreeMap<Id, CameraLanes>, changed: bool) -> Result<()> {
        let wanted = self.wanted(lanes)?;
        self.own_detection = wanted.own_detection();
        self.tell_available();
        let needed = wanted.needs_detector();
        // The effective model missing and in the catalogue: pulled meanwhile, its cameras `starting`.
        self.pull.want(
            wanted.chosen.as_deref().filter(|_| needed),
            !wanted.packages.is_empty(),
            wanted.better.as_deref().filter(|_| needed),
            wanted.asks_detector().cloned().collect(),
            changed,
        );
        if self.models.is_empty() && !self.own_detection {
            // Analysis is not available (no `analysis.v1`): nothing runs, as before analysis existed.
            if self.live.is_some() {
                eprintln!("analysis stops: no detector model is installed");
                self.stop();
            }
            self.block("no detector model is installed; analysis does not run".to_owned());
            if cfg!(target_os = "linux") {
                *self.place.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(nothing_detected("no detector model is installed"));
            }
            return Ok(());
        }
        let picked = if needed {
            self.pick(&wanted)
        } else {
            self.trial.want(None);
            None
        };
        let ready = picked.and_then(|(model, compute)| {
            let key = ModelKey::of(&model, compute);
            match self.detector(&model, compute) {
                Some(detector) => Some((key, detector)),
                None => {
                    self.block(format!(
                        "model {} cannot run on this platform; analysis watches motion only",
                        key.key
                    ));
                    None
                }
            }
        });
        // A model is installed but none can run: analysis runs with a detector that never loads, so every camera is
        // `failed` and its motion is still published, as motion incidents no detector looked at.
        let motion_only = ready.is_none() && needed;
        let (key, detector) = ready.unwrap_or_else(|| {
            if !needed {
                // What ran stays the run's model: the runtime lets it go by itself, and no camera's tracks end for it.
                let key = self.live.as_ref().map(|l| l.model.clone());
                let reason = "every camera detects by itself".to_owned();
                return (
                    key.unwrap_or_else(|| run_without(sw_api::BY_CAMERA, wanted.compute)),
                    unavailable(reason),
                );
            }
            let reason = match (wanted.packages.first(), &wanted.chosen) {
                (Some((model, _)), _) => {
                    format!("model {} cannot run on this platform", model.key())
                }
                (None, Some(chosen)) => format!("the chosen model {chosen} is not installed"),
                (None, None) => "no detector model is installed".to_owned(),
            };
            if wanted.packages.is_empty() {
                self.block(format!("{reason}; analysis watches motion only"));
            }
            (
                run_without(MOTION_ONLY, wanted.compute),
                unavailable(reason),
            )
        });
        if !needed {
            *self.place.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        let detector = if cfg!(target_os = "linux") {
            watched(detector, &self.place)
        } else {
            detector
        };
        let mut failed = None;
        match self.live.as_ref().map(|l| l.model.clone()) {
            None => {
                if !wanted.cameras.values().any(|c| c.enabled) {
                    return Ok(());
                }
                self.start(key, detector, &wanted)?;
            }
            Some(old) => {
                if old != key {
                    failed = self.change_model(key, detector).err();
                }
                let refused = self.apply_cameras(&wanted);
                if refused > 0 && failed.is_none() {
                    failed = Some(anyhow!(
                        "{refused} camera analysis changes were refused; they are tried again"
                    ));
                }
            }
        }
        // What the runtime refused is not in force yet: written once it is.
        if failed.is_none() {
            self.write_settings(&wanted);
        }
        self.update_cues(&wanted);
        // The stream each camera really runs on, which a refused change leaves as it was.
        let runs_on = |id: &str| self.live.as_ref()?.cameras.get(id).map(|a| a.analysed);
        self.view.set_cameras(
            wanted
                .cameras
                .iter()
                .map(|(id, c)| (id.clone(), (runs_on(id).unwrap_or(c.analysed), c.same_view)))
                .collect(),
        );
        match failed {
            Some(error) => Err(error),
            None => {
                // While motion only, the reason stays logged once.
                if !motion_only {
                    self.blocked = None;
                }
                self.follow(&wanted)
            }
        }
    }

    /// Writes the settings of every camera whose settings changed, and of all of them once the analysis starts, with the
    /// time they are in force from. Queued behind the writer's other work; nothing waits for it.
    fn write_settings(&mut self, wanted: &Wanted) {
        let Some(live) = self.live.as_mut() else {
            return;
        };
        let now = wanted
            .cameras
            .iter()
            .map(|(id, w)| {
                let model = match w.feed {
                    Some(_) => sw_api::BY_CAMERA,
                    None => &live.model.key,
                };
                (id.clone(), w.settings.with_model(model))
            })
            .collect();
        let changed = live.written.changed(now);
        if changed.is_empty() {
            return;
        }
        let from_us = sw_ingest::wall_clock_us();
        let failed = live.written.failed();
        live.outputs.run_on_writer(Box::new(move |store| {
            if let Err(error) = written::write(store, changed, from_us) {
                eprintln!("analysis: the cameras' settings could not be written: {error}");
                failed.store(true, std::sync::atomic::Ordering::Release);
            }
        }));
    }

    /// The package the cameras run now: the first of `wanted.packages`, once it is known to run.
    ///
    /// While another package of the model runs, the first is loaded beside it ([`trial::Trial`]) and the cameras move only
    /// when that worked; if it didn't, the next one counts as the first. At a start it is loaded beside the package of the
    /// last run, or the one the settings name, for the same reason. A change to another model waits for nothing.
    ///
    /// None when no package of the model can run where it is to.
    fn pick(&mut self, wanted: &Wanted) -> Option<(Installed, &'static str)> {
        let keys: Vec<ModelKey> = wanted
            .packages
            .iter()
            .map(|(m, compute)| ModelKey::of(m, compute))
            .collect();
        let live = self.live.as_ref().map(|l| &l.model);
        let find = |key: &ModelKey| keys.iter().position(|k| k.same_package(key));
        let running = live.and_then(find);
        let first = keys.iter().position(|k| !self.trial.failed(k));
        // Where the cameras stay meanwhile.
        let stand = match live {
            Some(model) if model.key != MOTION_ONLY => running,
            _ => self.last_run.as_ref().and_then(find).or_else(|| {
                let chosen = wanted.chosen.as_deref();
                keys.iter().position(|k| Some(k.key.as_str()) == chosen)
            }),
        }
        .filter(|at| !self.trial.failed(&keys[*at]));
        // What runs is a package of this model that no longer suits where it is to run: the cameras stay on it meanwhile
        // too.
        let leaving = live.filter(|_| running.is_none()).and_then(|live| {
            let model = &wanted.packages.first()?.0.model.model;
            let same = |m: &&Installed| ModelKey::of(m, &live.compute) == *live;
            let found = self.models.iter().find(same)?;
            (model.is_some() && found.model.model == *model).then(|| found.clone())
        });
        let mut wants = None;
        let mut at = first;
        if let Some(first) = first
            && (leaving.is_some() || stand.is_some_and(|at| at != first))
            && !self.trial.loaded(&keys[first])
        {
            let (model, compute) = &wanted.packages[first];
            wants = (self.detector(model, compute)).map(|load| (keys[first].clone(), load));
            if wants.is_some() {
                at = stand;
            }
        }
        let waits = wants.is_some();
        self.trial.want(wants);
        if first.is_none() {
            // None of them loads: it stays as it is, and is tried again as any that fails while running.
            at = running.or((!keys.is_empty()).then_some(0));
        }
        let failed = keys
            .iter()
            .take(at.or(first).unwrap_or(0))
            .find(|k| self.trial.failed(k));
        *self.failed_update.lock().unwrap_or_else(|e| e.into_inner()) =
            failed.map(|k| k.key.clone());
        // Running already, it stays on what it runs on until the one to run is known: a change of that is a load too.
        let stays_on = live.map(|live| {
            if live.compute == models::ANE {
                models::ANE
            } else {
                models::GPU
            }
        });
        if let (true, Some(leaving), Some(compute)) = (waits, leaving, stays_on) {
            return Some((leaving, compute));
        }
        let (model, compute) = wanted.packages.get(at?)?;
        let stays_on = stays_on.filter(|_| running == at && first != at);
        Some((model.clone(), stays_on.unwrap_or(compute)))
    }

    /// Brings the version the settings name to the one that runs, as if it had been picked there: by the plain package's
    /// name if that version of it is installed, so that Runs on alone says which one runs. Not while a package is still to
    /// be tried, nor while the one named is to be downloaded; one that is gone for good gives way to the one that runs.
    fn follow(&mut self, wanted: &Wanted) -> Result<()> {
        let (Some(live), Some(named)) = (&self.live, &wanted.named) else {
            return Ok(());
        };
        let here = |key: &str| wanted.packages.iter().any(|(m, _)| m.key() == key);
        let version = models::version_of(&live.model.key);
        let coming = wanted.better.is_some() && wanted.better == wanted.chosen;
        let settled = if here(named) {
            models::version_of(named) == version
        } else {
            coming
        };
        if self.trial.busy() || settled || !here(&live.model.key) {
            return Ok(());
        }
        let plain = wanted
            .packages
            .iter()
            .find(|(m, _)| m.model.version == version && !models::only_neural(m));
        let to = plain.map_or(live.model.key.clone(), |(m, _)| m.key());
        let from = named.clone();
        let changed = self
            .control
            .authorized(Credential::Owner, "unix", |a| a.follow_model(&from, &to))
            .context("recording the version of the model that runs")?;
        if changed {
            self.api.recorder().journal_grew();
        }
        Ok(())
    }

    /// Reads the wanted state in one control transaction, and refreshes the notice names. Each camera's step settings
    /// come from [`analysis_config`], as the replay's do.
    fn wanted(&mut self, lanes: &BTreeMap<Id, CameraLanes>) -> Result<Wanted> {
        let installation = self.control.installation().clone();
        let settings = &self.settings;
        let (configured, names, deleted, disabled, analysis) = self
            .control
            .read(Credential::Owner, "unix", |a| {
                let analysis = a.resource(ResourceKind::Analysis, &installation)?;
                let configured = match a.recording_plan(None, settings)? {
                    Some(plan) => analysis_config::cameras(a, &plan)?,
                    None => vec![],
                };
                let cameras: Vec<Item<sw_api::Camera>> =
                    analysis_config::all(|cursor| a.resources(ResourceKind::Camera, 200, cursor))?;
                // A Disabled camera is not analysed: the runtime removes it, which ends its
                // live tracks and open incidents, and its health has analysis null.
                let disabled: BTreeSet<String> = cameras
                    .iter()
                    .filter(|c| !c.value.enabled)
                    .map(|c| c.id.as_str().to_owned())
                    .collect();
                let names: BTreeMap<String, String> = cameras
                    .into_iter()
                    .map(|c| (c.id.as_str().to_owned(), c.value.name))
                    .collect();
                let deleted = a.deleted_cameras()?;
                let deleted: BTreeSet<String> = deleted
                    .into_iter()
                    .map(|id| id.as_str().to_owned())
                    .collect();
                Ok((configured, names, deleted, disabled, analysis.value))
            })
            .context("reading the analysis configuration")?;
        // Every camera resource, enabled or not, and every camera deleted for good: only those lose their data.
        self.membership = Some(upkeep::Membership {
            configured: names.keys().cloned().collect(),
            deleted,
        });
        let settings: AnalysisSettings =
            serde_json::from_value(analysis).context("reading the analysis settings")?;
        if let Some(search) = &self.search {
            search.set_enabled(settings.search.enabled);
        }
        // The list changed without this server's scan (`models install` asks a running server to scan; a list
        // restored from a backup may name packages this disk does not hold): scan again.
        let listed = |m: &sw_api::InstalledModel| {
            (m.name.clone(), m.version.clone(), m.package_sha256.clone())
        };
        if settings
            .models
            .iter()
            .map(listed)
            .ne(self.models.iter().map(|m| listed(&m.model)))
        {
            self.rescan();
        }
        let compute = match settings.detector.compute {
            sw_api::Compute::Ane if self.neural_engine => models::ANE,
            sw_api::Compute::Ane | sw_api::Compute::Gpu => models::GPU,
        };
        // The effective model: `detector.model`, or the catalogue's default for this platform when it is null.
        let chosen = settings
            .detector
            .model
            .clone()
            .or_else(|| self.pull.default_model());
        // Its packages removed from the disk by hand since the last scan: scan again, so that a missing one is pulled again.
        let neural_engine = self.neural_engine;
        let of = |models: &[Installed]| -> Vec<(Installed, &'static str)> {
            let asked = settings.detector.compute;
            models::packages(chosen.as_deref(), asked, neural_engine, models)
                .into_iter()
                .map(|(m, policy)| (m.clone(), policy))
                .collect()
        };
        let gone = |(m, _): &(Installed, _)| m.dir.as_ref().is_some_and(|dir| !dir.is_dir());
        let mut packages = of(&self.models);
        if packages.iter().any(gone) {
            self.rescan();
            packages = of(&self.models);
        }
        // Off the Neural Engine a name of a package for it means the model's plain one.
        let twin = chosen
            .as_deref()
            .filter(|_| compute == models::GPU)
            .and_then(|key| models::plain_twin(key, &self.models));
        let chosen = match twin {
            Some(twin) if packages.is_empty() => Some(self.pull.plain_of(twin)),
            Some(twin) => Some(twin),
            // Settings from a Mac may name a version that has no Linux package: the newest of that model then.
            None if cfg!(target_os = "linux") && packages.is_empty() => {
                chosen.map(|key| self.pull.plain_of(key))
            }
            None => chosen,
        };
        let better = self.better(chosen.as_deref(), compute, &packages);

        // Each camera's analysed stream's overlay rectangles, as the engine last read them.
        let osd = self.feed.overlays();
        let mut configured = configured;
        for camera in &mut configured {
            if camera.detects_itself() {
                camera.take_its_own();
            }
            let key = (
                camera.id.as_str().to_owned(),
                camera.kind == StreamKind::Main,
            );
            camera.osd = osd.get(&key).cloned().unwrap_or_default();
        }
        let mut zone_names = BTreeMap::new();
        for camera in &configured {
            for zone in &camera.zones {
                if let Ok(uuid) = Uuid::parse_str(zone.id.as_str()) {
                    zone_names.insert(
                        (camera.id.as_str().to_owned(), uuid),
                        zone.value.name.clone(),
                    );
                }
            }
        }
        self.names.set(names, zone_names);
        self.names.set_motion_notifies(
            configured
                .iter()
                .filter(|c| c.values.motion_notifies)
                .map(|c| c.id.as_str().to_owned())
                .collect(),
        );

        let mut cameras = BTreeMap::new();
        for camera in &configured {
            let id = camera.id.as_str();
            // Nor is one with no stream, until it has one again: its lanes are there but never carry a picture.
            if disabled.contains(id) || !camera.has.any() {
                continue;
            }
            let Some(lanes) = lanes.get(&camera.id) else {
                continue;
            };
            let lane = match camera.kind {
                StreamKind::Main => lanes.main.as_ref(),
                StreamKind::Sub => lanes.sub.as_ref(),
            };
            let Some(lane) = lane else { continue };
            let config = match analysis_config::camera_config(camera, &Overrides::default()) {
                Ok(config) => config,
                Err(reason) => {
                    eprintln!("camera {id}: not analysed: {reason:#}");
                    continue;
                }
            };
            cameras.insert(
                id.to_owned(),
                WantedCamera {
                    config,
                    display_aspect: camera
                        .aspect
                        .map(|a| analysis_config::aspect_value(Some(a))),
                    enabled: camera.values.enabled,
                    analysed: camera.kind,
                    same_view: camera.values.overlay_view != "separate",
                    lane: lane.recording.clone(),
                    feed: lanes.feed.clone().filter(|_| camera.detects_itself()),
                    incident_lanes: cues::incident_lanes(lanes),
                    lanes: [lanes.main.as_ref(), lanes.sub.as_ref()]
                        .into_iter()
                        .flatten()
                        .map(|l| l.recording.clone())
                        .collect(),
                    overlay_cells: cells(&sw_motion::build_mask(
                        &[],
                        &analysis_config::overlay_rects(camera),
                    )),
                    settings: written::Settings::of(camera),
                },
            );
        }
        // Each camera is asked for what it sees only while that is used.
        for (id, lanes) in lanes {
            if let Some(feed) = &lanes.feed {
                let camera = cameras.get(id.as_str());
                feed.want(camera.is_some_and(|c| c.enabled && c.feed.is_some()));
            }
        }
        Ok(Wanted {
            packages,
            chosen,
            named: settings.detector.model,
            better,
            compute,
            cameras,
        })
    }

    /// The package to download because it would run instead of the installed `packages` of the effective model `chosen`:
    /// `chosen` itself where only older versions of it are here (a new catalogue's default); else, with the Neural Engine
    /// to run on, the newest plain package's own for it, where there is none or only older versions.
    fn better(
        &self,
        chosen: Option<&str>,
        compute: &str,
        packages: &[(Installed, &'static str)],
    ) -> Option<String> {
        let newer = |key: &str, m: &Installed| {
            models::versions(models::version_of(key), &m.model.version).is_gt()
        };
        let chosen = chosen.filter(|key| {
            !packages.is_empty()
                && packages.iter().all(|(m, _)| newer(key, m))
                && self.pull.holds(key)
        });
        if let Some(chosen) = chosen {
            return Some(chosen.to_owned());
        }
        let neural = |policy: &str| policy == models::ANE;
        let plain = &packages.iter().find(|(_, policy)| !neural(policy))?.0;
        let key = (compute == models::ANE).then(|| self.pull.neural_of(plain))??;
        packages
            .iter()
            .filter(|(_, policy)| neural(policy))
            .all(|(m, _)| newer(&key, m))
            .then_some(key)
    }

    /// The detector factory for `model`: the test hook's fake, Core ML on macOS or ONNX Runtime on Linux; `None` where it
    /// cannot run.
    fn detector(&self, model: &Installed, compute: &str) -> Option<DetectorFactory> {
        if let Some(fake) = hook::detector(&self.data, model) {
            return Some(fake);
        }
        platform_detector(model.dir.clone()?, compute.to_owned())
    }

    fn spec(
        &self,
        id: &str,
        camera: &WantedCamera,
        saved_left_states: Vec<sw_analysis_store::LeftZoneStateRow>,
    ) -> CameraSpec {
        let data = self.data.clone();
        let aspect = camera.display_aspect;
        let camera_id = id.to_owned();
        let decoder: DecoderFactory =
            Box::new(move |_| match hook::decoder(&data, &camera_id, aspect) {
                Some(fake) => Ok(fake),
                None => crate::decoding::decoder(&camera_id, aspect),
            });
        let mut config = camera.config.clone();
        config.saved_left_states = saved_left_states;
        CameraSpec {
            id: id.to_owned(),
            config,
            enabled: camera.enabled,
            bus: camera.lane.lock().unwrap_or_else(|e| e.into_inner()).bus(),
            decoder,
            boxes: camera.feed.as_ref().map(|f| f.boxes()),
        }
    }

    fn applied(&mut self, id: &str, camera: &WantedCamera) -> Applied {
        self.adds = self.adds.wrapping_add(1);
        overlay_mask(id, camera.overlay_cells, 0);
        Applied {
            config: camera.config.clone(),
            enabled: camera.enabled,
            analysed: camera.analysed,
            display_aspect: camera.display_aspect,
            lane: address(&camera.lane),
            feed: camera.feed_address(),
            add: self.adds,
            overlay_cells: camera.overlay_cells,
        }
    }

    /// Starts the outputs and the runtime with every wanted camera whose analysis is on (in this order: the store
    /// recovered again, in case a stopped runtime left something open, then the live run, the outputs and the
    /// runtime). The runtime numbers its cameras by their place in the list it starts with, so the list is the
    /// enabled cameras in id order (the configuration's order): `cameras` is their count and `camera_index` each one's
    /// place among them, the numbering replay uses. A camera whose analysis is off is left out until it is
    /// turned on, when [`Self::apply_cameras`] adds it.
    fn start(&mut self, model: ModelKey, detector: DetectorFactory, wanted: &Wanted) -> Result<()> {
        let mut store = store::open_at(&self.data, &self.images.root)?;
        let post_roll = wanted
            .cameras
            .iter()
            .map(|(id, c)| (id.clone(), c.config.incidents.post_roll_us))
            .collect();
        store::recover(
            &mut store,
            &mut self.control,
            &self.api.recorder(),
            &post_roll,
            self.default_post_us,
        )?;
        let run = store
            .live_run(new_run(&model))
            .context("starting the analysis run")?;
        let reader = store.reader().ok();
        let outputs = Arc::new(
            Outputs::start(OutputsConfig {
                store: Box::new(hand::SplitStore::new(store, self.images_hand.clone())),
                run,
                mirror: Some(Box::new(store::WakingMirror {
                    control: self.control.reader()?,
                    recorder: self.api.recorder(),
                    hold: sw_serve::TEST_HOOKS.then(|| self.data.join("fixture-publish-hold")),
                })),
                encoder: Box::new(sw_vision::WebpEncoder::new()),
                notices: Some(self.delivery.notices()),
                names: self.names.clone(),
                clock: clock(),
            })
            .context("starting the analysis outputs")?,
        );
        let specs = wanted
            .cameras
            .iter()
            .filter(|(_, c)| c.enabled)
            .map(|(id, c)| {
                let saved = reader
                    .as_ref()
                    .and_then(|r| r.left_zone_states(id).ok())
                    .unwrap_or_default();
                self.spec(id, c, saved)
            })
            .collect();
        let started = runtime::start(
            &self.tokio,
            RuntimeConfig {
                workers: WORKERS,
                clock: clock(),
                detector,
                unreadable_reads: crate::decoding::unreadable_reads(),
            },
            specs,
            outputs.clone() as Arc<dyn Sink>,
        );
        let started = match started {
            Ok(runtime) => runtime,
            Err(error) => {
                outputs.shutdown();
                return Err(error).context("starting the analysis runtime");
            }
        };
        *self.runtime.write().unwrap_or_else(|e| e.into_inner()) = Some(started);
        let mut cameras = BTreeMap::new();
        for (id, c) in wanted.cameras.iter().filter(|(_, c)| c.enabled) {
            let applied = self.applied(id, c);
            cameras.insert(id.clone(), applied);
        }
        if model.key == MOTION_ONLY {
            eprintln!(
                "analysis runs on {} cameras watching motion only: no model can run",
                cameras.len()
            );
        } else if model.key == sw_api::BY_CAMERA {
            eprintln!(
                "analysis runs on {} cameras that detect by themselves",
                cameras.len()
            );
        } else {
            eprintln!(
                "analysis runs with model {} ({}) on {} cameras",
                model.key,
                model.compute,
                cameras.len()
            );
        }
        self.last_run = Some(model.clone());
        self.live = Some(Live {
            outputs,
            model,
            cameras,
            reader,
            capacity: None,
            written: written::Written::default(),
        });
        if !self.view_installed {
            self.api.set_live_tracks(self.view.clone());
            self.view_installed = true;
        }
        Ok(())
    }

    /// A model change, in the outputs' order: the new live run on the writer, then `set_run`, then `set_detector`.
    fn change_model(&mut self, model: ModelKey, detector: DetectorFactory) -> Result<()> {
        let Some(live) = self.live.as_mut() else {
            return Ok(());
        };
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let wanted = new_run(&model);
        live.outputs.run_on_writer(Box::new(move |store| {
            let _ = tx.send(store.live_run(wanted));
        }));
        // Waited in slices, so the server's shutdown is not held up by a writer that cannot start the run.
        let deadline = Instant::now() + RUN_WAIT;
        let run: RunRow = loop {
            match rx.recv_timeout(WAIT_SLICE) {
                Ok(run) => break run.context("starting the new analysis run")?,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(anyhow!("the analysis writer stopped"));
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if self.feed.stopping() {
                        return Err(anyhow!("the server is stopping"));
                    }
                    if Instant::now() >= deadline {
                        return Err(anyhow!(
                            "the analysis writer did not start the new run in time"
                        ));
                    }
                }
            }
        };
        live.outputs.set_run(run);
        if let Some(runtime) = self
            .runtime
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            runtime.set_detector(detector);
        }
        eprintln!(
            "analysis model changed from {} to {}",
            live.model.key, model.key
        );
        self.last_run = Some(model.clone());
        live.model = model;
        Ok(())
    }

    /// Brings the running cameras to the wanted ones, without restarting the runtime. Returns how many changes the
    /// runtime refused; they stay unapplied, so they are tried again.
    fn apply_cameras(&mut self, wanted: &Wanted) -> usize {
        let Some(mut live) = self.live.take() else {
            return 0;
        };
        let mut failed = 0usize;
        let handle = self.tokio.clone();
        let runtime = self.runtime.clone();
        let guard = runtime.read().unwrap_or_else(|e| e.into_inner());
        let Some(rt) = guard.as_ref() else {
            drop(guard);
            self.live = Some(live);
            return 0;
        };
        let gone: Vec<String> = live
            .cameras
            .iter()
            .filter(|(id, a)| {
                wanted.cameras.get(*id).is_none_or(|w| {
                    w.analysed != a.analysed
                        || address(&w.lane) != a.lane
                        || w.feed_address() != a.feed
                        || w.display_aspect != a.display_aspect
                })
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in gone {
            if self.feed.stopping() {
                break;
            }
            if let Err(error) = rt.remove_camera(&id) {
                eprintln!("camera {id}: stopping its analysis: {error}");
            }
            live.cameras.remove(&id);
        }
        for (id, w) in &wanted.cameras {
            let Some(applied) = live.cameras.get_mut(id) else {
                // A camera the runtime does not have joins once its analysis is on; turned off later, it pauses.
                if !w.enabled {
                    continue;
                }
                let saved = live
                    .reader
                    .as_ref()
                    .and_then(|r| r.left_zone_states(id).ok())
                    .unwrap_or_default();
                match rt.add_camera(&handle, self.spec(id, w, saved)) {
                    Ok(()) => {
                        let applied = self.applied(id, w);
                        live.cameras.insert(id.clone(), applied);
                    }
                    Err(error) => {
                        eprintln!("camera {id}: starting its analysis: {error}");
                        failed = failed.saturating_add(1);
                    }
                }
                continue;
            };
            let result = if !config::same_step(&applied.config, &w.config) {
                rt.update_settings(id, w.config.clone())
            } else {
                let (old, new) = (&applied.config, &w.config);
                let mut result = Ok(());
                if old.zones != new.zones
                    || old.left_zones != new.left_zones
                    || old.motion_mask != new.motion_mask
                    || old.detection_masks != new.detection_masks
                {
                    result = result.and(rt.set_zones_and_masks(
                        id,
                        new.zones.clone(),
                        new.left_zones.clone(),
                        new.motion_mask.clone(),
                        new.detection_masks.clone(),
                    ));
                }
                if old.incidents != new.incidents {
                    result = result.and(rt.set_incident_settings(id, new.incidents));
                }
                if old.preview != new.preview {
                    result = result.and(rt.set_preview(id, new.preview));
                }
                result
            };
            // A change the runtime refused is not recorded as applied, so the next pass tries it again.
            match result {
                Ok(()) => {
                    applied.config = w.config.clone();
                    overlay_mask(id, w.overlay_cells, applied.overlay_cells);
                    applied.overlay_cells = w.overlay_cells;
                }
                Err(error) => {
                    eprintln!("camera {id}: changing its analysis: {error}");
                    failed = failed.saturating_add(1);
                }
            }
            if applied.enabled != w.enabled {
                match rt.set_enabled(id, w.enabled) {
                    Ok(()) => applied.enabled = w.enabled,
                    Err(error) => {
                        eprintln!("camera {id}: turning its analysis on or off: {error}");
                        failed = failed.saturating_add(1);
                    }
                }
            }
        }
        drop(guard);
        self.live = Some(live);
        failed
    }

    /// One cue task per stream of an analysed camera that records in incident mode, main and sub alike, each
    /// following the camera's one cue watch with the same window edges. A task stays while its stream's lane and the
    /// camera's add are the same, so a change of one stream's lane leaves the other stream's task alone; a camera
    /// removed and added again gets new tasks once the old ones have ended the recordings they started
    /// ([`cues::retire`]). A task is made for one mode generation of its stream's recording and kept only while the
    /// recording is in it: after an in-place mode change, even one analysis saw only the last of,
    /// the old task is aborted (its cues already do nothing) and a new one takes over from the change.
    fn update_cues(&mut self, wanted: &Wanted) {
        let Some(live) = self.live.as_ref() else {
            return;
        };
        let guard = self.runtime.read().unwrap_or_else(|e| e.into_inner());
        let mut next = BTreeMap::new();
        let mut attached = BTreeMap::new();
        for (id, applied) in &live.cameras {
            let Some(camera) = wanted.cameras.get(id) else {
                continue;
            };
            let watch = guard.as_ref().and_then(|rt| rt.cues(id));
            if let Some(watch) = &watch {
                for lane in &camera.lanes {
                    lane.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .attach_cues(watch);
                }
                attached.insert(id.clone(), (watch.clone(), camera.lanes.clone()));
            }
            for (kind, lane) in &camera.incident_lanes {
                let stream = (id.clone(), kind.to_string());
                let key = (address(lane), applied.add);
                match self.cues.remove(&stream) {
                    Some(task)
                        if (task.lane, task.add) == key
                            && cues::current(&task.recording)
                            && !task.task.is_finished() =>
                    {
                        next.insert(stream, task);
                        continue;
                    }
                    // The lane was replaced: its old recording is gone, so the old task has nothing left to end. Or
                    // its mode changed since the task was made: its cues do nothing, and the new task takes over.
                    Some(task) if task.lane != key.0 || !cues::current(&task.recording) => {
                        task.task.abort()
                    }
                    // The same recording, under a new add: the old task ends (with its trailing `End`) before the new
                    // one starts, so that `End` cannot end the new task's incident.
                    Some(task) => cues::retire(task.task, task.recording, CUE_END_WAIT),
                    None => {}
                }
                // The state now, read before the task is spawned, is what it counts from, or the
                // change into incident mode the task takes over; none for a lane no longer in
                // incident mode.
                if let Some((cues, start, target)) = watch
                    .clone()
                    .and_then(|cues| cues::subscribe_to(cues, lane))
                {
                    let task = self.tokio.spawn(cues::follow(
                        cues,
                        start,
                        target.clone(),
                        format!("{id} ({kind} stream)"),
                    ));
                    next.insert(
                        stream,
                        CueTask {
                            recording: target,
                            lane: key.0,
                            add: key.1,
                            task,
                        },
                    );
                }
            }
        }
        // A stream of a camera still analysed that left incident mode keeps its lane (the recording applies the
        // mode change itself, going on as continuous footage or stopping at the next key for off) or had it
        // replaced, so its task is stopped with no `End`; a camera no longer analysed is retired, ending what it
        // recorded even if its watch is still open (a camera thread stuck in a decode holds the sender).
        for ((id, _), task) in std::mem::replace(&mut self.cues, next) {
            let replaced = live.cameras.contains_key(&id);
            cues::stop(task.task, task.recording, replaced, CUE_END_WAIT);
        }
        // A watch whose camera is no longer analysed, or was replaced, is let go by the lanes that had it;
        // a lane that has the camera's new watch already lets go of nothing.
        for (id, (watch, lanes)) in std::mem::replace(&mut self.attached, attached) {
            let kept = self
                .attached
                .get(&id)
                .filter(|(now, _)| now.same_channel(&watch));
            let gone: Vec<_> = lanes
                .into_iter()
                .filter(|lane| {
                    !kept.is_some_and(|(_, now)| now.iter().any(|l| Arc::ptr_eq(l, lane)))
                })
                .collect();
            cues::detach(Some(&watch), &gone);
        }
    }

    /// Stops the runtime and then the outputs (each within 1 s), leaving the server ready to start them again.
    fn stop(&mut self) {
        let Some(live) = self.live.take() else {
            return;
        };
        let runtime = self
            .runtime
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(runtime) = runtime {
            let report = runtime.shutdown();
            if report.threads_left > 0 || report.cameras_not_ended > 0 {
                eprintln!(
                    "analysis stopped in {} ms with {} threads left running and {} cameras not ended",
                    report.elapsed.as_millis(),
                    report.threads_left,
                    report.cameras_not_ended
                );
            }
        }
        let report = live.outputs.shutdown();
        if report.unwritten > 0 || report.threads_left > 0 {
            eprintln!(
                "analysis outputs stopped in {} ms with {} writes lost and {} threads left running",
                report.elapsed.as_millis(),
                report.unwritten,
                report.threads_left
            );
        }
        // The runtime's shutdown closed the cue watches after its last `Cue::End`: each task ends the recording it
        // started, before the runtime can start again on the same recordings.
        for (_, task) in std::mem::take(&mut self.cues) {
            cues::retire(task.task, task.recording, CUE_END_WAIT);
        }
        // The lanes let go of the cue watches, which a camera thread stuck at the shutdown may keep open with an old
        // window still active.
        for (_, (watch, lanes)) in std::mem::take(&mut self.attached) {
            cues::detach(Some(&watch), &lanes);
        }
        self.view.set_cameras(BTreeMap::new());
    }
}

/// The cells set in a motion mask.
fn cells(mask: &sw_geom::CellMask) -> usize {
    (0..mask.rows())
        .map(|row| (0..mask.cols()).filter(|&col| mask.get(col, row)).count())
        .sum()
}

/// Logs a change of the motion cells a camera's burned-in overlays take out of its mask (`cells`, from `before`).
fn overlay_mask(id: &str, cells: usize, before: usize) {
    if cells != before {
        eprintln!("camera {id}: the motion mask leaves out {cells} cells of burned-in overlays");
    }
}

/// The live run's model while no model can run (motion only): `none`, with no package.
const MOTION_ONLY: &str = "none";

/// A live run without a package: `key` says why.
fn run_without(key: &str, compute: &str) -> ModelKey {
    ModelKey {
        key: key.to_owned(),
        sha256: String::new(),
        compute: compute.to_owned(),
    }
}

/// A detector factory that never loads, for motion only: the runtime fails the detector, retries it every minute,
/// and watches every camera's motion meanwhile.
fn unavailable(reason: String) -> DetectorFactory {
    Arc::new(move || Err(VisionError::NotLoaded(reason.clone())))
}

fn new_run(model: &ModelKey) -> NewRun {
    NewRun {
        kind: RunKind::Live,
        model: model.key.clone(),
        model_sha256: model.sha256.clone(),
        compute: model.compute.clone(),
        label: None,
        started_us: sw_ingest::wall_clock_us(),
    }
}

/// What health says while there is no detector, for the reason `why`.
fn nothing_detected(why: &str) -> sw_api::DetectorPlace {
    sw_api::DetectorPlace {
        on: "none".to_owned(),
        name: None,
        reason: Some(format!("Nothing is being detected: {why}.")),
    }
}

/// `detector`, leaving in `place` what it runs on, or why it doesn't run, each time it is loaded.
fn watched(detector: DetectorFactory, place: &SharedPlace) -> DetectorFactory {
    let place = place.clone();
    Arc::new(move || {
        let loaded = detector();
        let found = match &loaded {
            Ok(loaded) => loaded.detector.place().map(|p| sw_api::DetectorPlace {
                on: if p.card { "card" } else { "processor" }.to_owned(),
                name: Some(p.name.clone()),
                reason: (p.reason.as_ref()).map(|why| {
                    // A smaller model is worth it only where each look costs this much.
                    let small = if loaded.detector.model().input > 512 {
                        "; RF-DETR Small would look more often"
                    } else {
                        ""
                    };
                    format!("The processor does the detecting, which is slow: {why}{small}.")
                }),
            }),
            Err(error) => {
                let why = match error {
                    VisionError::NotLoaded(why) => why.clone(),
                    other => other.to_string(),
                };
                Some(nothing_detected(&why))
            }
        };
        *place.lock().unwrap_or_else(|e| e.into_inner()) = found;
        loaded
    })
}

#[cfg(target_os = "linux")]
pub(crate) fn platform_detector(dir: PathBuf, compute: String) -> Option<DetectorFactory> {
    Some(Arc::new(move || {
        // The program itself, with the hidden argument `main` answers. By this name it is the one that runs, even after an
        // update has replaced its file.
        let trial = |package: &Path, precision: sw_vision::linux::Precision| {
            let mut command = std::process::Command::new("/proc/self/exe");
            command.arg("--detector-trial").arg(package);
            command.arg(precision.name());
            command
        };
        let detector = sw_vision::OnnxDetector::load(&dir, &compute, &trial)?;
        let classes = detector.class_map().clone();
        Ok(runtime::LoadedDetector {
            detector: Box::new(detector),
            classes,
        })
    }))
}

#[cfg(target_os = "macos")]
fn platform_detector(dir: PathBuf, compute: String) -> Option<DetectorFactory> {
    Some(Arc::new(move || {
        let detector = sw_vision::CoreMlDetector::load(&dir, &compute)?;
        let classes = detector.class_map().clone();
        Ok(runtime::LoadedDetector {
            detector: Box::new(detector),
            classes,
        })
    }))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn platform_detector(_dir: PathBuf, _compute: String) -> Option<DetectorFactory> {
    None
}

#[cfg(test)]
mod place_tests {
    use super::*;

    /// No model is fetched, loaded or timed while every analysed camera detects by itself.
    #[test]
    fn the_detector_is_needed_by_a_camera_that_doesnt_detect_itself() {
        let needed = |cameras: &[(bool, bool)]| detector_needed(cameras.iter().copied());
        assert!(needed(&[]) && needed(&[(false, true)]));
        assert!(!needed(&[(true, true), (true, true), (false, false)]));
        assert!(needed(&[(true, true), (true, false)]));
    }

    use sw_vision::fake::FakeDetector;
    use sw_vision::{ClassMap, Detector, ModelInfo, Picture, Place, RawDetection};

    /// A detector that says it runs on the processor, for a reason.
    struct OnProcessor(FakeDetector, Place);

    impl Detector for OnProcessor {
        fn model(&self) -> &ModelInfo {
            self.0.model()
        }
        fn place(&self) -> Option<&Place> {
            Some(&self.1)
        }
        fn detect(&mut self, picture: &Picture) -> Result<Vec<RawDetection>, VisionError> {
            self.0.detect(picture)
        }
    }

    /// What health says on Linux: why nothing is detected, then what the detector runs on once it loads.
    #[test]
    fn a_load_leaves_what_it_found_for_health() {
        let place = SharedPlace::default();
        let missing = unavailable("ONNX Runtime is missing".into());
        assert!(watched(missing, &place)().is_err());
        let none = place.lock().unwrap().clone().unwrap();
        assert_eq!((none.on.as_str(), none.name), ("none", None));
        assert_eq!(
            none.reason.as_deref(),
            Some("Nothing is being detected: ONNX Runtime is missing.")
        );
        let loads: DetectorFactory = Arc::new(|| {
            let runs_on = Place {
                card: false,
                name: "A processor".into(),
                reason: Some("there is no graphics card".into()),
            };
            Ok(runtime::LoadedDetector {
                detector: Box::new(OnProcessor(
                    FakeDetector::new(Box::new(|_| Ok(vec![]))),
                    runs_on,
                )),
                classes: ClassMap::from_toml("[labels]\n1 = 1\n")?,
            })
        });
        assert!(watched(loads, &place)().is_ok());
        let found = place.lock().unwrap().clone().unwrap();
        assert_eq!(
            (found.on.as_str(), found.name.as_deref()),
            ("processor", Some("A processor"))
        );
        assert!(found.reason.unwrap().contains("there is no graphics card"));
    }
}

#[cfg(test)]
mod sweep_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// A newer sweep refused while an older one runs, then the older one finishing. The newer
    /// sweep's failure stands, and the older one's success is not taken for the newer membership's.
    #[test]
    fn an_older_sweep_ending_later_does_not_replace_the_newer_ones_outcome() {
        let outcome = AtomicU64::new(0);
        outcome.fetch_max(purge_tagged(2, PURGE_FAILED), Ordering::AcqRel);
        outcome.fetch_max(purge_tagged(1, PURGE_DONE), Ordering::AcqRel);
        let tagged = outcome.swap(0, Ordering::AcqRel);
        assert_eq!((tagged >> 2, tagged & 3), (2, PURGE_FAILED));
        // Read after the newer one was taken, the older one's outcome names a sweep that is not the newest.
        outcome.fetch_max(purge_tagged(1, PURGE_DONE), Ordering::AcqRel);
        assert_ne!(outcome.swap(0, Ordering::AcqRel) >> 2, 2);
    }

    /// When a footage location is away (`handover.floors == None`) and analysis is off,
    /// upkeep must still seal expired timed packs and enforce `timed_stills_max_bytes` (oldest
    /// first) on the verified images location, while pausing footage-dependent deletion.
    #[tokio::test]
    async fn timed_still_sealing_and_cap_run_while_footage_location_is_away() {
        const SEC: i64 = 1_000_000;
        const HOUR: i64 = 3_600 * SEC;

        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().canonicalize().unwrap().join("data");
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&data)
                .unwrap();
        }
        let api = Arc::new(
            sw_serve::Server::bind(
                &data,
                &data.join("control.sock"),
                std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
                None,
            )
            .await
            .unwrap(),
        );
        // Set timed_stills_max_bytes to 20 GB in control config.
        let mut ctl = Control::open(&data).unwrap();
        let inst = ctl.installation().clone();
        ctl.authorized(Credential::Owner, "unix", |a| {
            let mut item = a.resource(ResourceKind::Analysis, &inst)?;
            item.value.as_object_mut().unwrap().remove("models");
            item.value["timed_stills_max_bytes"] = serde_json::json!(20_000_000_000u64);
            a.put_analysis(
                ResourceKind::Analysis,
                &inst,
                sw_control::Condition::Match(item.version.into()),
                item.value,
                sw_control::AnalysisFields {
                    timed_stills: true,
                    ..Default::default()
                },
            )
            .map(|_| ())
        })
        .unwrap();
        drop(ctl);
        let settings = sw_control::recorder::Database::open(&data)
            .unwrap()
            .load()
            .unwrap()
            .server;

        let delivery =
            crate::notify::Delivery::start(&data, api.origin(), jiff::tz::TimeZone::UTC, None)
                .unwrap();
        let mut analysis =
            Analysis::prepare(&data, &settings, api, "UTC".into(), delivery).unwrap();
        // Complete the initial startup pack checks before seeding our synthetic 10 GB pack sizes.
        analysis.upkeep();
        let deadline = Instant::now() + Duration::from_secs(3);
        while analysis
            .timed_repair_owed
            .load(std::sync::atomic::Ordering::Acquire)
            || analysis
                .timed_upkeep_queued
                .load(std::sync::atomic::Ordering::Acquire)
        {
            assert!(
                Instant::now() < deadline,
                "timed startup checks did not finish"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            !analysis
                .repair_owed
                .load(std::sync::atomic::Ordering::Acquire)
        );

        // Seed 4 expired hourly timed packs (10 GB each => 40 GB > 20 GB cap) on the timed hand,
        // plus an old closed incident and sealed preview pack in analysis.sqlite to ensure
        // footage-dependent deletion stays paused.
        let (db, root) = analysis_config::store_paths(&data);
        let timed_db = analysis_config::timed_store_path(&data);
        let images = sw_analysis_store::ImageRoot::data(&root);
        let mut store = sw_analysis_store::AnalysisStore::open_images(&db, &images).unwrap();
        let run_id = store
            .live_run(NewRun {
                kind: RunKind::Live,
                model: "m".into(),
                model_sha256: "h".into(),
                compute: "cpu".into(),
                label: None,
                started_us: 0,
            })
            .unwrap()
            .id;
        store
            .apply(vec![sw_analysis_store::WriteOp::Incident(
                sw_analysis_store::IncidentRow {
                    uuid: uuid::Uuid::new_v4(),
                    run: run_id,
                    camera: "cam1".into(),
                    kind: "object".into(),
                    start_us: 10 * SEC,
                    end_us: Some(20 * SEC),
                    activity_start_us: 10 * SEC,
                    activity_end_us: 20 * SEC,
                    snapshot: None,
                    motion_peak: None,
                    motion_grid: None,
                    detector_ran: None,
                    camera_kind: None,
                    topic: None,
                    end_reason: Some("idle".into()),
                    tracks: vec![],
                    classes: vec![],
                    zones: vec![],
                    region: None,
                    with_person: None,
                },
            )])
            .unwrap();
        store
            .append_preview(
                "cam1",
                10 * SEC,
                sw_analysis_store::Image {
                    width: 64,
                    height: 36,
                    bytes: vec![1; 64],
                },
                "image/webp",
            )
            .unwrap();
        store.seal_due(2 * HOUR).unwrap();
        drop(store);

        analysis
            .images_hand
            .timed_task(move |timed| {
                for hour in 0..4 {
                    timed
                        .append_timed_still(
                            "cam1",
                            hour * HOUR + 10 * SEC,
                            sw_analysis_store::Image {
                                width: 64,
                                height: 36,
                                bytes: vec![7; 256],
                            },
                            "image/webp",
                        )
                        .unwrap();
                }
            })
            .unwrap();
        let timed_conn = rusqlite::Connection::open(&timed_db).unwrap();
        timed_conn
            .execute("UPDATE timed_packs SET bytes = 10000000000", [])
            .unwrap();
        let (pre_count, pre_sealed): (i64, i64) = timed_conn
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(sealed), 0) FROM timed_packs",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((pre_count, pre_sealed), (4, 0));

        // Footage location is away (`floors: None`), analysis is off (`live: None`).
        analysis.feed.set_floors(floors::Handover {
            epoch: 1,
            floors: None,
            current_read: None,
            footage_cap: None,
            checks: vec![],
        });
        *analysis.timed_upkeep_at.lock().unwrap() = None;

        // Drive upkeep ticks until any queued turns complete.
        for _ in 0..10 {
            analysis.upkeep();
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let (count, sealed): (i64, i64) = timed_conn
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(sealed), 0) FROM timed_packs",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            (count, sealed),
            (2, 2),
            "expected expired timed packs sealed and pruned to 2 under cap while footage is away, got count={count} sealed={sealed}"
        );
        let kept: Vec<i64> = timed_conn
            .prepare("SELECT first_us FROM timed_packs ORDER BY first_us")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(kept, [2 * HOUR + 10 * SEC, 3 * HOUR + 10 * SEC]);

        // Footage-dependent deletion must stay paused while footage is away.
        let conn = rusqlite::Connection::open(&db).unwrap();
        let incidents: i64 = conn
            .query_row("SELECT COUNT(*) FROM incidents", [], |r| r.get(0))
            .unwrap();
        let previews: i64 = conn
            .query_row("SELECT COUNT(*) FROM previews", [], |r| r.get(0))
            .unwrap();
        assert_eq!(incidents, 1, "incident must stay while footage is away");
        assert_eq!(previews, 1, "preview must stay while footage is away");
    }

    /// Timed upkeep has one independent timer that advances
    /// only when timed upkeep itself runs. When a full analysis retention pass starts and goes
    /// stale, timed upkeep is never deferred and still seals and prunes on schedule.
    #[tokio::test]
    async fn timed_upkeep_timer_is_not_deferred_when_full_analysis_pass_goes_stale() {
        const SEC: i64 = 1_000_000;
        const HOUR: i64 = 3_600 * SEC;

        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().canonicalize().unwrap().join("data");
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&data)
                .unwrap();
        }
        let api = Arc::new(
            sw_serve::Server::bind(
                &data,
                &data.join("control.sock"),
                std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
                None,
            )
            .await
            .unwrap(),
        );
        let mut ctl = Control::open(&data).unwrap();
        let inst = ctl.installation().clone();
        ctl.authorized(Credential::Owner, "unix", |a| {
            let mut item = a.resource(ResourceKind::Analysis, &inst)?;
            item.value.as_object_mut().unwrap().remove("models");
            item.value["timed_stills_max_bytes"] = serde_json::json!(20_000_000_000u64);
            a.put_analysis(
                ResourceKind::Analysis,
                &inst,
                sw_control::Condition::Match(item.version.into()),
                item.value,
                sw_control::AnalysisFields {
                    timed_stills: true,
                    ..Default::default()
                },
            )
            .map(|_| ())
        })
        .unwrap();
        drop(ctl);
        let settings = sw_control::recorder::Database::open(&data)
            .unwrap()
            .load()
            .unwrap()
            .server;
        let delivery =
            crate::notify::Delivery::start(&data, api.origin(), jiff::tz::TimeZone::UTC, None)
                .unwrap();
        let mut analysis =
            Analysis::prepare(&data, &settings, api, "UTC".into(), delivery).unwrap();

        analysis.upkeep();
        let deadline = Instant::now() + Duration::from_secs(3);
        while analysis
            .timed_repair_owed
            .load(std::sync::atomic::Ordering::Acquire)
            || analysis
                .timed_upkeep_queued
                .load(std::sync::atomic::Ordering::Acquire)
        {
            assert!(
                Instant::now() < deadline,
                "timed startup checks did not finish"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // Seed 4 expired 10 GB timed packs.
        analysis
            .images_hand
            .timed_task(move |timed| {
                for hour in 0..4 {
                    timed
                        .append_timed_still(
                            "cam1",
                            hour * HOUR + 10 * SEC,
                            sw_analysis_store::Image {
                                width: 64,
                                height: 36,
                                bytes: vec![7; 256],
                            },
                            "image/webp",
                        )
                        .unwrap();
                }
            })
            .unwrap();
        let timed_db = analysis_config::timed_store_path(&data);
        let timed_conn = rusqlite::Connection::open(&timed_db).unwrap();
        timed_conn
            .execute("UPDATE timed_packs SET bytes = 10000000000", [])
            .unwrap();

        // Trigger a full analysis pass at epoch 1 that immediately goes stale (epoch moves to 2
        // with footage away) while timed upkeep is slightly later (due in 30 ms).
        let mut floors = Floors::new();
        floors.insert("cam1".to_owned(), Some(0));
        analysis.feed.set_floors(floors::Handover {
            epoch: 1,
            floors: Some(floors.clone()),
            current_read: Some(floors),
            footage_cap: None,
            checks: vec![],
        });
        analysis.retention_at = None;
        let timed_due = Instant::now() + Duration::from_millis(30);
        *analysis.timed_upkeep_at.lock().unwrap() = Some(timed_due);

        // Start full analysis retention pass (which must NOT push timed_upkeep_at out by 10 min).
        analysis.upkeep();
        assert_eq!(
            *analysis.timed_upkeep_at.lock().unwrap(),
            Some(timed_due),
            "starting full analysis retention must not defer timed upkeep's timer"
        );

        // Make epoch 1 stale before full retention can do anything, leaving footage away.
        analysis.feed.set_floors(floors::Handover {
            epoch: 2,
            floors: None,
            current_read: None,
            footage_cap: None,
            checks: vec![],
        });

        // Wait past timed_due and drive upkeep: timed upkeep must run on schedule and prune to 2.
        tokio::time::sleep(Duration::from_millis(50)).await;
        for _ in 0..10 {
            analysis.upkeep();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let (count, sealed): (i64, i64) = timed_conn
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(sealed), 0) FROM timed_packs",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            (count, sealed),
            (2, 2),
            "timed upkeep must run on its own timer even after full analysis retention goes stale"
        );
        // After timed upkeep actually ran, its timer advanced by retention_every().
        let next = *analysis.timed_upkeep_at.lock().unwrap();
        assert!(
            next.is_some_and(|t| t > Instant::now() + Duration::from_secs(60)),
            "timed upkeep timer should advance only after timed upkeep ran, got {next:?}"
        );
    }

    /// Timed age retention uses only the cameras whose
    /// footage read completed in the current sample (`handover.current_read`), while ordinary
    /// retention keeps using the accumulated `handover.floors`. A camera read in sample 1 and then
    /// skipped in sample 2 because the sample ran out of budget keeps every timed still; a camera
    /// whose current read completed with no footage still gets its bounded policy.
    #[tokio::test]
    async fn timed_age_retention_uses_only_the_current_footage_read_from_handover() {
        const DAY: i64 = 86_400_000_000;

        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().canonicalize().unwrap().join("data");
        let footage = dir.path().canonicalize().unwrap().join("footage");
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&data)
                .unwrap();
        }
        std::fs::create_dir(&footage).unwrap();
        let api = Arc::new(
            sw_serve::Server::bind(
                &data,
                &data.join("control.sock"),
                std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
                None,
            )
            .await
            .unwrap(),
        );

        let cam60 = Id::try_from("00000000-0000-4000-8000-000000000060".to_owned()).unwrap();
        let cam7 = Id::try_from("00000000-0000-4000-8000-000000000007".to_owned()).unwrap();
        let loc_id = Id::try_from("00000000-0000-4000-8000-000000000100".to_owned()).unwrap();

        let mut ctl = Control::open(&data).unwrap();
        ctl.authorized(Credential::Owner, "unix", |a| {
            a.put_resource(
                ResourceKind::Storage,
                &loc_id,
                sw_control::Condition::Create,
                serde_json::json!({
                    "name": "Footage",
                    "directory": footage.to_str().unwrap(),
                    "purpose": "footage",
                    "reserve_bytes": 0
                }),
            )?;
            a.put_resource(
                ResourceKind::Camera,
                &cam60,
                sw_control::Condition::Create,
                serde_json::json!({
                    "name": "Cam 60d",
                    "enabled": true,
                    "endpoints": {"main": "rtsp://127.0.0.1/60m", "sub": "rtsp://127.0.0.1/60s"},
                    "settings": {
                        "main": [
                            {"key": "location_id", "value": loc_id.as_str()},
                            {"key": "max_age_us", "value": (60 * DAY) as u64}
                        ],
                        "sub": []
                    }
                }),
            )?;
            a.put_resource(
                ResourceKind::Camera,
                &cam7,
                sw_control::Condition::Create,
                serde_json::json!({
                    "name": "Cam 7d",
                    "enabled": true,
                    "endpoints": {"main": "rtsp://127.0.0.1/7m", "sub": "rtsp://127.0.0.1/7s"},
                    "settings": {
                        "main": [
                            {"key": "location_id", "value": loc_id.as_str()},
                            {"key": "max_age_us", "value": (7 * DAY) as u64}
                        ],
                        "sub": []
                    }
                }),
            )?;
            Ok(())
        })
        .unwrap();
        drop(ctl);

        let settings = sw_control::recorder::Database::open(&data)
            .unwrap()
            .load()
            .unwrap()
            .server;
        let delivery =
            crate::notify::Delivery::start(&data, api.origin(), jiff::tz::TimeZone::UTC, None)
                .unwrap();
        let mut analysis =
            Analysis::prepare(&data, &settings, api, "UTC".into(), delivery).unwrap();

        analysis.upkeep();
        let deadline = Instant::now() + Duration::from_secs(3);
        while analysis
            .timed_repair_owed
            .load(std::sync::atomic::Ordering::Acquire)
            || analysis
                .timed_upkeep_queued
                .load(std::sync::atomic::Ordering::Acquire)
        {
            assert!(
                Instant::now() < deadline,
                "timed startup checks did not finish"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let now = sw_ingest::wall_clock_us();
        let cam60_old = now - 70 * DAY;
        let cam60_new = now - 5 * DAY;
        let cam7_old = now - 10 * DAY;
        let cam7_new = now - 2 * DAY;
        let (c60, c7) = (cam60.as_str().to_owned(), cam7.as_str().to_owned());
        analysis
            .images_hand
            .timed_task(move |timed| {
                for (cam, at) in [
                    (c60.as_str(), cam60_old),
                    (c60.as_str(), cam60_new),
                    (c7.as_str(), cam7_old),
                    (c7.as_str(), cam7_new),
                ] {
                    timed
                        .append_timed_still(
                            cam,
                            at,
                            sw_analysis_store::Image {
                                width: 64,
                                height: 36,
                                bytes: vec![9; 128],
                            },
                            "image/webp",
                        )
                        .unwrap();
                }
            })
            .unwrap();

        // Build a real FloorBook: sample 1 reads both cameras; sample 2 stays in the same storage
        // epoch, reads cam7 (confirmed no footage), and runs out of budget before reaching cam60.
        let complete = StorageState {
            locations: vec![LocationState {
                id: loc_id.as_str().to_owned(),
                root: footage.clone(),
                online: true,
                recovering: false,
                quota_bytes: None,
                checks: None,
            }],
            unreadable: vec![],
            changes: 1,
        };
        let mut book = FloorBook::default();
        assert!(book.storage(complete.clone()));
        assert!(book.record(cam60.as_str(), Some(now - 60 * DAY)).is_none());
        assert!(book.record(cam7.as_str(), None).is_none());

        // Sample 2: same storage epoch, only cam7 completes before budget expires.
        assert!(book.storage(complete));
        assert!(book.record(cam7.as_str(), None).is_none());
        let handover = book.handover();
        // Accumulated floors for ordinary retention still keep cam60 from sample 1.
        assert_eq!(
            handover.floors.as_ref().and_then(|f| f.get(cam60.as_str())),
            Some(&Some(now - 60 * DAY)),
            "ordinary retention must still keep cam60 in handover.floors"
        );

        analysis.feed.set_floors(handover);
        *analysis.timed_upkeep_at.lock().unwrap() = None;
        for _ in 0..10 {
            analysis.upkeep();
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let (_, root) = analysis_config::store_paths(&data);
        let timed_db = analysis_config::timed_store_path(&data);
        let reader = sw_analysis_store::TimedReader::open(&timed_db, &root).unwrap();
        let (c60_kept, _) = reader
            .timed_stills_range(cam60.as_str(), 0, i64::MAX, 10)
            .unwrap();
        let (c7_kept, _) = reader
            .timed_stills_range(cam7.as_str(), 0, i64::MAX, 10)
            .unwrap();
        let c60_times: Vec<i64> = c60_kept.into_iter().map(|s| s.at_us).collect();
        let c7_times: Vec<i64> = c7_kept.into_iter().map(|s| s.at_us).collect();

        assert_eq!(
            c60_times,
            vec![cam60_old, cam60_new],
            "cam60 was skipped in the current footage read and must keep every timed still"
        );
        assert_eq!(
            c7_times,
            vec![cam7_new],
            "cam7 completed its current read with no footage and must drop its 10d still under its 7d policy"
        );
    }
}
