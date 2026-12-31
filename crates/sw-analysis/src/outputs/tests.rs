//! Tests of the outputs, each part driven on the test's thread with a manual clock: the writer's two paths (with a
//! store double and a real store in a temporary directory), the error mapping, the image jobs, the mirror's
//! coalescing (and its publisher thread with a double), and the notices. The tests with the runtime (add and remove,
//! a full lifecycle bound, the soak with the real sink) are in `runtime::tests::outputs`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sw_analysis_store::{
    AnalysisStore, IncidentRow, NewRun, RunId, RunKind, RunRow, SampleRow, StoreError, TrackRow,
    WriteOp,
};
use sw_control::AnalysisChange;
use sw_geom::{ClassCode, Rect, Us};
use sw_incident::{IncidentEvent, IncidentState, Kind};
use sw_rules::{IncidentNotice, NoticeImage, NoticePhase};
use sw_track::report::{EndReason, Lifecycle, TrackState};
use sw_vision::{Picture, Still, StillEncoder, VisionError};
use uuid::Uuid;

use super::notices::Notices;
use super::writer::{
    MOTION_ENCODE_WAIT_US, WritePath, Writer, code_path, sqlite_retry_codes, write_path,
};
use super::*;
use crate::runtime::{CameraRef, HeldPicture, LivePictures};

pub(crate) const SEC: Us = 1_000_000;
pub(crate) const MS: Us = 1_000;
pub(crate) const T0: Us = 1_700_000_000_000_000;

// --- Shared helpers (also used by the runtime's tests) ---

/// A camera id as the control database makes them.
pub(crate) fn camera_id(n: usize) -> String {
    format!("00000000-0000-4000-8000-{n:012x}")
}

/// A directory under the system's temporary directory, removed when dropped.
pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub(crate) fn new(name: &str) -> TempDir {
        static N: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "sw-analysis-{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A real analysis store in `dir`, and its live run.
pub(crate) fn open_store(dir: &Path) -> (AnalysisStore, RunRow) {
    let mut store = AnalysisStore::open(&dir.join("analysis.db"), &dir.join("images")).unwrap();
    let run = store
        .live_run(NewRun {
            kind: RunKind::Live,
            model: "sim@1".to_string(),
            model_sha256: "0".repeat(64),
            compute: "gpu".to_string(),
            label: None,
            started_us: T0,
        })
        .unwrap();
    (store, run)
}

/// A run for a store double.
fn double_run() -> RunRow {
    RunRow {
        id: RunId(1),
        uuid: Uuid::from_u128(0xabc),
        run: NewRun {
            kind: RunKind::Live,
            model: "sim@1".to_string(),
            model_sha256: "0".repeat(64),
            compute: "gpu".to_string(),
            label: None,
            started_us: T0,
        },
        ended_us: None,
    }
}

/// Names for the notices: the id itself, `class-N`, `zone-<uuid>`.
pub(crate) struct Names;

impl NoticeNames for Names {
    fn camera(&self, camera_id: &str) -> String {
        format!("name of {camera_id}")
    }
    fn class(&self, code: ClassCode) -> String {
        format!("class-{code}")
    }
    fn zone(&self, _camera_id: &str, zone: Uuid) -> String {
        format!("zone-{zone}")
    }
}

/// A still encoder that never enlarges and records what it was asked.
#[derive(Clone, Default)]
pub(crate) struct FakeEncoder {
    pub(crate) asked: Arc<Mutex<Vec<(u16, u8)>>>,
}

impl StillEncoder for FakeEncoder {
    fn encode(&mut self, picture: &Picture, width: u16, quality: u8) -> Result<Still, VisionError> {
        self.asked.lock().unwrap().push((width, quality));
        if width > picture.width() || width == 0 {
            return Err(VisionError::BadGeometry);
        }
        let height = u16::try_from(
            u32::from(width) * u32::from(picture.height()) / u32::from(picture.width()),
        )
        .unwrap()
            & !1;
        Ok(Still {
            width,
            height,
            media_type: "image/webp",
            bytes: vec![1, 2, 3, 4],
        })
    }
}

/// A mirror that records each transaction, with a scripted answer.
pub(crate) struct RecordingMirror {
    pub(crate) calls: Arc<Mutex<Vec<Vec<AnalysisChange>>>>,
    /// Answers `Unavailable` while set.
    pub(crate) down: Arc<AtomicBool>,
    /// Ids it refuses (`Rule("invalid_value")`).
    pub(crate) refuse: Vec<Uuid>,
    /// Also publishes to a real control database.
    pub(crate) control: Option<sw_control::Control>,
}

impl RecordingMirror {
    pub(crate) fn new() -> RecordingMirror {
        RecordingMirror {
            calls: Arc::default(),
            down: Arc::default(),
            refuse: Vec::new(),
            control: None,
        }
    }
}

pub(crate) fn change_id(change: &AnalysisChange) -> Uuid {
    let id = match change {
        AnalysisChange::TrackUpsert { id, .. }
        | AnalysisChange::TrackEnd { id, .. }
        | AnalysisChange::IncidentUpsert { id, .. }
        | AnalysisChange::IncidentEnd { id, .. } => id,
    };
    Uuid::parse_str(id.as_str()).unwrap()
}

impl Mirror for RecordingMirror {
    fn publish(&mut self, changes: Vec<AnalysisChange>) -> Result<(), sw_control::Error> {
        if self.down.load(Ordering::Acquire) {
            return Err(sw_control::Error::Unavailable);
        }
        if changes.iter().any(|c| self.refuse.contains(&change_id(c))) {
            return Err(sw_control::Error::Rule("invalid_value"));
        }
        if let Some(control) = &mut self.control {
            control.publish(changes.clone())?;
        }
        self.calls.lock().unwrap().push(changes);
        Ok(())
    }
}

fn sql(code: i32) -> StoreError {
    StoreError::Sql(rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(code),
        None,
    ))
}

// --- A manual clock ---

#[derive(Clone)]
struct TestClock(Arc<AtomicI64>);

impl TestClock {
    fn new() -> TestClock {
        TestClock(Arc::new(AtomicI64::new(T0)))
    }
    fn clock(&self) -> Clock {
        let now = Arc::clone(&self.0);
        Arc::new(move || now.load(Ordering::Acquire))
    }
    fn now(&self) -> Us {
        self.0.load(Ordering::Acquire)
    }
    fn set(&self, t: Us) {
        self.0.store(t, Ordering::Release);
    }
}

// --- The writer on the test's thread ---

#[derive(Default)]
struct StoreLog {
    /// `(clock, ops)` of every `apply`.
    calls: Vec<(Us, usize)>,
    applied: Vec<WriteOp>,
}

type Fail = Box<dyn FnMut(&[WriteOp], Us) -> Option<StoreError> + Send>;

/// A store that fails as scripted, then applies to a real store (when it has one) and records.
struct Double {
    store: Option<AnalysisStore>,
    fail: Fail,
    log: Arc<Mutex<StoreLog>>,
    clock: TestClock,
}

impl WriteStore for Double {
    fn apply(&mut self, ops: Vec<WriteOp>) -> Result<(), StoreError> {
        let now = self.clock.now();
        self.log.lock().unwrap().calls.push((now, ops.len()));
        if let Some(e) = (self.fail)(&ops, now) {
            return Err(e);
        }
        if let Some(store) = &mut self.store {
            store.apply(ops.clone())?;
        }
        self.log.lock().unwrap().applied.extend(ops);
        Ok(())
    }
    fn append_preview(
        &mut self,
        camera: &str,
        at_us: Us,
        image: Image,
        media_type: &str,
    ) -> Result<(), StoreError> {
        match &mut self.store {
            Some(s) => s.append_preview(camera, at_us, image, media_type),
            None => Ok(()),
        }
    }
    fn append_snapshot(
        &mut self,
        snapshot: NewSnapshot,
        images: Vec<Image>,
    ) -> Result<(), StoreError> {
        match &mut self.store {
            Some(s) => s.append_snapshot(snapshot, images),
            None => Ok(()),
        }
    }
    fn append_late_snapshot(
        &mut self,
        snapshot: NewSnapshot,
        images: Vec<Image>,
    ) -> Result<(), StoreError> {
        match &mut self.store {
            Some(s) => s.append_late_snapshot(snapshot, images),
            None => Ok(()),
        }
    }
    fn seal_due(&mut self, _now_us: Us) -> Result<(), StoreError> {
        Ok(())
    }
    fn set_busy_timeout(&mut self, timeout: Duration) -> Result<(), StoreError> {
        match &mut self.store {
            Some(s) => s.set_busy_timeout(timeout),
            None => Ok(()),
        }
    }
    fn run_task(&mut self, task: StoreTask) {
        if let Some(s) = &mut self.store {
            task(s);
        }
    }
}

struct Rig {
    clock: TestClock,
    inner: Arc<Inner>,
    writer: Writer,
    log: Arc<Mutex<StoreLog>>,
    run: RunRow,
    cam: Arc<str>,
}

impl Rig {
    fn new(store: Option<AnalysisStore>, run: RunRow, fail: Fail) -> Rig {
        Rig::new_with(store, run, fail, false)
    }

    /// As [`Rig::new`], with a mirror queue when `mirror` is set.
    fn new_with(store: Option<AnalysisStore>, run: RunRow, fail: Fail, mirror: bool) -> Rig {
        Rig::new_limits(store, run, fail, mirror, Limits::default())
    }

    /// As [`Rig::new_with`], with these limits.
    fn new_limits(
        store: Option<AnalysisStore>,
        run: RunRow,
        fail: Fail,
        mirror: bool,
        limits: Limits,
    ) -> Rig {
        let clock = TestClock::new();
        let inner = Inner::new(clock.clock(), limits, run.clone(), mirror);
        let log = Arc::new(Mutex::new(StoreLog::default()));
        let double = Double {
            store,
            fail,
            log: Arc::clone(&log),
            clock: clock.clone(),
        };
        let notices = Notices::new(None, Arc::new(Names), 16);
        let writer = Writer::new(Arc::clone(&inner), Box::new(double), notices);
        let cam: Arc<str> = Arc::from(camera_id(0).as_str());
        Rig {
            clock,
            inner,
            writer,
            log,
            run,
            cam,
        }
    }

    fn pump_at(&mut self, t: Us) {
        self.clock.set(t);
        self.writer.pump(t);
    }

    /// One wake of the writer at `t`, as its run loop has: the batch taken once due, then what waits applied.
    fn turn_at(&mut self, t: Us) {
        self.clock.set(t);
        self.writer.turn(t);
    }

    fn stats(&self) -> (u64, u64, u64, u64, u64) {
        let c = &self.inner.counts;
        let g = |a: &AtomicU64| a.load(Ordering::Relaxed);
        (
            g(&c.batches_applied),
            g(&c.retries),
            g(&c.batches_dropped),
            g(&c.faulty_ops),
            g(&c.dropped_writes),
        )
    }

    fn dropped_of_camera(&self) -> u64 {
        self.inner
            .dropped
            .lock()
            .unwrap()
            .get(&self.cam)
            .copied()
            .unwrap_or(0)
    }

    fn track(&self, id: Uuid, start_us: Us, end_us: Option<Us>) -> WriteOp {
        WriteOp::Track(track_row(&self.run, &self.cam, id, start_us, end_us))
    }
}

fn track_row(run: &RunRow, camera: &str, id: Uuid, start_us: Us, end_us: Option<Us>) -> TrackRow {
    TrackRow {
        uuid: id,
        run: run.id,
        camera: camera.to_string(),
        class: 1,
        start_us,
        last_us: end_us.unwrap_or(start_us),
        end_us,
        end_reason: end_us.map(|_| "lost".to_string()),
        confirmed_us: Some(start_us),
        moved_us: None,
        counted_us: None,
        stationary_since_us: None,
        max_confidence: 50_000,
        samples: 0,
    }
}

fn samples(track: Uuid, times: &[Us]) -> WriteOp {
    let rect = Rect::new(0.1, 0.1, 0.2, 0.3).unwrap();
    WriteOp::Samples {
        track,
        samples: times
            .iter()
            .map(|&t| SampleRow::from_box(t, rect, 0.8, true, false))
            .collect(),
    }
}

fn incident_row(
    run: &RunRow,
    camera: &str,
    id: Uuid,
    tracks: Vec<Uuid>,
    end_us: Option<Us>,
) -> IncidentRow {
    IncidentRow {
        uuid: id,
        run: run.id,
        camera: camera.to_string(),
        kind: "object".to_string(),
        start_us: T0,
        end_us,
        activity_start_us: T0,
        activity_end_us: end_us.unwrap_or(T0),
        snapshot: None,
        motion_peak: None,
        motion_grid: None,
        detector_ran: None,
        camera_kind: None,
        topic: None,
        end_reason: end_us.map(|_| "ended".to_string()),
        tracks,
        classes: vec![(1, 1)],
        zones: Vec::new(),
        region: None,
        with_person: None,
    }
}

fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

// --- The error mapping ---

#[test]
fn every_store_error_maps_to_its_path() {
    use WritePath::{Fault, Retry};
    // The codes that matter most, by name.
    let named = [
        (13, Retry), // FULL
        (10, Retry), // IOERR
        (14, Retry), // CANTOPEN
        (8, Retry),  // READONLY
        (5, Retry),  // BUSY
        (6, Retry),  // LOCKED
        (7, Retry),  // NOMEM
        (11, Retry), // CORRUPT
        (26, Retry), // NOTADB
        (15, Retry), // PROTOCOL
        (9, Retry),  // INTERRUPT
        (19, Fault), // CONSTRAINT
        (18, Fault), // TOOBIG
        (20, Fault), // MISMATCH
        (1, Fault),  // ERROR
    ];
    for (code, path) in named {
        assert_eq!(code_path(Some(code)), path, "code {code}");
        assert_eq!(write_path(&sql(code)), path, "code {code}");
    }
    // Every primary error code (1 to 28; 0 is success): the retry list and nothing else retries.
    let retry = sqlite_retry_codes();
    for code in 1..=28 {
        let want = if retry.contains(&code) { Retry } else { Fault };
        assert_eq!(write_path(&sql(code)), want, "code {code}");
    }
    // Extended codes go by their primary code.
    for (extended, path) in [
        (266, Retry),  // IOERR_READ
        (1034, Retry), // IOERR_FSYNC
        (517, Retry),  // BUSY_SNAPSHOT
        (262, Retry),  // LOCKED_SHAREDCACHE
        (1032, Retry), // READONLY_DBMOVED
        (787, Fault),  // CONSTRAINT_FOREIGNKEY
        (1555, Fault), // CONSTRAINT_PRIMARYKEY
        (2067, Fault), // CONSTRAINT_UNIQUE
    ] {
        assert_eq!(write_path(&sql(extended)), path, "extended {extended}");
    }
    // Errors with no SQLite code, and the store's own.
    assert_eq!(code_path(None), Fault);
    let conversion = StoreError::Sql(rusqlite::Error::InvalidColumnType(
        0,
        "x".to_string(),
        rusqlite::types::Type::Null,
    ));
    assert_eq!(write_path(&conversion), Fault);
    assert_eq!(
        write_path(&StoreError::Sql(rusqlite::Error::IntegralValueOutOfRange(
            0, -1
        ))),
        Fault
    );
    assert_eq!(
        write_path(&StoreError::Io(std::io::Error::other("disk"))),
        Retry
    );
    assert_eq!(write_path(&StoreError::UnknownTrack(id(1))), Fault);
    assert_eq!(write_path(&StoreError::BadChunk), Fault);
    assert_eq!(write_path(&StoreError::UnknownIncident(id(1))), Fault);
    assert_eq!(write_path(&StoreError::InvalidInput("x")), Fault);
    assert_eq!(write_path(&StoreError::Sealed), Fault);
}

// --- The retry path ---

#[test]
fn a_failing_store_keeps_the_batch_and_retries_with_a_doubling_backoff() {
    let down = Arc::new(AtomicBool::new(true));
    let down_fail = Arc::clone(&down);
    let mut r = Rig::new(
        None,
        double_run(),
        Box::new(move |_, _| down_fail.load(Ordering::Acquire).then(|| sql(13))),
    );
    let a = id(1);
    let ops = vec![r.track(a, T0, None), samples(a, &[T0])];
    r.writer.queue_ops(&Arc::clone(&r.cam), ops.clone());
    // Every millisecond for 17 s.
    let mut t = T0;
    while t <= T0 + 17 * SEC {
        r.pump_at(t);
        t += MS;
    }
    let calls: Vec<Us> = r.log.lock().unwrap().calls.iter().map(|c| c.0).collect();
    let gaps: Vec<Us> = calls.windows(2).map(|w| (w[1] - w[0]) / MS).collect();
    assert_eq!(
        gaps,
        vec![100, 200, 400, 800, 1_600, 3_200, 5_000, 5_000],
        "{calls:?}"
    );
    let (applied, retries, dropped, faulty, writes) = r.stats();
    assert_eq!((applied, retries, dropped, faulty, writes), (0, 9, 0, 0, 0));
    assert_eq!(r.writer.backlog(), (0, true));
    // The store recovers: the kept batch is applied at the next retry, whole and in order.
    down.store(false, Ordering::Release);
    let next = calls.last().unwrap() + 5 * SEC;
    r.pump_at(next - MS);
    assert!(r.log.lock().unwrap().applied.is_empty());
    r.pump_at(next);
    assert_eq!(r.log.lock().unwrap().applied, ops);
    assert_eq!(r.stats(), (1, 9, 0, 0, 0));
    assert_eq!(r.writer.backlog(), (0, false));
    // The backoff starts again from 100 ms after a success.
    down.store(true, Ordering::Release);
    r.writer
        .queue_ops(&Arc::clone(&r.cam), vec![samples(a, &[T0 + SEC])]);
    r.pump_at(next + SEC);
    r.pump_at(next + SEC + 99 * MS);
    r.pump_at(next + SEC + 100 * MS);
    let n = r.log.lock().unwrap().calls.len();
    assert_eq!(n, 12);
}

