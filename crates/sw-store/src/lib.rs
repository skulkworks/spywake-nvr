//! Single-writer video archive. Disk I/O runs on independent stream workers.
#![deny(missing_docs)]
macro_rules! ensure {
    ($ok:expr, $message:literal $(,)?) => {
        if !($ok) {
            return Err(crate::Error::State($message));
        }
    };
}
pub mod drive;
mod error;
mod index;
mod mp4;
mod playback;
mod reader;
#[cfg(any(test, feature = "test-fixtures"))]
pub use reader::fake_sound;
pub use reader::{
    ArchiveReader, CoveragePage, DecodeCost, ExportLimits, ExportPart, ExportStream, Extension,
    Footage, IndexReader, Playback, PlaybackItem, Position, RecordingRange, RunCursor, SoundFit,
    SoundPart, StreamFigures, Travel, join_ranges,
};
mod estimate;
pub use estimate::{Limits, Proposal, StreamEstimate};
mod retention;
mod runs;
pub use runs::Run;
pub mod sound;
mod sound_mp4;
mod soundtrack;
mod store;
mod track;
mod volume;
pub use error::{Error, Result};
pub use mp4::MuxError;
pub use track::{TrackPicture, TrackWriter};
pub use volume::{VolumeId, initialize};

/// Test builds only (`test-fixtures`): pauses storage worker filesystem calls under `root` until the guard drops.
#[cfg(feature = "test-fixtures")]
pub fn stall_root(root: &Path) -> impl Drop {
    volume::stalled(root)
}

use sw_media::{AccessUnit, Parameters, StreamKey, UnitSink};

use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::Ordering, mpsc},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// Locations and limits resolved from the configuration database.
#[derive(Clone)]
pub struct Config {
    /// Dedicated directory on the footage drive.
    pub root: PathBuf,
    /// Expected volume marker. None keeps an uninitialized external location offline.
    pub volume: Option<VolumeId>,
    /// SQLite index file.
    pub index: PathBuf,
    /// Space target for retained footage. The newest hour is protected.
    pub quota_bytes: Option<u64>,
    /// Rotate at the first keyframe after this duration.
    pub segment_seconds: i64,
    /// Maximum age in days, per stream. None means space-based retention alone.
    pub retention: BTreeMap<String, Retention>,
    /// Archive names of removed cameras: their `main` and `sub` streams are removing, pruned before any other footage
    /// with no age cutoff and no newest-hour clause. The mark is never lifted.
    pub removing: BTreeSet<String>,
}

/// Unit tests: an archive open made to fail at `step` ("scan", before the index's recent scan; "probe", as the
/// prober would start) for the index whose path has a sibling file named `<index>.fail-<step>`. It fails 200 ms in,
/// as a slow step would, so anything already started has had time to run.
#[cfg(test)]
fn fail_open(cfg: &Config, step: &str) -> Result<()> {
    if cfg
        .index
        .with_added_extension(format!("fail-{step}"))
        .exists()
    {
        thread::sleep(Duration::from_millis(200));
        return Err(Error::State("injected open failure"));
    }
    Ok(())
}

/// Integration tests: a read made to fail at `step` ("stream-bytes", the stream counters) for the index whose path has
/// a sibling file named `<index>.fail-<step>`.
#[cfg(feature = "test-fixtures")]
fn injected_read_failure(cfg: &Config, step: &str) -> Result<()> {
    if cfg
        .index
        .with_added_extension(format!("fail-{step}"))
        .exists()
    {
        return Err(Error::State("injected read failure"));
    }
    Ok(())
}
#[cfg(not(feature = "test-fixtures"))]
fn injected_read_failure(_: &Config, _: &str) -> Result<()> {
    Ok(())
}

/// Integration tests: a read held at `step` ("stream-bytes", in the stream counters' reader, with its connection open,
/// where a query that does not answer would hold it) for as long as a sibling file of the index named `<index>.hold-<step>` exists; the test releases it by
/// deleting the file.
#[cfg(feature = "test-fixtures")]
fn injected_hold(cfg: &Config, step: &str) {
    let hold = cfg.index.with_added_extension(format!("hold-{step}"));
    while hold.exists() {
        thread::sleep(Duration::from_millis(20));
    }
}
#[cfg(not(feature = "test-fixtures"))]
fn injected_hold(_: &Config, _: &str) {}

/// Integration tests: the footage prober's opening of the drive fails, where it produces its look,
/// while a sibling file of the index named `<index>.fail-look` exists: with a permission error when the file holds
/// `permission`, otherwise with another error.
#[cfg(feature = "test-fixtures")]
fn injected_look(cfg: &Config) -> Option<std::io::Error> {
    let said = fs::read_to_string(cfg.index.with_added_extension("fail-look")).ok()?;
    Some(if said.trim() == "permission" {
        std::io::ErrorKind::PermissionDenied.into()
    } else {
        std::io::Error::other("injected look failure")
    })
}
#[cfg(not(feature = "test-fixtures"))]
fn injected_look(_: &Config) -> Option<std::io::Error> {
    None
}

