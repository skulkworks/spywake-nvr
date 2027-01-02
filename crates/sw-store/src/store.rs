//! SQLite coordinator and per-stream writer state.
#[cfg(test)]
pub(crate) mod holds;
mod lane;
#[cfg(test)]
mod measure;
mod recovery;
pub(crate) mod runtime_limits;
mod segment;
pub(crate) mod select;
pub(crate) mod sound;
mod space;
use crate::mp4::{RATE, Sample};
use crate::playback::{Payload, Picture, Recent, Tail};
use crate::{
    Config,
    index::{self, Row},
    retention::{Rate, ReclaimDelay},
};
use crate::{Error, Result};
pub(super) use lane::Lane;
pub(super) use recovery::{ScanRequest, check_on_ticks};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
pub(crate) use sound::{RecentSound, SoundLane, SoundWorks};
pub(super) use space::maintain;
use std::sync::atomic::Ordering::SeqCst;
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    fs::File,
    io::{self, IoSlice, Write},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use time::OffsetDateTime;

pub struct Frame {
    pub sequence: u64,
    pub pts: i64,
    pub wall: i64,
    pub incident: bool,
    pub key: bool,
    pub data: bytes::Bytes,
    pub init: Arc<Vec<u8>>,
    pub nominal: u32,
}
pub enum Event {
    Maintenance,
    Frame(Arc<str>, Frame),

    Discontinuity(Arc<str>, u64),
}
#[derive(Clone, Default, Serialize)]
pub struct Stats {
    pub frames: u64,
    pub recovery_files_skipped: u64,
    pub recovery_days_listed: std::collections::BTreeMap<String, usize>,

    pub index_batch_commits: u64,

    pub bytes: u64,
    pub payload_bytes: u64,
    pub packet_loss: u64,

    pub timestamp_ties: u64,

    pub storage_errors: u64,
    pub evictions: u64,
    pub gaps: u64,

    pub volume_bytes: u64,
    pub min_available_bytes: Option<u64>,
    pub recent_peak_bytes_per_second: u64,
    pub reserve_bytes: u64,
    pub attainable_free_target_bytes: u64,
    pub max_reserve_bytes: u64,
    pub enospc: u64,
    pub write_retries: u64,
    pub successful_write_retries: u64,
    pub reclaim_delays: u64,
    pub short_reserve_checks: u64,
    /// Blocks of sound that weren't recorded: the drive was slow or refused them.
    pub sound_dropped: u64,
}
/// The footage appends' gate. Each append holds `appends` for reading while it checks `generation`
/// and writes. A failed index commit invalidates every open segment by moving `generation` on, without a lock, so it
/// never waits under the coordinator for an append stuck on a drive that does not answer; an append still in flight
/// from before finishes on its own, and recovery takes `appends` for writing, outside the coordinator, before it
/// touches a file, so it never works on a file such an append is still writing.
#[derive(Default)]
pub(crate) struct Gate {
    appends: std::sync::RwLock<()>,
    /// The same for sound, apart, so that a write of sound never holds up an append.
    sounds: std::sync::RwLock<()>,
    generation: std::sync::atomic::AtomicU64,
}
impl Gate {
    pub(crate) fn generation(&self) -> u64 {
        self.generation.load(SeqCst)
    }
    /// Waits for every append that is in flight to finish; later ones see the current generation.
    pub(crate) fn settle(&self) -> Result<()> {
        drop(
            self.appends
                .write()
                .map_err(|_| Error::State("storage gate poisoned"))?,
        );
        Ok(())
    }
}