#[test]
fn past_120_waiting_batches_the_oldest_is_dropped_and_counted() {
    let down = Arc::new(AtomicBool::new(true));
    let down_fail = Arc::clone(&down);
    let mut r = Rig::new(
        None,
        double_run(),
        Box::new(move |_, _| down_fail.load(Ordering::Acquire).then(|| sql(10))),
    );
    let cam = Arc::clone(&r.cam);
    let (a, b) = (id(1), id(2));
    // Batch 0 (kept): A starts.
    r.writer.queue_ops(&cam, vec![r.track(a, T0, None)]);
    r.pump_at(T0);
    // Batch 1: B starts. Batches 2 to 130: A's samples.
    r.writer
        .queue_ops(&cam, vec![r.track(b, T0, None), samples(b, &[T0])]);
    for n in 2..=130 {
        r.writer.queue_ops(&cam, vec![samples(a, &[T0 + n * MS])]);
    }
    assert_eq!(r.writer.backlog(), (120, true));
    let (_, _, batches_dropped, faulty, writes) = r.stats();
    // 130 batches waited; 10 were dropped: batch 1 (2 ops) and batches 2 to 10.
    assert_eq!((batches_dropped, faulty, writes), (10, 0, 11));
    // B's first op was dropped: B is on the dropped list.
    assert_eq!(r.writer.dropped_list().0, [b].into_iter().collect());
    // B's later ops, and its end, are discarded; A's end is not. These two batches push out batches 11 and 12.
    r.writer.queue_ops(
        &cam,
        vec![samples(b, &[T0 + SEC]), r.track(b, T0, Some(T0 + SEC))],
    );
    r.writer
        .queue_ops(&cam, vec![r.track(a, T0, Some(T0 + SEC))]);
    assert_eq!(r.stats().2, 12);
    down.store(false, Ordering::Release);
    let mut t = T0;
    while r.writer.backlog() != (0, false) {
        t += 10 * MS;
        r.pump_at(t);
        assert!(t < T0 + 60 * SEC);
    }
    let applied = r.log.lock().unwrap().applied.clone();
    assert!(
        applied
            .iter()
            .all(|op| !matches!(op, WriteOp::Track(row) if row.uuid == b))
    );
    assert!(
        applied
            .iter()
            .all(|op| !matches!(op, WriteOp::Samples { track, .. } if *track == b))
    );
    assert_eq!(applied.first(), Some(&r.track(a, T0, None)));
    assert_eq!(applied.last(), Some(&r.track(a, T0, Some(T0 + SEC))));
    // A's samples of batches 13 to 130, in order.
    let a_samples: Vec<Us> = applied
        .iter()
        .filter_map(|op| match op {
            WriteOp::Samples { samples, .. } => Some(samples[0].at_us),
            _ => None,
        })
        .collect();
    assert_eq!(
        a_samples,
        (13..=130).map(|n| T0 + n * MS).collect::<Vec<_>>()
    );
    // Dropped with batches: 2 + 11; discarded: B's samples and end.
    let (_, _, batches_dropped, faulty, writes) = r.stats();
    assert_eq!((batches_dropped, faulty, writes), (12, 0, 15));
    assert_eq!(r.dropped_of_camera(), 15);
    assert!(
        r.writer.dropped_list().0.is_empty(),
        "B left the list with its end"
    );
}

#[test]
fn a_store_failing_with_sqlite_full_for_30_s_keeps_retrying_drops_only_past_the_bound_and_resumes()
{
    let dir = TempDir::new("full");
    let (store, run) = open_store(dir.path());
    let mut r = Rig::new(
        Some(store),
        run,
        Box::new(|_, now| (now < T0 + 30 * SEC).then(|| sql(13))),
    );
    let cam = Arc::clone(&r.cam);
    let a = id(1);
    // A starts; then a batch of one sample every 200 ms for 40 s.
    r.writer.queue_ops(&cam, vec![r.track(a, T0, None)]);
    let mut queued = 1u64;
    let mut t = T0;
    while t < T0 + 40 * SEC {
        t += 100 * MS;
        if (t - T0) % (200 * MS) == 0 {
            r.writer.queue_ops(&cam, vec![samples(a, &[t])]);
            queued += 1;
        }
        r.pump_at(t);
    }
    let end_at = t;
    r.writer.queue_ops(&cam, vec![r.track(a, T0, Some(end_at))]);
    queued += 1;
    while r.writer.backlog() != (0, false) {
        t += 100 * MS;
        r.pump_at(t);
    }
    let (applied, retries, batches_dropped, faulty, writes) = r.stats();
    assert!(retries >= 10, "{retries} retries");
    assert_eq!(faulty, 0);
    assert!(batches_dropped > 0);
    // Every batch was applied or dropped by the bound; only the bound dropped anything (one op per batch).
    assert_eq!(applied + batches_dropped, queued);
    assert_eq!(writes, batches_dropped);
    // The store holds A, ended, with every sample not dropped.
    let reader = r.writer_store_reader(dir.path());
    let track = reader.track(a).unwrap().unwrap();
    assert_eq!(track.row.end_us, Some(end_at));
    let samples_queued = queued - 2;
    assert_eq!(
        u64::from(track.row.samples),
        samples_queued - batches_dropped
    );
}

impl Rig {
    /// A reader of the real store in `dir`.
    fn writer_store_reader(&self, dir: &Path) -> sw_analysis_store::StoreReader {
        let (store, _) = open_store_again(dir);
        store.reader().unwrap()
    }
}

fn open_store_again(dir: &Path) -> (AnalysisStore, ()) {
    (
        AnalysisStore::open(&dir.join("analysis.db"), &dir.join("images")).unwrap(),
        (),
    )
}

// --- The fault path ---

#[test]
fn a_corrupt_or_misordered_op_costs_only_its_own_track() {
    let dir = TempDir::new("fault");
    let (store, run) = open_store(dir.path());
    let mut r = Rig::new(Some(store), run.clone(), Box::new(|_, _| None));
    let cam = Arc::clone(&r.cam);
    let (a, b, c, i) = (id(1), id(2), id(3), id(9));
    r.writer.queue_ops(
        &cam,
        vec![
            r.track(a, T0, None),
            r.track(b, T0, None),
            // A's samples out of order: BadChunk.
            samples(a, &[T0 + 2 * MS, T0 + MS]),
            samples(b, &[T0 + MS, T0 + 2 * MS]),
            // C has no row: UnknownTrack.
            samples(c, &[T0 + MS]),
            r.track(a, T0, Some(T0 + 2 * MS)),
            WriteOp::Incident(incident_row(&run, &cam, i, vec![a, b], None)),
        ],
    );
    r.pump_at(T0 + SEC);
    let (applied, _, _, faulty, writes) = r.stats();
    assert_eq!((applied, faulty, writes), (1, 2, 2));
    // A's end passed (its row was stored before the fault, so it was applied); C waits on the list for its end.
    assert_eq!(r.writer.dropped_list().0, [c].into_iter().collect());
    let reader = r.writer_store_reader(dir.path());
    let ta = reader.track(a).unwrap().unwrap();
    assert_eq!((ta.row.end_us, ta.row.samples), (Some(T0 + 2 * MS), 0));
    let tb = reader.track(b).unwrap().unwrap();
    assert_eq!((tb.row.end_us, tb.row.samples), (None, 2));
    assert!(reader.track(c).unwrap().is_none());
    // The incident was stored without the dropped track's link.
    let inc = reader.incident(i).unwrap().unwrap();
    assert_eq!(inc.row.tracks, vec![b]);
    // C's later ops and its end are discarded (it was never stored); then it leaves the list.
    r.writer.queue_ops(
        &cam,
        vec![
            samples(c, &[T0 + 3 * MS]),
            r.track(c, T0, Some(T0 + 3 * MS)),
        ],
    );
    r.pump_at(T0 + 2 * SEC);
    assert_eq!(r.stats().4, 4);
    assert!(r.writer.dropped_list().0.is_empty());
    assert!(reader.track(c).unwrap().is_none());
    // Later links to A are still removed (kept for the run); B ends normally.
    r.writer.queue_ops(
        &cam,
        vec![
            r.track(b, T0, Some(T0 + 3 * SEC)),
            WriteOp::Incident(incident_row(&run, &cam, i, vec![a, b], Some(T0 + 3 * SEC))),
        ],
    );
    r.pump_at(T0 + 4 * SEC);
    let inc = reader.incident(i).unwrap().unwrap();
    assert_eq!(
        (inc.row.tracks.clone(), inc.row.end_us),
        (vec![b], Some(T0 + 3 * SEC))
    );
    assert_eq!(r.dropped_of_camera(), 4);
}

#[test]
fn a_foreign_key_failure_costs_only_its_track() {
    let dir = TempDir::new("fk");
    let (store, run) = open_store(dir.path());
    let mut r = Rig::new(Some(store), run.clone(), Box::new(|_, _| None));
    let cam = Arc::clone(&r.cam);
    let (d, e) = (id(4), id(5));
    let mut bad = track_row(&run, &cam, d, T0, None);
    bad.run = RunId(999);
    // The real error is a constraint failure, on the fault path.
    {
        let (mut direct, _) = open_store_again(dir.path());
        let err = direct.apply(vec![WriteOp::Track(bad.clone())]).unwrap_err();
        assert_eq!(write_path(&err), WritePath::Fault, "{err}");
    }
    r.writer.queue_ops(
        &cam,
        vec![
            WriteOp::Track(bad),
            samples(d, &[T0 + MS]),
            r.track(e, T0, None),
            samples(e, &[T0 + MS]),
        ],
    );
    r.pump_at(T0 + SEC);
    let (_, _, _, faulty, writes) = r.stats();
    assert_eq!((faulty, writes), (1, 2));
    let reader = r.writer_store_reader(dir.path());
    assert!(reader.track(d).unwrap().is_none());
    assert_eq!(reader.track(e).unwrap().unwrap().row.samples, 1);
}

// --- Snapshots and previews in the writer ---

fn still(width: u16) -> Still {
    Still {
        width,
        height: width * 9 / 16,
        media_type: "image/webp",
        bytes: vec![7; 16],
    }
}

#[test]
fn a_snapshot_finished_after_its_incident_closed_is_still_stored() {
    let dir = TempDir::new("snap");
    let (store, run) = open_store(dir.path());
    let mut r = Rig::new(Some(store), run.clone(), Box::new(|_, _| None));
    let cam = Arc::clone(&r.cam);
    let (a, i, s) = (id(1), id(9), id(20));
    r.inner.camera_id(CameraRef {
        index: 0,
        id: &cam,
        model: crate::runtime::FIRST_MODEL,
    });
    r.writer.queue_ops(
        &cam,
        vec![
            r.track(a, T0, None),
            WriteOp::Incident(incident_row(&run, &cam, i, vec![a], None)),
        ],
    );
    r.pump_at(T0 + SEC);
    r.writer.queue_ops(
        &cam,
        vec![
            r.track(a, T0, Some(T0 + SEC)),
            WriteOp::Incident(incident_row(&run, &cam, i, vec![a], Some(T0 + SEC))),
        ],
    );
    // The closing batch is not yet applied: the snapshot applies it first.
    let msg = |snapshot: Uuid, incident: Uuid| {
        Msg::Snapshot(SnapshotMsg {
            camera_index: 0,
            camera: Arc::clone(&cam),
            incident,
            snapshot,
            at_us: T0 + 500 * MS,
            boxes_json: "[]".to_string(),
            stills: vec![still(640), still(320)],
            subject: None,
            motion: false,
        })
    };
    r.clock.set(T0 + 2 * SEC);
    r.writer.message(msg(s, i), T0 + 2 * SEC);
    assert_eq!(r.inner.counts.snapshots_stored.load(Ordering::Relaxed), 1);
    let reader = r.writer_store_reader(dir.path());
    // The incident reads back closed, with the late snapshot as its snapshot.
    let record = reader.incident(i).unwrap().unwrap();
    assert_eq!(record.row.end_us, Some(T0 + SEC));
    assert_eq!(record.row.snapshot, Some(s));
    assert_eq!(record.snapshot_at_us, Some(T0 + 500 * MS));
    assert_eq!(record.snapshot_widths, [320, 640]);
    let image = reader.snapshot_image(s, Some(320)).unwrap().unwrap();
    assert_eq!(
        (image.width, image.media_type.as_str()),
        (320, "image/webp")
    );
    // Handed back for the step and kept for the mirror.
    let stored = r
        .inner
        .lock_cameras()
        .get_mut(&0)
        .map(|c| std::mem::take(&mut c.stored))
        .unwrap_or_default();
    assert_eq!(
        stored,
        vec![StoredSnapshot {
            incident: i,
            snapshot: s
        }]
    );
    assert_eq!(
        r.inner.snapshot_meta(s),
        Some(SnapshotMeta {
            at_us: T0 + 500 * MS,
            widths: vec![320, 640],
            subject: None,
        })
    );
    // A snapshot of an incident the store does not hold is dropped and counted.
    r.writer.message(msg(id(21), id(99)), T0 + 2 * SEC);
    assert_eq!(r.inner.counts.snapshots_dropped.load(Ordering::Relaxed), 1);
}

// --- Image jobs ---

/// A motion interval's snapshots are held until its incident is published, then stored in the order they were
/// taken, the row and the mirror's single end naming the newest; an interval that ends as no incident leaves nothing
/// stored (held, then let go, counted as unwanted); a snapshot finished after its interval closed is stored late for
/// a published incident and let go for a dropped one.
#[test]
fn a_motion_intervals_snapshots_wait_for_its_incident_and_are_never_stored_for_a_dropped_one() {
    let dir = TempDir::new("motion");
    let (store, run) = open_store(dir.path());
    let mut r = Rig::new_with(Some(store), run.clone(), Box::new(|_, _| None), true);
    let cam = Arc::clone(&r.cam);
    r.inner.camera_id(CameraRef {
        index: 0,
        id: &cam,
        model: crate::runtime::FIRST_MODEL,
    });
    let region = Rect::new(0.2, 0.2, 0.4, 0.4).unwrap();
    let snap = |snapshot: Uuid, incident: Uuid, at_us: Us| {
        Msg::Snapshot(SnapshotMsg {
            camera_index: 0,
            camera: Arc::clone(&cam),
            incident,
            snapshot,
            at_us,
            boxes_json: "[]".to_string(),
            stills: vec![still(640), still(320)],
            subject: Some((region, still(256))),
            motion: true,
        })
    };
    let count = |r: &Rig, f: fn(&Counts) -> &AtomicU64| f(&r.inner.counts).load(Ordering::Relaxed);
    let (published, dropped) = (id(30), id(31));
    let now = T0 + SEC;
    r.clock.set(now);
    r.writer
        .message(snap(id(40), published, T0 + 100 * MS), now);
    r.writer
        .message(snap(id(41), published, T0 + 2_100 * MS), now);
    r.writer.message(snap(id(42), dropped, T0 + 300 * MS), now);
    assert_eq!(count(&r, |c| &c.snapshots_stored), 0, "held");

    r.writer.message(
        Msg::Step(step_msg(
            &run,
            vec![],
            vec![IncidentEvent::MotionDropped(dropped)],
        )),
        now,
    );
    assert_eq!(count(&r, |c| &c.snapshots_unwanted), 1);

    let motion_state = |n: u128| {
        let mut motion = incident_state(n, Some(T0 + 5 * SEC), Kind::Motion);
        motion.tracks.clear();
        motion.classes.clear();
        motion.zones.clear();
        motion.motion_peak = Some(0.3);
        motion.detector_ran = false;
        motion
    };
    // The interval closes while one more of its snapshots is being encoded: its incident waits.
    r.inner.motion_job_accepted(published);
    let now = T0 + 6 * SEC;
    r.clock.set(now);
    r.writer.message(
        Msg::Step(step_msg(
            &run,
            vec![],
            vec![IncidentEvent::Motion(motion_state(30))],
        )),
        now,
    );
    r.writer.publish_waiting_motion(now);
    assert_eq!(
        count(&r, |c| &c.snapshots_stored),
        0,
        "waiting for the encode"
    );
    // The encode comes in: the incident is published with it, the row and the mirror's end naming the same one.
    r.writer.message(snap(id(43), published, T0 + 4 * SEC), now);
    r.writer.publish_waiting_motion(now);
    assert_eq!(count(&r, |c| &c.snapshots_stored), 3);
    let reader = r.writer_store_reader(dir.path());
    let record = reader.incident(published).unwrap().unwrap();
    assert_eq!(record.row.kind, "motion");
    assert_eq!(record.row.snapshot, Some(id(43)), "the newest");
    assert_eq!(record.row.detector_ran, Some(false));
    assert_eq!(record.snapshot_widths, [320, 640]);
    assert!(record.snapshot_subject.is_some());
    assert!(reader.snapshot_image(id(40), Some(320)).unwrap().is_some());
    assert!(reader.incident(dropped).unwrap().is_none());
    assert!(reader.snapshot_image(id(42), Some(320)).unwrap().is_none());

    // The mirror's single end names the same snapshot as the row.
    let mirror_end = |r: &Rig, now: Us| {
        let changes = r
            .inner
            .mirror
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .take(now, true);
        assert_eq!(changes.len(), 1, "{changes:?}");
        match &changes[0].1 {
            AnalysisChange::IncidentEnd { incident, .. } => {
                assert_eq!(incident.kind, "motion");
                assert_eq!(incident.detector_ran, Some(false));
                incident.snapshot.as_ref().map(|s| {
                    assert!(s.subject.is_some());
                    s.id.as_str().to_string()
                })
            }
            other => panic!("expected the incident's end, got {other:?}"),
        }
    };
    assert_eq!(mirror_end(&r, now), Some(id(43).hyphenated().to_string()));

    // An encode that does not come within the wait: the incident is published at the wait's end with what it holds.
    let slow = id(32);
    r.writer.message(snap(id(45), slow, T0 + 5 * SEC), now);
    r.inner.motion_job_accepted(slow);
    r.writer.message(
        Msg::Step(step_msg(
            &run,
            vec![],
            vec![IncidentEvent::Motion(motion_state(32))],
        )),
        now,
    );
    r.writer
        .publish_waiting_motion(now + MOTION_ENCODE_WAIT_US - 1);
    assert!(reader.incident(slow).unwrap().is_none(), "still waiting");
    r.writer.publish_waiting_motion(now + MOTION_ENCODE_WAIT_US);
    assert_eq!(
        reader.incident(slow).unwrap().unwrap().row.snapshot,
        Some(id(45))
    );
    assert_eq!(
        mirror_end(&r, now + MOTION_ENCODE_WAIT_US),
        Some(id(45).hyphenated().to_string())
    );

    // Late, after the wait: stored for the published incident (naming itself on the row), let go for the dropped
    // interval.
    r.writer.message(snap(id(46), slow, T0 + 5 * SEC), now);
    assert_eq!(count(&r, |c| &c.snapshots_stored), 5);
    assert_eq!(
        reader.incident(slow).unwrap().unwrap().row.snapshot,
        Some(id(46))
    );
    r.writer.message(snap(id(44), dropped, T0 + 4 * SEC), now);
    assert_eq!(count(&r, |c| &c.snapshots_unwanted), 2);
    assert_eq!(count(&r, |c| &c.snapshots_dropped), 0);
    assert!(reader.snapshot_image(id(44), Some(320)).unwrap().is_none());
}