/// A snapshot of the indexed recording bytes by stream ([`Archive::stream_bytes`]).
#[derive(Clone, Debug)]
pub struct StreamBytes {
    /// When the read that gave it finished.
    pub taken: Instant,
    /// Bytes by stream; streams with none are left out.
    pub bytes: Arc<BTreeMap<String, u64>>,
}

/// How often the counter reader reads the stream counters.
const COUNTS_LOOK: Duration = Duration::from_secs(1);

/// Start the stream counters' reader: about every second, on a thread of its own, it reads `stream_bytes` from the index
/// on its own read-only connection (opened again after a failure), so a read that does not answer holds only this
/// thread, never the archive or its status. A failed read leaves the last snapshot, which then only ages.
fn counter_reader(cfg: Arc<Config>) -> std::io::Result<drive::Probe<StreamBytes>> {
    let mut db: Option<rusqlite::Connection> = None;
    drive::Probe::spawn("archive-counts", COUNTS_LOOK, move || {
        injected_read_failure(&cfg, "stream-bytes").ok()?;
        if db.is_none() {
            db = index::reader(&cfg.index).ok();
        }
        injected_hold(&cfg, "stream-bytes");
        match store::runtime_limits::stream_bytes(db.as_ref()?) {
            Ok(bytes) => Some(StreamBytes {
                taken: Instant::now(),
                bytes: Arc::new(bytes),
            }),
            Err(_) => {
                db = None;
                None
            }
        }
    })
}

/// Start the footage drive's prober, which looks at once.
fn probe(cfg: Arc<Config>) -> Result<drive::Probe<Space>> {
    let mut counted: Option<Arc<BTreeMap<String, u64>>> = None;
    Ok(drive::Probe::spawn(
        "archive-probe",
        SPACE_LOOK,
        move || {
            // The quarantine folder is listed with the space, so a removal's count never opens the drive, from one
            // opening of the verified directory, so a slow drive's look makes as few calls as it can.
            // Only "not there" means away; any other error is no answer.
            let opened = match injected_look(&cfg) {
                Some(e) => Err(e),
                None => cfg.verified_root(),
            };
            Some(match opened {
                Err(e) => match LookFailure::of_open(&e) {
                    None => Space::Away,
                    Some(failed) => Space::Unanswered(counted.clone(), failed),
                },
                Ok(root) => match volume::space_at(&root) {
                    Ok((free, total)) => {
                        let quarantined = reader::quarantine_counts_at(&root).ok().map(Arc::new);
                        if quarantined.is_some() {
                            counted.clone_from(&quarantined);
                        }
                        Space::Mounted(Looked {
                            free,
                            total,
                            quarantined,
                            drive: drive::identity(&root),
                        })
                    }
                    Err(e) => Space::Unanswered(counted.clone(), LookFailure::of(&e)),
                },
            })
        },
    )?)
}

/// Effective retention for a single stream.
#[derive(Clone, Copy, Default)]
pub struct Retention {
    /// Maximum age, subject to the newest-hour guarantee.
    pub days: Option<u32>,
    /// Stream byte budget, subject to the same guarantee.
    pub bytes: Option<u64>,
}

impl Config {
    fn online(&self) -> bool {
        self.verified_root().is_ok()
    }
}

type Worker = JoinHandle<Result<()>>;
/// The longest a status read waits for a fresh look at the footage drive before it reports the last one.
pub const STATUS_WAIT: Duration = Duration::from_millis(250);
/// How often the footage drive's prober looks at it between status reads.
const SPACE_LOOK: Duration = Duration::from_secs(1);
/// What one look at the footage drive found.
#[derive(Clone, Debug)]
enum Space {
    /// The drive answered that the directory is not there or is not marked as this archive's: it is away.
    Away,
    /// Mounted and marked, with its space.
    Mounted(Looked),
    /// The look got an error other than "not there": the drive did not answer the question, which
    /// is never taken as the drive being away. Carries the quarantine counts of the last look that had them, and what
    /// kind of error it was.
    Unanswered(Option<Arc<BTreeMap<String, u64>>>, LookFailure),
}

/// Why a finished look at the footage drive got no answer about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LookFailure {
    /// The server may not open the directory or read its marker.
    NoPermission,
    /// Any other error than "not there".
    Other,
}

impl LookFailure {
    fn of(e: &std::io::Error) -> Self {
        match e.kind() {
            std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem => {
                LookFailure::NoPermission
            }
            _ => LookFailure::Other,
        }
    }
    /// Why opening a location's directory (checked for its marker) failed: `None` when it is not there or not marked,
    /// which is the drive being away; otherwise the kind of error. Footage and index looks both split errors so.
    pub fn of_open(e: &std::io::Error) -> Option<Self> {
        match e.kind() {
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => None,
            _ => Some(Self::of(e)),
        }
    }
}