struct Segment {
    format_id: i64,
    generation: u64,
    gate: Arc<Gate>,
    /// The store's [`Store::deleted`], checked before each append.
    deleted: Arc<std::sync::atomic::AtomicBool>,
    file: File,
    id: i64,
    path: PathBuf,
    /// The path below the footage directory.
    rel: PathBuf,
    wall: i64,
    /// How far its pictures reach, by the camera's times (without `wall_offset`).
    covered: i64,
    rtp: i64,
    bytes: u64,
    init: Arc<Vec<u8>>,
    seq: u32,
    pending: Vec<(Frame, u32)>,
    pending_bytes: usize,
    payload_written: u64,
    sequence_bias: u64,
    stream: Arc<str>,
    pending_since: Instant,
    last_tick: i64,
    wall_offset: i64,
    /// Incident footage: a frame of the other class starts a new segment at its key ([`crate::Writer::set_incident`]).
    incident: bool,
}
pub struct Store {
    gate: Arc<Gate>,
    config: Arc<Config>,
    db: Connection,

    active: HashMap<i64, PathBuf>,
    creating: HashSet<PathBuf>,
    recovering: Option<String>,
    reservations: HashMap<i64, u64>,
    total: u64,
    dirty: HashSet<PathBuf>,
    rollback_floors: HashMap<String, Option<i64>>,
    pub rescan_requested: Arc<std::sync::atomic::AtomicBool>,
    /// The checks the volume's return asked for, and how far they have got ([`Checks`]).
    pub checks: Arc<Checks>,
    pub(super) recent: HashMap<String, Recent>,
    started: Instant,
    rate: Rate,
    saved_rate: Rate,
    reclaim: ReclaimDelay,
    next_age_check: Instant,
    configured_reserve: u64,
    pub(super) quota_bytes: Option<u64>,
    low_space: bool,
    pub examined: Arc<std::sync::atomic::AtomicU64>,
    pub recovery_stop: Arc<std::sync::atomic::AtomicBool>,
    /// The location was deleted while this archive was still retiring: from then on nothing
    /// on its drive is written or unlinked, checked just before each write and unlink.
    pub deleted: Arc<std::sync::atomic::AtomicBool>,
    prune: Arc<std::sync::Mutex<()>>,
    next_ticket: i64,

    commit_ticks: u32,
    pub stats: Stats,