/// A motion incident's mirror end goes out only once its row has committed, so a count read as
/// soon as the end is seen includes it: with no snapshot to store (nothing flushes the batch for one), with the store
/// failing until a retry, and for two motion incidents of one step, whose rows commit in the first one's flush.
#[test]
fn a_motion_incidents_mirror_end_follows_its_rows_commit() {
    let dir = TempDir::new("motion-commit");
    let (store, run) = open_store(dir.path());
    let failing = Arc::new(AtomicBool::new(false));
    let fail = Arc::clone(&failing);
    let mut r = Rig::new_with(
        Some(store),
        run.clone(),
        Box::new(move |_, _| {
            fail.load(Ordering::Acquire)
                .then(|| sql(rusqlite::ffi::SQLITE_BUSY))
        }),
        true,
    );
    let reader = r.writer_store_reader(dir.path());
    let motion = |n: u128| {
        let mut m = incident_state(n, Some(T0 + 5 * SEC), Kind::Motion);
        m.tracks.clear();
        m.classes.clear();
        m.zones.clear();
        m.motion_peak = Some(0.3);
        m
    };
    // The ends the mirror holds now, each with the count of motion rows a client reading at that moment would get.
    let ends = |r: &Rig, now: Us| -> Vec<(Uuid, usize)> {
        let changes = r
            .inner
            .mirror
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .take(now, true);
        changes
            .iter()
            .filter_map(|(_, c)| match c {
                AnalysisChange::IncidentEnd { .. } => Some(change_id(c)),
                _ => None,
            })
            .map(|id| {
                let query = sw_analysis_store::IncidentQuery {
                    kinds: vec!["motion".to_string()],
                    ..Default::default()
                };
                let (rows, _) = reader.incidents(&query).unwrap();
                assert!(
                    rows.iter().any(|row| row.row.uuid == id),
                    "{id} readable when its end is seen"
                );
                (id, rows.len())
            })
            .collect()
    };

    // No snapshot: the row rides the normal batch; its end is out once the batch commits, and the
    // row is readable then.
    let now = T0 + 6 * SEC;
    r.clock.set(now);
    r.writer.message(
        Msg::Step(step_msg(
            &run,
            vec![],
            vec![IncidentEvent::Motion(motion(30))],
        )),
        now,
    );
    r.turn_at(now);
    assert_eq!(ends(&r, now), []);
    r.turn_at(now + SEC);
    assert_eq!(ends(&r, now + SEC), [(id(30), 1)]);

    // The store fails: no end while the row waits for its retry; the end comes with the commit.
    failing.store(true, Ordering::Release);
    r.writer.message(
        Msg::Step(step_msg(
            &run,
            vec![],
            vec![IncidentEvent::Motion(motion(31))],
        )),
        now + SEC,
    );
    r.turn_at(now + 2 * SEC);
    assert_eq!(ends(&r, now + 2 * SEC), []);
    assert!(reader.incident(id(31)).unwrap().is_none());
    failing.store(false, Ordering::Release);
    r.turn_at(now + 10 * SEC);
    assert_eq!(ends(&r, now + 10 * SEC), [(id(31), 2)]);

    // Two in one step: one batch commits both rows, and both ends go out.
    let now = now + 20 * SEC;
    r.clock.set(now);
    r.writer.message(
        Msg::Step(step_msg(
            &run,
            vec![],
            vec![
                IncidentEvent::Motion(motion(32)),
                IncidentEvent::Motion(motion(33)),
            ],
        )),
        now,
    );
    r.turn_at(now + SEC);
    let mut both = ends(&r, now + SEC);
    both.sort();
    assert_eq!(both, [(id(32), 4), (id(33), 4)]);
    assert_eq!(r.writer.held(), 0, "nothing left waiting");
}

/// Snapshot-free motion closes ride the normal batch. During a store outage, six closes in six
/// steps within one batch age make one waiting batch, not six, so a queue of three drops nothing; once the store
/// recovers, every row commits and each end is published once, after its row is readable.
#[test]
fn snapshot_free_motion_closes_in_an_outage_fill_one_batch_and_each_end_is_published_once() {
    let dir = TempDir::new("motion-outage");
    let (store, run) = open_store(dir.path());
    let failing = Arc::new(AtomicBool::new(true));
    let fail = Arc::clone(&failing);
    let limits = Limits {
        waiting_batches: 3,
        ..Limits::default()
    };
    let mut r = Rig::new_limits(
        Some(store),
        run.clone(),
        Box::new(move |_, _| {
            fail.load(Ordering::Acquire)
                .then(|| sql(rusqlite::ffi::SQLITE_BUSY))
        }),
        true,
        limits,
    );
    let reader = r.writer_store_reader(dir.path());
    let motion = |n: u128| {
        let mut m = incident_state(n, Some(T0 + 5 * SEC), Kind::Motion);
        m.tracks.clear();
        m.classes.clear();
        m.zones.clear();
        m.motion_peak = Some(0.3);
        m
    };
    let mut seen: Vec<Uuid> = Vec::new();
    let collect = |r: &Rig, now: Us, seen: &mut Vec<Uuid>| {
        let changes = r
            .inner
            .mirror
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .take(now, true);
        for (_, c) in &changes {
            if let AnalysisChange::IncidentEnd { .. } = c {
                let end = change_id(c);
                assert!(
                    reader.incident(end).unwrap().is_some(),
                    "{end} readable when its end is seen"
                );
                seen.push(end);
            }
        }
    };
    // The store is busy: six closes, each in its own step and wake, 50 ms apart.
    let start = T0 + 6 * SEC;
    for n in 0..6u128 {
        let now = start + i64::try_from(n).unwrap() * 50 * MS;
        r.clock.set(now);
        r.writer.message(
            Msg::Step(step_msg(
                &run,
                vec![],
                vec![IncidentEvent::Motion(motion(40 + n))],
            )),
            now,
        );
        r.turn_at(now);
        collect(&r, now, &mut seen);
    }
    // The batch is due and taken; the store still fails.
    r.turn_at(start + SEC);
    collect(&r, start + SEC, &mut seen);
    assert!(seen.is_empty(), "no end before its row commits");
    let (_, _, batches_dropped, _, _) = r.stats();
    assert_eq!(
        batches_dropped, 0,
        "nothing evicted from the queue of three"
    );
    assert_eq!(
        r.inner.counts.mirror_dropped.load(Ordering::Relaxed),
        0,
        "no end let go"
    );
    // The store recovers: every row commits, and each end comes once.
    failing.store(false, Ordering::Release);
    let mut t = start + SEC;
    while r.writer.backlog() != (0, false) {
        t += 100 * MS;
        r.turn_at(t);
        collect(&r, t, &mut seen);
        assert!(t < start + 60 * SEC);
    }
    r.turn_at(t + SEC);
    collect(&r, t + SEC, &mut seen);
    seen.sort();
    assert_eq!(seen, (40..46).map(id).collect::<Vec<_>>());
    assert_eq!(r.writer.held(), 0, "nothing left waiting");
}

/// The writer holds motion snapshots per camera, so another camera's intervals, however many,
/// never let go of a camera's running interval; one camera's are bounded on their own (its oldest let go, counted).
#[test]
fn a_cameras_running_interval_is_never_let_go_for_another_cameras() {
    let dir = TempDir::new("motion-held");
    let (store, run) = open_store(dir.path());
    let mut r = Rig::new_with(Some(store), run.clone(), Box::new(|_, _| None), true);
    let cam = Arc::clone(&r.cam);
    r.inner.camera_id(CameraRef {
        index: 0,
        id: &cam,
        model: crate::runtime::FIRST_MODEL,
    });
    let other: Arc<str> = Arc::from(camera_id(1).as_str());
    let snap = |camera_index: usize, camera: &Arc<str>, snapshot: Uuid, incident: Uuid| {
        Msg::Snapshot(SnapshotMsg {
            camera_index,
            camera: Arc::clone(camera),
            incident,
            snapshot,
            at_us: T0 + 100 * MS,
            boxes_json: "[]".to_string(),
            stills: vec![still(640), still(320)],
            subject: None,
            motion: true,
        })
    };
    let now = T0 + SEC;
    r.clock.set(now);
    let running = id(30);
    r.writer.message(snap(0, &cam, id(40), running), now);
    // Forty intervals of the other camera, none published yet.
    for n in 0..40 {
        r.writer
            .message(snap(1, &other, id(1_000 + n), id(500 + n)), now);
    }
    assert_eq!(
        r.inner.counts.snapshots_dropped.load(Ordering::Relaxed),
        37,
        "the other camera keeps its newest three"
    );
    let mut motion = incident_state(30, Some(T0 + 5 * SEC), Kind::Motion);
    motion.tracks.clear();
    motion.classes.clear();
    motion.zones.clear();
    motion.motion_peak = Some(0.3);
    let now = T0 + 6 * SEC;
    r.clock.set(now);
    r.writer.message(
        Msg::Step(step_msg(&run, vec![], vec![IncidentEvent::Motion(motion)])),
        now,
    );
    let reader = r.writer_store_reader(dir.path());
    assert_eq!(
        reader.incident(running).unwrap().unwrap().row.snapshot,
        Some(id(40))
    );
}

/// The review's drain order: in one writer drain, three of a camera's intervals close, each with
/// its first snapshot in before the close and its second after it, then the next interval's first snapshot comes.
/// The three closed ones wait to the drain's end; the fourth held interval does not let go of the running one's
/// snapshot: the oldest closed one is published at once with what it holds, and nothing is dropped.
#[test]
fn item5_a_drain_of_three_closes_keeps_the_running_intervals_snapshot() {
    let dir = TempDir::new("motion-drain");
    let (store, run) = open_store(dir.path());
    let mut r = Rig::new_with(Some(store), run.clone(), Box::new(|_, _| None), true);
    let cam = Arc::clone(&r.cam);
    r.inner.camera_id(CameraRef {
        index: 0,
        id: &cam,
        model: crate::runtime::FIRST_MODEL,
    });
    let snap = |snapshot: Uuid, incident: Uuid, at_us: Us| {
        Msg::Snapshot(SnapshotMsg {
            camera_index: 0,
            camera: Arc::clone(&cam),
            incident,
            snapshot,
            at_us,
            boxes_json: "[]".to_string(),
            stills: vec![still(640), still(320)],
            subject: None,
            motion: true,
        })
    };
    let motion = |n: u128, end_us: Us| {
        let mut m = incident_state(n, Some(end_us), Kind::Motion);
        m.tracks.clear();
        m.classes.clear();
        m.zones.clear();
        m.motion_peak = Some(0.3);
        m
    };
    let now = T0 + 60 * SEC;
    r.clock.set(now);
    let intervals: Vec<Uuid> = (30..33).map(id).collect();
    let mut drain = Vec::new();
    for (k, &interval) in intervals.iter().enumerate() {
        let base = T0 + (k as Us) * 10 * SEC;
        r.inner.motion_job_accepted(interval);
        drain.push(snap(id(100 + 2 * k as u128), interval, base));
        r.inner.motion_job_accepted(interval);
        drain.push(Msg::Step(step_msg(
            &run,
            vec![],
            vec![IncidentEvent::Motion(motion(
                30 + k as u128,
                base + 5 * SEC,
            ))],
        )));
        drain.push(snap(id(101 + 2 * k as u128), interval, base + 2 * SEC));
    }
    let running = id(33);
    r.inner.motion_job_accepted(running);
    drain.push(snap(id(200), running, T0 + 40 * SEC));
    for msg in drain {
        r.writer.message(msg, now);
    }
    r.writer.publish_waiting_motion(now);
    assert_eq!(r.inner.counts.snapshots_dropped.load(Ordering::Relaxed), 0);
    // The running interval closes later, with the snapshot it held.
    r.writer.message(
        Msg::Step(step_msg(
            &run,
            vec![],
            vec![IncidentEvent::Motion(motion(33, T0 + 45 * SEC))],
        )),
        now,
    );
    let reader = r.writer_store_reader(dir.path());
    for (k, &interval) in intervals.iter().enumerate() {
        assert_eq!(
            reader.incident(interval).unwrap().unwrap().row.snapshot,
            Some(id(101 + 2 * k as u128)),
            "interval {k}"
        );
    }
    assert_eq!(
        reader.incident(running).unwrap().unwrap().row.snapshot,
        Some(id(200)),
        "the running interval kept its snapshot"
    );
    assert_eq!(r.inner.counts.snapshots_stored.load(Ordering::Relaxed), 7);
    assert_eq!(r.inner.counts.snapshots_dropped.load(Ordering::Relaxed), 0);
}

/// Motion intervals' snapshots take at most half the snapshot slots, so objects' always have the
/// rest; a motion ask refused for want of room is told to the camera's step through the sink.
#[test]
fn motion_takes_at_most_half_the_snapshot_slots_and_a_refusal_is_told() {
    let (inner, live) = image_rig();
    let p = picture(160, 90, T0, &live);
    let motion_ask = |interval: Uuid| crate::camera::SnapshotAsk {
        incident: interval,
        at_us: T0,
        boxes: Vec::new(),
        motion: Some(Rect::new(0.2, 0.2, 0.3, 0.3).unwrap()),
        region: None,
    };
    let cam = |n: usize| -> Arc<str> { Arc::from(camera_id(n).as_str()) };
    for n in 0..4 {
        assert!(images::offer_snapshot(
            &inner,
            n,
            &cam(n),
            &motion_ask(id(50 + n as u128)),
            &p
        ));
    }
    assert!(!images::offer_snapshot(
        &inner,
        4,
        &cam(4),
        &motion_ask(id(54)),
        &p
    ));
    assert_eq!(inner.lock_images().counts(), (0, 4));
    for n in 5..9 {
        assert!(images::offer_snapshot(
            &inner,
            n,
            &cam(n),
            &ask(id(60 + n as u128), T0),
            &p
        ));
    }
    assert_eq!(inner.lock_images().counts(), (0, 8));

    // Through the sink's share of an output: the refusal is kept for the camera's step until it is taken.
    let id9 = cam(9);
    let camera = CameraRef {
        index: 9,
        id: &id9,
        model: crate::runtime::FIRST_MODEL,
    };
    let out = |snapshot| StepOut {
        report: Default::default(),
        incidents: Vec::new(),
        snapshot,
        extra_snapshots: Vec::new(),
        left_states: None,
    };
    inner.take_step(camera, &out(Some(motion_ask(id(70)))), Some(&p));
    inner.take_step(camera, &out(None), Some(&p));
    let lost = |inner: &Inner| std::mem::take(&mut inner.lock_cameras().get_mut(&9).unwrap().lost);
    assert_eq!(lost(&inner), [id(70)]);
    assert!(lost(&inner).is_empty());
}

/// The image thread encodes object incidents' snapshots first, then motion intervals', then
/// previews, each oldest first.
#[test]
fn item6_object_snapshots_are_encoded_before_motion_ones() {
    let (inner, live) = image_rig();
    let p = picture(160, 90, T0, &live);
    let cam = |n: usize| -> Arc<str> { Arc::from(camera_id(n).as_str()) };
    let motion_ask = |interval: Uuid| crate::camera::SnapshotAsk {
        incident: interval,
        at_us: T0,
        boxes: Vec::new(),
        motion: Some(Rect::new(0.2, 0.2, 0.3, 0.3).unwrap()),
        region: None,
    };
    images::offer_preview(&inner, 8, &cam(8), &p);
    for n in 0..4 {
        assert!(images::offer_snapshot(
            &inner,
            n,
            &cam(n),
            &motion_ask(id(50 + n as u128)),
            &p
        ));
    }
    for n in 4..8 {
        assert!(images::offer_snapshot(
            &inner,
            n,
            &cam(n),
            &ask(id(60 + n as u128), T0),
            &p
        ));
    }
    let order: Vec<_> =
        std::iter::from_fn(|| inner.lock_images().next().map(|j| j.summary())).collect();
    assert_eq!(
        order,
        [
            (4, "object"),
            (5, "object"),
            (6, "object"),
            (7, "object"),
            (0, "motion"),
            (1, "motion"),
            (2, "motion"),
            (3, "motion"),
            (8, "preview"),
        ]
    );
}