/// What a status read takes from the prober's look: whether an answer about the drive stands, why the last finished
/// look failed when it did, and the space when the drive is mounted.
fn look_parts(look: drive::Look<Space>) -> (bool, Option<LookFailure>, Option<Looked>) {
    match look.answer() {
        Some(Space::Away) => (true, None, None),
        Some(Space::Mounted(looked)) => (true, None, Some(looked)),
        Some(Space::Unanswered(_, failed)) => (false, Some(failed), None),
        None => (false, None, None),
    }
}

/// One answered look at a mounted footage drive.
#[derive(Clone, Debug)]
struct Looked {
    free: u64,
    total: u64,
    /// Quarantined files by archive name; `None` when the folder could not be listed.
    quarantined: Option<Arc<BTreeMap<String, u64>>>,
    /// The identity of the filesystem the directory is on; `None` when it could not be read.
    drive: Option<drive::Identity>,
}
/// Runtime archive, owning the writer lock, maintenance and recovery workers.
pub struct Archive {
    overflows: Arc<std::sync::atomic::AtomicU64>,
    core: Arc<Mutex<store::Store>>,
    cfg: Arc<Config>,
    checks: Arc<store::Checks>,
    /// The footage drive's prober: every status read takes its space and whether it is mounted from it, so no status
    /// read waits on a drive that does not answer for more than [`STATUS_WAIT`].
    space: drive::Probe<Space>,
    /// The stream counters' reader ([`Archive::stream_bytes`]); `None` when it could not start. Stopped by the shutdown
    /// and never waited for: it holds only a read connection to the index.
    counts: Option<drive::Probe<StreamBytes>>,
    lanes: BTreeMap<String, (Arc<store::Lane>, Worker)>,
    /// The worker that writes every stream's sound, and what it works for. It ends after the last stream's writer; one
    /// that failed leaves the pictures as they are.
    sounds: Arc<store::SoundWorks>,
    sound_worker: Option<JoinHandle<()>>,
    /// Writers closed while their worker was still in a call that did not answer ([`Archive::close_writer_within`]):
    /// joined once they end, and by the shutdown.
    closing: BTreeMap<String, Worker>,
    stop: Option<mpsc::Sender<()>>,
    workers: Vec<Worker>,
    /// The shutdown has finished: every worker joined and the index committed.
    finished: bool,
    /// The store's deletion mark ([`Archive::mark_deleted`]), set without its lock.
    deleted: Arc<std::sync::atomic::AtomicBool>,
    /// The store's recovery stop, set by the shutdown without its lock.
    recovery_stop: Arc<std::sync::atomic::AtomicBool>,
    _lock: File,
}

/// Operational storage and recovery counters.
#[derive(Clone, Debug, Serialize)]
pub struct StorageStatus {
    /// Configured directory for footage.
    pub footage_path: PathBuf,
    /// Configured frame index file.
    pub index_path: PathBuf,
    /// Available bytes on the index filesystem.
    pub index_free_bytes: Option<u64>,
    /// Current measured rate of successful media writes.
    pub write_bytes_per_second: f64,
    /// Index entries and directory entries examined by recovery.
    pub recovery_entries_examined: u64,
    /// UTC day folders listed so far, by completed stream.
    pub recovery_days_listed: BTreeMap<String, usize>,
    /// Whether the marked footage directory is available.
    pub online: bool,
    /// The footage drive has not answered a look for [`drive::NOT_ANSWERING_AFTER`] or longer; it is reported as not
    /// online meanwhile.
    pub not_answering: bool,
    /// An answer about the drive stands: `online` false then means a look saw it not mounted (or not marked), while
    /// without one (no look has answered yet, or the drive does not answer) it means only that nothing is known.
    #[serde(skip)]
    pub answered: bool,
    /// The last finished look got an error other than "not there", and of which kind; `None`
    /// when it answered, or before any look has finished.
    #[serde(skip)]
    pub look_failed: Option<LookFailure>,
    /// The quarantined files by archive name at the drive's last answered look; `None` without one, or when the
    /// quarantine folder could not be listed (never listed on the reader's thread).
    #[serde(skip)]
    pub quarantined: Option<Arc<BTreeMap<String, u64>>>,
    /// Indexed recording bytes.
    pub used_bytes: u64,
    /// Available bytes on the recording filesystem.
    pub free_bytes: Option<u64>,
    /// Size of the recording filesystem, measured with the free bytes.
    pub total_bytes: Option<u64>,
    /// The identity of the recording filesystem, read with the free bytes: `None` while they are unknown, or when
    /// it could not be read.
    #[serde(skip)]
    pub drive: Option<drive::Identity>,
    /// Estimated recording capacity at the recent write rate.
    pub days_at_current_rate: Option<f64>,
    /// Total SQLite file and WAL size.
    pub index_bytes: u64,
    /// Streams awaiting or undergoing the startup check.
    pub recovery_pending: u64,
    /// A full listing of the footage is still to finish, as after the index was created or rebuilt: until it has,
    /// the index may lack older footage the volume holds.
    pub recovery_walk: bool,
    /// The volume came back (or the index asked for a fresh listing) and the check that follows has not finished:
    /// until it has, the index may lack footage the volume holds.
    pub remount_check: bool,
    /// Completed streams.
    pub recovery_completed: usize,
    /// Unreadable or foreign files skipped during the check.
    pub recovery_skipped: u64,
    /// Successful media writes including fragment headers.
    pub bytes_written: u64,
    /// Media writes for which the filesystem reported ENOSPC.
    pub enospc: u64,
    /// Failed storage operations.
    pub storage_errors: u64,
    /// Number of storage queue overruns.
    pub queue_overflows: u64,
    /// Blocks of sound that weren't recorded because the drive was slow or refused them.
    pub sound_dropped: u64,
}