    pending_gaps: HashSet<Arc<str>>,
    /// Streams with an open segment, and a counter that moves whenever that set changes.
    pub(super) recording: HashSet<Arc<str>>,
    pub(super) footage_generation: u64,
    /// The files of sound being written, below the footage directory.
    sounding: HashSet<PathBuf>,
    /// The fragments of sound written since the last commit.
    pub(super) recent_sounds: Vec<RecentSound>,
    /// The next fragment's row. Never used twice while the archive is open, so that a reader can tell what came later.
    pub(super) next_sound: i64,
    /// Sound recorded before these times goes, by camera.
    sound_deleted: Arc<BTreeMap<String, i64>>,
    /// The cameras that were removed.
    sound_removed: Arc<std::collections::BTreeSet<String>>,
    /// One of those changed, or a file of sound was set aside, and the worker hasn't looked yet.
    sound_due: bool,
    /// The last startup or remount check failed and waits for its retry: the footage is not all listed.
    pub(super) check_failing: bool,
}
/// The footage checks the maintenance worker asks for when the volume comes back (or the index asks for a fresh
/// listing), and how far they have got. Such a check can bring older footage into the index, so evidence read before
/// it started no longer stands, and the footage is not all listed until it has finished.
#[derive(Default)]
pub struct Checks {
    /// Checks asked for, counted up before each is asked for: each ask's generation is the count after it.
    requested: std::sync::atomic::AtomicU64,
    /// The highest generation a finished check covered.
    done: std::sync::atomic::AtomicU64,
    /// The volume was mounted at the maintenance worker's last look.
    seen_online: std::sync::atomic::AtomicBool,
    /// Held to count a check, and by [`Checks::hold`]: no check starts while a holder runs.
    gate: std::sync::Mutex<()>,
}
impl Checks {
    /// Counts a check about to be asked for, and returns its generation, which the request carries to the check that
    /// covers it. Waits for any [`Checks::hold`] that is running.
    pub(crate) fn ask(&self) -> u64 {
        let _gate = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        self.requested.fetch_add(1, SeqCst) + 1
    }
    /// Runs `f` with the checks asked for so far, starting none until it returns.
    pub(crate) fn hold<T>(&self, f: impl FnOnce(u64) -> T) -> T {
        let _gate = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        f(self.requested.load(SeqCst))
    }
    /// Records whether the maintenance worker found the volume mounted.
    pub(crate) fn seen(&self, online: bool) {
        self.seen_online.store(online, SeqCst);
    }
    /// The checks asked for so far.
    pub(crate) fn asked(&self) -> u64 {
        self.requested.load(SeqCst)
    }
    /// A check covering the asks up to generation `covers` has finished: the startup check covers the ask made at
    /// open, a remount check its own and every older one. An ask it was not asked for stays owed, whenever it was
    /// counted.
    pub(crate) fn finished(&self, covers: u64) {
        self.done.fetch_max(covers, SeqCst);
    }
    /// Every check asked for has finished: none is queued or running.
    pub(crate) fn settled(&self) -> bool {
        self.requested.load(SeqCst) == self.done.load(SeqCst)
    }
    /// A check is owed: the volume is `online` but the maintenance worker has not seen it come back yet, or a check
    /// asked for has not finished.
    pub(crate) fn owed(&self, online: bool) -> bool {
        (online && !self.seen_online.load(SeqCst))
            || self.requested.load(SeqCst) != self.done.load(SeqCst)
    }
}
impl Store {
    pub(super) fn write_rate(&self) -> f64 {
        self.saved_rate.average(self.started.elapsed().as_secs())
    }
    /// Indexed bytes, streams awaiting the startup check, and whether a full listing of the footage is still to
    /// finish (as after the index was created or rebuilt, or while a failed check waits for its retry).
    pub(super) fn usage(&self) -> Result<(u64, u64, bool)> {
        Ok((
            self.total,
            self.db
                .query_row("SELECT count(*) FROM pending_floors", [], |r| {
                    r.get::<_, i64>(0)
                })?
                .try_into()?,
            self.check_failing
                || self
                    .db
                    .query_row("SELECT walk FROM recovery", [], |r| r.get::<_, bool>(0))?,
        ))
    }
    pub(crate) fn timeline_floor(&self, stream: &str) -> Result<Option<i64>> {
        Ok(self.db.query_row("SELECT end_us FROM segments WHERE stream=? AND end_us IS NOT NULL ORDER BY wall DESC,id DESC LIMIT 1",[stream],|r|r.get(0)).optional()?)
    }
    pub fn open(config: Arc<Config>) -> Result<Self> {
        let db = index::open(&config.index)?;
        if let Some(id) = &config.volume {
            db.execute(
                "INSERT OR IGNORE INTO archive_identity VALUES(1,?)",
                [id.as_str()],
            )?;
            let bound: String =
                db.query_row("SELECT tag FROM archive_identity WHERE id=1", [], |r| {
                    r.get(0)
                })?;
            ensure!(
                bound == id.as_str(),
                "index belongs to a different footage volume"
            );
        }
        db.execute_batch("DROP INDEX IF EXISTS stream_end")?;
        let total = runtime_limits::initialize(&db, &config)?;
        let quota_bytes = config.quota_bytes;
        let next_sound =
            db.query_row("SELECT coalesce(max(id),0)+1 FROM sound_blocks", [], |r| {
                r.get(0)
            })?;
        Ok(Self {
            sounding: HashSet::new(),
            recent_sounds: vec![],
            next_sound,
            sound_deleted: Default::default(),
            sound_removed: Arc::new(config.removing.clone()),
            sound_due: true,
            config,
            active: HashMap::new(),
            creating: HashSet::new(),
            recovering: None,
            reservations: HashMap::new(),
            gate: Default::default(),
            db,

            total,
            configured_reserve: 0,
            quota_bytes,
            dirty: HashSet::new(),
            rollback_floors: HashMap::new(),
            rescan_requested: Default::default(),
            checks: Default::default(),
            recent: HashMap::new(),
            started: Instant::now(),
            rate: Rate::default(),
            saved_rate: Rate::default(),
            reclaim: ReclaimDelay::default(),
            next_age_check: Instant::now(),
            low_space: false,
            examined: Default::default(),
            recovery_stop: Default::default(),
            deleted: Default::default(),
            prune: Default::default(),
            next_ticket: -2,

            commit_ticks: 0,
            stats: Stats::default(),

            pending_gaps: HashSet::new(),
            recording: HashSet::new(),
            footage_generation: 0,
            check_failing: false,
        })
    }
    pub fn start_recent_scan(&mut self) -> Result<index::Heads> {
        let tx = self.db.transaction()?;
        let mut heads = index::Heads::new();
        for stream in index::indexed_streams(&tx)? {
            let head = tx.query_row(
                "SELECT wall,id FROM segments WHERE stream=? ORDER BY wall DESC,id DESC LIMIT 1",
                [&stream],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            heads.insert(stream.clone(), head);
            index::seed_floor(&tx, &stream)?;
        }
        for name in self.config.retention.keys() {
            index::seed_floor(&tx, name)?;
        }
        tx.commit()?;
        Ok(heads)
    }
    fn seal(&mut self, seg: &mut Segment) -> Result<()> {
        if self.active.get(&seg.id) != Some(&seg.path) {
            return Ok(());
        }
        self.batch()?;
        self.db
            .prepare_cached("UPDATE segments SET clean=1 WHERE id=?")?
            .execute([seg.id])?;
        self.active.remove(&seg.id);
        Ok(())
    }
    fn batch(&self) -> Result<()> {
        if self.db.is_autocommit() {
            self.db.execute_batch("BEGIN IMMEDIATE")?;
        }
        Ok(())
    }
    fn commit_tick(&mut self) -> Result<()> {
        self.commit_ticks += 1;
        if self.commit_ticks >= 10 {
            self.commit_ticks = 0;
            self.commit()?;
        }
        Ok(())
    }
    /// The index connection, for a test's own statements (a temporary trigger) outside the writer's batch.
    #[cfg(test)]
    pub(super) fn db_for_test(&self) -> &Connection {
        &self.db
    }
    /// A commit has failed and rolled back, and no commit has succeeded since.
    #[cfg(test)]
    pub(super) fn rolled_back_for_test(&self) -> bool {
        !self.rollback_floors.is_empty()
    }
    #[cfg(test)]
    pub(super) fn commit_for_test(&mut self) -> Result<()> {
        self.commit()
    }
    /// One statement in the writer's batch, then its commit, as retention and recovery write.
    #[cfg(test)]
    pub(super) fn execute_for_test(&mut self, sql: &str) -> Result<()> {
        self.batch()?;
        self.db.execute(sql, [])?;
        self.commit()
    }
    fn commit(&mut self) -> Result<()> {
        if !self.rollback_floors.is_empty() {
            self.batch()?;
            for (stream, floor) in &self.rollback_floors {
                self.db.execute(
                    "INSERT INTO pending_floors(stream,wall) VALUES(?1,?2)
                    ON CONFLICT(stream) DO UPDATE SET wall=min(pending_floors.wall,excluded.wall)",
                    params![stream, floor],
                )?;
            }
        }
        let has_batch = !self.db.is_autocommit();
        if has_batch
            && let Err(e) =
                crate::runs::fold(&self.db).and_then(|()| self.db.execute_batch("COMMIT"))
        {
            // Never the gate's lock here: an append holding it may be stuck on the drive.
            self.gate.generation.fetch_add(1, SeqCst);
            self.reservations.clear();
            self.recent.clear();
            self.recent_sounds.clear();
            self.sounding.clear();
            self.dirty.extend(self.active.drain().map(|(_, path)| path));
            if !self.db.is_autocommit() {
                self.db.execute_batch("ROLLBACK")?;
            }
            // Keep file I/O off the SQLite coordinator even on a failed commit.
            // Persist the earliest affected date on the next successful transaction.
            for path in &self.dirty {
                let relative = path.strip_prefix(&self.config.root)?;
                let Some(stream) = relative.ancestors().nth(2).and_then(|p| p.to_str()) else {
                    continue;
                };
                let wall = relative
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|n| n.split_once('_'))
                    .and_then(|(w, _)| w.parse::<i64>().ok());
                self.rollback_floors
                    .entry(stream.into())
                    .and_modify(|old| *old = old.zip(wall).map(|(a, b)| a.min(b)))
                    .or_insert(wall);
            }
            self.total = self
                .db
                .query_row(
                    "SELECT (SELECT coalesce(sum(bytes),0) FROM segments)+(SELECT coalesce(sum(bytes),0) FROM sounds)",
                    [],
                    |r| r.get::<_, i64>(0),
                )?
                .try_into()?;
            self.dirty.clear();
            return Err(e.into());
        }
        if !self.rollback_floors.is_empty() {
            self.rollback_floors.clear();
            self.rescan_requested
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.recent.retain(|_, segments| {
            segments.retain(|_, tail| {
                tail.written.clear();
                !tail.pending.is_empty()
            });
            !segments.is_empty()
        });
        self.recent_sounds.clear();
        self.stats.index_batch_commits += u64::from(has_batch);
        self.dirty.clear();
        Ok(())
    }
    /// The oldest sealed segment of a removing stream: see [`select::removing`].
    fn oldest_removing(&self, current: i64) -> Result<Option<(i64, String, u64, i64)>> {
        #[cfg(test)]
        if holds::before() {
            return measure::before_oldest_removing(self, current);
        }
        select::removing(&self.db, self.recovering.as_deref(), |id| {
            id == current || self.active.contains_key(&id)
        })
    }
    fn oldest_sealed(
        &self,
        current: i64,
        expires: Option<i64>,
    ) -> Result<Option<(i64, String, u64, i64)>> {
        if let Some(removing) = self.oldest_removing(current)? {
            return Ok(Some(removing));
        }
        select::next(
            &self.db,
            self.recovering.as_deref(),
            |id| id == current || self.active.contains_key(&id),
            expires,
        )
    }
    fn tail(&mut self, s: &Segment) -> &mut Tail {
        self.recent
            .entry(s.stream.to_string())
            .or_default()
            .entry((s.wall, s.path.clone()))
            .or_insert_with(|| Tail {
                format_id: Some(s.format_id),
                ..Default::default()
            })
    }
    fn discard_pending(&mut self, s: &Segment) {
        if let Some(tail) = self
            .recent
            .get_mut(s.stream.as_ref())
            .and_then(|v| v.get_mut(&(s.wall, s.path.clone())))
        {
            tail.pending.clear();
        }
    }
    fn update_rate(&mut self, n: u64) {
        let (peak, reserve) = self.rate.add(self.started.elapsed().as_secs(), n);
        self.stats.recent_peak_bytes_per_second = peak;
        self.stats.reserve_bytes = reserve;
        self.stats.max_reserve_bytes = self.stats.max_reserve_bytes.max(reserve);
    }
    fn owns_path(&self, path: &std::path::Path) -> bool {
        self.creating.contains(path) || self.active.values().any(|p| p == path)
    }
    pub fn finish(&mut self) -> Result<()> {
        self.commit()?;
        self.db.execute_batch("PRAGMA wal_checkpoint(PASSIVE)")?;
        Ok(())
    }
}

struct Access<'a>(&'a std::sync::Mutex<Store>);
impl Access<'_> {
    fn with<T>(&mut self, action: impl FnOnce(&mut Store) -> Result<T>) -> Result<T> {
        let mut core = self
            .0
            .lock()
            .map_err(|_| Error::State("storage coordinator panicked"))?;
        #[cfg(test)]
        let taken = Instant::now();
        let result = action(&mut core);
        // The hold ends when the guard is dropped: the time is read just before that and logged after it, so the
        // log's own work is not part of the hold or done under the lock.
        #[cfg(test)]
        {
            let held = taken.elapsed();
            drop(core);
            holds::record(held);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::{ScanRequest, Store, check_on_ticks, maintain};
    use crate::{
        Archive, StreamKey, index,
        tests::{params, recorded_segment, setup, wait},
    };
    use rusqlite::params;
    use std::sync::{Arc, Mutex};
    use sw_media::StreamKind;

    #[test]
    fn retention_totals_follow_inserts_updates_deletes_and_eight_per_pass() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = crate::tests::setup(dir.path());
        cfg.retention.insert(
            "gate/main".into(),
            crate::Retention {
                days: None,
                bytes: Some(100),
            },
        );
        let mut store = Store::open(Arc::new(cfg)).unwrap();
        let used = |s: &Store| {
            s.db.query_row(
                "SELECT used FROM limits WHERE stream='gate/main'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
        };
        for i in 1..=20 {
            store.db.execute("INSERT INTO segments(stream,path,wall,rtp,bytes,clean,end_us) VALUES('gate/main',?,?,0,10,1,?)",params![format!("gate/main/day/{i}.mp4"),i*4_000_000_000_i64,i*4_000_000_000_i64+100]).unwrap();
        }
        assert_eq!(used(&store), 200);
        store
            .db
            .execute("UPDATE segments SET bytes=20 WHERE id=1", [])
            .unwrap();
        assert_eq!(used(&store), 210);
        store
            .db
            .execute("DELETE FROM segments WHERE id=1", [])
            .unwrap();
        assert_eq!(used(&store), 190);
        // The per-stream figure the status reports is the same counter, kept in the index as well, where another
        // connection reads it once committed.
        assert_eq!(
            super::runtime_limits::stream_bytes(&store.db).unwrap(),
            [("gate/main".to_owned(), 190)].into()
        );
        let other = crate::index::reader(&store.config.index).unwrap();
        assert_eq!(
            super::runtime_limits::stream_bytes(&other).unwrap(),
            [("gate/main".to_owned(), 190)].into()
        );
        drop(other);
        // Filled again from the segments at the next open, whatever an older server left in it.
        store
            .db
            .execute("UPDATE stream_bytes SET used=7", [])
            .unwrap();
        let reopened = Store::open(store.config.clone()).unwrap();
        assert_eq!(
            super::runtime_limits::stream_bytes(&reopened.db).unwrap(),
            [("gate/main".to_owned(), 190)].into()
        );
        drop(reopened);
        store.total = 190;
        let core = Mutex::new(store);
        maintain(&core).unwrap();
        assert_eq!(used(&core.lock().unwrap()), 110);
        maintain(&core).unwrap();
        assert_eq!(used(&core.lock().unwrap()), 100);
    }
    #[test]
    fn recovery_retries_a_failed_remount_reseed() {
        use std::sync::mpsc;
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = crate::tests::setup(dir.path());
        cfg.retention.insert("gate/main".into(), Default::default());
        let mut store = Store::open(Arc::new(cfg)).unwrap();
        let heads = store.start_recent_scan().unwrap();
        let stop = store.recovery_stop.clone();
        let core = Arc::new(Mutex::new(store));
        let runner = core.clone();
        let (send, rx) = mpsc::channel();
        let checks = core.lock().unwrap().checks.clone();
        let opened = checks.ask();
        let worker =
            std::thread::spawn(move || check_on_ticks(&runner, heads, opened, &stop, &checks, rx));
        crate::tests::wait(|| !core.lock().unwrap().stats.recovery_days_listed.is_empty());
        core.lock().unwrap().db.execute_batch("CREATE TEMP TRIGGER fail_reseed BEFORE INSERT ON pending_floors BEGIN SELECT RAISE(FAIL,'fixture'); END").unwrap();
        let remount = core.lock().unwrap().checks.ask();
        send.send(ScanRequest::Remounted(remount)).unwrap();
        crate::tests::wait(|| core.lock().unwrap().stats.storage_errors > 0);
        {
            let mut s = core.lock().unwrap();
            s.db.execute_batch("DROP TRIGGER fail_reseed").unwrap();
            s.stats.recovery_days_listed.clear();
        }
        send.send(ScanRequest::Retry).unwrap();
        crate::tests::wait(|| !core.lock().unwrap().stats.recovery_days_listed.is_empty());
        drop(send);
        worker.join().unwrap().unwrap();
    }
    /// A remount asked before the startup check begins (here asked and queued before the check
    /// worker starts) is not acknowledged by the startup check, which runs on heads read at open. The check stays
    /// owed, and the watch unsettled so a commit on evidence is refused, until the remount check itself finishes.
    #[test]
    fn a_remount_asked_before_the_startup_check_stays_owed_until_its_own_check_finishes() {
        use std::sync::mpsc;
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = crate::tests::setup(dir.path());
        cfg.retention.insert("gate/main".into(), Default::default());
        let mut store = Store::open(Arc::new(cfg)).unwrap();
        let heads = store.start_recent_scan().unwrap();
        let stop = store.recovery_stop.clone();
        let checks = store.checks.clone();
        let opened = checks.ask();
        // The remount check's reseed fails while this trigger is there, so that check stays unfinished.
        store.db.execute_batch("CREATE TEMP TRIGGER fail_reseed BEFORE INSERT ON pending_floors BEGIN SELECT RAISE(FAIL,'fixture'); END").unwrap();
        let core = Arc::new(Mutex::new(store));
        let (send, rx) = mpsc::channel();
        let remount = checks.ask();
        send.send(ScanRequest::Remounted(remount)).unwrap();
        let runner = core.clone();
        let worker_checks = checks.clone();
        let worker = std::thread::spawn(move || {
            check_on_ticks(&runner, heads, opened, &stop, &worker_checks, rx)
        });
        // The startup check has finished and the remount check has failed once.
        crate::tests::wait(|| core.lock().unwrap().stats.storage_errors > 0);
        let watch = crate::CheckWatch(checks.clone());
        assert!(
            checks.owed(false),
            "the startup check acknowledged the remount"
        );
        assert!(!watch.settled());
        assert!(!watch.hold(|_| watch.settled()));
        core.lock()
            .unwrap()
            .db
            .execute_batch("DROP TRIGGER fail_reseed")
            .unwrap();
        send.send(ScanRequest::Retry).unwrap();
        crate::tests::wait(|| !checks.owed(false));
        assert!(watch.settled());
        drop(send);
        worker.join().unwrap().unwrap();
    }
    /// A full walk whose listing failed (the main stream's directory could not be read) and
    /// whose stream then records again before the retry still lists that stream's older footage: rows live ingest
    /// added do not stand for the walk.
    #[test]
    fn a_full_walk_lists_a_stream_that_recorded_again_before_the_retry() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::mpsc;
        let dir = tempfile::tempdir().unwrap();
        // No retention entries, as the server configures the archive: none seeds the stream's listing at open.
        let cfg = setup(dir.path());
        let key = StreamKey::new("gate", StreamKind::Main).unwrap();
        let day = 86_400_000_000i64;
        {
            let mut recording = cfg.clone();
            recording
                .retention
                .insert(key.to_string(), Default::default());
            let mut a = Archive::open(recording).unwrap();
            wait(|| a.status().unwrap().recovery_completed == 1);
            let w = a.writer(&key, false).unwrap();
            for start in [day, day * 2] {
                recorded_segment(&w, start, &params());
            }
            a.shutdown().unwrap();
        }
        // Rebuilt at the next open, while the main stream's directory cannot be read.
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", cfg.index.display()));
        }
        let main = cfg.root.join("gate/main");
        std::fs::set_permissions(&main, std::fs::Permissions::from_mode(0o000)).unwrap();
        let mut store = Store::open(Arc::new(cfg.clone())).unwrap();
        let heads = store.start_recent_scan().unwrap();
        let stop = store.recovery_stop.clone();
        let core = Arc::new(Mutex::new(store));
        let runner = core.clone();
        let (send, rx) = mpsc::channel();
        let checks = core.lock().unwrap().checks.clone();
        let opened = checks.ask();
        let worker =
            std::thread::spawn(move || check_on_ticks(&runner, heads, opened, &stop, &checks, rx));
        wait(|| core.lock().unwrap().stats.storage_errors > 0);
        std::fs::set_permissions(&main, std::fs::Permissions::from_mode(0o755)).unwrap();
        // The stream records again before the retry: live ingest adds a row of its own.
        core.lock()
            .unwrap()
            .db
            .execute(
                "INSERT INTO segments(stream,path,wall,rtp,clean,end_us) VALUES('gate/main','gate/main/live.mp4',?1,0,1,?2)",
                [day * 3, day * 3 + 2_000_000],
            )
            .unwrap();
        send.send(ScanRequest::Retry).unwrap();
        let walked = || {
            core.lock()
                .unwrap()
                .db
                .query_row("SELECT walk FROM recovery", [], |r| r.get::<_, i64>(0))
                .unwrap()
                == 0
        };
        wait(walked);
        let listed: i64 = core
            .lock()
            .unwrap()
            .db
            .query_row(
                "SELECT count(*) FROM segments WHERE stream='gate/main' AND path<>'gate/main/live.mp4'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            listed, 2,
            "the walk finished without listing the older footage"
        );
        drop(send);
        worker.join().unwrap().unwrap();
    }
    #[test]
    fn failed_batch_recovers_newly_written_segment_without_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = setup(dir.path());
        let key = StreamKey::new("gate", StreamKind::Main).unwrap();
        cfg.retention.insert(key.to_string(), Default::default());
        let mut archive = Archive::open(cfg.clone()).unwrap();
        wait(|| archive.status().unwrap().recovery_completed == 1);
        let writer = archive.writer(&key, false).unwrap();
        recorded_segment(&writer, 86_400_000_000, &params());
        wait(|| {
            let store = archive.core.lock().unwrap();
            store
                .db
                .query_row("SELECT count(*) FROM segments WHERE clean=1", [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap()
                == 1
        });
        {
            let mut store = archive.core.lock().unwrap();
            assert!(!store.db.is_autocommit());
            store
                .db
                .execute_batch(
                    "PRAGMA defer_foreign_keys=ON;
                INSERT INTO frames(segment,off,size,tick,wall,duration,key) VALUES(-999,0,1,0,0,1,1)",
                )
                .unwrap();
            assert!(store.commit().is_err());
            assert_eq!(store.rollback_floors["gate/main"], Some(86_400_000_000));
            store.commit().unwrap();
        }
        wait(|| {
            archive
                .core
                .lock()
                .unwrap()
                .db
                .query_row("SELECT count(*) FROM frames", [], |r| r.get::<_, i64>(0))
                .unwrap()
                == 42
        });
        archive.shutdown().unwrap();
        let reader = index::reader(&cfg.index).unwrap();
        assert!(
            reader
                .prepare("PRAGMA foreign_key_check")
                .unwrap()
                .query([])
                .unwrap()
                .next()
                .unwrap()
                .is_none()
        );
    }
}