/// An object incident's snapshot that finds no room displaces the newest waiting motion snapshot
/// instead of being refused: with all 8 slots taken (4 motion, 4 object), and with its camera at its bound of 3 jobs
/// and no preview to give way. The displaced job is counted as dropped, no longer waited for by the writer, and told
/// to its camera's step as lost, so the interval asks again. A motion snapshot never displaces anything.
#[test]
fn item6_an_object_snapshot_displaces_the_newest_motion_snapshot() {
    let (inner, live) = image_rig();
    let p = picture(160, 90, T0, &live);
    let cam = |n: usize| -> Arc<str> { Arc::from(camera_id(n).as_str()) };
    for n in 0..10 {
        let id = cam(n);
        inner.camera_id(CameraRef {
            index: n,
            id: &id,
            model: crate::runtime::FIRST_MODEL,
        });
    }
    let motion_ask = |interval: Uuid| crate::camera::SnapshotAsk {
        incident: interval,
        at_us: T0,
        boxes: Vec::new(),
        motion: Some(Rect::new(0.2, 0.2, 0.3, 0.3).unwrap()),
        region: None,
    };
    let lost = |inner: &Inner, n: usize| {
        std::mem::take(&mut inner.lock_cameras().get_mut(&n).unwrap().lost)
    };
    for n in 0..4 {
        assert!(images::offer_snapshot(
            &inner,
            n,
            &cam(n),
            &motion_ask(id(50 + n as u128)),
            &p
        ));
    }
    for n in 4..8 {
        assert!(images::offer_snapshot(
            &inner,
            n,
            &cam(n),
            &ask(id(60 + n as u128), T0),
            &p
        ));
    }
    assert_eq!(inner.lock_images().counts(), (0, 8));
    // A motion ask finds no room and displaces nothing.
    assert!(!images::offer_snapshot(
        &inner,
        9,
        &cam(9),
        &motion_ask(id(59)),
        &p
    ));
    assert_eq!(count(&inner, |c| &c.snapshots_dropped), 1);
    // An object's displaces the newest motion job, camera 3's.
    assert!(images::offer_snapshot(
        &inner,
        8,
        &cam(8),
        &ask(id(68), T0),
        &p
    ));
    assert_eq!(inner.lock_images().counts(), (0, 8));
    assert_eq!(count(&inner, |c| &c.snapshots_dropped), 2);
    assert!(!inner.motion_jobs_pending(id(53)));
    assert!(inner.motion_jobs_pending(id(52)));
    assert_eq!(lost(&inner, 3), [id(53)]);
    assert!(lost(&inner, 2).is_empty());
    let order: Vec<_> =
        std::iter::from_fn(|| inner.lock_images().next().map(|j| j.summary())).collect();
    assert_eq!(
        order
            .iter()
            .filter(|(_, kind)| *kind == "motion")
            .map(|(n, _)| *n)
            .collect::<Vec<_>>(),
        [0, 1, 2]
    );

    // A camera at its bound with no preview: its object displaces its own motion job.
    let (inner, live) = image_rig();
    let p = picture(160, 90, T0, &live);
    let id0 = cam(0);
    inner.camera_id(CameraRef {
        index: 0,
        id: &id0,
        model: crate::runtime::FIRST_MODEL,
    });
    assert!(images::offer_snapshot(
        &inner,
        0,
        &cam(0),
        &ask(id(90), T0),
        &p
    ));
    assert!(images::offer_snapshot(
        &inner,
        0,
        &cam(0),
        &motion_ask(id(92)),
        &p
    ));
    assert!(images::offer_snapshot(
        &inner,
        0,
        &cam(0),
        &ask(id(91), T0),
        &p
    ));
    assert_eq!(inner.lock_images().counts(), (0, 3));
    assert!(images::offer_snapshot(
        &inner,
        0,
        &cam(0),
        &ask(id(93), T0),
        &p
    ));
    assert_eq!(inner.lock_images().counts(), (0, 3));
    assert!(!inner.motion_jobs_pending(id(92)));
    assert_eq!(lost(&inner, 0), [id(92)]);
    let order: Vec<_> =
        std::iter::from_fn(|| inner.lock_images().next().map(|j| j.summary())).collect();
    assert_eq!(order, [(0, "object"), (0, "object"), (0, "object")]);
}

fn picture(width: u16, height: u16, at_us: Us, live: &LivePictures) -> HeldPicture {
    let y = vec![16; usize::from(width) * usize::from(height)];
    let uv = vec![128; usize::from(width) * usize::from(height) / 2];
    let p = Picture::from_nv12(at_us, 0, width, height, 16.0 / 9.0, y, uv).unwrap();
    HeldPicture::new(p, live)
}

fn snapshot_box(track: u128, rect: Rect, active: bool) -> crate::camera::SnapshotBox {
    crate::camera::SnapshotBox {
        track: id(track),
        class: 1,
        rect,
        active,
    }
}

fn ask(incident: Uuid, at_us: Us) -> crate::camera::SnapshotAsk {
    crate::camera::SnapshotAsk {
        incident,
        at_us,
        boxes: vec![snapshot_box(
            1,
            Rect::new(0.1, 0.1, 0.2, 0.3).unwrap(),
            true,
        )],
        motion: None,
        region: None,
    }
}

fn image_rig() -> (Arc<Inner>, LivePictures) {
    let clock = TestClock::new();
    (
        Inner::new(clock.clock(), Limits::default(), double_run(), false),
        LivePictures::new(),
    )
}

fn count(inner: &Inner, f: impl Fn(&Counts) -> &AtomicU64) -> u64 {
    f(&inner.counts).load(Ordering::Relaxed)
}

#[test]
fn image_jobs_are_bounded_per_camera_and_previews_give_way_first() {
    let (inner, live) = image_rig();
    let cam: Arc<str> = Arc::from(camera_id(0).as_str());
    // Five previews of one camera: three kept, the oldest two dropped.
    for n in 0..5 {
        let p = picture(160, 90, T0 + n, &live);
        images::offer_preview(&inner, 0, &cam, &p);
    }
    assert_eq!(inner.lock_images().counts(), (3, 0));
    assert_eq!(count(&inner, |c| &c.previews_dropped), 2);
    // The jobs hold copies: no decoder picture is held once the calls returned.
    assert_eq!(live.now(), 0);
    assert_eq!(live.max(), 1);
    // A snapshot replaces the camera's oldest preview; a second of the same incident replaces the first.
    let p = picture(160, 90, T0 + 10, &live);
    images::offer_snapshot(&inner, 0, &cam, &ask(id(9), T0 + 10), &p);
    assert_eq!(inner.lock_images().counts(), (2, 1));
    images::offer_snapshot(&inner, 0, &cam, &ask(id(9), T0 + 11), &p);
    assert_eq!(inner.lock_images().counts(), (2, 1));
    assert_eq!(count(&inner, |c| &c.snapshots_dropped), 1);
    // Two more incidents: the previews go; a fourth finds no room and is dropped.
    images::offer_snapshot(&inner, 0, &cam, &ask(id(10), T0 + 12), &p);
    images::offer_snapshot(&inner, 0, &cam, &ask(id(11), T0 + 13), &p);
    assert_eq!(inner.lock_images().counts(), (0, 3));
    images::offer_snapshot(&inner, 0, &cam, &ask(id(12), T0 + 14), &p);
    assert_eq!(inner.lock_images().counts(), (0, 3));
    assert_eq!(count(&inner, |c| &c.snapshots_dropped), 2);
    assert_eq!(count(&inner, |c| &c.previews_dropped), 5);
    // A preview of a camera with three snapshots waiting is dropped.
    images::offer_preview(&inner, 0, &cam, &p);
    assert_eq!(inner.lock_images().counts(), (0, 3));
    assert_eq!(count(&inner, |c| &c.previews_dropped), 6);
    drop(p);
    assert_eq!(live.now(), 0);
}

/// A motion interval's snapshot jobs are counted from the queue taking one until it is resolved,
/// so the writer knows what it waits for: a job replaced by a newer of the same interval is counted once, and one
/// that ends without a snapshot for the writer (handed to a camera the outputs no longer know, an encode that fails,
/// its camera removed) is resolved where it ends.
#[test]
fn a_motion_intervals_snapshot_jobs_are_counted_until_resolved() {
    struct Failing;
    impl StillEncoder for Failing {
        fn encode(&mut self, _: &Picture, _: u16, _: u8) -> Result<Still, VisionError> {
            Err(VisionError::BadGeometry)
        }
    }
    let (inner, live) = image_rig();
    let cam: Arc<str> = Arc::from(camera_id(0).as_str());
    let p = picture(160, 90, T0, &live);
    let motion_ask = |interval: Uuid, at_us: Us| crate::camera::SnapshotAsk {
        incident: interval,
        at_us,
        boxes: Vec::new(),
        motion: Some(Rect::new(0.2, 0.2, 0.3, 0.3).unwrap()),
        region: None,
    };
    images::offer_snapshot(&inner, 0, &cam, &motion_ask(id(20), T0), &p);
    assert!(inner.motion_jobs_pending(id(20)));
    images::offer_snapshot(&inner, 0, &cam, &motion_ask(id(20), T0 + 1), &p);
    assert_eq!(inner.lock_images().counts(), (0, 1));
    let job = inner.lock_images().next().unwrap();
    images::encode(&inner, &mut FakeEncoder::default(), job);
    assert!(
        !inner.motion_jobs_pending(id(20)),
        "the one job, refused by the writer's side, is resolved"
    );

    images::offer_snapshot(&inner, 0, &cam, &motion_ask(id(21), T0), &p);
    let job = inner.lock_images().next().unwrap();
    images::encode(&inner, &mut Failing, job);
    assert!(!inner.motion_jobs_pending(id(21)));

    images::offer_snapshot(&inner, 0, &cam, &motion_ask(id(22), T0), &p);
    assert!(inner.motion_jobs_pending(id(22)));
    images::forget_camera(&inner, 0);
    assert!(!inner.motion_jobs_pending(id(22)));

    // An object's snapshot is never counted.
    images::offer_snapshot(&inner, 0, &cam, &ask(id(23), T0), &p);
    assert!(!inner.motion_jobs_pending(id(23)));
}

#[test]
fn image_jobs_are_bounded_overall_at_24_previews_and_8_snapshots() {
    let (inner, live) = image_rig();
    let p = picture(160, 90, T0, &live);
    for camera in 0..10 {
        let cam: Arc<str> = Arc::from(camera_id(camera).as_str());
        for _ in 0..3 {
            images::offer_preview(&inner, camera, &cam, &p);
        }
    }
    assert_eq!(inner.lock_images().counts(), (24, 0));
    assert_eq!(count(&inner, |c| &c.previews_dropped), 6);
    for camera in 10..20 {
        let cam: Arc<str> = Arc::from(camera_id(camera).as_str());
        images::offer_snapshot(
            &inner,
            camera,
            &cam,
            &ask(Uuid::from_u128(1_000 + camera as u128), T0),
            &p,
        );
    }
    assert_eq!(inner.lock_images().counts(), (24, 8));
    assert_eq!(count(&inner, |c| &c.snapshots_dropped), 2);
    // Snapshots first, oldest first; then previews.
    let first = inner.lock_images().next().unwrap();
    assert!(first.is_snapshot());
    // A removed camera's waiting jobs go.
    images::forget_camera(&inner, 9);
    images::forget_camera(&inner, 11);
    assert_eq!(inner.lock_images().counts(), (21, 6));
    assert_eq!(count(&inner, |c| &c.previews_dropped), 9);
    assert_eq!(count(&inner, |c| &c.snapshots_dropped), 3);
}

#[test]
fn the_image_thread_encodes_previews_at_320_and_snapshots_at_640_and_320_never_enlarging() {
    let (inner, live) = image_rig();
    let cam: Arc<str> = Arc::from(camera_id(0).as_str());
    // The camera is known to the sink, as on its first output.
    inner.camera_id(CameraRef {
        index: 0,
        id: &cam,
        model: crate::runtime::FIRST_MODEL,
    });
    let mut encoder = FakeEncoder::default();
    let big = picture(640, 360, T0, &live);
    images::offer_preview(&inner, 0, &cam, &big);
    images::offer_snapshot(&inner, 0, &cam, &ask(id(9), T0), &big);
    let small = picture(160, 90, T0 + 1, &live);
    images::offer_snapshot(&inner, 0, &cam, &ask(id(10), T0 + 1), &small);
    while let Some(job) = inner.lock_images().next() {
        images::encode(&inner, &mut encoder, job);
    }
    // Each snapshot's subject crop follows its widths: 288×162 on the 640 picture, 72×40 on the 160 one.
    assert_eq!(
        *encoder.asked.lock().unwrap(),
        vec![
            (640, 70),
            (320, 70),
            (288, 70),
            (160, 70),
            (72, 70),
            (320, 60)
        ]
    );
    let msgs = inner.lock_inbox().take();
    let kinds: Vec<String> = msgs
        .iter()
        .map(|m| match m {
            Msg::Snapshot(s) => format!(
                "snapshot {:?} subject {:?}",
                s.stills.iter().map(|s| s.width).collect::<Vec<_>>(),
                s.subject
                    .as_ref()
                    .map(|(_, still)| (still.width, still.height))
            ),
            Msg::Preview { still, .. } => format!("preview {}", still.width),
            _ => "other".to_string(),
        })
        .collect();
    assert_eq!(
        kinds,
        [
            "snapshot [640, 320] subject Some((288, 162))",
            "snapshot [160] subject Some((72, 40))",
            "preview 320"
        ]
    );
}

/// An encoder whose still at the picture's own width is its NV12 planes, Y then CbCr; narrower stills are 4 bytes.
struct PlanesEncoder;

impl StillEncoder for PlanesEncoder {
    fn encode(
        &mut self,
        picture: &Picture,
        width: u16,
        _quality: u8,
    ) -> Result<Still, VisionError> {
        if width > picture.width() || width == 0 {
            return Err(VisionError::BadGeometry);
        }
        let (bytes, height) = if width == picture.width() {
            let (y, uv) = picture.to_nv12();
            ([y, uv].concat(), picture.height())
        } else {
            let h = u32::from(width) * u32::from(picture.height()) / u32::from(picture.width());
            (vec![1, 2, 3, 4], u16::try_from(h).unwrap() & !1)
        };
        Ok(Still {
            width,
            height,
            media_type: "image/webp",
            bytes,
        })
    }
}

#[test]
fn the_stored_subject_crop_holds_the_region_of_the_analysis_picture() {
    let dir = TempDir::new("subject");
    let (store, run) = open_store(dir.path());
    let mut r = Rig::new(Some(store), run.clone(), Box::new(|_, _| None));
    let cam = Arc::clone(&r.cam);
    let (a, i) = (id(1), id(9));
    r.inner.camera_id(CameraRef {
        index: 0,
        id: &cam,
        model: crate::runtime::FIRST_MODEL,
    });
    r.writer.queue_ops(
        &cam,
        vec![
            r.track(a, T0, Some(T0 + SEC)),
            WriteOp::Incident(incident_row(&run, &cam, i, vec![a], Some(T0 + SEC))),
        ],
    );
    r.pump_at(T0 + SEC);
    // A 640×360 picture whose bytes say where they are.
    let live = LivePictures::new();
    let y: Vec<u8> = (0..640 * 360)
        .map(|n| ((n % 640) * 3 + (n / 640) * 5) as u8)
        .collect();
    let uv: Vec<u8> = (0..640 * 180)
        .map(|n| ((n % 640) + (n / 640) * 11) as u8)
        .collect();
    let source = Picture::from_nv12(
        T0 + 500 * MS,
        0,
        640,
        360,
        16.0 / 9.0,
        y.clone(),
        uv.clone(),
    )
    .unwrap();
    let held = HeldPicture::new(source, &live);
    // A 160×96 box at (240, 132): the crop is 256×144 at (192, 108).
    let ask = crate::camera::SnapshotAsk {
        incident: i,
        at_us: T0 + 500 * MS,
        boxes: vec![crate::camera::SnapshotBox {
            track: a,
            class: 1,
            rect: Rect::new(0.375, 132.0 / 360.0, 0.25, 96.0 / 360.0).unwrap(),
            active: true,
        }],
        motion: None,
        region: None,
    };
    images::offer_snapshot(&r.inner, 0, &cam, &ask, &held);
    drop(held);
    let job = r.inner.lock_images().next().unwrap();
    images::encode(&r.inner, &mut PlanesEncoder, job);
    let msgs = r.inner.lock_inbox().take();
    assert_eq!(msgs.len(), 1);
    let snapshot = match &msgs[0] {
        Msg::Snapshot(s) => s.snapshot,
        _ => panic!("not a snapshot"),
    };
    r.clock.set(T0 + 2 * SEC);
    for msg in msgs {
        r.writer.message(msg, T0 + 2 * SEC);
    }
    assert_eq!(r.inner.counts.snapshots_stored.load(Ordering::Relaxed), 1);

    let reader = r.writer_store_reader(dir.path());
    let crop = reader.snapshot_subject_image(snapshot).unwrap().unwrap();
    assert_eq!((crop.width, crop.height), (256, 144));
    let mut want = Vec::new();
    for row in 108..252 {
        want.extend_from_slice(&y[row * 640 + 192..row * 640 + 448]);
    }
    for row in 54..126 {
        want.extend_from_slice(&uv[row * 640 + 192..row * 640 + 448]);
    }
    assert_eq!(crop.bytes, want);
    // The incident tells its region; the snapshot's own widths are unchanged.
    let record = reader.incident(i).unwrap().unwrap();
    assert_eq!(record.snapshot_widths, [320, 640]);
    let subject = record.snapshot_subject.unwrap();
    assert_eq!((subject.width, subject.height), (256, 144));
    let region = subject.region;
    assert_eq!(
        (region.x, region.y, region.w, region.h),
        (0.3, 0.3, 0.4, 0.4)
    );
    // The mirror's incident names the crop, its region in rounded fractions.
    let meta = r.inner.snapshot_meta(snapshot).unwrap();
    assert_eq!(meta.subject, Some((region, 256)));
    let mut state = incident_state(9, Some(T0 + SEC), Kind::Object);
    state.snapshot = Some(snapshot);
    let incident = convert::api_incident(&cam, &state, Some(&meta)).unwrap();
    let json = serde_json::to_value(incident.snapshot.unwrap()).unwrap();
    assert_eq!(
        json["subject"],
        serde_json::json!({"region": {"x": 0.3, "y": 0.3, "width": 0.4, "height": 0.4}, "widths": [256]})
    );
}

#[test]
fn a_snapshot_without_boxes_or_with_a_too_wide_union_gets_no_crop() {
    let (inner, live) = image_rig();
    let cam: Arc<str> = Arc::from(camera_id(0).as_str());
    inner.camera_id(CameraRef {
        index: 0,
        id: &cam,
        model: crate::runtime::FIRST_MODEL,
    });
    let p = picture(640, 360, T0, &live);
    let mut none = ask(id(9), T0);
    none.boxes.clear();
    let mut wide = ask(id(10), T0);
    wide.boxes = vec![
        snapshot_box(1, Rect::new(0.05, 0.4, 0.1, 0.2).unwrap(), true),
        snapshot_box(2, Rect::new(0.85, 0.4, 0.1, 0.2).unwrap(), true),
    ];
    images::offer_snapshot(&inner, 0, &cam, &none, &p);
    images::offer_snapshot(&inner, 0, &cam, &wide, &p);
    let mut encoder = FakeEncoder::default();
    while let Some(job) = inner.lock_images().next() {
        images::encode(&inner, &mut encoder, job);
    }
    assert_eq!(
        *encoder.asked.lock().unwrap(),
        vec![(640, 70), (320, 70), (640, 70), (320, 70)]
    );
    for msg in inner.lock_inbox().take() {
        match msg {
            Msg::Snapshot(s) => assert!(s.subject.is_none()),
            _ => panic!("not a snapshot"),
        }
    }
}