impl Archive {
    /// Persist the startup recovery floors, then start the archive workers.
    pub fn open(cfg: Config) -> Result<Self> {
        ensure!(
            (1..=86400).contains(&cfg.segment_seconds),
            "invalid segment target"
        );
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(cfg.index.with_added_extension("writer-lock"))?;
        fs2::FileExt::try_lock_exclusive(&lock)?;
        let cfg = Arc::new(cfg);
        let mut store = store::Store::open(cfg.clone())?;
        #[cfg(test)]
        fail_open(&cfg, "scan")?;
        let heads = store.start_recent_scan()?;
        let stop_flag = store.recovery_stop.clone();
        let deleted = store.deleted.clone();
        let recovery_stop = store.recovery_stop.clone();
        let rescan = store.rescan_requested.clone();
        let checks = store.checks.clone();
        // The startup check is owed from before the archive is returned, so no status read finds the footage all
        // listed before the check has found what is on disk.
        let opened = checks.ask();
        let core = Arc::new(Mutex::new(store));
        let (retry, ticks) = mpsc::channel();
        let checker = core.clone();
        let check_count = checks.clone();
        // Every fallible step is done before the first worker starts, and the workers wait idle until the archive
        // owns them: a failed open leaves nothing running and has touched no drive.
        let (start_recovery, recovery_gate) = mpsc::channel::<()>();
        let recovery = thread::Builder::new()
            .name("archive-recovery".into())
            .spawn(move || {
                if recovery_gate.recv().is_err() {
                    return Ok(());
                }
                store::check_on_ticks(&checker, heads, opened, &stop_flag, &check_count, ticks)
            })?;
        let mut idle = vec![(start_recovery, recovery)];
        let (stop, rx) = mpsc::channel();
        let db = core.clone();
        let volume = cfg.clone();
        let looks = checks.clone();
        let (start_maintenance, maintenance_gate) = mpsc::channel::<()>();
        let maintenance = thread::Builder::new()
            .name("archive-maintenance".into())
            .spawn(move || {
                if maintenance_gate.recv().is_err() {
                    return Ok(());
                }
                // The volume's first look is here, not on the caller's thread: opening an archive never touches its
                // drive, so a drive that does not answer holds this thread and never the opener. Until it has
                // looked, the startup check asked for above is owed anyway.
                let mut was_online = volume.online();
                looks.seen(was_online);
                let mut ticks = 0;
                while matches!(
                    rx.recv_timeout(Duration::from_secs(1)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ) {
                    #[cfg(feature = "test-fixtures")]
                    if volume.root.join("fixture-stop-maintenance").is_file() {
                        return Err(Error::State("injected maintenance worker exit"));
                    }
                    if let Err(e) = store::maintain(&db) {
                        db.lock()
                            .map_err(|_| Error::State("archive lock poisoned"))?
                            .stats
                            .storage_errors += 1;
                        if ticks % 60 == 0 {
                            eprintln!("archive maintenance: {e}");
                        }
                    }
                    ticks += 1;
                    let online = volume.online();
                    if online && (!was_online || rescan.swap(false, Ordering::Relaxed)) {
                        // Counted before it is asked for, and before the return is marked seen: a status read in
                        // between finds the check owed either way.
                        let generation = looks.ask();
                        let _ = retry.send(store::ScanRequest::Remounted(generation));
                    } else if ticks % 60 == 0 {
                        let _ = retry.send(store::ScanRequest::Retry);
                    }
                    looks.seen(online);
                    was_online = online;
                }
                Ok(())
            });
        let stopped = |idle: Vec<(mpsc::Sender<()>, Worker)>| {
            for (gate, worker) in idle {
                drop(gate);
                let _ = worker.join();
            }
        };
        match maintenance {
            Ok(worker) => idle.push((start_maintenance, worker)),
            Err(e) => {
                stopped(idle);
                return Err(e.into());
            }
        }
        // The prober is the last to start: it looks at the drive at once.
        #[cfg(test)]
        let injected = fail_open(&cfg, "probe");
        #[cfg(not(test))]
        let injected = Ok(());
        let space = match injected.and_then(|()| probe(cfg.clone())) {
            Ok(space) => space,
            Err(e) => {
                stopped(idle);
                return Err(e);
            }
        };
        // The stream counters' reader: optional, so one that cannot start leaves only the
        // status's per-camera figures unknown.
        let counts = match counter_reader(cfg.clone()) {
            Ok(counts) => Some(counts),
            Err(e) => {
                eprintln!(
                    "the stream counters of {} are not read: {e}",
                    cfg.index.display()
                );
                None
            }
        };
        let sounds = Arc::new(store::SoundWorks::default());
        let (works, db) = (sounds.clone(), core.clone());
        let sound_worker = thread::Builder::new()
            .name("archive-sound".into())
            .spawn(move || store::sound::run(&works, &db))
            .map_err(|e| eprintln!("no sound is recorded into {}: {e}", cfg.root.display()))
            .ok();
        // Owned now: the workers start. The maintenance worker comes first, as before: when it exits, the recovery
        // worker its ticks drive ends too, and [`Archive::failed_worker`] names the first that ended in this order.
        let workers = idle
            .into_iter()
            .rev()
            .map(|(gate, worker)| {
                let _ = gate.send(());
                worker
            })
            .collect();
        Ok(Self {
            core,
            cfg,
            checks,
            lanes: BTreeMap::new(),
            sounds,
            sound_worker,
            closing: BTreeMap::new(),
            space,
            counts,
            overflows: Default::default(),
            stop: Some(stop),
            workers,
            finished: false,
            deleted,
            recovery_stop,
            _lock: lock,
        })
    }

    /// Start one ordered writer for an independent camera stream.
    pub fn writer(&mut self, key: &StreamKey, incident: bool) -> Result<Writer> {
        let name = key.to_string();
        ensure!(self.stop.is_some(), "archive already stopped");
        ensure!(
            !self.lanes.contains_key(&name),
            "stream already has a writer"
        );
        // A stream whose last writer closed late stays reserved until that worker has ended.
        self.reap_closing();
        ensure!(
            !self.closing.contains_key(&name),
            "the stream's last writer is still closing: its drive has not answered"
        );
        let lane = Arc::new(store::Lane::new(
            name.as_str().into(),
            self.overflows.clone(),
            self.sounds.clone(),
        ));
        let worker_lane = lane.clone();
        let core = self.core.clone();
        let worker = thread::Builder::new()
            .name(format!("write-{key}"))
            .spawn(move || worker_lane.run(&core))?;
        lane.send(store::Event::Discontinuity(name.clone().into(), 0))?;
        self.sounds.add(lane.clone());
        self.lanes.insert(name.clone(), (lane.clone(), worker));
        Ok(Writer {
            name: name.into(),
            lane,
            incident,
            init: Mutex::default(),
        })
    }

    /// Name of a worker that exited while the archive was still running.
    pub fn failed_worker(&self) -> Option<&str> {
        self.workers
            .iter()
            .chain(self.lanes.values().map(|(_, worker)| worker))
            .find(|worker| worker.is_finished())
            .and_then(|worker| worker.thread().name())
    }

    /// Counts the footage checks this archive has started since it opened ([`CheckWatch`]).
    pub fn check_watch(&self) -> CheckWatch {
        CheckWatch(self.checks.clone())
    }

    /// A status reader that does not own the service or delay its shutdown.
    pub fn status_reader(&self) -> StatusReader {
        StatusReader {
            overflows: self.overflows.clone(),
            core: self.core.clone(),
            cfg: self.cfg.clone(),
            checks: self.checks.clone(),
            space: self.space.clone(),
        }
    }
    /// Snapshot storage and recovery counters.
    pub fn status(&self) -> Result<StorageStatus> {
        self.status_reader().status()
    }
    /// The last snapshot of the indexed recording bytes by stream (`<archive name>/main` or `/sub`; streams with none
    /// left out) and when it was taken. Taken by the archive's counter reader on a connection
    /// of its own, about every second; this only reads what it last published, with neither the archive's lock nor
    /// any wait. `None` before its first snapshot, while a read has gone [`drive::NOT_ANSWERING_AFTER`] without an
    /// answer, or when the reader could not start.
    pub fn stream_bytes(&self) -> Option<StreamBytes> {
        self.counts.as_ref()?.last().answer()
    }
    /// Latest indexed server time for anchoring a new ingest process.
    pub fn timeline_floor(&self, key: &StreamKey) -> Result<Option<i64>> {
        self.core
            .lock()
            .map_err(|_| Error::State("archive lock poisoned"))?
            .timeline_floor(&key.to_string())
    }

    /// Find the latest indexed keyframe at or before a server timestamp, including the current batch.
    pub fn keyframe_before(&self, key: &StreamKey, at: i64) -> Result<Option<i64>> {
        Ok(self.reader().keyframe_before(key, at)?.map(|p| p.wall_us))
    }

    /// Return continuous intervals intersecting a half-open time range.
    pub fn coverage(&self, key: &StreamKey, start: i64, end: i64) -> Result<Vec<(i64, i64)>> {
        self.reader().coverage(key, start, end)
    }
    /// Cloneable read handle for API workers and playback sessions.
    pub fn reader(&self) -> ArchiveReader {
        ArchiveReader {
            core: Some(self.core.clone()),
            cfg: self.cfg.clone(),
        }
    }

    /// Assemble a keyframe-aligned MP4 from indexed samples and the active fragment.
    pub fn export(&self, key: &StreamKey, start: i64, end: i64, out: &Path) -> Result<u64> {
        let name = key.to_string();
        let mut reader = index::reader(&self.cfg.index)?;
        let tx = reader.transaction()?;
        let recent = self.snapshot_recent(&name, &tx)?;
        let groups = playback::plan(&tx, &self.cfg.root, &name, start, end, recent)?;
        tx.commit()?;
        playback::write(groups, &mut reader, &self.cfg, out)
    }

    fn snapshot_recent(
        &self,
        name: &str,
        tx: &rusqlite::Transaction<'_>,
    ) -> Result<playback::Recent> {
        let store = self
            .core
            .lock()
            .map_err(|_| Error::State("archive lock poisoned"))?;
        tx.query_row("SELECT id FROM recovery", [], |_| Ok(()))?;
        Ok(store.recent.get(name).cloned().unwrap_or_default())
    }

    /// Drain all accepted pictures and checkpoint the index. Shutdown is idempotent.
    pub fn shutdown(&mut self) -> Result<()> {
        self.shutdown_until(None).map(|_| ())
    }

    /// The archive's location was deleted while the archive is still retiring on a drive that does not answer:
    /// from now on it writes and unlinks nothing on that drive. A call already past its check
    /// finishes; every later segment write, creation, truncation, removal and quarantine is refused. Needs no lock, so
    /// a worker stuck on the drive cannot hold it up.
    pub fn mark_deleted(&self) {
        self.deleted
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// [`Archive::shutdown`], waiting at most `wait` for the workers to end: `Ok(true)` once the archive is shut
    /// down; `Ok(false)` while a worker is still in a call that has not answered (a drive that does not answer), with
    /// every worker told to stop. The archive then stays open, its writer lock held so no other archive opens on its
    /// index, and a later call finishes the shutdown once the workers have ended. Dropping it waits for them.
    pub fn shutdown_within(&mut self, wait: Duration) -> Result<bool> {
        self.shutdown_until(Some(Instant::now() + wait))
    }

    fn shutdown_until(&mut self, deadline: Option<Instant>) -> Result<bool> {
        if self.finished {
            return Ok(true);
        }
        if self.stop.is_some() {
            // Not through the coordinator, which a worker may hold.
            self.recovery_stop.store(true, Ordering::Relaxed);
            self.stop.take();
            self.space.stop();
            if let Some(counts) = &self.counts {
                counts.stop();
            }
            for (lane, _) in self.lanes.values() {
                lane.shutdown();
            }
            // A retiring archive's writers keep their streams' keys until they join, with those already closing, so
            // the stream stays reserved ([`Archive::stream_alive`]) and no other archive starts its writer while
            // this one may still write.
            for (name, (_, worker)) in std::mem::take(&mut self.lanes) {
                self.closing.insert(name, worker);
            }
            self.sounds.stop();
        }
        // The drive's prober counts as one of the archive's workers until it ends: a look that is
        // still stuck on the drive keeps the archive, and with it its lock, from finishing.
        // So does the worker of sound: what it still writes is the end of what those streams recorded.
        let pictures = self.workers.iter().chain(self.closing.values());
        let ended = ended_by(pictures, &self.space, deadline)
            && ended_by(self.sound_worker.iter(), &self.space, deadline);
        if !ended {
            return Ok(false);
        }
        self.finished = true;
        let mut failed = None;
        let closing = std::mem::take(&mut self.closing).into_values();
        for worker in self.workers.drain(..).chain(closing) {
            if let Err(e) = worker
                .join()
                .unwrap_or(Err(Error::State("archive worker panicked")))
            {
                failed = Some(e);
            }
        }
        if let Some(worker) = self.sound_worker.take()
            && worker.join().is_err()
        {
            eprintln!("the archive's sound worker failed");
        }
        self.core
            .lock()
            .map_err(|_| Error::State("archive lock poisoned"))?
            .finish()?;
        failed.map_or(Ok(()), Err)?;
        Ok(true)
    }
}

/// Waits until every worker and the drive's prober have ended, or `deadline` has passed (never, without one); whether
/// they all ended.
fn ended_by<'a, W: 'a, T: Clone>(
    workers: impl Iterator<Item = &'a JoinHandle<W>> + Clone,
    probe: &drive::Probe<T>,
    deadline: Option<Instant>,
) -> bool {
    loop {
        if workers.clone().all(JoinHandle::is_finished) && probe.ended() {
            return true;
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            return false;
        }
        thread::sleep(Duration::from_millis(10));
    }
}
impl Drop for Archive {
    fn drop(&mut self) {
        if let Err(e) = self.shutdown() {
            eprintln!("archive shutdown: {e}");
        }
    }
}

/// Counts the footage checks an archive has asked for since it opened: one starts when its volume comes back or its
/// index asks for a fresh listing, and can bring older footage into the index. A reader that took evidence from the
/// index (such as the earliest footage) can tell from a changed count, without waiting for a status read, that the
/// evidence no longer stands.
#[derive(Clone)]
pub struct CheckWatch(Arc<store::Checks>);

impl CheckWatch {
    /// The checks asked for so far.
    pub fn started(&self) -> u64 {
        self.0.asked()
    }

    /// Runs `f` with the checks asked for so far, and starts no check until it returns: a check due meanwhile waits
    /// for it. A reader that commits on evidence while the count is unchanged does so inside it.
    pub fn hold<T>(&self, f: impl FnOnce(u64) -> T) -> T {
        self.0.hold(f)
    }

    /// Every check asked for has finished: none is queued or running. A reader commits on evidence only when this
    /// holds inside [`CheckWatch::hold`] too.
    pub fn settled(&self) -> bool {
        self.0.settled()
    }
}

#[cfg(feature = "test-fixtures")]
impl CheckWatch {
    /// A watch of no archive's checks (a test's).
    pub fn detached() -> Self {
        CheckWatch(Arc::default())
    }

    /// Counts a check as started, as the maintenance worker does before it asks for one, and returns its generation
    /// (a test's seam).
    pub fn start_check(&self) -> u64 {
        self.0.ask()
    }

    /// Records that the check of generation `covers` has finished (a test's seam).
    pub fn finish_check(&self, covers: u64) {
        self.0.finished(covers);
    }
}

impl std::fmt::Debug for CheckWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("CheckWatch").field(&self.started()).finish()
    }
}

