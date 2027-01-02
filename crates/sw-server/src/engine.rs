//! Reconcile committed control changes against running supervisors, draining only affected lanes.
use crate::{
    config::{Database, Mode, Settings},
    record::{Recording, Trigger},
    secrets::SecretStore,
    telemetry::Process,
};
use anyhow::{Context, Result, ensure};
use rusqlite::OptionalExtension;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use sw_api::{DataImages, Health, Id, Item, Profiles, Recovery, RetainedFootage, Space, Status};
use sw_control::{
    Control, Credential, ResourceKind,
    recording::{IndexLocation, LocationPlan, ProfilePlan, RecordingPlan},
};
use sw_ingest::{CameraAuth, Endpoint, Monitor, SoundItem, SoundSwitch};
use sw_media::{StreamKey, StreamKind};
use sw_store::Archive;
use tokio::task::JoinHandle;

struct Lane {
    plan: ProfilePlan,
    monitor: Arc<Monitor>,
    /// What it is received with, while it is.
    received: Option<crate::camera_boxes::Stream>,
    sound: SoundSwitch,
    recording: Arc<Mutex<Recording>>,
    task: Option<JoinHandle<()>>,
    /// Hands the stream's sound to its recording, while that is wanted.
    keeping: Option<JoinHandle<()>>,
    writing: bool,
    /// Should be writing but its location could not be opened; started again once it opens.
    waiting: bool,
}
impl Lane {
    /// Starts or stops recording the stream's sound, as its plan says. Its connection doesn't notice.
    fn keep_sound(&mut self) {
        let wanted = self.plan.record_sound && self.writing && self.task.is_some();
        if wanted == self.keeping.is_some() {
            return;
        }
        if let Some(task) = self.keeping.take() {
            task.abort();
            // The task may be in the middle of handing a block over, so it is the recording that takes no more.
            let mut recording = self.recording.lock().unwrap_or_else(|e| e.into_inner());
            recording.keep_sound(false);
            return;
        }
        let mut now = self.recording.lock().unwrap_or_else(|e| e.into_inner());
        now.keep_sound(true);
        drop(now);
        let (mut heard, recording) = (self.sound.bus().subscribe(), self.recording.clone());
        self.keeping = Some(tokio::spawn(async move {
            while let Some(item) = heard.next().await {
                let SoundItem::Block(unit) = item else {
                    continue;
                };
                let mut recording = recording.lock().unwrap_or_else(|e| e.into_inner());
                recording.sound(unit);
            }
        }));
    }
}
struct Location {
    plan: LocationPlan,
    archive: Archive,
    rate: crate::telemetry::WriteRate,
    /// The connection the every-second footage read keeps for this location's index.
    index: Option<sw_store::IndexReader>,
}
/// The every-second footage read holds the engine loop at most about this long; cameras it did not reach are read
/// first in the next pass.
const FOOTAGE_BUDGET: Duration = Duration::from_millis(250);
/// How long one footage read waits for a busy index before that location is skipped for the pass.
const FOOTAGE_INDEX_WAIT: Duration = Duration::from_millis(25);
/// The oldest snapshot of a location's stream counters the cameras' retained figures are complete with:
/// two sample intervals, plus one of slack for the reader, which reads about every second and waits a second
/// after each read. Older, or none, and the figures say they are partial.
const STREAM_BYTES_MAX_AGE: Duration = Duration::from_secs(3);
/// What the index location's prober last found.
#[derive(Clone, Copy, Debug, Default)]
struct IndexLook {
    /// Its directory holds its volume's marker.
    mounted: bool,
    /// Free and total bytes of its filesystem, read through the directory checked.
    space: Option<(u64, u64)>,
    /// The identity of its filesystem, likewise.
    drive: Option<sw_store::drive::Identity>,
    /// Why the directory couldn't be opened, when the error was other than its not being there or not marked.
    failed: Option<sw_store::LookFailure>,
}

/// The index row's look and fault from one reading of its prober (`None`: the prober could not start, so the row
/// can't be read): `checking` before its first answer, `not_answering`, `not_mounted` without its volume's marker, and
/// `not_writable` or `io_error` when its directory couldn't be opened for another reason, as for a footage look.
fn index_reading(
    reading: Option<sw_store::drive::Look<IndexLook>>,
) -> (IndexLook, Option<&'static str>) {
    use crate::location_faults::{IO_ERROR, footage_look, probed};
    match reading {
        None => (IndexLook::default(), Some(IO_ERROR)),
        Some(sw_store::drive::Look::Pending) => (IndexLook::default(), probed(None, false)),
        Some(sw_store::drive::Look::NotAnswering) => (IndexLook::default(), probed(None, true)),
        Some(sw_store::drive::Look::Answered(look)) => {
            let fault = footage_look(look.mounted, true, false, look.failed);
            (look, fault)
        }
    }
}

/// The storage component: `ready` while every footage location is open and mounted, the images location isn't away
/// and the index location has no fault; otherwise `degraded` (api.md: a row with a fault is one the storage component
/// is degraded for).
fn storage_state(footage_open: bool, images_away: bool, index_fault: Option<&str>) -> &'static str {
    if footage_open && !images_away && index_fault.is_none() {
        "ready"
    } else {
        "degraded"
    }
}

/// Starts the index location's prober: every second, on a thread of its own, it opens the directory, checks its
/// volume's marker through that descriptor and reads the space and identity through the same one.
fn index_probe(location: &IndexLocation) -> std::io::Result<sw_store::drive::Probe<IndexLook>> {
    if sw_serve::thread_refused("index-probe") {
        return Err(std::io::Error::other("injected refusal"));
    }
    let dir = location.directory.clone();
    let volume = location
        .tag
        .as_deref()
        .and_then(|tag| sw_store::VolumeId::parse(tag).ok());
    sw_store::drive::Probe::spawn("index-probe", Duration::from_secs(1), move || {
        // Without its volume's tag the directory can't be marked: not there, as without the marker.
        let opened = match &volume {
            Some(volume) => volume.open_verified(&dir),
            None => Err(std::io::ErrorKind::NotFound.into()),
        };
        Some(index_look(opened))
    })
}

/// What one look finds from the index directory's opening (checked for its volume's marker): not mounted, and why when
/// the error was other than its not being there or not marked.
fn index_look(opened: std::io::Result<std::os::fd::OwnedFd>) -> IndexLook {
    let opened = match opened {
        Ok(opened) => opened,
        Err(e) => {
            return IndexLook {
                failed: sw_store::LookFailure::of_open(&e),
                ..IndexLook::default()
            };
        }
    };
    IndexLook {
        mounted: true,
        space: sw_store::drive::space(&opened).ok(),
        drive: sw_store::drive::identity(&opened),
        failed: None,
    }
}

/// The configured index location's row: its prober, `None` while it could not be started, and whether that has
/// been logged. The row is reported either way, not mounted while there is no prober.
struct IndexRow {
    location: IndexLocation,
    probe: Option<sw_store::drive::Probe<IndexLook>>,
    refused: bool,
}

impl IndexRow {
    /// Starts the prober unless it runs: at the apply that configures the location, and again at every sample while
    /// it could not be started. Its first failure is logged, and its start after one.
    fn start(&mut self) {
        if self.probe.is_some() {
            return;
        }
        match index_probe(&self.location) {
            Ok(probe) => {
                if self.refused {
                    eprintln!("the index location's prober has started");
                }
                self.probe = Some(probe);
            }
            Err(error) => {
                if !std::mem::replace(&mut self.refused, true) {
                    eprintln!(
                        "the index location's prober did not start (its row shows it not mounted; tried again every second): {error}"
                    );
                }
            }
        }
    }
}

struct Account {
    fingerprint: String,
    gate: Arc<CameraAuth>,
}
struct Published {
    health: Health,
    version: sw_api::Version,
    at: Instant,
}

/// The longest one configuration apply waits in all: for its writers to drain and seal, for moved
/// and deleted locations' archives to shut down, and for a writer lock another process holds for a moment while a
/// location opens. Every close starts at once and they are waited for together. Past it, a writer still in a call on
/// a drive that does not answer finishes on its own, keeping its stream reserved; an archive still held is retired and
/// finished later; a location whose lock is still held is tried again at the next read.
const APPLY_WAIT: Duration = Duration::from_secs(2);
/// The longest the stop waits for every location's archive to shut down. One still held by a drive that does not
/// answer is left to the process's end: what its writers had not written stays on the stuck drive's side, and the
/// next start's footage check finds what reached the disk.
const FINISH_WAIT: Duration = Duration::from_secs(2);

/// Footage can no longer be written: the only error that stops the service.
#[derive(Debug)]
pub struct StorageFailed;
impl std::fmt::Display for StorageFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("storage worker exited")
    }
}
impl std::error::Error for StorageFailed {}