/// The crop frames the members active at the snapshot's run, so a parked car that was active
/// earlier does not widen it past the limit; with no active member it frames every measured box. The stored boxes keep
/// every member, each with its flag.
#[test]
fn the_crop_frames_the_active_members_and_falls_back_to_every_box() {
    let (inner, live) = image_rig();
    let cam: Arc<str> = Arc::from(camera_id(0).as_str());
    inner.camera_id(CameraRef {
        index: 0,
        id: &cam,
        model: crate::runtime::FIRST_MODEL,
    });
    let p = picture(640, 360, T0, &live);
    // A 160×96 dog at (240, 132), whose crop is 256×144 at (192, 108), and a car parked far to the right.
    let dog = Rect::new(0.375, 132.0 / 360.0, 0.25, 96.0 / 360.0).unwrap();
    let car = Rect::new(0.85, 0.4, 0.1, 0.2).unwrap();
    let mut moving = ask(id(9), T0);
    moving.boxes = vec![snapshot_box(1, dog, true), snapshot_box(2, car, false)];
    // No member active: every box counts, and the two together are too wide for a crop.
    let mut still = ask(id(10), T0);
    still.boxes = vec![snapshot_box(1, dog, false), snapshot_box(2, car, false)];
    images::offer_snapshot(&inner, 0, &cam, &moving, &p);
    images::offer_snapshot(&inner, 0, &cam, &still, &p);
    let mut encoder = FakeEncoder::default();
    while let Some(job) = inner.lock_images().next() {
        images::encode(&inner, &mut encoder, job);
    }
    let msgs: Vec<_> = inner
        .lock_inbox()
        .take()
        .into_iter()
        .map(|msg| match msg {
            Msg::Snapshot(s) => s,
            _ => panic!("not a snapshot"),
        })
        .collect();
    assert_eq!(msgs.len(), 2);
    let (region, crop) = msgs[0].subject.as_ref().unwrap();
    assert_eq!(
        (region.x, region.y, region.w, region.h),
        (0.3, 0.3, 0.4, 0.4)
    );
    assert_eq!(crop.width, 256);
    assert!(msgs[1].subject.is_none());
    let boxes: serde_json::Value = serde_json::from_str(&msgs[0].boxes_json).unwrap();
    assert_eq!(boxes.as_array().unwrap().len(), 2);
    assert_eq!(boxes[0]["active"], true);
    assert_eq!(boxes[1]["active"], false);
}

// --- The mirror ---

fn track_state(n: u128, last_us: Us, confirmed: bool, end: Option<EndReason>) -> TrackState {
    TrackState {
        id: id(n),
        class: 1,
        start_us: T0,
        last_us,
        last_rect: Rect::new(0.1, 0.1, 0.2, 0.3).unwrap(),
        max_confidence: 0.8,
        confirmed_us: confirmed.then_some(T0),
        moved_us: None,
        counted_us: None,
        stationary_since_us: None,
        zones: Vec::new(),
        samples: 1,
        end,
    }
}

fn incident_state(n: u128, end_us: Option<Us>, kind: Kind) -> IncidentState {
    IncidentState {
        id: id(n),
        kind,
        start_us: T0 - 5 * SEC,
        end_us,
        activity_start_us: T0,
        activity_end_us: end_us.unwrap_or(T0),
        tracks: vec![id(1)],
        classes: vec![1],
        zones: vec![id(500)],
        entered: vec![],
        turned: Vec::new(),
        snapshot: None,
        motion_peak: None,
        motion_grid: None,
        detector_ran: true,
        close: end_us.map(|_| sw_incident::CloseReason::Ended),
        region: None,
        with_person: None,
    }
}

fn step_msg(run: &RunRow, lifecycle: Vec<Lifecycle>, incidents: Vec<IncidentEvent>) -> StepMsg {
    StepMsg {
        camera: Arc::from(camera_id(0).as_str()),
        run: Arc::new(run.clone()),
        received_us: T0,
        sample_us: T0,
        lifecycle,
        measured: Vec::new(),
        stored: Vec::new(),
        incidents,
        left_states: None,
    }
}

fn kinds(changes: &[(Uuid, AnalysisChange)]) -> Vec<(u128, &'static str)> {
    changes
        .iter()
        .map(|(key, c)| {
            (
                key.as_u128(),
                match c {
                    AnalysisChange::TrackUpsert { .. } => "track upsert",
                    AnalysisChange::TrackEnd { .. } => "track end",
                    AnalysisChange::IncidentUpsert { .. } => "incident upsert",
                    AnalysisChange::IncidentEnd { .. } => "incident end",
                },
            )
        })
        .collect()
}

fn last_us_of(change: &AnalysisChange) -> u64 {
    match change {
        AnalysisChange::TrackUpsert { track, .. } | AnalysisChange::TrackEnd { track, .. } => {
            u64::try_from(i64::from(track.last_us)).unwrap()
        }
        _ => 0,
    }
}

#[test]
fn the_mirror_coalesces_updates_to_one_a_second_and_never_coalesces_starts_or_ends() {
    let clock = TestClock::new();
    let run = double_run();
    let inner = Inner::new(clock.clock(), Limits::default(), run.clone(), true);
    let mut q = mirror::MirrorQueue::default();
    let push = |q: &mut mirror::MirrorQueue, l: Vec<Lifecycle>, i: Vec<IncidentEvent>| {
        mirror::push_step(q, &inner, &step_msg(&run, l, i), T0);
    };
    let take = |q: &mut mirror::MirrorQueue, now: Us| {
        let out = q.take(now, false);
        for (key, c) in &out {
            q.done(*key, c, now);
        }
        out
    };
    // An unconfirmed track is never published.
    push(
        &mut q,
        vec![Lifecycle::Started(track_state(7, T0, false, None))],
        vec![],
    );
    push(
        &mut q,
        vec![Lifecycle::Changed(track_state(7, T0, false, None))],
        vec![],
    );
    push(
        &mut q,
        vec![Lifecycle::Ended(track_state(
            7,
            T0,
            false,
            Some(EndReason::Expired),
        ))],
        vec![],
    );
    assert!(take(&mut q, T0).is_empty());
    // Confirmation publishes the start; five updates in the next second become one, the newest.
    push(
        &mut q,
        vec![Lifecycle::Confirmed(track_state(1, T0, true, None))],
        vec![],
    );
    assert_eq!(kinds(&take(&mut q, T0)), [(1, "track upsert")]);
    for n in 1..=5 {
        push(
            &mut q,
            vec![Lifecycle::Changed(track_state(
                1,
                T0 + n * 100 * MS,
                true,
                None,
            ))],
            vec![],
        );
    }
    assert!(take(&mut q, T0 + 500 * MS).is_empty());
    let out = take(&mut q, T0 + SEC);
    assert_eq!(kinds(&out), [(1, "track upsert")]);
    assert_eq!(last_us_of(&out[0].1), u64::try_from(T0 + 500 * MS).unwrap());
    // An end replaces a waiting update and is published at once.
    push(
        &mut q,
        vec![Lifecycle::Changed(track_state(
            1,
            T0 + 1_100 * MS,
            true,
            None,
        ))],
        vec![],
    );
    push(
        &mut q,
        vec![Lifecycle::Ended(track_state(
            1,
            T0 + 1_200 * MS,
            true,
            Some(EndReason::Lost),
        ))],
        vec![],
    );
    assert_eq!(kinds(&take(&mut q, T0 + 1_200 * MS)), [(1, "track end")]);
    // Never published again after its removal, whatever comes late.
    push(
        &mut q,
        vec![Lifecycle::Changed(track_state(
            1,
            T0 + 1_300 * MS,
            true,
            None,
        ))],
        vec![],
    );
    push(
        &mut q,
        vec![Lifecycle::Confirmed(track_state(
            1,
            T0 + 1_300 * MS,
            true,
            None,
        ))],
        vec![],
    );
    assert!(take(&mut q, T0 + 10 * SEC).is_empty());
    assert_eq!(q.len(), 0);
    // An incident opened, changed and closed between two takes: its start and its end, in that order.
    push(
        &mut q,
        vec![],
        vec![
            IncidentEvent::Opened(incident_state(30, None, Kind::Object)),
            IncidentEvent::Changed(incident_state(30, None, Kind::Object)),
            IncidentEvent::Closed(incident_state(30, Some(T0 + SEC), Kind::Object)),
        ],
    );
    // A motion incident: nothing from the step (the writer publishes it once its snapshots are stored), then one
    // end (the terminal upsert and removal).
    let motion = incident_state(31, Some(T0 + SEC), Kind::Motion);
    let before = q.len();
    push(&mut q, vec![], vec![IncidentEvent::Motion(motion.clone())]);
    assert_eq!(q.len(), before);
    mirror::push_motion(&mut q, &inner, &camera_id(0), &motion);
    assert_eq!(
        kinds(&take(&mut q, T0 + 11 * SEC)),
        [
            (30, "incident upsert"),
            (30, "incident end"),
            (31, "incident end")
        ]
    );
    // Arrival order across entries.
    push(
        &mut q,
        vec![Lifecycle::Confirmed(track_state(41, T0, true, None))],
        vec![],
    );
    push(
        &mut q,
        vec![Lifecycle::Confirmed(track_state(40, T0, true, None))],
        vec![],
    );
    assert_eq!(
        kinds(&take(&mut q, T0 + 12 * SEC)),
        [(41, "track upsert"), (40, "track upsert")]
    );
    assert_eq!(inner.counts.mirror_dropped.load(Ordering::Relaxed), 0);
}

#[test]
fn the_mirror_keeps_at_most_its_bound_of_entries() {
    let clock = TestClock::new();
    let run = double_run();
    let limits = Limits {
        mirror_entries: 4,
        ..Limits::default()
    };
    let inner = Inner::new(clock.clock(), limits, run.clone(), true);
    let mut q = mirror::MirrorQueue::default();
    for n in 1..=6 {
        mirror::push_step(
            &mut q,
            &inner,
            &step_msg(
                &run,
                vec![Lifecycle::Confirmed(track_state(n, T0, true, None))],
                vec![],
            ),
            T0,
        );
    }
    assert_eq!(q.len(), 4);
    assert_eq!(inner.counts.mirror_dropped.load(Ordering::Relaxed), 2);
    assert_eq!(
        kinds(&q.take(T0, false)),
        [
            (3, "track upsert"),
            (4, "track upsert"),
            (5, "track upsert"),
            (6, "track upsert")
        ]
    );
}

/// The publisher, stopping, finds its queue empty; just then the writer queues its last change
/// (a motion incident it published) and says it is done. The publisher still publishes that change before it stops.
#[test]
fn the_stopping_publisher_takes_the_writers_last_change() {
    let clock = TestClock::new();
    let run = double_run();
    let inner = Inner::new(clock.clock(), Limits::default(), run.clone(), true);
    inner.writer_done.store(false, Ordering::Release);
    let target = RecordingMirror::new();
    let calls = Arc::clone(&target.calls);
    let hook_inner = Arc::clone(&inner);
    *inner.mirror_found_empty.lock().unwrap() = Some(Box::new(move || {
        let msg = step_msg(
            &run,
            vec![Lifecycle::Confirmed(track_state(7, T0, true, None))],
            vec![],
        );
        mirror::push_step(
            &mut hook_inner.mirror.as_ref().unwrap().lock().unwrap(),
            &hook_inner,
            &msg,
            T0,
        );
        hook_inner.writer_done.store(true, Ordering::Release);
    }));
    inner.stop.store(true, Ordering::Release);
    let thread_inner = Arc::clone(&inner);
    std::thread::spawn(move || mirror::run(&thread_inner, Box::new(target)))
        .join()
        .unwrap();
    assert!(
        inner.mirror_found_empty.lock().unwrap().is_none(),
        "the interleaving ran"
    );
    let published: Vec<Uuid> = calls
        .lock()
        .unwrap()
        .iter()
        .flatten()
        .map(change_id)
        .collect();
    assert_eq!(published, vec![id(7)]);
}

#[test]
fn the_publisher_retries_an_unavailable_database_and_drops_only_what_is_refused() {
    let clock = TestClock::new();
    let run = double_run();
    let inner = Inner::new(clock.clock(), Limits::default(), run.clone(), true);
    let mut target = RecordingMirror::new();
    target.down.store(true, Ordering::Release);
    target.refuse = vec![id(2)];
    let calls = Arc::clone(&target.calls);
    let down = Arc::clone(&target.down);
    let push = |l: Vec<Lifecycle>| {
        let msg = step_msg(&run, l, vec![]);
        let mut q = inner.mirror.as_ref().unwrap().lock().unwrap();
        mirror::push_step(&mut q, &inner, &msg, T0);
    };
    push(vec![
        Lifecycle::Confirmed(track_state(1, T0, true, None)),
        Lifecycle::Confirmed(track_state(2, T0, true, None)),
    ]);
    let thread_inner = Arc::clone(&inner);
    let thread = std::thread::spawn(move || mirror::run(&thread_inner, Box::new(target)));
    // Down: nothing is published, nothing dropped; the changes wait for the backoff.
    std::thread::sleep(Duration::from_millis(100));
    assert!(calls.lock().unwrap().is_empty());
    down.store(false, Ordering::Release);
    clock.set(T0 + 10 * SEC);
    let deadline = Instant::now() + Duration::from_secs(5);
    while inner.counts.mirror_published.load(Ordering::Relaxed) < 1 {
        assert!(Instant::now() < deadline, "nothing published");
        std::thread::sleep(Duration::from_millis(5));
    }
    // The refused change of track 2 was dropped alone; track 1 was published.
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(inner.counts.mirror_dropped.load(Ordering::Relaxed), 1);
    let published: Vec<Uuid> = calls
        .lock()
        .unwrap()
        .iter()
        .flatten()
        .map(change_id)
        .collect();
    assert_eq!(published, vec![id(1)]);
    // Track 1 ends: published once as its end; then the thread stops.
    push(vec![Lifecycle::Ended(track_state(
        1,
        T0 + SEC,
        true,
        Some(EndReason::Lost),
    ))]);
    let deadline = Instant::now() + Duration::from_secs(5);
    while inner.counts.mirror_published.load(Ordering::Relaxed) < 2 {
        assert!(Instant::now() < deadline, "end not published");
        std::thread::sleep(Duration::from_millis(5));
    }
    inner.stop.store(true, Ordering::Release);
    thread.join().unwrap();
    let all: Vec<(u128, &str)> = calls
        .lock()
        .unwrap()
        .iter()
        .flat_map(|c| {
            kinds(
                &c.iter()
                    .map(|c| (change_id(c), c.clone()))
                    .collect::<Vec<_>>(),
            )
        })
        .collect();
    assert_eq!(all, [(1, "track upsert"), (1, "track end")]);
}

// --- Notices ---

struct NoticeRig {
    inner: Arc<Inner>,
    notices: Notices,
    rx: tokio::sync::mpsc::Receiver<IncidentNotice>,
    cam: Arc<str>,
}

fn notice_rig(channel: usize, outbox: usize) -> NoticeRig {
    let clock = TestClock::new();
    let (tx, rx) = tokio::sync::mpsc::channel(channel);
    NoticeRig {
        inner: Inner::new(clock.clock(), Limits::default(), double_run(), false),
        notices: Notices::new(Some(tx), Arc::new(Names), outbox),
        rx,
        cam: Arc::from(camera_id(0).as_str()),
    }
}

impl NoticeRig {
    fn event(&mut self, at: Us, event: IncidentEvent) {
        self.notices.event(&self.cam, at, at, &event);
    }
    fn tick(&mut self, now: Us) {
        self.notices.tick(now, &self.inner);
    }
    fn received(&mut self) -> Vec<(u128, NoticePhase, bool)> {
        let mut out = Vec::new();
        while let Ok(n) = self.rx.try_recv() {
            out.push((n.incident.as_u128(), n.phase, n.snapshot.is_some()));
        }
        out
    }
}

fn notice_image() -> NoticeImage {
    NoticeImage {
        snapshot: id(0xa1),
        subject: false,
        bytes: vec![1, 2, 3].into(),
        media_type: "image/webp".to_string(),
        width: 320,
        height: 180,
    }
}

#[test]
fn a_start_notice_waits_for_the_first_snapshot_or_2_s_and_an_end_follows_only_a_start() {
    let mut r = notice_rig(64, 4_096);
    let obj = |n, end| incident_state(n, end, Kind::Object);
    // Without a snapshot: the start at 2 s.
    r.event(T0, IncidentEvent::Opened(obj(1, None)));
    r.tick(T0 + 1_999 * MS);
    assert!(r.received().is_empty());
    r.tick(T0 + 2 * SEC);
    assert_eq!(r.received(), [(1, NoticePhase::Start, false)]);
    // With a snapshot: at once, carrying it.
    r.event(T0 + 2 * SEC, IncidentEvent::Opened(obj(2, None)));
    r.notices.snapshot(id(2), T0, Some(notice_image()), None);
    r.tick(T0 + 2_100 * MS);
    assert_eq!(r.received(), [(2, NoticePhase::Start, true)]);
    // Ends, once each.
    r.event(
        T0 + 3 * SEC,
        IncidentEvent::Closed(obj(1, Some(T0 + 3 * SEC))),
    );
    r.tick(T0 + 3 * SEC);
    r.tick(T0 + 4 * SEC);
    assert_eq!(r.received(), [(1, NoticePhase::End, false)]);
    // Opened and closed within 2 s without a snapshot: its start at 2 s, then its end at once.
    r.event(T0 + 5 * SEC, IncidentEvent::Opened(obj(3, None)));
    r.event(
        T0 + 5_500 * MS,
        IncidentEvent::Closed(obj(3, Some(T0 + 5_500 * MS))),
    );
    r.tick(T0 + 6 * SEC);
    assert!(r.received().is_empty());
    r.tick(T0 + 7 * SEC);
    assert_eq!(
        r.received(),
        [(3, NoticePhase::Start, false), (3, NoticePhase::End, false)]
    );
    // An incident this run never opened (closed by recovery after a restart) and motion incidents get none.
    r.event(
        T0 + 8 * SEC,
        IncidentEvent::Closed(obj(4, Some(T0 + 8 * SEC))),
    );
    r.event(
        T0 + 8 * SEC,
        IncidentEvent::Motion(incident_state(5, Some(T0 + 8 * SEC), Kind::Motion)),
    );
    r.tick(T0 + 20 * SEC);
    assert!(r.received().is_empty());
    assert_eq!(r.notices.pending(), 1, "incident 2 still open");
}