/// Read-only handle for the local status endpoint.
#[derive(Clone)]
pub struct StatusReader {
    overflows: Arc<std::sync::atomic::AtomicU64>,
    core: Arc<Mutex<store::Store>>,
    cfg: Arc<Config>,
    checks: Arc<store::Checks>,
    space: drive::Probe<Space>,
}
impl StatusReader {
    /// Counts the footage checks this archive has started since it opened ([`CheckWatch`]), as
    /// [`Archive::check_watch`]: without the archive's lock.
    pub fn check_watch(&self) -> CheckWatch {
        CheckWatch(self.checks.clone())
    }
    /// The quarantine counts of the last look that listed them, whatever the drive has done since, without waiting
    /// for anything: for an answer given without a fresh look.
    pub fn cached_quarantined(&self) -> Option<Arc<BTreeMap<String, u64>>> {
        match self.space.kept()? {
            Space::Mounted(looked) => looked.quarantined,
            Space::Unanswered(counted, _) => counted,
            Space::Away => None,
        }
    }

    /// Whether the prober already knows this location is away or unreadable, without touching the drive.
    /// `false` while the first look is still pending or the last look found the directory mounted.
    pub fn known_unavailable(&self) -> bool {
        matches!(
            self.space.last(),
            drive::Look::NotAnswering
                | drive::Look::Answered(Space::Away | Space::Unanswered(_, _))
        )
    }