pub struct Engine {
    /// The keyed digest that gives each drive its volume ID in the status.
    volume_ids: sw_control::VolumeIds,
    /// The explicit index location and its prober, which reads whether its volume is mounted, and its space and
    /// identity, for its row in the status.
    index_probe: Option<IndexRow>,
    settings: Settings,
    control: Control,
    lanes: BTreeMap<String, Lane>,
    locations: BTreeMap<Id, Location>,
    /// Planned locations that could not be opened, with the reason and its fault in the status: logged,
    /// reported in health and tried again.
    unreadable: BTreeMap<Id, (LocationPlan, String, &'static str)>,
    /// When each location's fault in the status began.
    fault_since: crate::location_faults::Since,
    /// Archives of moved or deleted locations whose shutdown outlived its bound because their drive does not answer:
    /// finished on later polls once it answers. Their index stays locked meanwhile, so the location is not
    /// opened again on it.
    retiring: Vec<Location>,
    /// When to read the plan again although it has not changed, while a location or lane waits.
    retry_plan: Option<Instant>,
    accounts: BTreeMap<String, Account>,
    published: BTreeMap<Id, Published>,
    view: sw_serve::Recorder,
    cut: Option<(u64, u64)>,
    /// The configuration database as of the plan last read and applied ([`Control::stamp`]).
    seen: Option<(i64, u64)>,
    /// A plan has been read that analysis, the camera events and the timed stills have not followed yet.
    applied: bool,
    running: bool,
    process: Process,
    last_incident: Option<sw_api::TimeUs>,
    footage: crate::footage::FootageMirror,
    /// The cameras whose footage is read, with their archive names, as of the plan last read.
    cameras: Vec<(Id, String)>,
    /// Where the next footage pass starts among the cameras, after one that ran out of time.
    footage_from: usize,
    /// Each camera's analysis retention floor from the footage passes, with the storage evidence it rests on.
    floors: crate::analysis::FloorBook,
    /// How many times a location was opened or closed: part of the storage evidence floors rest on.
    storage_changes: u64,
    pub diagnostics: Arc<std::sync::RwLock<serde_json::Value>>,
    /// Control and sampling errors the service loop rode through, reported in the local status.
    pub faults: u64,
    /// The server's analysis, once attached.
    analysis: Option<crate::analysis::AnalysisHandle>,
    /// What cameras that detect by themselves say they see.
    camera_feeds: crate::camera_boxes::CameraFeeds,
    /// Per-camera ONVIF PullPoint event subscribers.
    camera_events: crate::camera_events::CameraEventsManager,
    /// Full-size timed stills runner, once attached.
    timed_stills: Option<crate::timed_stills::TimedStills>,
    /// The streams' burned-in overlay rectangles, once attached.
    overlays: Option<crate::overlays::Overlays>,
    /// The copies of events, for the status.
    backup: Option<Arc<crate::backup::Shared>>,
    /// Every removed camera's archive name, from the plan: removing on every location, for good.
    removing: BTreeSet<String>,
    /// When the incomplete removals were last sampled.
    last_removals: Option<Instant>,
    /// Where a removed camera's analysis purge stands, once attached (see [`sw_serve::Server::purge_state`]).
    purges: Option<Purges>,
}

/// One incomplete removal as [`Engine::removals`] found it.
struct RemovalSample {
    camera: Id,
    footage: sw_api::RemovalFootage,
    pictures: &'static str,
    complete: bool,
}

/// One removal's progress, and whether it is complete: its footage gone from every
/// configured location with none of them away or being checked, its analysis purge done (`purge`: `None` when it
/// cannot be read, `Some(None)` before the sweep has purged the camera, `Some(Some(pending))` after, with whether its
/// picture files are still to be deleted), and the evidence complete (`evidence`: the floors stand, and every
/// location is open and mounted).
fn sample_removal(
    camera: Id,
    figures: &[sw_serve::removal::LocationFigures],
    purge: Option<Option<bool>>,
    evidence: bool,
) -> Result<RemovalSample> {
    let footage = sw_serve::removal::footage_left(figures)?;
    let pictures = match purge {
        Some(Some(false)) => "done",
        Some(Some(true)) => "waiting",
        _ => "deleting",
    };
    let gone = figures
        .iter()
        .all(|l| l.bound.is_none() && l.figures.segments == 0 && l.figures.recorded_us == 0);
    Ok(RemovalSample {
        camera,
        footage,
        pictures,
        complete: evidence && gone && pictures == "done",
    })
}

/// Reads where a removed camera's analysis purge stands: `None` when it cannot be read.
pub type Purges = Arc<dyn Fn(&str) -> Option<Option<bool>> + Send + Sync>;

/// Cameras that connect together connect spread over this long.
const START_SPREAD: Duration = Duration::from_secs(4);

/// How long the camera whose `turn` it is of `cameras` that connect together waits. A camera sends a whole picture as it is
/// connected to and then one every few seconds, often every 4 s. Connected to at once, all of them send theirs in the same
/// moment for hours after, and for somebody who watches a grid from far away everything else waits behind them (nine 4K
/// cameras, 29 December 2026: 2.5 s of every 4). One or two cameras aren't worth a wait.
fn start_wait(turn: usize, cameras: usize) -> Duration {
    if cameras < 3 {
        return Duration::ZERO;
    }
    START_SPREAD.mul_f64(turn as f64 / cameras as f64)
}

impl Engine {
    pub fn new(data: &Path, settings: Settings, view: sw_serve::Recorder) -> Result<Self> {
        let mut control = Control::open(data)?;
        // The recorder's loop never waits long for the API's write lock; a busy moment is retried at the next tick.
        control.busy_timeout(Duration::from_millis(250))?;
        // From the start, not only from the first apply: GET /server-settings reports it.
        view.segment_seconds(settings.segment_seconds);
        let volume_ids = control.volume_ids()?;
        // Its recovery of the last run's incidents is the first poll's, once analysis has opened (and upgraded) the store.
        let camera_events =
            crate::camera_events::CameraEventsManager::new(data.to_path_buf(), view.clone());
        Ok(Self {
            settings,
            volume_ids,
            index_probe: None,
            view,
            control,
            lanes: BTreeMap::new(),
            locations: BTreeMap::new(),
            unreadable: BTreeMap::new(),
            fault_since: Default::default(),
            retiring: Vec::new(),
            retry_plan: None,
            accounts: BTreeMap::new(),
            published: BTreeMap::new(),
            cut: None,
            seen: None,
            applied: false,
            running: true,
            process: Default::default(),
            last_incident: None,
            footage: Default::default(),
            cameras: vec![],
            footage_from: 0,
            floors: Default::default(),
            storage_changes: 0,
            diagnostics: Default::default(),
            faults: 0,
            analysis: None,
            camera_feeds: Default::default(),
            camera_events,
            timed_stills: None,
            overlays: None,
            backup: None,
            removing: BTreeSet::new(),
            last_removals: None,
            purges: None,
        })
    }
    /// Attaches the server's analysis: from now on every poll brings it to the configuration, every sample publishes
    /// its health, and `finish` stops it first.
    pub fn attach_analysis(&mut self, analysis: crate::analysis::AnalysisHandle) {
        self.camera_events.attach_hint(analysis.hint_sender());
        self.analysis = Some(analysis);
    }
    /// Attaches the timed-stills runner: reconciled on every poll, sampled into `/status`, and stopped before analysis.
    pub fn attach_timed_stills(&mut self, timed_stills: crate::timed_stills::TimedStills) {
        self.timed_stills = Some(timed_stills);
    }
    /// Attaches the reader of the cameras' overlay rectangles: from now on every sample reads them where due and
    /// publishes them in health.
    pub fn attach_overlays(&mut self, overlays: crate::overlays::Overlays) {
        self.overlays = Some(overlays);
    }
    /// Attaches the copies of events, whose status goes with each sample.
    pub fn attach_backup(&mut self, backup: Arc<crate::backup::Shared>) {
        self.backup = Some(backup);
    }
    /// Attaches the reader of removed cameras' analysis purges, which the completion of a removal waits for.
    pub fn attach_purges(&mut self, purges: Purges) {
        self.purges = Some(purges);
    }
    pub async fn poll(
        &mut self,
        data: &Path,
        legacy: &Database,
        vault: &impl SecretStore,
    ) -> Result<()> {
        // Test builds hold the recorder's configuration polls while `fixture-engine-hold` exists, writing
        // `fixture-engine-held`, as a recorder busy elsewhere would.
        if sw_serve::TEST_HOOKS && data.join("fixture-engine-hold").exists() {
            let _ = std::fs::write(data.join("fixture-engine-held"), b"");
            return Ok(());
        }
        // While a location or lane waits, read the same plan again every few seconds to try it.
        let retry = self.retry_plan.is_some_and(|t| Instant::now() >= t);
        let stamp = self.control.stamp()?;
        let plan = if retry || self.seen != Some(stamp) {
            let cut = self.cut.filter(|_| !retry);
            self.control.read(Credential::Owner, "unix", |a| {
                let plan = a.recording_plan(cut, &self.settings)?;
                plan.map(|plan| Ok((plan, a.footage_cameras()?)))
                    .transpose()
            })?
        } else {
            None
        };
        if let Some((plan, cameras)) = plan {
            self.applied = true;
            self.cameras = cameras;
            // A configuration being applied may add, move or reopen the storage the floors were read from: they no
            // longer stand from now, not only once the next read finds the change.
            self.drop_floors();
            self.retry_plan = None;
            let started = Instant::now();
            self.apply(plan, data, legacy, vault).await?;
            // An apply that waited on a drive says how long, so its bound can be seen in the log.
            let took = started.elapsed();
            if took >= Duration::from_millis(500) {
                eprintln!("applying the configuration took {} ms", took.as_millis());
            }
        }
        let changed = self.seen.replace(stamp) != Some(stamp);
        let applied = std::mem::take(&mut self.applied);
        // A retired archive whose drive answers again finishes its shutdown; a location waiting for it is tried
        // again with the plan.
        self.retiring
            .retain_mut(|old| matches!(old.archive.shutdown_within(Duration::ZERO), Ok(false)));
        // A storage deletion's answer waits for its archive to have retired, not only to have left the open list.
        self.view.publish_retiring(
            self.retiring
                .iter()
                .map(|old| old.plan.id.clone())
                .collect(),
        );
        // The configuration as read is applied: a deleted location's archive is shut down and the open locations
        // published, which a storage deletion's answer waits for.
        self.view.polled();
        // Analysis follows the configuration the recorder just applied, on its own thread: this only hands it the
        // newest lanes and never waits.
        if let Some(analysis) = self.analysis.as_mut() {
            let (lanes, feeds) = (&self.lanes, &self.camera_feeds);
            analysis.offer(applied, || analysis_lanes(lanes, feeds));
            if changed {
                analysis.changed();
            }
        }
        // Both follow the lanes and login gates, which only an apply changes.
        if applied || !self.camera_events.synced() {
            let account_gates: BTreeMap<String, (String, Arc<CameraAuth>)> = self
                .accounts
                .iter()
                .map(|(k, a)| (k.clone(), (a.fingerprint.clone(), a.gate.clone())))
                .collect();
            self.camera_events
                .sync(&mut self.control, vault, &account_gates)
                .await;
        }
        if applied && let Some(timed) = self.timed_stills.as_mut() {
            let main_lanes: BTreeMap<Id, (u32, sw_ingest::PacketBus)> = self
                .lanes
                .values()
                .filter(|l| l.plan.kind == StreamKind::Main && l.plan.endpoint.is_some())
                .map(|l| {
                    let bus = l.recording.lock().unwrap_or_else(|e| e.into_inner()).bus();
                    (l.plan.camera.clone(), (l.plan.timed_stills_every_s, bus))
                })
                .collect();
            timed.reconcile(self.running, &main_lanes);
        }
        #[cfg(feature = "benchmark-fixture")]
        if std::env::var_os("SW_BENCH_FIXTURE").is_some()
            && std::fs::remove_file(data.join("measure-peer")).is_ok()
        {
            let location = self
                .locations
                .values_mut()
                .next()
                .context("missing benchmark location")?;
            let times = tokio::task::block_in_place(|| {
                crate::benchmark_fixture::peer(&mut location.archive, &location.plan.root)
            })?;
            std::fs::write(data.join("peer.tmp"), serde_json::to_vec(&times)?)?;
            std::fs::rename(data.join("peer.tmp"), data.join("peer.json"))?;
        }
        if let Some((id, worker)) = self
            .locations
            .iter()
            .find_map(|(id, location)| location.archive.failed_worker().map(|w| (id, w)))
        {
            *self.diagnostics.write().unwrap_or_else(|e| e.into_inner()) =
                serde_json::json!({"recording_available":false,"storage_worker_failed":worker});
            // The failing location's row says so for the grace period.
            self.view.failed(
                id,
                sw_api::StorageFault {
                    code: crate::location_faults::IO_ERROR.to_owned(),
                    since_us: sw_control::now_us()?.try_into()?,
                },
            );
            tokio::time::sleep(Duration::from_secs(1)).await;
            return Err(StorageFailed.into());
        }
        self.footage(false)
    }
    async fn apply(
        &mut self,
        plan: RecordingPlan,
        data: &Path,
        legacy: &Database,
        vault: &impl SecretStore,
    ) -> Result<()> {
        let restart = self.cut.is_some_and(|(_, old)| old != plan.action);
        let deadline = Instant::now() + APPLY_WAIT;
        if self.index_probe.as_ref().map(|r| &r.location) != plan.index_location.as_ref() {
            if let Some(old) = self.index_probe.take().and_then(|r| r.probe) {
                old.stop();
            }
            self.index_probe = plan.index_location.clone().map(|location| {
                let mut row = IndexRow {
                    location,
                    probe: None,
                    refused: false,
                };
                row.start();
                row
            });
        }
        // A deleted location's archives write and unlink nothing more from here on, retiring ones included, before any
        // close or wait.
        for old in self.locations.values().chain(self.retiring.iter()) {
            if !plan.locations.iter().any(|l| l.id == old.plan.id) {
                old.archive.mark_deleted();
            }
        }
        let moved: BTreeSet<_> = self
            .locations
            .iter()
            .filter_map(|(id, old)| {
                let same = plan.locations.iter().any(|new| {
                    new.id == *id
                        && new.root == old.plan.root
                        && new.index == old.plan.index
                        && new.tag == old.plan.tag
                        && new.index_volume == old.plan.index_volume
                });
                (!same).then(|| id.clone())
            })
            .collect();
        let cue_pre = cue_pre_us(&plan.profiles);
        let wanted: BTreeMap<_, _> = plan
            .profiles
            .into_iter()
            .map(|p| (format!("{}/{}", p.archive_name, p.kind), p))
            .collect();
        let mut remove = vec![];
        for (name, lane) in &self.lanes {
            let keep = wanted.get(name).is_some_and(|p| same_ingest(&lane.plan, p))
                && !restart
                && !lane
                    .plan
                    .location
                    .as_ref()
                    .is_some_and(|id| moved.contains(id));
            if !keep {
                remove.push(name.clone());
            }
        }
        let mut closing = vec![];
        for name in remove {
            closing.extend(self.begin_close(&name).await?);
        }
        self.await_closes(closing, deadline).await;
        // Every moved archive is told to stop at once, then waited for together, within the apply's one deadline.
        let mut leaving = vec![];
        for id in moved {
            if let Some(mut old) = self.locations.remove(&id) {
                self.storage_changes = self.storage_changes.wrapping_add(1);
                if !old.archive.shutdown_within(Duration::ZERO)? {
                    leaving.push((id, old));
                }
            }
        }
        for (id, mut old) in leaving {
            if !old
                .archive
                .shutdown_within(deadline.saturating_duration_since(Instant::now()))?
            {
                eprintln!(
                    "storage location {}: its drive does not answer; its archive is closed once it does",
                    id.as_str()
                );
                self.retiring.push(old);
            }
        }
        // A removed camera's streams are removing on every location from its removal on, and an archive opened later
        // gets the set at open.
        self.removing.extend(plan.removing.iter().cloned());
        let removing = self.removing.clone();
        // Each location is reconciled on its own: one that cannot be opened is logged, reported in health and tried
        // again later, and every other location and its cameras carry on.
        self.unreadable
            .retain(|id, _| plan.locations.iter().any(|l| l.id == *id));
        for loc in plan.locations {
            if !self.locations.contains_key(&loc.id)
                && self.retiring.iter().any(|old| {
                    old.plan.index == loc.index
                        || old.plan.root == loc.root
                        || (old.plan.tag.is_some() && old.plan.tag == loc.tag)
                })
            {
                // Its previous archive still works on the index, the footage directory or the volume while its drive
                // does not answer: one archive per footage root.
                let error =
                    "its previous archive is still closing: its drive does not answer".to_owned();
                if self
                    .unreadable
                    .get(&loc.id)
                    .is_none_or(|(_, old, _)| *old != error)
                {
                    eprintln!(
                        "storage location {} cannot be opened; its cameras wait and the others record: {error}",
                        loc.id.as_str()
                    );
                }
                self.unreadable.insert(
                    loc.id.clone(),
                    (loc, error, crate::location_faults::NOT_ANSWERING),
                );
                continue;
            }
            if !self.locations.contains_key(&loc.id) {
                let quota_bytes = loc.quota_bytes;
                // Another process may hold the location's writer lock for a moment, such as a recorder still
                // exiting or a child process briefly sharing the descriptor: wait for it within the apply's deadline
                // before calling the location unreadable.
                let lock_wait = deadline;
                // An explicit index location is used only while its own volume is mounted: an empty mount point
                // would otherwise receive a blank index on the system disk.
                let index_mounted = loc.index_volume.as_ref().is_none_or(|(dir, tag)| {
                    tag.as_deref()
                        .and_then(|t| sw_store::VolumeId::parse(t).ok())
                        .is_some_and(|v| v.is_present(dir))
                });
                let opened = loop {
                    if !index_mounted {
                        break Err(sw_store::Error::State(
                            "the index location's volume is not mounted",
                        ));
                    }
                    let opened = loc
                        .tag
                        .as_deref()
                        .map(sw_store::VolumeId::parse)
                        .transpose()
                        .and_then(|volume| {
                            Archive::open(sw_store::Config {
                                root: loc.root.clone(),
                                index: loc.index.clone(),
                                volume,
                                quota_bytes,
                                segment_seconds: self.settings.segment_seconds,
                                retention: Default::default(),
                                removing: removing.clone(),
                            })
                        });
                    match opened {
                        Err(sw_store::Error::Io(e))
                            if e.kind() == std::io::ErrorKind::WouldBlock
                                && Instant::now() < lock_wait =>
                        {
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                        opened => break opened,
                    }
                };
                match opened {
                    Ok(archive) => {
                        if self.unreadable.remove(&loc.id).is_some() {
                            eprintln!("storage location {} can be read again", loc.id.as_str());
                        }
                        self.storage_changes = self.storage_changes.wrapping_add(1);
                        self.locations.insert(
                            loc.id.clone(),
                            Location {
                                plan: loc.clone(),
                                archive,
                                rate: Default::default(),
                                index: None,
                            },
                        );
                    }
                    Err(error) => {
                        let fault = crate::location_faults::unopened(&error);
                        let error = format!("{error:#}");
                        if self
                            .unreadable
                            .get(&loc.id)
                            .is_none_or(|(_, old, _)| *old != error)
                        {
                            eprintln!(
                                "storage location {} cannot be opened; its cameras wait and the others record: {error}",
                                loc.id.as_str()
                            );
                        }
                        self.unreadable.insert(loc.id.clone(), (loc, error, fault));
                        continue;
                    }
                }
            }
            if let Some(store) = self.locations.get_mut(&loc.id) {
                if let Err(error) = store.archive.set_free_space_reserve(loc.reserve) {
                    eprintln!("storage location {}: {error:#}", loc.id.as_str());
                }
                if let Err(error) = store.archive.set_quota_bytes(loc.quota_bytes) {
                    eprintln!("storage location {}: {error:#}", loc.id.as_str());
                }
                store.plan = loc;
            }
        }
        for (id, location) in &self.locations {
            if let Err(error) = location.archive.set_removing(&self.removing) {
                eprintln!("storage location {}: {error:#}", id.as_str());
            }
            if let Err(error) = location.archive.delete_sound(&plan.sound_deleted) {
                eprintln!("storage location {}: {error:#}", id.as_str());
            }
        }
        for limit in plan.retained {
            if let Some(location) = self.locations.get(&limit.location)
                && let Err(error) = location.archive.set_stream_limits(
                    &limit.stream,
                    limit.limits.0,
                    limit.limits.1,
                )
            {
                eprintln!("storage location {}: {error:#}", limit.location.as_str());
            }
        }
        // Lanes that waited for a location now open start again, with a writer; not one whose stream still has a writer
        // alive on any archive, such as one closing on a drive that does not answer,
        // which keeps its live video until it has.
        let mut ready = vec![];
        for (name, l) in &self.lanes {
            if !l.waiting
                || !l
                    .plan
                    .location
                    .as_ref()
                    .is_some_and(|id| self.locations.contains_key(id))
            {
                continue;
            }
            ready.push((
                name.clone(),
                StreamKey::new(&l.plan.archive_name, l.plan.kind)?,
            ));
        }
        let mut closing = vec![];
        for (name, key) in ready {
            if !self.stream_alive(&key) {
                closing.extend(self.begin_close(&name).await?);
            }
        }
        self.await_closes(closing, deadline).await;
        self.running = plan.running;
        // The cameras that connect now, in the order they will.
        let mut starting: Vec<Id> = vec![];
        for (name, p) in &wanted {
            if p.endpoint.is_some()
                && !self.lanes.contains_key(name)
                && !starting.contains(&p.camera)
            {
                starting.push(p.camera.clone());
            }
        }
        for (name, p) in wanted {
            let key = StreamKey::new(&p.archive_name, p.kind)?;
            if let Some(store) = p
                .location
                .as_ref()
                .and_then(|id| self.locations.get_mut(id))
                && let Err(error) = store
                    .archive
                    .set_stream_limits(&key, p.max_age_us, p.max_bytes)
            {
                eprintln!("{name}: {error:#}");
            }
            let wants = self.running && p.endpoint.is_some() && p.mode != Mode::Off;
            if let Some((writing, waiting)) = self.lanes.get(&name).map(|l| (l.writing, l.waiting))
            {
                // A kept lane (its connection unchanged) takes its recording settings in place: its mode, its
                // rolls, and the incidents' pre-roll its ring reaches back by (the main stream's), keeping its
                // bus and ingest, so analysis, live view and open incidents go on. A lane built while it did not
                // record gets its writer now; one whose writer cannot be had waits, as a new lane would.
                let writer = if wants && !writing {
                    // A lane already waiting logged why when it started to.
                    self.start_writer(&name, &key, p.location.as_ref(), p.mode, !waiting)
                } else {
                    None
                };
                let Some(lane) = self.lanes.get_mut(&name) else {
                    continue;
                };
                let mut recording = lane.recording.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(writer) = writer {
                    recording.set_writer(writer);
                    lane.writing = true;
                }
                lane.waiting = wants && !lane.writing && p.location.is_some();
                if let Err(error) = recording.reconfigure(
                    p.mode,
                    p.pre_us,
                    p.post_us,
                    cue_pre.get(&name).copied().unwrap_or(p.pre_us),
                ) {
                    eprintln!("{name}: changing its recording: {error:#}");
                }
                drop(recording);
                // Its connection takes the sound up, or leaves it, by itself.
                lane.sound.set(p.sound);
                lane.plan = p;
                lane.keep_sound();
                continue;
            }
            // A location that cannot be read, or a writer it refuses, leaves this camera live but not recording until
            // a later attempt; it never stops the others.
            let writer = if wants {
                self.start_writer(&name, &key, p.location.as_ref(), p.mode, true)
            } else {
                None
            };
            let writing = writer.is_some();
            let waiting = wants && !writing && p.location.is_some();
            let mut recording = Recording::configured(
                writer,
                p.mode,
                p.pre_us,
                p.post_us,
                cue_pre.get(&name).copied().unwrap_or(p.pre_us),
            );
            // An analysed camera's lane has its cue watch from the start, not only from the analysis thread's next pass:
            // a mode edit into incident mode before that pass reads the window open then and
            // counts the windows after it from there.
            if let Some(cues) = self
                .analysis
                .as_ref()
                .and_then(|a| a.cues(p.camera.as_str()))
            {
                recording.attach_cues(&cues);
            }
            let recording = Arc::new(Mutex::new(recording));
            let login = p.credential.as_deref().map(|r| vault.get(r)).transpose();
            let unavailable = p.missing_login || login.is_err();
            let monitor = Arc::new(if unavailable {
                Monitor::credentials_unavailable()
            } else {
                Monitor::default()
            });
            let sound = SoundSwitch::new(p.sound);
            // Every configured camera has its login gate, recorded or not, so a plan or an add that logs in to a camera
            // the recorder is not running is decided by, and recorded in, the same stored state the recorder uses.
            let auth = self.account(data, legacy, &p)?;
            let mut received = None;
            let task = if self.running
                && !unavailable
                && let Some(url) = &p.endpoint
            {
                let wall = self
                    .locations
                    .iter()
                    .filter_map(|(id, s)| {
                        s.archive
                            .timeline_floor(&key)
                            .map_err(|error| {
                                eprintln!("storage location {}: {error:#}", id.as_str())
                            })
                            .ok()
                            .flatten()
                    })
                    .max();
                let stream = recording.clone();
                let monitor = monitor.clone();
                let sound = sound.clone();
                let endpoint = Endpoint {
                    url: url
                        .parse()
                        .map_err(|_| anyhow::anyhow!("invalid camera endpoint"))?,
                    login: login?,
                };
                received = Some(crate::camera_boxes::Stream {
                    endpoint: endpoint.clone(),
                    monitor: monitor.clone(),
                    auth: auth.clone(),
                });
                let turn = starting.iter().position(|id| *id == p.camera);
                let wait = start_wait(turn.unwrap_or(0), starting.len());
                Some(tokio::spawn(async move {
                    tokio::time::sleep(wait).await;
                    sw_ingest::supervise_camera(
                        endpoint,
                        monitor,
                        wall,
                        &auth,
                        key.kind(),
                        sound,
                        |event| {
                            if let Err(e) = stream
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .event(event)
                            {
                                eprintln!("stream recording: {e}");
                            }
                        },
                    )
                    .await;
                }))
            } else {
                None
            };
            let mut lane = Lane {
                plan: p,
                monitor,
                received,
                sound,
                recording,
                task,
                keeping: None,
                writing,
                waiting,
            };
            lane.keep_sound();
            self.lanes.insert(name, lane);
        }
        if !self.unreadable.is_empty() || self.lanes.values().any(|l| l.waiting) {
            self.retry_plan = Some(Instant::now() + Duration::from_secs(5));
        }
        self.cut = Some((plan.version, plan.action));
        self.view.publish(
            self.lanes
                .iter()
                .filter(|(_, l)| l.plan.endpoint.is_some() && self.running)
                .map(|(name, l)| {
                    (
                        name.clone(),
                        l.recording.lock().unwrap_or_else(|e| e.into_inner()).bus(),
                    )
                })
                .collect(),
            self.locations
                .values()
                .map(|s| s.archive.reader())
                .collect(),
        );
        self.view.publish_sounds(
            self.lanes
                .iter()
                .filter(|(_, l)| l.plan.endpoint.is_some() && self.running)
                .map(|(name, l)| (name.clone(), l.sound.bus()))
                .collect(),
        );
        self.view.publish_monitors(
            self.lanes
                .iter()
                .filter(|(_, l)| l.plan.endpoint.is_some() && self.running)
                .map(|(name, l)| (name.clone(), l.monitor.clone()))
                .collect(),
        );
        self.view.publish_locations(
            self.locations
                .iter()
                .map(|(id, s)| sw_serve::removal::OpenLocation {
                    id: id.clone(),
                    reader: s.archive.reader(),
                    status: Some(s.archive.status_reader()),
                })
                .collect(),
        );
        let configured: BTreeSet<&str> = self
            .lanes
            .values()
            .map(|l| l.plan.archive_name.as_str())
            .collect();
        self.view.publish_gates(
            self.accounts
                .iter()
                .filter(|(name, _)| configured.contains(name.as_str()))
                .map(|(name, a)| (name.clone(), (a.fingerprint.clone(), a.gate.clone())))
                .collect(),
        );
        self.view.segment_seconds(self.settings.segment_seconds);
        // Before the sample, whose health would replace what the last run had published.
        let control = &mut self.control;
        (self.camera_feeds).sync(received(&self.lanes), |camera| {
            // Read once for each camera, the first time it is there.
            let health = control.read(Credential::Owner, "unix", |a| {
                a.resource(ResourceKind::Health, camera)
            });
            health.ok()?.value["camera_detection"]["last_detection_us"].as_i64()
        });
        self.sample()?;
        Ok(())
    }

    fn account(
        &mut self,
        data: &Path,
        legacy: &Database,
        p: &ProfilePlan,
    ) -> Result<Arc<CameraAuth>> {
        // Both profiles share a camera login gate; its generation follows the credential and camera configuration.
        let fingerprint = p.auth_config.clone();
        if let Some(old) = self.accounts.get(&p.archive_name)
            && old.fingerprint == fingerprint
        {
            return Ok(old.gate.clone());
        }
        let prior: Option<String> = legacy
            .0
            .query_row(
                "SELECT state FROM camera_auth WHERE camera=? AND config=?",
                rusqlite::params![p.archive_name, fingerprint],
                |r| r.get(0),
            )
            .optional()?;
        let state = prior
            .map(|text| serde_json::from_str(&text))
            .transpose()?
            .unwrap_or_default();
        let camera = p.archive_name.clone();
        let db = data.join("config.db");
        let expected = fingerprint.clone();
        let gate = Arc::new(CameraAuth::new(state, move |state| {
            let save = || -> Result<()> {
                let db = rusqlite::Connection::open(&db)?;
                db.busy_timeout(Duration::from_secs(3))?;
                db.execute(
                    "INSERT OR REPLACE INTO camera_auth VALUES(?,?,?)",
                    rusqlite::params![camera, expected, serde_json::to_string(state)?],
                )?;
                Ok(())
            };
            save().is_ok()
        }));
        self.accounts.insert(
            p.archive_name.clone(),
            Account {
                fingerprint,
                gate: gate.clone(),
            },
        );
        Ok(gate)
    }
    /// Starts closing a lane: its ingest stops, and its writer, if it has one, starts to drain and seal without being
    /// waited for. The stream and the location it wrote to, for [`Engine::await_closes`].
    async fn begin_close(&mut self, name: &str) -> Result<Option<(Id, String, StreamKey)>> {
        let Some(mut lane) = self.lanes.remove(name) else {
            return Ok(None);
        };
        if let Some(task) = lane.keeping.take() {
            task.abort();
        }
        if let Some(task) = lane.task.take() {
            task.abort();
            let _ = task.await;
        }
        let Some(id) = lane.plan.location.clone() else {
            return Ok(None);
        };
        if !lane.writing {
            return Ok(None);
        }
        let Some(store) = self.locations.get_mut(&id) else {
            return Ok(None);
        };
        let key = StreamKey::new(&lane.plan.archive_name, lane.plan.kind)?;
        // A lost drive fails the close after the segment was left for recovery; other lanes still reconcile.
        if let Err(error) = store.archive.begin_close_writer(&key) {
            eprintln!("closing {name}: {error}");
            return Ok(None);
        }
        Ok(Some((id, name.to_owned(), key)))
    }

    /// Waits for writers [`Engine::begin_close`] started, together, until `deadline`. One still in
    /// a call on a drive that does not answer then finishes on its own, and its stream stays reserved until it has.
    async fn await_closes(&mut self, mut closing: Vec<(Id, String, StreamKey)>, deadline: Instant) {
        loop {
            closing.retain(|(id, name, key)| {
                let Some(store) = self.locations.get_mut(id) else {
                    return false;
                };
                match store.archive.join_closed_writer(key) {
                    Ok(ended) => !ended,
                    Err(error) => {
                        eprintln!("closing {name}: {error}");
                        false
                    }
                }
            });
            if closing.is_empty() || Instant::now() >= deadline {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Starts the stream's writer on its location: the one place a lane's writer starts, for a new lane, a kept lane
    /// that starts recording (a mode edit from off) and a waiting lane's retry. It refuses while the stream has a
    /// writer alive on any archive, active or retiring (one writer per stream),
    /// and while the location is not open; the lane then waits and is tried again. `log` says why it waits.
    fn start_writer(
        &mut self,
        name: &str,
        key: &StreamKey,
        location: Option<&Id>,
        mode: Mode,
        log: bool,
    ) -> Option<sw_store::Writer> {
        if self.stream_alive(key) {
            if log {
                eprintln!(
                    "{name}: recording waits: the stream's last writer is still closing: its drive has not answered"
                );
            }
            return None;
        }
        let store = location.and_then(|id| self.locations.get_mut(id))?;
        match store.archive.writer(key, mode == Mode::IncidentsOnly) {
            Ok(writer) => Some(writer),
            Err(error) => {
                if log {
                    eprintln!("{name}: recording waits: {error:#}");
                }
                None
            }
        }
    }

    /// Whether the stream has a writer alive on any archive the engine holds, active or retiring: the engine-wide set
    /// of live streams, read from the archives' own records. A stream leaves it only once its last
    /// worker has joined.
    fn stream_alive(&mut self, key: &StreamKey) -> bool {
        self.locations
            .values_mut()
            .chain(self.retiring.iter_mut())
            .any(|l| l.archive.stream_alive(key))
    }

    pub async fn command(&mut self, cmd: crate::service::Command) -> Result<()> {
        match cmd {
            crate::service::Command::Incident { stream, action } => {
                self.lanes
                    .get(&stream)
                    .context("unknown stream; pass <camera>/main or <camera>/sub for a configured camera (run `spywake camera list` to see cameras)")?
                    .recording
                    .lock()
                    .map_err(|_| anyhow::anyhow!("stream is temporarily unavailable; try again"))?
                    .trigger(action)?;
                if matches!(action, Trigger::Start) {
                    self.last_incident = Some(sw_control::now_us()?.try_into()?);
                }
            }
            crate::service::Command::Retry { camera } => {
                let account = self.accounts.get(&camera).context(
                    "unknown camera; run `spywake camera list` to see configured cameras",
                )?;
                ensure!(
                    account.gate.retry().await,
                    "could not save camera login retry state; try again"
                );
                self.camera_events.retry_camera(&camera);
            }
        }
        Ok(())
    }
    pub fn sample(&mut self) -> Result<()> {
        let now = sw_control::now_us()?;
        let (uptime, cpu, rss) = self.process.sample();
        let mut storage = vec![];
        // Each row's fault, in the rows' order.
        let mut faults = vec![];
        let mut raw_storage = vec![];
        let mut index_bytes = 0;
        let mut checked = 0;
        let mut scanning = false;
        let mut mounted = BTreeSet::new();
        let mut evidence = crate::analysis::StorageState {
            unreadable: self
                .unreadable
                .keys()
                .map(|id| id.as_str().to_owned())
                .collect(),
            changes: self.storage_changes,
            ..Default::default()
        };
        let mut status_failed = None;
        // Each camera stream's footage over every location, from the indexes' own counters, and whether any
        // location's figures may be short.
        let mut stream_bytes: BTreeMap<String, u64> = BTreeMap::new();
        let mut partial = !self.unreadable.is_empty();
        for (id, s) in &mut self.locations {
            // Counted before the status is read: a footage check that starts after the read moves the count.
            let checks = crate::analysis::Checked::now(s.archive.check_watch());
            let value = match s.archive.status() {
                Ok(value) => value,
                Err(error) => {
                    status_failed = Some(error);
                    break;
                }
            };
            evidence.locations.push(crate::analysis::LocationState {
                id: id.as_str().to_owned(),
                root: s.plan.root.clone(),
                online: value.online,
                recovering: value.recovery_pending > 0
                    || value.recovery_walk
                    || value.remount_check,
                quota_bytes: s.plan.quota_bytes,
                checks: Some(checks),
            });
            index_bytes += value.index_bytes;
            checked += value.recovery_entries_examined;
            scanning |= value.recovery_pending > 0;
            if value.online {
                mounted.insert(id.clone());
            }
            let free = value.free_bytes;
            // Measured by the drive's prober with the free space, never here.
            let used = value
                .total_bytes
                .zip(free)
                .map(|(total, free)| total.saturating_sub(free));
            let written = s.rate.sample(value.bytes_written);
            let rate = value.online.then_some(written.rate).flatten();
            // Until its footage check has finished, the index may lack older footage the location holds.
            let footage_partial = !value.online
                || value.recovery_pending > 0
                || value.recovery_walk
                || value.remount_check;
            partial |= footage_partial;
            // From the last snapshot of the archive's counter reader, which reads them on its own connection:
            // this takes neither the archive's lock nor any wait. With no snapshot, or one older than
            // STREAM_BYTES_MAX_AGE, this location's footage is left out of the cameras' figures, which say they are
            // partial.
            match s.archive.stream_bytes() {
                Some(counted) if counted.taken.elapsed() <= STREAM_BYTES_MAX_AGE => {
                    for (stream, bytes) in counted.bytes.iter() {
                        *stream_bytes.entry(stream.clone()).or_default() += bytes;
                    }
                }
                _ => partial = true,
            }
            faults.push(crate::location_faults::footage(&value));
            storage.push(Space {
                id: id.clone(),
                mounted: value.online,
                used_bytes: used.map(TryInto::try_into).transpose()?,
                free_bytes: free.map(TryInto::try_into).transpose()?,
                footage_bytes: value.online.then_some(value.used_bytes.try_into()?),
                write_bytes_per_second: rate,
                estimated_days: free.zip(rate).map(|(n, r)| {
                    value
                        .used_bytes
                        .saturating_add(n.saturating_sub(s.plan.reserve)) as f64
                        / (86400. * r)
                }),
                volume_id: value.drive.as_ref().map(|d| self.volume_ids.id(d)),
                footage_partial,
                written_24h_bytes: written.last_day.map(TryInto::try_into).transpose()?,
                images_bytes: None,
                fault: None,
            });
            let mut raw = serde_json::to_value(value)?;
            raw["id"] = serde_json::json!(id);
            raw_storage.push(raw);
        }
        // The stills' storage location: mounted while its directory holds the analysis store's marker; its space
        // measured on the directory itself. Both come from the probe's last look (the service loop
        // never looks at the drive). Its bytes are not footage, so it has no footage bytes, rate or days.
        let images = self.analysis.as_ref().map(|a| a.images());
        if let Some((Some(id), _, probed)) = &images {
            // Mounted only once a look has verified it: not before the first look answers.
            let verified = probed.health == crate::analysis::probe::ImagesHealth::Verified;
            let (free, total) = (probed.free, probed.total);
            // Away, or not answering, is what degrades the storage; pending is not a fault.
            faults.push(match probed.health {
                crate::analysis::probe::ImagesHealth::Away => {
                    Some(crate::location_faults::NOT_MOUNTED)
                }
                crate::analysis::probe::ImagesHealth::NotAnswering => {
                    Some(crate::location_faults::NOT_ANSWERING)
                }
                _ => None,
            });
            storage.push(Space {
                id: id.clone(),
                mounted: verified,
                used_bytes: total
                    .zip(free)
                    .map(|(total, free)| total.saturating_sub(free).try_into())
                    .transpose()?,
                free_bytes: free.map(TryInto::try_into).transpose()?,
                footage_bytes: None,
                write_bytes_per_second: None,
                estimated_days: None,
                volume_id: probed.drive.as_ref().map(|d| self.volume_ids.id(d)),
                footage_partial: false,
                written_24h_bytes: None,
                images_bytes: probed.bytes.map(TryInto::try_into).transpose()?,
                fault: None,
            });
        }
        // The explicit index location: mounted while its directory holds its volume's marker, its
        // space and drive from its prober's last look. It holds no footage or pictures.
        if let Some(row) = &mut self.index_probe {
            row.start();
        }
        let mut index_fault = None;
        if let Some(IndexRow {
            location, probe, ..
        }) = &self.index_probe
        {
            // One reading of the prober gives both the row's figures and its fault.
            let (look, fault) = index_reading(probe.as_ref().map(|p| p.last()));
            index_fault = fault;
            let space = look.space.filter(|_| look.mounted);
            faults.push(fault);
            storage.push(Space {
                id: location.id.clone(),
                mounted: look.mounted,
                used_bytes: space
                    .map(|(free, total)| total.saturating_sub(free).try_into())
                    .transpose()?,
                free_bytes: space.map(|(free, _)| free.try_into()).transpose()?,
                footage_bytes: None,
                write_bytes_per_second: None,
                estimated_days: None,
                volume_id: look
                    .drive
                    .filter(|_| look.mounted)
                    .as_ref()
                    .map(|d| self.volume_ids.id(d)),
                footage_partial: false,
                written_24h_bytes: None,
                images_bytes: None,
                fault: None,
            });
        }
        // Without an images location the stills are in the data directory: a row of their own, measured by the same
        // probe on that directory, so they are never counted under a footage location on the same drive.
        let data_images = match &images {
            Some((None, _, probed)) => Some(DataImages {
                mounted: probed.health == crate::analysis::probe::ImagesHealth::Verified,
                volume_id: probed.drive.as_ref().map(|d| self.volume_ids.id(d)),
                used_bytes: probed
                    .total
                    .zip(probed.free)
                    .map(|(total, free)| total.saturating_sub(free).try_into())
                    .transpose()?,
                free_bytes: probed.free.map(TryInto::try_into).transpose()?,
                images_bytes: probed.bytes.map(TryInto::try_into).transpose()?,
            }),
            _ => None,
        };
        // Away, or not answering, degrades the storage; pending (no look has answered yet) does not.
        let images_away = images.as_ref().is_some_and(|(_, _, p)| p.health.away());
        // Storage whose status cannot be read gives no evidence: the floors read before it no longer stand.
        if let Some(error) = status_failed {
            self.drop_floors();
            return Err(anyhow::Error::new(error).context("reading storage status"));
        }
        // A planned location that could not be opened is reported as not mounted.
        for (id, (_, error, fault)) in &self.unreadable {
            faults.push(Some(*fault));
            storage.push(Space {
                id: id.clone(),
                mounted: false,
                used_bytes: None,
                free_bytes: None,
                footage_bytes: None,
                write_bytes_per_second: None,
                estimated_days: None,
                volume_id: None,
                footage_partial: true,
                written_24h_bytes: None,
                images_bytes: None,
                fault: None,
            });
            raw_storage.push(serde_json::json!({"id":id,"online":false,"error":error}));
        }
        self.fault_since
            .stamp(&mut storage, &faults, now.try_into()?);
        // Each configured camera's footage by stream, from the lanes' archive names (every profile has a lane).
        let mut retained: BTreeMap<Id, RetainedFootage> = BTreeMap::new();
        for (name, lane) in &self.lanes {
            let bytes = stream_bytes.get(name).copied().unwrap_or(0).try_into()?;
            let entry =
                retained
                    .entry(lane.plan.camera.clone())
                    .or_insert_with(|| RetainedFootage {
                        camera_id: lane.plan.camera.clone(),
                        main_bytes: sw_api::Uint::exact(0),
                        sub_bytes: sw_api::Uint::exact(0),
                        partial,
                    });
            if lane.plan.kind == StreamKind::Main {
                entry.main_bytes = bytes;
            } else {
                entry.sub_bytes = bytes;
            }
        }
        let mut raw_streams = BTreeMap::new();
        let mut ingest_degraded = false;
        let mut measured = BTreeMap::new();
        for (name, lane) in &self.lanes {
            let status = lane.monitor.status();
            let old = self.published.get(&lane.plan.camera).map(|p| {
                if lane.plan.kind == StreamKind::Main {
                    &p.health.streams.main
                } else {
                    &p.health.streams.sub
                }
            });
            let mounted = lane
                .plan
                .location
                .as_ref()
                .is_some_and(|id| mounted.contains(id));
            let mut h = lane
                .recording
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .observations
                .sample(&lane.plan, &status, self.running, now, old, mounted)?;
            ingest_degraded |=
                lane.plan.endpoint.is_some() && !matches!(status.state, sw_ingest::State::Live);
            raw_streams.insert(name.clone(), status);
            // Of a stream the camera has: one it has not shows no boxes, aligned or not.
            if lane.plan.configured
                && self.analysis.as_ref().is_some_and(|a| {
                    a.overlays_unaligned(lane.plan.camera.as_str(), lane.plan.kind)
                })
            {
                h.warnings.push("overlays_unaligned".into());
            }
            let profiles = measured
                .entry(lane.plan.camera.clone())
                .or_insert_with(|| (None, None));
            if lane.plan.kind == StreamKind::Main {
                profiles.0 = Some(h);
            } else {
                profiles.1 = Some(h);
            }
        }
        if let Some(overlays) = self.overlays.as_mut() {
            overlays.sample(measured.iter().flat_map(|(id, (main, sub))| {
                [
                    main.as_ref().map(|h| (id, StreamKind::Main, h)),
                    sub.as_ref().map(|h| (id, StreamKind::Sub, h)),
                ]
                .into_iter()
                .flatten()
            }));
            for (id, (main, sub)) in &mut measured {
                for (kind, health) in [(StreamKind::Main, main), (StreamKind::Sub, sub)] {
                    if let Some(health) = health {
                        health.osd_rects = overlays.rects(id, kind);
                        if overlays.pending(id, kind) {
                            health.warnings.push("osd_refresh_pending".into());
                        }
                    }
                }
            }
            if let Some(analysis) = self.analysis.as_ref() {
                analysis.overlays(overlays.all());
            }
        }
        let mut publish = BTreeMap::new();
        let mut cameras = vec![];
        for (id, (main, sub)) in measured {
            let mut main = main.context("missing main health")?;
            let mut sub = sub.context("missing sub health")?;
            (main.recording, sub.recording) = self.footage.recording(&id);
            let feed = self.camera_feeds.get(&id);
            let own = feed.filter(|f| f.wanted()).map(|f| f.place());
            let health = Health {
                // Kept beside, and filled in where it is read.
                speaker: None,
                capabilities: vec![],
                clock_offset_us: None,
                streams: Profiles { main, sub },
                analysis: self
                    .analysis
                    .as_ref()
                    .and_then(|a| a.health(id.as_str(), own)),
                camera_events: Some(self.camera_events.health(&id)),
                camera_detection: feed.map(|f| f.health()),
            };
            let due = self.published.get(&id).is_none_or(|old| {
                old.at.elapsed()
                    >= if health_transition(&old.health, &health) {
                        Duration::from_secs(1)
                    } else {
                        sw_serve::test_duration("SW_TEST_HEALTH_REPUBLISH_MS")
                            .unwrap_or(Duration::from_secs(60))
                    }
            });
            if due {
                publish.insert(id.clone(), health.clone());
            }
            cameras.push((id, health));
        }
        // Incomplete removals: their `removal` entries follow the real state, sampled at
        // most every `removal_every`, and one completes on complete evidence that its footage is gone (every location
        // open, mounted and checked, on the storage the floors were read from), once its analysis purge has finished
        // too. An empty coverage read from an index being rebuilt or checked proves nothing.
        let removal_every =
            sw_serve::test_duration("SW_TEST_REMOVAL_SAMPLE_MS").unwrap_or(Duration::from_secs(10));
        let removals = if self
            .last_removals
            .is_none_or(|t| t.elapsed() >= removal_every)
        {
            self.last_removals = Some(Instant::now());
            let stands = self.floors.stands_on(&evidence);
            self.removals(stands)?
        } else {
            vec![]
        };
        // An archive that starts a footage check after the evidence was read may bring the footage back: a removal
        // completes only while none has.
        let checks_stand = || {
            evidence.locations.iter().all(|l| {
                l.checks
                    .as_ref()
                    .is_none_or(crate::analysis::Checked::stands)
            })
        };
        if !publish.is_empty() || !removals.is_empty() {
            self.control.authorized(Credential::Owner, "unix", |a| {
                a.publish_health(publish.clone())?;
                // A check that started after the evidence was read may bring footage back: a removal completes only
                // while none has, and is sampled again otherwise.
                for r in &removals {
                    if r.complete && checks_stand() {
                        a.complete_removal(&r.camera)?;
                    } else {
                        a.update_removal(&r.camera, r.footage.clone(), r.pictures)?;
                    }
                }
                for (id, health) in publish {
                    let version = match a.resource(ResourceKind::Health, &id) {
                        Ok(item) => item.version,
                        Err(sw_control::Error::Rule("not_found")) => {
                            self.published.remove(&id);
                            continue;
                        }
                        Err(error) => return Err(error),
                    };
                    self.published.insert(
                        id,
                        Published {
                            health,
                            version,
                            at: Instant::now(),
                        },
                    );
                }
                Ok(())
            })?;
            // Health and removal commits come from this connection and concern only the event sockets.
            self.view.journal_grew();
        }
        let analysis = self.analysis.as_ref().map(|_| {
            let mut health = cameras.iter().filter_map(|(_, h)| h.analysis.as_ref());
            if health.any(|a| a.slowed.is_some()) {
                "degraded"
            } else {
                "ready"
            }
        });
        let cameras = cameras
            .into_iter()
            .filter_map(|(id, value)| {
                self.published.get(&id).map(|p| Item {
                    id,
                    version: p.version,
                    value,
                })
            })
            .collect();
        *self.diagnostics.write().unwrap_or_else(|e| e.into_inner()) = serde_json::json!({
            "streams": raw_streams,
            "storage": raw_storage,
            "faults": self.faults,
            "analysis": self.analysis.as_ref().map(|a| a.diagnostics()),
            "camera_events": self.camera_events.diagnostics(),
            "camera_detection": self.camera_feeds.diagnostics(),
        });
        let components = [
            ("recorder", if self.running { "running" } else { "stopped" }),
            (
                "storage",
                storage_state(
                    mounted.len() == self.locations.len() && self.unreadable.is_empty(),
                    images_away,
                    index_fault,
                ),
            ),
            ("index", "ready"),
            ("ingest", if ingest_degraded { "degraded" } else { "ready" }),
        ]
        .into_iter()
        .chain(analysis.map(|state| ("analysis", state)))
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
        let timed_summary = images.as_ref().map(|(_, _, probed)| &probed.timed_stills);
        let timed_skipped = self
            .timed_stills
            .as_ref()
            .map(crate::timed_stills::TimedStills::skipped_counts)
            .unwrap_or_default();
        let mut timed_ids: BTreeSet<Id> =
            self.lanes.values().map(|l| l.plan.camera.clone()).collect();
        if let Some(summary) = timed_summary {
            for cam in summary.keys() {
                if let Ok(id) = Id::try_from(cam.clone()) {
                    timed_ids.insert(id);
                }
            }
        }
        for id in timed_skipped.keys() {
            timed_ids.insert(id.clone());
        }
        let mut timed_stills = Vec::with_capacity(timed_ids.len());
        for camera_id in timed_ids {
            let entry = timed_summary
                .and_then(|m| m.get(camera_id.as_str()))
                .copied()
                .unwrap_or_default();
            let skipped = timed_skipped.get(&camera_id).copied().unwrap_or(0);
            timed_stills.push(sw_api::TimedStillsStatus {
                camera_id,
                count: entry.count.try_into()?,
                bytes: entry.bytes.try_into()?,
                newest_us: entry.newest_us.map(TryInto::try_into).transpose()?,
                skipped: skipped.try_into()?,
            });
        }
        self.view.measured(Status {
            at_us: now.try_into()?,
            uptime_us: uptime.try_into()?,
            cpu_percent: cpu,
            memory_bytes: rss.try_into()?,
            index_bytes: index_bytes.try_into()?,
            recovery: Recovery {
                state: if scanning { "scanning" } else { "idle" }.into(),
                checked: checked.try_into()?,
                total: None,
            },
            components,
            last_incident_us: self.last_incident,
            cameras,
            storage,
            data_images,
            retained: retained.into_values().collect(),
            timed_stills,
            search: self.analysis.as_ref().and_then(|a| a.search()),
            backup: self.backup.as_ref().and_then(|b| b.status()),
        });
        // The storage this second's footage read rests on: a change begins a new epoch of floors.
        self.floors.storage(evidence);
        self.footage(true)
    }

    /// Drops the retention evidence now and hands analysis the result, so no retention transaction commits on it
    /// from here on ([`crate::analysis::FloorBook::invalidate`]).
    fn drop_floors(&mut self) {
        self.floors.invalidate();
        if let Some(analysis) = self.analysis.as_ref() {
            analysis.floors(self.floors.handover());
        }
    }

    /// Read footage from the archives and publish what the rules in footage.rs allow: every second from `sample`, and
    /// from `poll` every 250 ms when a stream started or stopped recording or an edge waits for its second.
    fn footage(&mut self, every_second: bool) -> Result<()> {
        let mut generation = 0u64;
        let mut unread = None;
        for location in self.locations.values() {
            match location.archive.reader().footage_generation() {
                Ok(g) => generation = generation.wrapping_add(g),
                Err(error) => {
                    unread = Some(error);
                    break;
                }
            }
        }
        if let Some(error) = unread {
            self.drop_floors();
            return Err(anyhow::Error::new(error).context("reading footage"));
        }
        if !every_second && !self.footage.due(generation) {
            return Ok(());
        }
        if !self.footage.seeded() {
            let published = self
                .control
                .read(Credential::Owner, "unix", |a| a.published_footage())?;
            self.footage.seed(published);
        }
        let cameras = &self.cameras;
        self.footage.retain(
            &cameras.iter().map(|(id, _)| id.clone()).collect(),
            generation,
        );
        self.floors
            .retain(|id| cameras.iter().any(|(c, _)| c.as_str() == id));
        // Pictures are stamped with the system clock, so recording is judged against it.
        let now = sw_ingest::wall_clock_us();
        let at = Instant::now();
        let complete = self.unreadable.is_empty();
        let locations: Vec<Id> = self.locations.keys().cloned().collect();
        let mut publish = BTreeMap::new();
        let mut failed = None;
        // Each location's index is read through one kept connection. A location that is busy, slow or failing is
        // skipped for this pass, and so is every camera not yet fully read from it; the pass stops at its budget and
        // the next one starts where it stopped.
        let mut skipped = BTreeSet::new();
        let count = cameras.len();
        let first = self.footage_from % count.max(1);
        self.footage_from = first;
        'camera: for k in 0..count {
            let (id, name) = &cameras[(first + k) % count];
            if at.elapsed() >= FOOTAGE_BUDGET {
                self.footage_from = (first + k) % count;
                break;
            }
            let mut seen = crate::footage::Observed {
                locations: locations.clone(),
                ..Default::default()
            };
            let keys = [
                StreamKey::new(name, StreamKind::Main)?,
                StreamKey::new(name, StreamKind::Sub)?,
            ];
            for (location_id, location) in self.locations.iter_mut() {
                if skipped.contains(location_id) {
                    continue 'camera;
                }
                let read = match &mut location.index {
                    Some(index) => index.footage_batch(&keys, now),
                    None => location.archive.reader().index_reader().and_then(|index| {
                        index.busy_timeout(FOOTAGE_INDEX_WAIT)?;
                        location.index.insert(index).footage_batch(&keys, now)
                    }),
                };
                match read {
                    Ok(streams) => {
                        for (i, footage) in streams.into_iter().enumerate() {
                            if let Some(footage) = footage {
                                seen.add(i, footage);
                            }
                        }
                    }
                    Err(error) => {
                        skipped.insert(location_id.clone());
                        // A busy index is read again next second on the same connection; another failure opens a
                        // new one. Either drops the evidence.
                        if !busy(&error) {
                            location.index = None;
                        }
                        failed.get_or_insert(error);
                        continue 'camera;
                    }
                }
            }
            // The floor analysis retention keeps to: the earliest footage over both streams, recorded only in the
            // every-second read and only while its storage evidence is complete ([`crate::analysis::FloorBook`]).
            if every_second {
                let earliest = seen.streams.iter().flatten().map(|f| f.earliest_us).min();
                // A new epoch goes to analysis at once, before the next camera is read, and the
                // floor is recorded under the floors' lock, so no retention commit runs between the two.
                let floors = &mut self.floors;
                match self.analysis.as_ref() {
                    Some(analysis) => {
                        analysis.record_floor(|| floors.record(id.as_str(), earliest))
                    }
                    None => drop(floors.record(id.as_str(), earliest)),
                }
            }
            if let Some(value) = self.footage.observe(id, seen, complete, at)? {
                publish.insert(id.clone(), value);
            }
        }
        // An index that failed to answer, busy or not, may no longer hold what the floors were read from.
        if failed.is_some() {
            self.drop_floors();
        } else if every_second && let Some(analysis) = self.analysis.as_ref() {
            analysis.floors(self.floors.handover());
        }
        if !publish.is_empty() {
            self.control.authorized(Credential::Owner, "unix", |a| {
                a.publish_footage(publish.clone())
            })?;
            for (id, value) in publish {
                self.footage.published(&id, value, at);
            }
            self.view.journal_grew();
        }
        match failed {
            Some(error) => Err(anyhow::Error::new(error).context("reading footage")),
            None => Ok(()),
        }
    }
    /// Each incomplete removal's progress as it stands, and whether it is complete: its
    /// footage gone from every location, read on complete evidence (`stands`: the floors stand on the storage as it
    /// is, every location open, mounted by its tag and checked), and its analysis purge finished.
    fn removals(&mut self, stands: bool) -> Result<Vec<RemovalSample>> {
        let (pending, configured) = self.control.read(Credential::Owner, "unix", |a| {
            Ok((a.pending_removals()?, a.footage_locations()?))
        })?;
        if pending.is_empty() {
            return Ok(vec![]);
        }
        let open = self.open_locations();
        // Mounted by its tag: the status's online is the drive's prober finding the location's marker.
        let mounted = self.unreadable.is_empty()
            && self
                .locations
                .values()
                .all(|loc| loc.plan.tag.is_some() && loc.archive.status().is_ok_and(|s| s.online));
        let mut samples = vec![];
        for removal in pending {
            let figures = sw_serve::removal::measure(&configured, &open, &removal.stream_name);
            let purge = self
                .purges
                .as_ref()
                .and_then(|p| p(removal.camera.as_str()));
            samples.push(sample_removal(
                removal.camera,
                &figures,
                purge,
                stands && mounted,
            )?);
        }
        Ok(samples)
    }
    /// Every open location, to measure a removed camera's footage on.
    fn open_locations(&self) -> Vec<sw_serve::removal::OpenLocation> {
        self.locations
            .iter()
            .map(|(id, s)| sw_serve::removal::OpenLocation {
                id: id.clone(),
                reader: s.archive.reader(),
                status: Some(s.archive.status_reader()),
            })
            .collect()
    }
    pub async fn finish(&mut self) -> Result<()> {
        // Timed stills first so no background decode/append runs during shutdown.
        if let Some(timed) = self.timed_stills.as_mut() {
            timed.shutdown().await;
        }
        // Analysis next, while the lanes still run, so its last ends are stored and published.
        if let Some(analysis) = self.analysis.as_mut() {
            analysis.shutdown().await;
        }
        self.camera_feeds.finish();
        self.camera_events.finish().await;
        for (_, mut lane) in std::mem::take(&mut self.lanes) {
            if let Some(task) = lane.keeping.take() {
                task.abort();
            }
            if let Some(task) = lane.task.take() {
                task.abort();
                let _ = task.await;
            }
        }
        let mut teardown = tokio::task::JoinSet::new();
        for (_, a) in std::mem::take(&mut self.accounts) {
            teardown.spawn(async move { a.gate.finish_sessions().await });
        }
        let _ = tokio::time::timeout(Duration::from_millis(250), teardown.join_all()).await;
        self.close_archives()
    }

    /// Every archive is told to stop at once, then waited for together, at most FINISH_WAIT in all; one whose drive
    /// still does not answer is left for the process's end to close.
    fn close_archives(&mut self) -> Result<()> {
        let deadline = Instant::now() + FINISH_WAIT;
        let mut failed = None;
        let mut stuck = vec![];
        let all = std::mem::take(&mut self.locations)
            .into_values()
            .chain(std::mem::take(&mut self.retiring));
        let mut open: Vec<Location> = vec![];
        for mut l in all {
            match l.archive.shutdown_within(Duration::ZERO) {
                Ok(true) => {}
                Ok(false) => open.push(l),
                Err(error) => failed = Some(error),
            }
        }
        for mut l in open {
            match l
                .archive
                .shutdown_within(deadline.saturating_duration_since(Instant::now()))
            {
                Ok(true) => {}
                Ok(false) => stuck.push(l),
                Err(error) => failed = Some(error),
            }
        }
        for l in stuck {
            eprintln!(
                "storage location {}: its drive does not answer; stopping without waiting for it",
                l.plan.id.as_str()
            );
            // Dropping it would wait for the drive; the process's end closes it.
            std::mem::forget(l);
        }
        failed.map_or(Ok(()), |e| Err(e.into()))
    }
}

/// An engine dropped without [`Engine::finish`], as a start that fails does, stops its archives with the same bound,
/// never with their own drop, which waits for a drive that does not answer.
impl Drop for Engine {
    fn drop(&mut self) {
        if (!self.locations.is_empty() || !self.retiring.is_empty())
            && let Err(error) = self.close_archives()
        {
            eprintln!("closing the storage: {error:#}");
        }
    }
}

/// Which of a camera's streams carry the `overlays_unaligned` warning.
/// Whether a camera's health changed in a way published on the state-change cadence (within a second) rather than the
/// metrics schedule (every 60 s): a stream's state or, while offline, its reason, its analysis's
/// state, model or slowing down, whether each profile is recording, or whether a stream's boxes are drawn (which changes what a viewer sees).
fn health_transition(old: &Health, new: &Health) -> bool {
    std::mem::discriminant(&old.streams.main.state)
        != std::mem::discriminant(&new.streams.main.state)
        || std::mem::discriminant(&old.streams.sub.state)
            != std::mem::discriminant(&new.streams.sub.state)
        || old.streams.main.sound != new.streams.main.sound
        || old.streams.sub.sound != new.streams.sub.sound
        || old.streams.main.recording != new.streams.main.recording
        || old.streams.sub.recording != new.streams.sub.recording
        || old.streams.main.offline_reason != new.streams.main.offline_reason
        || old.streams.sub.offline_reason != new.streams.sub.offline_reason
        || old.analysis.as_ref().map(analysis_edge) != new.analysis.as_ref().map(analysis_edge)
        || old.camera_events != new.camera_events
        || old.camera_detection.as_ref().map(detection_edge)
            != new.camera_detection.as_ref().map(detection_edge)
        || unaligned(&old.streams) != unaligned(&new.streams)
}

/// What of a camera's analysis health is a change of state rather than a figure.
fn analysis_edge(
    a: &sw_api::AnalysisHealth,
) -> (
    &str,
    Option<&str>,
    Option<sw_api::TimeUs>,
    Option<&str>,
    Option<&sw_api::DetectorPlace>,
) {
    (
        &a.state,
        a.model.as_deref(),
        a.slowed.as_ref().map(|s| s.since_us),
        a.failed_update.as_deref(),
        a.detector.as_ref(),
    )
}

/// What of a camera's own detection is a change of state: not when it last sent something, but that it once has.
fn detection_edge(d: &sw_api::CameraDetectionHealth) -> (Option<bool>, &str, bool) {
    (d.offered, &d.state, d.last_detection_us.is_some())
}

fn unaligned(streams: &sw_api::Profiles<sw_api::StreamHealth>) -> (bool, bool) {
    let has = |w: &[String]| w.iter().any(|w| w == "overlays_unaligned");
    (has(&streams.main.warnings), has(&streams.sub.warnings))
}

/// Every configured camera's streams that are being received, the main one first.
fn received(lanes: &BTreeMap<String, Lane>) -> BTreeMap<Id, Vec<crate::camera_boxes::Stream>> {
    let mut cameras: BTreeMap<Id, Vec<crate::camera_boxes::Stream>> = BTreeMap::new();
    for kind in [StreamKind::Main, StreamKind::Sub] {
        for lane in lanes.values().filter(|l| l.plan.kind == kind) {
            let streams = cameras.entry(lane.plan.camera.clone()).or_default();
            streams.extend(lane.received.clone());
        }
    }
    cameras
}

/// Every configured camera's lanes, for analysis, each with what the camera itself says it sees.
fn analysis_lanes(
    lanes: &BTreeMap<String, Lane>,
    feeds: &crate::camera_boxes::CameraFeeds,
) -> BTreeMap<Id, crate::analysis::CameraLanes> {
    let mut cameras: BTreeMap<Id, crate::analysis::CameraLanes> = BTreeMap::new();
    for lane in lanes.values() {
        let camera = cameras.entry(lane.plan.camera.clone()).or_default();
        let lane_ref = crate::analysis::LaneRef {
            recording: lane.recording.clone(),
            incidents: lane.plan.mode == Mode::IncidentsOnly,
        };
        match lane.plan.kind {
            StreamKind::Main => camera.main = Some(lane_ref),
            StreamKind::Sub => camera.sub = Some(lane_ref),
        }
        camera.feed = feeds.get(&lane.plan.camera).cloned();
    }
    cameras
}

/// The pre-roll of the incidents each lane's recording follows, by lane name: the camera's main stream's (section
/// 7.1), or the lane's own when the camera has no main stream. Analysis cues every incident-mode stream of the camera
/// with the same windows, so a sub stream's packet bus reaches back by it too ([`Recording::ring_us`]). A later
/// change of the main stream's pre-roll resizes the sub stream's ring in place, as any recording edit does
/// ([`Recording::reconfigure`]).
fn cue_pre_us(profiles: &[ProfilePlan]) -> BTreeMap<String, i64> {
    profiles
        .iter()
        .map(|p| {
            let main = profiles
                .iter()
                .find(|m| m.camera == p.camera && m.kind == StreamKind::Main);
            (
                format!("{}/{}", p.archive_name, p.kind),
                main.map_or(p.pre_us, |m| m.pre_us),
            )
        })
        .collect()
}

/// Whether a lane can be kept for a new plan: everything its connection and its writer need is the same. The
/// recording mode, pre-roll and post-roll are not among them: a kept lane takes them in place
/// ([`Recording::reconfigure`]); a change of address, login, the stream's enabling or its footage location builds it
/// again.
fn same_ingest(a: &ProfilePlan, b: &ProfilePlan) -> bool {
    a.auth_config == b.auth_config
        && a.endpoint == b.endpoint
        && a.credential == b.credential
        && a.missing_login == b.missing_login
        && a.location == b.location
}

/// Whether a store error is SQLite finding the index busy (locked by another connection).
fn busy(error: &sw_store::Error) -> bool {
    matches!(
        error,
        sw_store::Error::Database(rusqlite::Error::SqliteFailure(e, _))
            if matches!(e.code, rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    )
}

#[cfg(test)]
mod start_tests {
    use super::*;

    // Every restart lined up all cameras' whole pictures, and a grid of nine stuttered every 4 s.
    #[test]
    fn cameras_that_connect_together_send_their_whole_pictures_in_turn() {
        for cameras in 3..=32 {
            let gap = START_SPREAD.as_secs_f64() / cameras as f64;
            let waits: Vec<_> = (0..cameras)
                .map(|turn| start_wait(turn, cameras).as_secs_f64())
                .collect();
            assert_eq!(waits[0], 0.0);
            assert!(waits.windows(2).all(|w| (w[1] - w[0] - gap).abs() < 1e-6));
            // The last one is as far from the first one's next picture.
            assert!((START_SPREAD.as_secs_f64() - waits[cameras - 1] - gap).abs() < 1e-6);
        }
        assert_eq!(start_wait(1, 2), Duration::ZERO);
        assert_eq!(start_wait(0, 0), Duration::ZERO);
    }
}

#[cfg(test)]
mod index_row_tests {
    use super::*;
    use sw_store::drive::Look;

    /// The index row's `mounted` and `fault`, and the storage component, agree in every state
    /// of its prober: pending, not started (failed), not answering, without its marker, and recovered.
    #[test]
    fn the_index_row_and_the_storage_component_agree() {
        let mounted = IndexLook {
            mounted: true,
            space: Some((1, 2)),
            drive: None,
            failed: None,
        };
        let cases = [
            (Some(Look::Pending), false, Some("checking")),
            (None, false, Some("io_error")),
            (Some(Look::NotAnswering), false, Some("not_answering")),
            (
                Some(Look::Answered(IndexLook::default())),
                false,
                Some("not_mounted"),
            ),
            (Some(Look::Answered(mounted)), true, None),
        ];
        for (reading, is_mounted, code) in cases {
            let (look, fault) = index_reading(reading);
            assert_eq!((look.mounted, fault), (is_mounted, code));
            // With footage and stills healthy, the component follows the index row alone.
            let expected = if fault.is_some() { "degraded" } else { "ready" };
            assert_eq!(storage_state(true, false, fault), expected, "{code:?}");
        }
        assert_eq!(storage_state(false, false, None), "degraded");
        assert_eq!(storage_state(true, true, None), "degraded");
    }

    /// The index directory's opening, injected, through the look, the reading and the storage
    /// component. Not there or not marked is `not_mounted`; a permission error `not_writable`; any other error
    /// `io_error`; the row not mounted and storage degraded in each. A directory that opens is mounted, without a fault.
    #[test]
    fn an_index_drive_that_cant_be_read_says_why() {
        use std::io::{Error, ErrorKind};
        let cases = [
            (Error::from(ErrorKind::NotFound), "not_mounted"),
            (Error::from(ErrorKind::NotADirectory), "not_mounted"),
            (Error::from(ErrorKind::PermissionDenied), "not_writable"),
            (Error::from(ErrorKind::ReadOnlyFilesystem), "not_writable"),
            (Error::from_raw_os_error(5), "io_error"),
            (Error::other("injected"), "io_error"),
        ];
        for (error, code) in cases {
            let what = format!("{error:?}");
            let (look, fault) = index_reading(Some(Look::Answered(index_look(Err(error)))));
            assert_eq!((look.mounted, fault), (false, Some(code)), "{what}");
            assert_eq!(storage_state(true, false, fault), "degraded", "{what}");
        }
        let dir = tempfile::tempdir().unwrap();
        let opened = std::fs::File::open(dir.path()).unwrap();
        let (look, fault) = index_reading(Some(Look::Answered(index_look(Ok(opened.into())))));
        assert_eq!((look.mounted, fault), (true, None));
        assert!(look.space.is_some() && look.drive.is_some());
        assert_eq!(storage_state(true, false, fault), "ready");
    }
}

#[cfg(test)]
mod removal_tests {
    use super::*;
    use sw_serve::removal::{Bound, LocationFigures};

    fn location(segments: u64, bound: Option<Bound>) -> LocationFigures {
        LocationFigures {
            id: Id::try_from("00000000-0000-4000-8000-000000000020".to_owned()).unwrap(),
            name: "Footage".to_owned(),
            figures: sw_store::StreamFigures {
                segments,
                bytes: segments * 100,
                recorded_us: segments * 1_000_000,
                first_us: (segments > 0).then_some(0),
                last_us: (segments > 0).then_some(1_000_000),
                intervals: (segments > 0)
                    .then_some((0, 1_000_000))
                    .into_iter()
                    .collect(),
            },
            quarantined: 0,
            bound,
        }
    }

    fn camera() -> Id {
        Id::try_from("00000000-0000-4000-8000-000000000001".to_owned()).unwrap()
    }

    /// A removal is incomplete while a location's check is running, even with nothing
    /// indexed on it, and its entry says `checking` there.
    #[test]
    fn a_removal_is_incomplete_while_a_locations_check_is_running() {
        let checking = [location(0, Some(Bound::Checking))];
        let sample = sample_removal(camera(), &checking, Some(Some(false)), true).unwrap();
        assert!(!sample.complete);
        assert_eq!(sample.footage.locations[0].state, "checking");
        assert!(sample.footage.at_least);
        // The check over, with nothing left: complete.
        let sample =
            sample_removal(camera(), &[location(0, None)], Some(Some(false)), true).unwrap();
        assert!(sample.complete);
        assert_eq!(sample.footage.locations[0].state, "done");
    }

    /// A removal is incomplete while its pictures are pending (the sweep has not purged the
    /// camera, its picture files are still to be deleted, or the analysis store cannot be read), with its footage
    /// all gone; and while the evidence is not complete.
    #[test]
    fn a_removal_is_incomplete_while_its_pictures_are_pending() {
        let gone = [location(0, None)];
        for (purge, pictures) in [
            (None, "deleting"),
            (Some(None), "deleting"),
            (Some(Some(true)), "waiting"),
        ] {
            let sample = sample_removal(camera(), &gone, purge, true).unwrap();
            assert!(!sample.complete, "{purge:?}");
            assert_eq!(sample.pictures, pictures, "{purge:?}");
            assert_eq!(sample.footage.locations[0].state, "done");
        }
        let done = sample_removal(camera(), &gone, Some(Some(false)), true).unwrap();
        assert!(done.complete);
        assert_eq!(done.pictures, "done");
        assert!(
            !sample_removal(camera(), &gone, Some(Some(false)), false)
                .unwrap()
                .complete
        );
        // Footage left, or a location away, keeps it incomplete too.
        let left = sample_removal(camera(), &[location(2, None)], Some(Some(false)), true).unwrap();
        assert!(!left.complete);
        assert_eq!(left.footage.locations[0].state, "deleting");
        let away = sample_removal(
            camera(),
            &[location(0, Some(Bound::Away))],
            Some(Some(false)),
            true,
        )
        .unwrap();
        assert!(!away.complete);
        assert_eq!(away.footage.locations[0].state, "away");
    }
}

#[cfg(test)]
mod health_cadence_tests {
    use super::*;

    fn health(main: &str, reason: Option<&str>, picture_us: i64) -> Health {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../sw-api/fixtures/health.json")).unwrap();
        let mut value = fixture["value"].clone();
        value["streams"]["main"]["state"] = main.into();
        value["streams"]["main"]["offline_reason"] = reason.into();
        value["streams"]["main"]["last_picture_us"] = picture_us.into();
        serde_json::from_value(value).unwrap()
    }

    /// A package analysis could not move to is published as soon as it is known, and once it no longer stands.
    #[test]
    fn a_failed_update_is_a_transition() {
        let mut failed = health("live", None, 1_000);
        let before = failed.clone();
        failed.analysis.as_mut().unwrap().failed_update = Some("m@2".into());
        assert!(health_transition(&before, &failed) && health_transition(&failed, &before));
        assert!(!health_transition(&failed, &failed.clone()));
    }

    /// An offline stream whose reason changes is published at once, as a state change is; the same
    /// state and reason with new figures waits for the metrics schedule.
    #[test]
    fn a_changed_offline_reason_is_a_transition() {
        let timed_out = health("offline", Some("timed_out"), 1_000);
        assert!(health_transition(
            &timed_out,
            &health("offline", Some("refused"), 1_000)
        ));
        assert!(health_transition(&health("live", None, 1_000), &timed_out));
        assert!(!health_transition(
            &timed_out,
            &health("offline", Some("timed_out"), 2_000)
        ));
    }
}

#[cfg(test)]
mod camera_detection_tests {
    use super::*;

    struct NoSecrets;
    impl SecretStore for NoSecrets {
        fn get(&self, _: &str) -> Result<(String, String)> {
            Err(anyhow::anyhow!("none"))
        }
    }

    /// 31 December 2026: the first health of a run was published before what the last one knew was read, so after every
    /// restart a camera that detects by itself counted as one that had never sent a detection.
    #[tokio::test]
    async fn a_restart_remembers_that_a_camera_has_sent_detections() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().canonicalize().unwrap().join("data");
        {
            use std::os::unix::fs::DirBuilderExt;
            let mut private = std::fs::DirBuilder::new();
            private.mode(0o700).create(&data).unwrap();
        }
        let api = sw_serve::Server::bind(
            &data,
            &data.join("control.sock"),
            std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
            None,
        )
        .await
        .unwrap();
        let mut control = Control::open(&data).unwrap();
        let camera = Id::try_from("00000000-0000-4000-8000-000000000001".to_owned()).unwrap();
        let mut owner =
            |f: &mut dyn FnMut(&mut sw_control::Authorized<'_>) -> sw_control::Result<()>| {
                control
                    .authorized(Credential::Owner, "unix", |a| f(a))
                    .unwrap();
            };
        owner(&mut |a| {
            let body = serde_json::json!({"name": "Gate", "enabled": true, "endpoints": {"main": "rtsp://127.0.0.1:9/main", "sub": null}, "settings": {"main": [], "sub": []}});
            let made = sw_control::Condition::Create;
            a.put_resource(ResourceKind::Camera, &camera, made, body)
                .map(|_| ())
        });
        let legacy = Database::open(&data).unwrap();
        let settings = legacy.load().unwrap().server;
        let health = |engine: &mut Engine| {
            let read =
                |a: &mut sw_control::Authorized<'_>| a.resource(ResourceKind::Health, &camera);
            let item = engine.control.read(Credential::Owner, "unix", read);
            serde_json::from_value::<Health>(item.unwrap().value).unwrap()
        };
        let mut engine = Engine::new(&data, settings.clone(), api.recorder()).unwrap();
        engine.poll(&data, &legacy, &NoSecrets).await.unwrap();
        let mut sent = health(&mut engine);
        let known = sw_api::TimeUs::try_from(1_800_000_000_000_000i64).unwrap();
        sent.camera_detection.as_mut().unwrap().last_detection_us = Some(known);
        engine.finish().await.unwrap();
        drop(engine);
        owner(&mut |a| a.publish_health(BTreeMap::from([(camera.clone(), sent.clone())])));

        let mut engine = Engine::new(&data, settings, api.recorder()).unwrap();
        engine.poll(&data, &legacy, &NoSecrets).await.unwrap();
        let now = health(&mut engine).camera_detection.unwrap();
        assert_eq!(now.last_detection_us.map(i64::from), Some(i64::from(known)));
        engine.finish().await.unwrap();
    }
}