/// A zone reached after the start notice went gets one of its own, about who
/// reached which zone, with a picture from then or later, or the event's newest after 2 s without one. An entry already
/// told of is not told again.
#[test]
fn a_zone_reached_after_the_start_is_told_with_a_picture_from_then() {
    let mut r = notice_rig(64, 4_096);
    let picture = |n: u128| NoticeImage {
        snapshot: id(n),
        ..notice_image()
    };
    let state = |at: Us, entered: &[(u16, u128)]| IncidentState {
        activity_end_us: at,
        entered: entered.iter().map(|&(c, z)| (c, id(z))).collect(),
        ..incident_state(1, None, Kind::Object)
    };
    r.event(T0, IncidentEvent::Opened(state(T0, &[(2, 500)])));
    r.notices.snapshot(id(1), T0, Some(picture(1)), None);
    r.tick(T0 + 100 * MS);
    let start = r.rx.try_recv().unwrap();
    assert_eq!(start.entered, [(2, id(500).to_string())]);

    // Someone reaches the zone the car was in: told once a picture from then is stored.
    let at = T0 + 10 * SEC;
    r.event(at, IncidentEvent::Changed(state(at, &[(1, 500), (2, 500)])));
    r.tick(at + 100 * MS);
    assert!(r.rx.try_recv().is_err(), "waits for a picture");
    r.notices.snapshot(id(1), at, Some(picture(2)), None);
    r.tick(at + 200 * MS);
    let reached = r.rx.try_recv().unwrap();
    assert_eq!(reached.phase, NoticePhase::Reached);
    assert_eq!(reached.entered, [(1, id(500).to_string())]);
    assert_eq!(reached.classes, [1]);
    assert_eq!(reached.reached_us, Some(at));
    assert_eq!(reached.snapshot, Some(picture(2)));

    // Somebody standing still is in the next one: the event's last activity stays where it was, and the notice has a time
    // of its own all the same. No picture comes: the event's newest, after 2 s. Then nothing more but the end.
    let later = T0 + 20 * SEC;
    let all = [(1, 500), (1, 501), (2, 500)];
    r.event(later, IncidentEvent::Changed(state(at, &all)));
    r.tick(later + 1_900 * MS);
    assert!(r.rx.try_recv().is_err());
    r.tick(later + 2 * SEC);
    let reached = r.rx.try_recv().unwrap();
    assert_eq!(reached.zone_ids, [id(501).to_string()]);
    assert_eq!(reached.reached_us, Some(later));
    assert_eq!(reached.snapshot, Some(picture(2)));
    r.event(later + 3 * SEC, IncidentEvent::Closed(state(later, &all)));
    r.tick(later + 3 * SEC);
    assert_eq!(r.received(), [(1, NoticePhase::End, true)]);
}

/// An animal is Animal until it is sure what it is. The alert goes out at once with what is known
/// then; a name that comes later is told on its own, for the rules that ask for that species, and is no arrival in a zone.
#[test]
fn an_animal_named_after_the_start_is_told_once_and_is_no_arrival() {
    let state = |at: Us, class: u16, zones: &[u128]| IncidentState {
        activity_end_us: at,
        classes: vec![class],
        entered: zones.iter().map(|&z| (class, id(z))).collect(),
        ..incident_state(1, None, Kind::Object)
    };
    let (animal, dog, bird) = (3, 303, 301);
    let mut r = notice_rig(64, 4_096);
    r.event(T0, IncidentEvent::Opened(state(T0, animal, &[500])));
    r.tick(T0 + 2 * SEC);
    assert_eq!(r.rx.try_recv().unwrap().classes, [animal]);

    // A name that is gone again before its notice went was never sure.
    let at = T0 + 3 * SEC;
    r.event(at, IncidentEvent::Changed(state(at, bird, &[500])));
    r.event(at + SEC, IncidentEvent::Changed(state(at, animal, &[500])));
    r.tick(at + 3 * SEC);
    assert!(r.rx.try_recv().is_err());

    let at = T0 + 10 * SEC;
    r.event(at, IncidentEvent::Changed(state(at, dog, &[500])));
    r.tick(at + 100 * MS);
    assert!(r.rx.try_recv().is_err(), "waits for a picture");
    r.notices.snapshot(id(1), at, Some(notice_image()), None);
    r.tick(at + 200 * MS);
    let named = r.rx.try_recv().unwrap();
    assert_eq!(
        (named.phase, named.reached_us),
        (NoticePhase::Named, Some(at))
    );
    assert_eq!(named.classes, [dog]);
    assert_eq!(named.entered, [(dog, id(500).to_string())]);
    assert!(r.rx.try_recv().is_err());

    // It loses the name and gets it back: told already.
    for (n, class) in [animal, dog, dog].into_iter().enumerate() {
        let at = at + (n as Us + 1) * SEC;
        r.event(at, IncidentEvent::Changed(state(at, class, &[500])));
        r.tick(at + 2 * SEC);
        assert!(r.rx.try_recv().is_err());
    }
    // It walks into another zone, by its name: that is an arrival, and nothing about a name.
    let at = T0 + 30 * SEC;
    r.event(at, IncidentEvent::Changed(state(at, dog, &[500, 501])));
    r.tick(at + 2 * SEC);
    let reached = r.rx.try_recv().unwrap();
    assert_eq!(reached.phase, NoticePhase::Reached);
    assert_eq!(reached.entered, [(dog, id(501).to_string())]);
    // Another animal gets its name, and a moment later the dog is in a third zone: the name's notice, which goes first,
    // doesn't take the arrival's with it.
    let with_bird = |zones: &[u128]| IncidentState {
        classes: vec![bird, dog],
        ..state(at, dog, zones)
    };
    let named_at = T0 + 40 * SEC;
    let there_at = named_at + SEC;
    r.event(named_at, IncidentEvent::Changed(with_bird(&[500, 501])));
    r.event(
        there_at,
        IncidentEvent::Changed(with_bird(&[500, 501, 502])),
    );
    r.tick(named_at + 2 * SEC);
    let named = r.rx.try_recv().unwrap();
    assert_eq!(named.phase, NoticePhase::Named);
    assert_eq!(named.classes, [bird]);
    r.tick(there_at + 2 * SEC);
    let reached = r.rx.try_recv().unwrap();
    assert_eq!(reached.phase, NoticePhase::Reached);
    assert_eq!(reached.entered, [(dog, id(502).to_string())]);
    let over = T0 + 60 * SEC;
    r.event(over, IncidentEvent::Closed(with_bird(&[500, 501, 502])));
    r.tick(over);
    assert_eq!(r.received(), [(1, NoticePhase::End, true)]);
}

/// A dog the start told of as a car is told again as an animal, and later by its name. One that came to somebody's event as
/// a car is no news to anyone but the rules for its species, like any animal that does.
#[test]
fn a_car_of_the_start_that_is_an_animal_is_told_as_one() {
    let (dog_track, person_track) = (id(1), id(2));
    let state = |tracks: &[Uuid], classes: &[u16], turned: Option<u16>| IncidentState {
        tracks: tracks.to_vec(),
        classes: classes.to_vec(),
        turned: turned.map(|class| (dog_track, class)).into_iter().collect(),
        ..incident_state(1, None, Kind::Object)
    };
    let told = |events: &[IncidentState]| {
        let mut r = notice_rig(64, 4_096);
        let mut told = Vec::new();
        for (i, s) in events.iter().enumerate() {
            let at = T0 + 10 * SEC * i as Us;
            r.event(
                at,
                match i {
                    0 => IncidentEvent::Opened(s.clone()),
                    _ => IncidentEvent::Changed(s.clone()),
                },
            );
            r.tick(at + 2 * SEC);
            while let Ok(n) = r.rx.try_recv() {
                told.push((n.phase, n.classes));
            }
        }
        told
    };
    use NoticePhase::{Named, Start, Turned};
    let alone = [dog_track];
    assert_eq!(
        told(&[
            state(&alone, &[201], None),
            state(&alone, &[3], Some(3)),
            state(&alone, &[303], Some(303)),
        ]),
        [(Start, vec![201]), (Turned, vec![3]), (Named, vec![303])]
    );
    // Named by the time it is told.
    assert_eq!(
        told(&[
            state(&alone, &[201], None),
            state(&alone, &[303], Some(303)),
            state(&alone, &[303], Some(303)),
        ]),
        [(Start, vec![201]), (Turned, vec![303])]
    );
    // Found out before the start went, or come to a person's event.
    let both = [person_track, dog_track];
    assert_eq!(
        told(&[state(&alone, &[3], Some(3)), state(&alone, &[3], Some(3))]),
        [(Start, vec![3])]
    );
    assert_eq!(
        told(&[
            state(&[person_track], &[1], None),
            state(&both, &[1, 201], None),
            state(&both, &[1, 3], Some(3)),
            state(&both, &[1, 303], Some(303)),
        ]),
        [(Start, vec![1]), (Named, vec![303])]
    );
}

/// [`Names`], with motion notices on for camera 0 only.
struct MotionNames;

impl NoticeNames for MotionNames {
    fn camera(&self, camera_id: &str) -> String {
        Names.camera(camera_id)
    }
    fn class(&self, code: ClassCode) -> String {
        Names.class(code)
    }
    fn zone(&self, camera_id: &str, zone: Uuid) -> String {
        Names.zone(camera_id, zone)
    }
    fn motion_notifies(&self, camera: &str) -> bool {
        camera == camera_id(0)
    }
}

#[test]
fn a_motion_incident_notifies_at_once_where_its_camera_says_so() {
    let mut r = notice_rig(64, 4_096);
    r.notices = Notices::new(
        Some({
            let (tx, rx) = tokio::sync::mpsc::channel(64);
            r.rx = rx;
            tx
        }),
        Arc::new(MotionNames),
        4_096,
    );
    let motion = |n| IncidentEvent::Motion(incident_state(n, Some(T0 + 8 * SEC), Kind::Motion));
    // Camera 0 notifies: the start and the end together, at once (its snapshots, when it has any, were stored with
    // it).
    r.event(T0 + 8 * SEC, motion(5));
    // Camera 1 does not.
    let other: Arc<str> = Arc::from(camera_id(1).as_str());
    r.notices
        .event(&other, T0 + 8 * SEC, T0 + 8 * SEC, &motion(6));
    r.tick(T0 + 8 * SEC);
    let start = r.rx.try_recv().unwrap();
    let end = r.rx.try_recv().unwrap();
    assert!(r.rx.try_recv().is_err(), "nothing from camera 1");
    assert_eq!(
        (start.incident.as_u128(), start.phase, start.kind.as_str()),
        (5, NoticePhase::Start, "motion")
    );
    assert_eq!(start.camera_id, camera_id(0));
    assert_eq!(start.snapshot, None);
    assert_eq!(
        (end.incident.as_u128(), end.phase, end.end_us),
        (5, NoticePhase::End, Some(T0 + 8 * SEC))
    );
    assert_eq!(r.notices.pending(), 0);
    // With snapshots (the writer stores a motion incident's held snapshots right after its row), the notices
    // carry the newest, which is the best by motion score.
    r.event(T0 + 9 * SEC, motion(7));
    let image = |byte: u8| NoticeImage {
        bytes: vec![byte].into(),
        ..notice_image()
    };
    r.notices.snapshot(id(7), T0, Some(image(1)), None);
    r.notices.snapshot(id(7), T0, Some(image(2)), None);
    r.tick(T0 + 9 * SEC);
    let start = r.rx.try_recv().unwrap();
    let end = r.rx.try_recv().unwrap();
    assert_eq!(start.snapshot, Some(image(2)));
    assert_eq!(end.snapshot, Some(image(2)));
}

#[test]
fn notice_fields_come_from_the_incident_and_the_names() {
    let mut r = notice_rig(4, 16);
    r.event(
        T0,
        IncidentEvent::Opened(incident_state(1, None, Kind::Object)),
    );
    r.notices.snapshot(id(1), T0, Some(notice_image()), None);
    r.tick(T0);
    r.event(
        T0,
        IncidentEvent::Closed(incident_state(1, Some(T0 + 9 * SEC), Kind::Object)),
    );
    r.tick(T0);
    let start = r.rx.try_recv().unwrap();
    let end = r.rx.try_recv().unwrap();
    assert_eq!(start.kind, "object");
    assert_eq!(start.camera_id, camera_id(0));
    assert_eq!(start.camera_name, format!("name of {}", camera_id(0)));
    assert_eq!(
        (start.classes.clone(), start.class_names.clone()),
        (vec![1], vec!["class-1".to_string()])
    );
    assert_eq!(start.zone_ids, vec![id(500).to_string()]);
    assert_eq!(start.zone_names, vec![format!("zone-{}", id(500))]);
    assert_eq!(
        (start.start_us, start.activity_start_us, start.end_us),
        (T0 - 5 * SEC, T0, None)
    );
    assert_eq!(start.snapshot, Some(notice_image()));
    assert_eq!(
        (end.phase, end.end_us),
        (NoticePhase::End, Some(T0 + 9 * SEC))
    );
}

#[test]
fn a_full_notice_channel_keeps_notices_in_order_and_the_outbox_bound_drops_a_start_with_its_end() {
    let mut r = notice_rig(2, 3);
    for n in 1..=3 {
        r.event(
            T0,
            IncidentEvent::Opened(incident_state(n, None, Kind::Object)),
        );
    }
    r.tick(T0 + 2 * SEC);
    // Two in the channel, one waiting.
    assert_eq!(
        r.received(),
        [
            (1, NoticePhase::Start, false),
            (2, NoticePhase::Start, false)
        ]
    );
    r.tick(T0 + 2 * SEC);
    assert_eq!(r.received(), [(3, NoticePhase::Start, false)]);
    assert_eq!(r.inner.counts.notices_sent.load(Ordering::Relaxed), 3);
    // Six starts due at once with an outbox of 3: the three oldest are dropped, and their ends later.
    for n in 10..=15 {
        r.event(
            T0 + 3 * SEC,
            IncidentEvent::Opened(incident_state(n, None, Kind::Object)),
        );
    }
    r.tick(T0 + 5 * SEC);
    assert_eq!(r.inner.counts.notices_dropped.load(Ordering::Relaxed), 3);
    r.event(
        T0 + 6 * SEC,
        IncidentEvent::Closed(incident_state(10, Some(T0 + 6 * SEC), Kind::Object)),
    );
    r.event(
        T0 + 6 * SEC,
        IncidentEvent::Closed(incident_state(13, Some(T0 + 6 * SEC), Kind::Object)),
    );
    r.tick(T0 + 6 * SEC);
    assert_eq!(r.inner.counts.notices_dropped.load(Ordering::Relaxed), 4);
    let mut got = r.received();
    r.tick(T0 + 6 * SEC);
    got.extend(r.received());
    assert_eq!(
        got,
        [
            (13, NoticePhase::Start, false),
            (14, NoticePhase::Start, false),
            (15, NoticePhase::Start, false),
            (13, NoticePhase::End, false),
        ]
    );
    assert_eq!(r.inner.counts.notices_sent.load(Ordering::Relaxed), 7);
}

#[test]
fn a_preview_finished_after_its_camera_was_removed_is_not_stored() {
    let dir = TempDir::new("late-preview");
    let (store, run) = open_store(dir.path());
    let mut r = Rig::new(Some(store), run, Box::new(|_, _| None));
    let cam = Arc::clone(&r.cam);
    let live = LivePictures::new();
    r.inner.camera_id(CameraRef {
        index: 0,
        id: &cam,
        model: crate::runtime::FIRST_MODEL,
    });
    // The image thread takes the camera's preview job and is encoding it when the camera is removed.
    let p = picture(160, 90, T0, &live);
    images::offer_preview(&r.inner, 0, &cam, &p);
    let job = r.inner.lock_images().next().unwrap();
    r.inner.camera_removed(0, &cam);
    // The server's cleanup task, queued after `remove_camera` returned.
    let ran = Arc::new(AtomicBool::new(false));
    let ran_task = Arc::clone(&ran);
    r.inner
        .send(Msg::Task(Box::new(move |_store: &mut AnalysisStore| {
            ran_task.store(true, Ordering::Release);
        })));
    // The encode finishes after it.
    images::encode(&r.inner, &mut FakeEncoder::default(), job);
    let msgs = r.inner.lock_inbox().take();
    for msg in msgs {
        r.writer.message(msg, T0);
    }
    assert!(ran.load(Ordering::Acquire));
    let reader = r.writer_store_reader(dir.path());
    assert!(
        reader.preview_at(&cam, T0, SEC).unwrap().is_none(),
        "a preview of the removed camera was stored"
    );
    assert_eq!(count(&r.inner, |c| &c.previews_dropped), 1);
}

/// A camera retired (deleted, its footage kept) while its closed motion interval waits for a
/// second snapshot encode. The removal forces the incident through the writer ahead of the task that closes the
/// camera to writes: the row is stored with the snapshot already held, the mirror's end names that stored snapshot,
/// and the encode that finishes after the retirement stores nothing.
#[test]
fn item1_a_retired_cameras_waiting_motion_incident_is_stored_before_the_camera_closes() {
    let dir = TempDir::new("motion-retired");
    let (store, run) = open_store(dir.path());
    let mut r = Rig::new_with(Some(store), run.clone(), Box::new(|_, _| None), true);
    let cam = Arc::clone(&r.cam);
    let live = LivePictures::new();
    r.inner.camera_id(CameraRef {
        index: 0,
        id: &cam,
        model: crate::runtime::FIRST_MODEL,
    });
    let interval = id(30);
    let motion_ask = |at_us: Us| crate::camera::SnapshotAsk {
        incident: interval,
        at_us,
        boxes: Vec::new(),
        motion: Some(Rect::new(0.2, 0.2, 0.3, 0.3).unwrap()),
        region: None,
    };
    let now = T0 + SEC;
    r.clock.set(now);
    // The first snapshot is encoded and reaches the writer, which holds it.
    let p = picture(160, 90, T0, &live);
    images::offer_snapshot(&r.inner, 0, &cam, &motion_ask(T0), &p);
    let job = r.inner.lock_images().next().unwrap();
    images::encode(&r.inner, &mut FakeEncoder::default(), job);
    // The second is taken by the image thread and blocked there.
    let p = picture(160, 90, T0 + 2 * SEC, &live);
    images::offer_snapshot(&r.inner, 0, &cam, &motion_ask(T0 + 2 * SEC), &p);
    let blocked = r.inner.lock_images().next().unwrap();
    assert!(r.inner.motion_jobs_pending(interval));
    // The interval closes: its incident waits for the blocked encode.
    let mut motion = incident_state(30, Some(T0 + 5 * SEC), Kind::Motion);
    motion.tracks.clear();
    motion.classes.clear();
    motion.zones.clear();
    motion.motion_peak = Some(0.3);
    r.inner.send(Msg::Step(step_msg(
        &run,
        vec![],
        vec![IncidentEvent::Motion(motion)],
    )));
    // The camera is removed, then the server queues its retirement.
    r.inner.camera_removed(0, &cam);
    let retired = Arc::new(AtomicBool::new(false));
    let retired_task = Arc::clone(&retired);
    let retired_cam = Arc::clone(&cam);
    r.inner
        .send(Msg::Task(Box::new(move |store: &mut AnalysisStore| {
            store.retire_camera(&retired_cam).unwrap();
            retired_task.store(true, Ordering::Release);
        })));
    let held = {
        let msgs = r.inner.lock_inbox().take();
        let mut held = None;
        for msg in msgs {
            if let Msg::Snapshot(s) = &msg {
                held = Some(s.snapshot);
            }
            r.writer.message(msg, now);
        }
        held.unwrap()
    };
    r.writer.publish_waiting_motion(now);
    assert!(retired.load(Ordering::Acquire));
    // The blocked encode finishes after the retirement.
    images::encode(&r.inner, &mut FakeEncoder::default(), blocked);
    for msg in r.inner.lock_inbox().take() {
        r.writer.message(msg, now);
    }
    r.writer.publish_waiting_motion(now + MOTION_ENCODE_WAIT_US);

    let reader = r.writer_store_reader(dir.path());
    let record = reader
        .incident(interval)
        .unwrap()
        .expect("the incident's row is stored before the camera closed");
    assert_eq!(record.row.snapshot, Some(held));
    assert!(reader.snapshot_image(held, Some(320)).unwrap().is_some());
    assert_eq!(
        r.inner.counts.snapshots_stored.load(Ordering::Relaxed),
        1,
        "the late encode stores nothing"
    );
    // The mirror's one end names the stored snapshot; nothing is published without its row.
    let changes = r
        .inner
        .mirror
        .as_ref()
        .unwrap()
        .lock()
        .unwrap()
        .take(now, true);
    let ends: Vec<_> = changes
        .iter()
        .filter_map(|(_, c)| match c {
            AnalysisChange::IncidentEnd { id, incident } => Some((id, incident)),
            _ => None,
        })
        .collect();
    assert_eq!(ends.len(), 1, "{changes:?}");
    assert_eq!(ends[0].0.as_str(), interval.hyphenated().to_string());
    assert_eq!(
        ends[0]
            .1
            .snapshot
            .as_ref()
            .map(|s| s.id.as_str().to_string()),
        Some(held.hyphenated().to_string())
    );
}