    /// Snapshot storage counters. Free space is unavailable while the drive is absent.
    pub fn status(&self) -> Result<StorageStatus> {
        // From the drive's prober, never from the drive itself: a drive that does not answer holds this read for at
        // most STATUS_WAIT and then shows as not answering, while the index and counters below are read as ever.
        let look = self.space.fresh(STATUS_WAIT);
        let not_answering = matches!(look, drive::Look::NotAnswering);
        let (answered, look_failed, space) = look_parts(look);
        let quarantined = space.as_ref().and_then(|l| l.quarantined.clone());
        let drive = space.as_ref().and_then(|l| l.drive);
        let space = space.map(|l| (l.free, l.total));
        let free = space.map(|v| v.0);
        // Read after the volume: a volume found back before the maintenance worker has seen it is owed its check.
        let check_owed = self.checks.owed(free.is_some());
        let index_free_bytes = self
            .cfg
            .index
            .parent()
            .and_then(|p| fs2::available_space(p).ok());
        let index_bytes = [self.cfg.index.clone(), {
            let mut p = self.cfg.index.as_os_str().to_owned();
            p.push("-wal");
            p.into()
        }]
        .iter()
        .filter_map(|p| fs::metadata(p).ok())
        .map(|m| m.len())
        .sum();
        let db = self
            .core
            .lock()
            .map_err(|_| Error::State("archive lock poisoned"))?;
        let (used, pending, walk) = db.usage()?;
        let s = &db.stats;
        let budget = free.map(|free| {
            db.quota_bytes
                .unwrap_or(u64::MAX)
                .min(used.saturating_add(free))
        });
        Ok(StorageStatus {
            footage_path: self.cfg.root.clone(),
            index_path: self.cfg.index.clone(),
            index_free_bytes,
            write_bytes_per_second: db.write_rate(),
            recovery_entries_examined: db.examined.load(Ordering::Relaxed),
            recovery_days_listed: s.recovery_days_listed.clone(),
            online: free.is_some(),
            not_answering,
            answered,
            look_failed,
            quarantined,
            used_bytes: used,
            free_bytes: free,
            total_bytes: space.map(|v| v.1),
            drive,
            days_at_current_rate: budget
                .filter(|_| db.write_rate() > 0.)
                .map(|n| n as f64 / db.write_rate() / 86400.),
            index_bytes,
            recovery_pending: pending,
            recovery_walk: walk,
            remount_check: check_owed,
            recovery_completed: s.recovery_days_listed.len(),
            recovery_skipped: s.recovery_files_skipped,
            bytes_written: s.bytes,
            enospc: s.enospc,
            storage_errors: s.storage_errors,
            sound_dropped: s.sound_dropped,
            queue_overflows: self.overflows.load(Ordering::Relaxed),
        })
    }
}

type CachedInit = Option<(Arc<Parameters>, Arc<Vec<u8>>)>;
/// Nonblocking input for one storage worker.
pub struct Writer {
    name: Arc<str>,
    lane: Arc<store::Lane>,
    incident: bool,
    init: Mutex<CachedInit>,
}
impl Writer {
    /// Seal the current segment on loss, disconnection or incident end.
    pub fn discontinuity(&self) -> Result<()> {
        self.lane
            .send(store::Event::Discontinuity(self.name.clone(), 0))
    }
    /// The stream's next block of sound, by the clock of its pictures. It is recorded where pictures are, whether they
    /// come before it or after it, so a block may be given at any time. This never waits and never fails: sound that
    /// can't be kept is left out.
    pub fn sound(&self, unit: sw_media::SoundUnit) {
        self.lane.sound.push(unit);
    }
    /// Let go of sound from before a time that waits for its pictures: none that old can come any more. What belongs to
    /// pictures already given stays. Like [`Writer::sound`] it never waits for the drive.
    pub fn forget_sound(&self, before_us: i64) {
        self.lane.forget_sound(before_us);
    }
    /// Whether the segments this writer starts are incident footage.
    pub fn incident(&self) -> bool {
        self.incident
    }
    /// Changes whether the pictures pushed from now on are incident footage, as a stream's recording mode changes in
    /// place. A segment keeps the class it was started with: the open one ends at the next key pushed, and that
    /// key starts a segment of the new class, with no gap between them.
    pub fn set_incident(&mut self, incident: bool) {
        self.incident = incident;
    }
}
impl UnitSink for Writer {
    type Error = Error;
    fn push(&self, u: AccessUnit) -> Result<()> {
        let mut cache = self
            .init
            .lock()
            .map_err(|_| Error::State("writer lock poisoned"))?;
        if cache
            .as_ref()
            .is_none_or(|(p, _)| !Arc::ptr_eq(p, &u.parameters))
        {
            let p = u.parameters;
            let init = mp4::init(&p.sample_entry, p.width, p.height)?;
            *cache = Some((p, Arc::new(init)));
        }
        let init = cache
            .as_ref()
            .ok_or(Error::State("missing decoder configuration"))?
            .1
            .clone();
        self.lane.send(store::Event::Frame(
            self.name.clone(),
            store::Frame {
                sequence: u.sequence,
                wall: u.wall_us,
                pts: u.camera_tick,
                nominal: u.nominal_ticks,
                incident: self.incident,
                key: u.key,
                data: u.data,
                init,
            },
        ))
    }
}

#[cfg(test)]
mod sound_tests;
#[cfg(test)]
mod tests;