#[test]
fn the_notice_outbox_never_drops_an_end_whose_start_was_sent() {
    let mut r = notice_rig(2, 2);
    let obj = |n, end| incident_state(n, end, Kind::Object);
    r.event(T0, IncidentEvent::Opened(obj(1, None)));
    r.tick(T0 + 2 * SEC);
    assert_eq!(r.received(), [(1, NoticePhase::Start, false)]);
    // The channel fills with two starts; incident 1's end waits in the outbox.
    r.event(T0 + 2 * SEC, IncidentEvent::Opened(obj(2, None)));
    r.event(T0 + 2 * SEC, IncidentEvent::Opened(obj(3, None)));
    r.tick(T0 + 4 * SEC);
    r.event(
        T0 + 4 * SEC,
        IncidentEvent::Closed(obj(1, Some(T0 + 4 * SEC))),
    );
    r.tick(T0 + 4 * SEC);
    // Two more starts overflow the outbox (bound 2): a start goes, not the end.
    r.event(T0 + 4 * SEC, IncidentEvent::Opened(obj(4, None)));
    r.event(T0 + 4_001 * MS, IncidentEvent::Opened(obj(5, None)));
    r.tick(T0 + 7 * SEC);
    let mut got = r.received();
    r.tick(T0 + 7 * SEC);
    got.extend(r.received());
    r.tick(T0 + 7 * SEC);
    got.extend(r.received());
    assert_eq!(
        got,
        [
            (2, NoticePhase::Start, false),
            (3, NoticePhase::Start, false),
            (1, NoticePhase::End, false),
            (5, NoticePhase::Start, false),
        ]
    );
    assert_eq!(r.inner.counts.notices_dropped.load(Ordering::Relaxed), 1);
}

/// While the image directory is not the store's (here it holds another
/// store's marker), a preview is refused before any file is written, and counted as skipped as well as dropped.
#[test]
fn pictures_are_skipped_and_counted_while_the_image_directory_is_not_verified() {
    let dir = TempDir::new("volume-away");
    let (store, run) = open_store(dir.path());
    let mut r = Rig::new(Some(store), run, Box::new(|_, _| None));
    std::fs::remove_file(dir.path().join("images/.sw-images")).unwrap();
    std::fs::write(dir.path().join("images/.sw-images"), "0".repeat(32)).unwrap();
    r.writer.message(
        Msg::Preview {
            camera: Arc::clone(&r.cam),
            at_us: T0,
            still: still(320),
        },
        T0,
    );
    assert_eq!(count(&r.inner, |c| &c.previews_stored), 0);
    assert_eq!(count(&r.inner, |c| &c.previews_dropped), 1);
    assert_eq!(count(&r.inner, |c| &c.images_skipped), 1);
    assert!(!dir.path().join("images/preview").exists());
}

#[test]
fn a_preview_is_dropped_while_the_writer_keeps_a_failed_batch() {
    let mut r = Rig::new(None, double_run(), Box::new(|_, _| Some(sql(13))));
    let a = id(1);
    let ops = vec![r.track(a, T0, None), samples(a, &[T0])];
    r.writer.queue_ops(&Arc::clone(&r.cam), ops);
    r.pump_at(T0);
    assert_eq!(r.writer.backlog(), (0, true));
    r.writer.message(
        Msg::Preview {
            camera: Arc::clone(&r.cam),
            at_us: T0,
            still: still(320),
        },
        T0,
    );
    assert_eq!(count(&r.inner, |c| &c.previews_stored), 0);
    assert_eq!(count(&r.inner, |c| &c.previews_dropped), 1);
}

#[test]
fn the_writers_connection_waits_at_most_250_ms_for_a_lock() {
    let dir = TempDir::new("busy");
    let (store, run) = open_store(dir.path());
    let outputs = Outputs::start(OutputsConfig {
        store: Box::new(store),
        run,
        mirror: None,
        encoder: Box::new(FakeEncoder::default()),
        notices: None,
        names: Arc::new(Names),
        clock: Arc::new(|| T0),
    })
    .unwrap();
    // Another connection holds the database's write lock.
    let other = rusqlite::Connection::open(dir.path().join("analysis.db")).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    // An append begins with its write, so the connection's busy handler is what waits (a batch whose transaction
    // reads first is refused at once whatever the timeout).
    outputs.run_on_writer(Box::new(move |store: &mut AnalysisStore| {
        let image = Image {
            width: 320,
            height: 180,
            bytes: vec![1; 16],
        };
        let started = Instant::now();
        let refused = store.append_preview("cam", T0, image, "image/webp").err();
        tx.send((refused, started.elapsed())).unwrap();
    }));
    let (refused, waited) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    other.execute_batch("ROLLBACK").unwrap();
    assert!(
        matches!(&refused, Some(e) if write_path(e) == WritePath::Retry),
        "{refused:?}"
    );
    assert!(
        waited >= Duration::from_millis(200) && waited < Duration::from_secs(1),
        "{waited:?}"
    );
    outputs.shutdown();
}

/// Parked replay: the report's still flag on a stored sample goes into the store's row as it was.
#[test]
fn a_stored_sample_keeps_the_reports_still_flag() {
    let run = double_run();
    let mut r = Rig::new(None, run.clone(), Box::new(|_, _| None));
    let rect = Rect::new(0.1, 0.1, 0.2, 0.3).unwrap();
    let sample = |at_us: Us, still: bool| sw_track::report::Sample {
        at_us,
        rect,
        confidence: 0.8,
        measured: true,
        still,
    };
    let mut m = step_msg(&run, vec![], vec![]);
    m.stored = vec![
        (id(1), sample(T0, false)),
        (id(1), sample(T0 + SEC, true)),
        (id(2), sample(T0, true)),
    ];
    r.writer.message(Msg::Step(m), T0);
    r.turn_at(T0 + 10 * SEC);
    let stored: Vec<(Uuid, Us, bool)> = r
        .log
        .lock()
        .unwrap()
        .applied
        .iter()
        .filter_map(|op| match op {
            WriteOp::Samples { track, samples } => Some(
                samples
                    .iter()
                    .map(|s| (*track, s.at_us, s.still))
                    .collect::<Vec<_>>(),
            ),
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(
        stored,
        [
            (id(1), T0, false),
            (id(1), T0 + SEC, true),
            (id(2), T0, true)
        ]
    );
}

#[test]
fn a_left_object_notice_waits_for_its_snapshot_and_prefers_the_subject_crop() {
    let mut r = notice_rig(64, 4_096);
    let image = |byte: u8, width: u32, height: u32| NoticeImage {
        snapshot: id(0xa1),
        subject: false,
        bytes: vec![byte].into(),
        media_type: "image/webp".to_string(),
        width,
        height,
    };
    let full = image(1, 320, 180);
    let crop = image(2, 128, 96);

    let mut left = incident_state(10, Some(T0 + 30 * SEC), Kind::LeftObject);
    left.with_person = Some(true);
    r.event(T0, IncidentEvent::LeftObject(left));
    r.tick(T0 + 1_999 * MS);
    assert!(r.received().is_empty(), "waits for snapshot up to 2 s");
    r.notices
        .snapshot(id(10), T0, Some(full.clone()), Some(crop.clone()));
    r.tick(T0 + 2_000 * MS);
    let start = r.rx.try_recv().unwrap();
    let end = r.rx.try_recv().unwrap();
    assert_eq!(start.kind, "left_object");
    assert_eq!(start.with_person, Some(true));
    assert_eq!(start.snapshot, Some(crop.clone()));
    assert_eq!(end.phase, NoticePhase::End);
    assert_eq!(end.snapshot, Some(crop.clone()));
    assert_eq!(r.notices.pending(), 0);

    // Without a subject crop, falls back to the full still.
    let mut removed = incident_state(11, Some(T0 + 40 * SEC), Kind::ObjectRemoved);
    removed.with_person = Some(false);
    r.event(T0 + 5 * SEC, IncidentEvent::LeftObject(removed));
    r.notices.snapshot(id(11), T0, Some(full.clone()), None);
    r.tick(T0 + 5 * SEC);
    let rem_start = r.rx.try_recv().unwrap();
    let _rem_end = r.rx.try_recv().unwrap();
    assert_eq!(rem_start.kind, "object_removed");
    assert_eq!(rem_start.with_person, Some(false));
    assert_eq!(rem_start.snapshot, Some(full.clone()));

    // Without any snapshot, emits after 2 s with snapshot = None.
    let no_snap = incident_state(12, Some(T0 + 50 * SEC), Kind::LeftObject);
    r.event(T0 + 10 * SEC, IncidentEvent::LeftObject(no_snap));
    r.tick(T0 + 11_999 * MS);
    assert!(r.received().is_empty());
    r.tick(T0 + 12 * SEC);
    assert_eq!(
        r.received(),
        [
            (12, NoticePhase::Start, false),
            (12, NoticePhase::End, false)
        ]
    );

    // Object notices keep using the full 320-wide still rather than the crop.
    r.event(
        T0 + 15 * SEC,
        IncidentEvent::Opened(incident_state(13, None, Kind::Object)),
    );
    r.notices
        .snapshot(id(13), T0, Some(full.clone()), Some(crop));
    r.tick(T0 + 15 * SEC);
    let obj = r.rx.try_recv().unwrap();
    assert_eq!(obj.snapshot, Some(full));
}

#[test]
fn left_object_incident_stores_snapshot_crop_publishes_mirror_and_sends_notice() {
    struct MotionNames;
    impl NoticeNames for MotionNames {
        fn camera(&self, camera_id: &str) -> String {
            format!("name of {camera_id}")
        }
        fn class(&self, code: ClassCode) -> String {
            format!("class-{code}")
        }
        fn zone(&self, _camera_id: &str, zone: Uuid) -> String {
            format!("zone-{zone}")
        }
        fn motion_notifies(&self, _camera_id: &str) -> bool {
            true
        }
    }

    let dir = TempDir::new("outputs-left-object");
    let (store, run) = open_store(dir.path());
    let reader = store.reader().unwrap();
    let mirror = RecordingMirror::new();
    let published = Arc::clone(&mirror.calls);
    let (notice_tx, mut notice_rx) = tokio::sync::mpsc::channel(16);
    let clock = TestClock::new();

    let outputs = Outputs::start(OutputsConfig {
        store: Box::new(store),
        run,
        mirror: Some(Box::new(mirror)),
        encoder: Box::new(FakeEncoder::default()),
        notices: Some(notice_tx),
        names: Arc::new(MotionNames),
        clock: clock.clock(),
    })
    .unwrap();

    let incident_id = id(9101);
    let zone_id = id(9102);
    let region = Rect::new(0.30, 0.30, 0.20, 0.25).unwrap();
    let state = IncidentState {
        id: incident_id,
        kind: Kind::LeftObject,
        start_us: T0,
        end_us: Some(T0 + 30 * SEC),
        activity_start_us: T0,
        activity_end_us: T0 + 30 * SEC,
        tracks: Vec::new(),
        classes: Vec::new(),
        zones: vec![zone_id],
        entered: vec![],
        turned: Vec::new(),
        snapshot: None,
        motion_peak: None,
        motion_grid: None,
        detector_ran: true,
        close: Some(sw_incident::CloseReason::Ended),
        region: Some(region),
        with_person: Some(true),
    };
    let ask = crate::camera::SnapshotAsk {
        incident: incident_id,
        at_us: T0 + 30 * SEC,
        boxes: Vec::new(),
        motion: None,
        region: Some(region),
    };
    let out = crate::camera::StepOut {
        report: Default::default(),
        incidents: vec![IncidentEvent::LeftObject(state)],
        snapshot: None,
        extra_snapshots: vec![ask],
        left_states: None,
    };
    let live = LivePictures::new();
    let pic = picture(640, 360, T0 + 30 * SEC, &live);
    let cam = camera_id(0);
    outputs.step(
        CameraRef {
            index: 0,
            id: cam.as_str(),
            model: crate::runtime::FIRST_MODEL,
        },
        out,
        Some(&pic),
    );
    drop(pic);
    // Give the image thread and writer a moment to encode and commit before shutdown.
    let deadline = Instant::now() + Duration::from_secs(2);
    while outputs.stats().snapshots_stored == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    clock.set(T0 + 35 * SEC);
    let shutdown = outputs.shutdown();
    assert_eq!(shutdown.unwritten, 0);

    // Stored in SQLite with region, with_person, snapshot, and subject crop.
    let stored = reader
        .incident(incident_id)
        .unwrap()
        .expect("left_object incident stored");
    assert_eq!(stored.row.kind, "left_object");
    assert_eq!(stored.row.region, Some(region));
    assert_eq!(stored.row.with_person, Some(true));
    assert!(stored.row.snapshot.is_some(), "expected stored snapshot");
    assert!(
        stored.snapshot_subject.is_some(),
        "expected subject crop around left-object region"
    );

    // Published to mirror with region, with_person, and snapshot.
    let ends: Vec<_> = published
        .lock()
        .unwrap()
        .iter()
        .flatten()
        .filter_map(|c| match c {
            AnalysisChange::IncidentEnd { incident, .. } => Some(incident.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0].kind, "left_object");
    assert_eq!(ends[0].with_person, Some(true));
    assert!(ends[0].region.is_some());
    assert!(ends[0].snapshot.is_some());

    // Emits left_object Start and End notices with with_person and the subject crop.
    let start = notice_rx
        .try_recv()
        .expect("left_object must emit a Start notice");
    let end = notice_rx
        .try_recv()
        .expect("left_object must emit an End notice");
    assert!(notice_rx.try_recv().is_err());
    assert_eq!(start.kind, "left_object");
    assert_eq!(start.phase, NoticePhase::Start);
    assert_eq!(start.with_person, Some(true));
    assert_eq!(end.phase, NoticePhase::End);
    let subject = stored.snapshot_subject.unwrap();
    let attached = start.snapshot.expect("left_object notice crop");
    assert_eq!(
        (Some(attached.snapshot), attached.subject),
        (stored.row.snapshot, true),
        "the notice names the stored crop it carries"
    );
    assert_eq!(
        (attached.width, attached.height),
        (u32::from(subject.width), u32::from(subject.height))
    );
    assert_ne!(attached.width, 320);
}

#[test]
fn four_left_object_blobs_on_one_picture_share_one_encode_job_and_store_four_crops() {
    let dir = TempDir::new("outputs-four-left");
    let (store, run) = open_store(dir.path());
    let reader = store.reader().unwrap();
    let mut r = Rig::new(Some(store), run, Box::new(|_, _| None));
    let cam = camera_id(0);
    let cam_ref = CameraRef {
        index: 0,
        id: cam.as_str(),
        model: crate::runtime::FIRST_MODEL,
    };
    let zone_id = id(9200);
    let regions = [
        Rect::new(0.10, 0.15, 0.12, 0.16).unwrap(),
        Rect::new(0.35, 0.15, 0.12, 0.16).unwrap(),
        Rect::new(0.60, 0.15, 0.12, 0.16).unwrap(),
        Rect::new(0.20, 0.55, 0.12, 0.16).unwrap(),
    ];
    let mut incidents = Vec::new();
    let mut asks = Vec::new();
    let mut ids = Vec::new();
    for (i, &region) in regions.iter().enumerate() {
        let inc_id = id(9201 + i as u128);
        ids.push(inc_id);
        incidents.push(IncidentEvent::LeftObject(IncidentState {
            id: inc_id,
            kind: Kind::LeftObject,
            start_us: T0,
            end_us: Some(T0 + 30 * SEC),
            activity_start_us: T0,
            activity_end_us: T0 + 30 * SEC,
            tracks: Vec::new(),
            classes: Vec::new(),
            zones: vec![zone_id],
            entered: vec![],
            turned: Vec::new(),
            snapshot: None,
            motion_peak: None,
            motion_grid: None,
            detector_ran: false,
            close: Some(sw_incident::CloseReason::Ended),
            region: Some(region),
            with_person: Some(false),
        }));
        asks.push(crate::camera::SnapshotAsk {
            incident: inc_id,
            at_us: T0 + 30 * SEC,
            boxes: Vec::new(),
            motion: None,
            region: Some(region),
        });
    }

    let out = crate::camera::StepOut {
        report: Default::default(),
        incidents,
        snapshot: None,
        extra_snapshots: asks,
        left_states: None,
    };
    let live = LivePictures::new();
    let pic = picture(640, 360, T0 + 30 * SEC, &live);

    // Encoder is paused (no image thread running on Rig): take_step must enqueue ONE job for all 4 blobs.
    r.inner.take_step(cam_ref, &out, Some(&pic));
    drop(pic);
    assert_eq!(
        r.inner.lock_images().counts(),
        (0, 1),
        "four same-picture left-object blobs must take ONE queue job"
    );

    // Encode that single job: full picture (640, 320) encoded ONCE, plus 4 subject crops.
    let mut encoder = FakeEncoder::default();
    let job = r.inner.lock_images().next().expect("one shared job");
    images::encode(&r.inner, &mut encoder, job);
    let asked = encoder.asked.lock().unwrap().clone();
    let full_640 = asked.iter().filter(|&&(w, _)| w == 640).count();
    assert_eq!(
        full_640, 1,
        "shared picture must be encoded only once: {asked:?}"
    );

    // Drive writer on all queued messages and flush.
    for msg in r.inner.lock_inbox().take() {
        r.writer.message(msg, T0 + 31 * SEC);
    }
    r.writer.publish_waiting_motion(T0 + 31 * SEC);
    r.pump_at(T0 + 32 * SEC);
    r.writer.finish();

    for inc_id in ids {
        let rec = reader.incident(inc_id).unwrap().expect("incident stored");
        assert!(rec.row.snapshot.is_some(), "expected snapshot on {inc_id}");
        assert!(
            rec.snapshot_subject.is_some(),
            "expected subject crop on {inc_id}"
        );
    }

    // When the camera's 3-slot snapshot queue is already full, a shared 4-incident left-object
    // snapshot job is dropped and counts all 4 requested crops while all 4 incidents are still stored.
    let dir2 = TempDir::new("outputs-left-full-queue");
    let (store2, run2) = open_store(dir2.path());
    let reader2 = store2.reader().unwrap();
    let mut r2 = Rig::new(Some(store2), run2, Box::new(|_, _| None));
    let cam_arc: Arc<str> = Arc::from(cam.as_str());
    let live2 = LivePictures::new();
    let fill_pic = picture(160, 90, T0 + 10 * SEC, &live2);
    for n in 0..3 {
        images::offer_snapshot(
            &r2.inner,
            0,
            &cam_arc,
            &ask(id(9300 + n), T0 + (10 + n as i64) * SEC),
            &fill_pic,
        );
    }
    assert_eq!(r2.inner.lock_images().counts(), (0, 3));
    let before_dropped = count(&r2.inner, |c| &c.snapshots_dropped);
    let mut dropped_ids = Vec::new();
    let mut dropped_incidents = Vec::new();
    let mut dropped_asks = Vec::new();
    for (i, &region) in regions.iter().enumerate() {
        let inc_id = id(9350 + i as u128);
        dropped_ids.push(inc_id);
        dropped_incidents.push(IncidentEvent::LeftObject(IncidentState {
            id: inc_id,
            kind: Kind::LeftObject,
            start_us: T0,
            end_us: Some(T0 + 30 * SEC),
            activity_start_us: T0,
            activity_end_us: T0 + 30 * SEC,
            tracks: Vec::new(),
            classes: Vec::new(),
            zones: vec![zone_id],
            entered: vec![],
            turned: Vec::new(),
            snapshot: None,
            motion_peak: None,
            motion_grid: None,
            detector_ran: false,
            close: Some(sw_incident::CloseReason::Ended),
            region: Some(region),
            with_person: Some(false),
        }));
        dropped_asks.push(crate::camera::SnapshotAsk {
            incident: inc_id,
            at_us: T0 + 30 * SEC,
            boxes: Vec::new(),
            motion: None,
            region: Some(region),
        });
    }
    let out2 = crate::camera::StepOut {
        report: Default::default(),
        incidents: dropped_incidents,
        snapshot: None,
        extra_snapshots: dropped_asks,
        left_states: None,
    };
    let pic2 = picture(640, 360, T0 + 30 * SEC, &live2);
    r2.inner.take_step(cam_ref, &out2, Some(&pic2));
    drop(pic2);
    drop(fill_pic);
    assert_eq!(
        count(&r2.inner, |c| &c.snapshots_dropped),
        before_dropped + 4,
        "full queue must drop the 4-incident shared snapshot job and count all 4 dropped snapshots"
    );
    for msg in r2.inner.lock_inbox().take() {
        r2.writer.message(msg, T0 + 31 * SEC);
    }
    r2.writer.publish_waiting_motion(T0 + 31 * SEC);
    r2.pump_at(T0 + 32 * SEC);
    r2.writer.finish();
    for inc_id in dropped_ids {
        let stored = reader2
            .incident(inc_id)
            .unwrap()
            .expect("incident must still be stored when snapshot queue is full");
        assert_eq!(stored.row.snapshot, None);
        assert_eq!(stored.row.detector_ran, None);
    }
}

#[test]
fn left_object_arrival_and_removal_commit_incident_and_zone_state_together_while_encoder_paused() {
    let dir = TempDir::new("outputs-left-atomic-commit");
    let (store, run) = open_store(dir.path());
    let reader = store.reader().unwrap();
    let mut r = Rig::new(Some(store), run, Box::new(|_, _| None));
    let cam = camera_id(0);
    let cam_ref = CameraRef {
        index: 0,
        id: cam.as_str(),
        model: crate::runtime::FIRST_MODEL,
    };
    let zone_id = id(9400);
    let region = Rect::new(0.25, 0.30, 0.12, 0.16).unwrap();
    let live = LivePictures::new();

    // 1. Arrival with snapshot encoder paused (no image thread running):
    //    both the left_object incident AND the remembered-object zone state must commit together
    //    on the very first batch commit, with snapshot still missing until the encoder runs later.
    let arrival_id = id(9401);
    let arrival_state_bytes = vec![1, 2, 3, 4];
    let arrival_out = crate::camera::StepOut {
        report: Default::default(),
        incidents: vec![IncidentEvent::LeftObject(IncidentState {
            id: arrival_id,
            kind: Kind::LeftObject,
            start_us: T0,
            end_us: Some(T0 + 30 * SEC),
            activity_start_us: T0,
            activity_end_us: T0 + 30 * SEC,
            tracks: Vec::new(),
            classes: Vec::new(),
            zones: vec![zone_id],
            entered: vec![],
            turned: Vec::new(),
            snapshot: None,
            motion_peak: None,
            motion_grid: None,
            detector_ran: false,
            close: Some(sw_incident::CloseReason::Ended),
            region: Some(region),
            with_person: Some(false),
        })],
        snapshot: None,
        extra_snapshots: vec![crate::camera::SnapshotAsk {
            incident: arrival_id,
            at_us: T0 + 30 * SEC,
            boxes: Vec::new(),
            motion: None,
            region: Some(region),
        }],
        left_states: Some(vec![sw_analysis_store::LeftZoneStateRow {
            zone: zone_id.hyphenated().to_string(),
            config_hash: [7u8; 32],
            updated_us: T0 + 30 * SEC,
            state: arrival_state_bytes.clone(),
        }]),
    };
    let pic1 = picture(640, 360, T0 + 30 * SEC, &live);
    r.inner.take_step(cam_ref, &arrival_out, Some(&pic1));
    drop(pic1);

    // Feed only the Step message and take ONE batch commit (encoder still paused!).
    for msg in r.inner.lock_inbox().take() {
        r.writer.message(msg, T0 + 30 * SEC + 100 * MS);
    }
    r.pump_at(T0 + 31 * SEC);

    let stored_arrival = reader
        .incident(arrival_id)
        .unwrap()
        .expect("arrival incident must commit on the first batch while encoder is paused");
    assert_eq!(stored_arrival.row.snapshot, None, "snapshot still paused");
    let states_after_arrival = reader.left_zone_states(&cam).unwrap();
    assert_eq!(states_after_arrival.len(), 1);
    assert_eq!(states_after_arrival[0].state, arrival_state_bytes);

    // Unpause encoder: snapshot attaches afterwards to the already-committed arrival incident.
    let mut encoder = FakeEncoder::default();
    let job1 = r.inner.lock_images().next().expect("arrival snapshot job");
    images::encode(&r.inner, &mut encoder, job1);
    for msg in r.inner.lock_inbox().take() {
        r.writer.message(msg, T0 + 31 * SEC + 100 * MS);
    }
    r.pump_at(T0 + 32 * SEC);
    let attached = reader.incident(arrival_id).unwrap().unwrap();
    assert!(
        attached.row.snapshot.is_some(),
        "snapshot must attach once encoder runs"
    );

    // 2. Removal with snapshot encoder paused:
    //    both the object_removed incident AND the updated zone state must commit together on the
    //    first batch commit, with snapshot still missing until the encoder runs later.
    let removal_id = id(9402);
    let removal_state_bytes = vec![9, 9];
    let removal_out = crate::camera::StepOut {
        report: Default::default(),
        incidents: vec![IncidentEvent::LeftObject(IncidentState {
            id: removal_id,
            kind: Kind::ObjectRemoved,
            start_us: T0 + 40 * SEC,
            end_us: Some(T0 + 70 * SEC),
            activity_start_us: T0 + 40 * SEC,
            activity_end_us: T0 + 70 * SEC,
            tracks: Vec::new(),
            classes: Vec::new(),
            zones: vec![zone_id],
            entered: vec![],
            turned: Vec::new(),
            snapshot: None,
            motion_peak: None,
            motion_grid: None,
            detector_ran: false,
            close: Some(sw_incident::CloseReason::Ended),
            region: Some(region),
            with_person: Some(true),
        })],
        snapshot: None,
        extra_snapshots: vec![crate::camera::SnapshotAsk {
            incident: removal_id,
            at_us: T0 + 70 * SEC,
            boxes: Vec::new(),
            motion: None,
            region: Some(region),
        }],
        left_states: Some(vec![sw_analysis_store::LeftZoneStateRow {
            zone: zone_id.hyphenated().to_string(),
            config_hash: [7u8; 32],
            updated_us: T0 + 70 * SEC,
            state: removal_state_bytes.clone(),
        }]),
    };
    let pic2 = picture(640, 360, T0 + 70 * SEC, &live);
    r.inner.take_step(cam_ref, &removal_out, Some(&pic2));
    drop(pic2);

    for msg in r.inner.lock_inbox().take() {
        r.writer.message(msg, T0 + 70 * SEC + 100 * MS);
    }
    r.pump_at(T0 + 71 * SEC);

    let stored_removal = reader
        .incident(removal_id)
        .unwrap()
        .expect("removal incident must commit on the first batch while encoder is paused");
    assert_eq!(stored_removal.row.snapshot, None, "snapshot still paused");
    let states_after_removal = reader.left_zone_states(&cam).unwrap();
    assert_eq!(states_after_removal.len(), 1);
    assert_eq!(states_after_removal[0].state, removal_state_bytes);

    let job2 = r.inner.lock_images().next().expect("removal snapshot job");
    images::encode(&r.inner, &mut encoder, job2);
    for msg in r.inner.lock_inbox().take() {
        r.writer.message(msg, T0 + 71 * SEC + 100 * MS);
    }
    r.pump_at(T0 + 72 * SEC);
    let attached_removal = reader.incident(removal_id).unwrap().unwrap();
    assert!(
        attached_removal.row.snapshot.is_some(),
        "removal snapshot must attach once encoder runs"
    );
    r.writer.finish();
}

/// The writer, the image thread and the mirror's publisher sleep while they have nothing in hand, and are woken by what
/// comes: each does its work at once, and stops at once.
#[test]
fn idle_threads_are_told_of_work_and_of_the_stop() {
    let dir = TempDir::new("outputs-idle");
    let (store, run) = open_store(dir.path());
    let mirror = RecordingMirror::new();
    let published = Arc::clone(&mirror.calls);
    let outputs = Outputs::start(OutputsConfig {
        store: Box::new(store),
        run: run.clone(),
        mirror: Some(Box::new(mirror)),
        encoder: Box::new(FakeEncoder::default()),
        notices: None,
        names: Arc::new(Names),
        clock: TestClock::new().clock(),
    })
    .unwrap();
    let inner = Arc::clone(outputs.inner());
    let camera: Arc<str> = Arc::from(camera_id(0).as_str());
    let live = LivePictures::new();
    let (task_tx, task_rx) = std::sync::mpsc::channel();
    std::thread::sleep(Duration::from_millis(100));

    let started = Instant::now();
    outputs.run_on_writer(Box::new(move |_| task_tx.send(()).unwrap()));
    images::offer_preview(&inner, 0, &camera, &picture(160, 90, T0, &live));
    let confirmed = Lifecycle::Confirmed(track_state(7, T0, true, None));
    mirror::push_step(
        &mut inner.mirror.as_ref().unwrap().lock().unwrap(),
        &inner,
        &step_msg(&run, vec![confirmed], vec![]),
        T0,
    );
    task_rx.recv_timeout(Duration::from_millis(500)).unwrap();
    while published.lock().unwrap().is_empty() || inner.lock_images().counts() != (0, 0) {
        assert!(started.elapsed() < Duration::from_millis(500));
        std::thread::sleep(Duration::from_millis(1));
    }

    std::thread::sleep(Duration::from_millis(100));
    let stopped = Instant::now();
    assert_eq!(outputs.shutdown().threads_left, 0);
    assert!(stopped.elapsed() < Duration::from_millis(400));
}

// --- The running record of movement ---

fn squares(set: &[(u16, u16)]) -> CellMask {
    let mut mask = CellMask::empty(20, 12);
    set.iter().for_each(|&(c, r)| mask.set(c, r, true));
    mask
}

fn camera_ref(id: &str) -> CameraRef<'_> {
    CameraRef {
        index: 0,
        id,
        model: crate::runtime::FIRST_MODEL,
    }
}

/// Pictures without a ticket, a track or an event (as while the detector is off or failing) leave where they moved in the
/// store, found by an outline drawn there: here in the picture's last rows, where the grid's squares are not even.
#[test]
fn live_pictures_leave_where_they_moved_without_a_detector() {
    let dir = TempDir::new("movement");
    let (store, run) = open_store(dir.path());
    let clock = TestClock::new();
    let outputs = Outputs::start(OutputsConfig {
        store: Box::new(store),
        run,
        mirror: None,
        encoder: Box::new(FakeEncoder::default()),
        notices: None,
        names: Arc::new(Names),
        clock: clock.clock(),
    })
    .unwrap();
    let live = LivePictures::new();
    let mut motion = sw_motion::MotionDetector::new(sw_motion::MotionParams::default()).unwrap();
    for n in 0..50 {
        let at_us = T0 + n * 100 * MS;
        // Still for three seconds, then the last row of cells changes at the left edge.
        let mut means = vec![60.0; 80 * 45];
        if n >= 30 {
            means[44 * 80..44 * 80 + 4].fill(200.0);
        }
        let out = PictureOut {
            motion: motion.update_means(at_us, &means).unwrap(),
            ticket: None,
            held: false,
            preview_due: false,
            step: StepOut::default(),
        };
        outputs.picture(
            camera_ref(&camera_id(0)),
            out,
            &picture(64, 36, at_us, &live),
        );
    }
    assert_eq!(outputs.shutdown().unwritten, 0);
    let (store, ()) = open_store_again(dir.path());
    let reader = store.reader().unwrap();
    let seconds = |y0: f32, y1: f32| {
        let corners = [(0.0, y0), (0.05, y0), (0.05, y1), (0.0, y1)];
        let outline = corners.map(|(x, y)| sw_geom::Point { x, y }).to_vec();
        let there = sw_analysis_store::squares_in(&sw_geom::Polygon::new(outline).unwrap());
        reader
            .moved_seconds(&camera_id(0), T0, T0 + 60 * SEC, &there, 100)
            .unwrap()
    };
    assert_eq!(seconds(0.98, 1.0), [T0 + 4 * SEC, T0 + 3 * SEC]);
    assert!(seconds(0.0, 0.97).is_empty());
}

#[test]
fn movement_past_the_writers_bound_is_dropped_and_counted_and_never_waits() {
    let limits = Limits {
        movement: 2,
        ..Limits::default()
    };
    // No writer takes anything from this one's input.
    let inner = Inner::new(TestClock::new().clock(), limits, double_run(), false);
    let id = camera_id(0);
    let moves = |at_us, set: &[(u16, u16)]| inner.movement(camera_ref(&id), at_us, &squares(set));
    moves(T0, &[(1, 1)]);
    // Nothing new in the same second, and nothing at all: no message.
    moves(T0 + 1, &[(1, 1)]);
    moves(T0 + 2, &[]);
    assert_eq!(inner.lock_inbox().movement, 1);
    // A new square is passed on with those before it.
    moves(T0 + 3, &[(2, 2)]);
    for n in 1..=3 {
        moves(T0 + n * SEC, &[(1, 1)]);
    }
    assert_eq!(inner.lock_inbox().movement, 2);
    assert_eq!(count(&inner, |c| &c.dropped_writes), 3);
    assert!(!inner.lock_cameras()[&0].blocked);
    let taken = inner.lock_inbox().take();
    assert!(matches!(
        taken.back(),
        Some(Msg::Movement { squares: all, .. }) if *all == squares(&[(1, 1), (2, 2)])
    ));
}

/// Something always moves somewhere: in an outage its batches must not push out those with the events.
#[test]
fn in_an_outage_movement_leaves_the_waiting_batches_to_the_events() {
    let down = Arc::new(AtomicBool::new(true));
    let fail = Arc::clone(&down);
    let mut r = Rig::new(
        None,
        double_run(),
        Box::new(move |_, _| fail.load(Ordering::Acquire).then(|| sql(13))),
    );
    let cam = Arc::clone(&r.cam);
    let row = incident_row(&r.run, &cam, id(1), vec![], Some(T0 + SEC));
    r.writer
        .queue_ops(&cam, vec![WriteOp::Incident(row.clone())]);
    r.pump_at(T0);
    for n in 1..=300 {
        let at_us = T0 + n * SEC;
        r.clock.set(at_us);
        let msg = Msg::Movement {
            camera: Arc::clone(&cam),
            at_us,
            squares: squares(&[(1, 1)]),
        };
        r.writer.message(msg, at_us);
        r.turn_at(at_us + 600 * MS);
    }
    assert_eq!(r.writer.backlog(), (30, true));
    assert_eq!(r.stats().2, 0, "no batch was dropped");
    assert_eq!(r.dropped_of_camera(), 270);
    down.store(false, Ordering::Release);
    r.pump_at(T0 + 400 * SEC);
    let applied = r.log.lock().unwrap().applied.clone();
    assert_eq!(applied.len(), 31);
    assert_eq!(applied[0], WriteOp::Incident(row));
}
