//! The writer thread: step outputs into [`WriteOp`]s, batched and applied, with the two error paths of the analysis
//! outputs.
//!
//! **Which path an error takes** is decided by the error alone ([`write_path`]), never by how often it repeats:
//! - The **retry path** is for a database that fails whatever it is given (I/O, disk full, file gone or locked):
//!   the writer keeps the batch and retries it with a backoff (100 ms doubling to 5 s), and batches taken meanwhile
//!   wait in a queue of 120 that drops its oldest batch past the bound. Nothing else is dropped on this path.
//! - The **fault path** is for an error the batch's content causes, which fails again on every retry. The writer
//!   applies the batch one op at a time, in order (each op its own transaction, which `apply`'s in-order semantics
//!   make equivalent to the batch without the faulty ops), so it finds every faulty op in one pass. A faulty op
//!   costs only its own track (`Track`, `TrackZone`, `Samples`) or incident (`Incident`): that key goes on the
//!   dropped list and every later op of it is discarded until its ending op has passed, which is still applied when
//!   the row was stored before the fault (so the row is closed rather than left open until recovery).
//!
//! An incident linking a dropped track is stored without that link (the store refuses a link to a missing track):
//! before each `apply` the writer removes every track it has dropped from every `Incident` op's tracks, keeping
//! those ids for the rest of the run. Every op removed, discarded or dropped with a batch is counted against its
//! camera.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use sw_analysis_store::{
    Image, NewSnapshot, NewSubject, RunId, RunRow, SampleRow, StoreError, TrackRow, WriteBatcher,
    WriteOp,
};
use sw_geom::Us;
use sw_incident::{IncidentEvent, IncidentState};
use sw_rules::NoticeImage;
use sw_track::report::Lifecycle;
use uuid::Uuid;

use super::notices::Notices;
use super::{
    IDLE, Inner, Msg, POLL, SHUTDOWN_BUDGET, SnapshotMeta, SnapshotMsg, StepMsg, StoreTask,
    WriteStore, add, bump, convert,
};
use crate::runtime::StoredSnapshot;

/// The path a failed `apply` takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WritePath {
    /// The database fails whatever it is given: keep the batch and retry it.
    Retry,
    /// The batch's content caused it: find the faulty op and drop its track or incident.
    Fault,
}

/// SQLite primary result codes of the retry path.
/// Motion intervals whose snapshots the writer holds for one camera at most: its running interval's, and those of
/// closed ones not yet published or dropped (one waiting for its encodes, and one more only while the camera's
/// records are held back by a full writer, whose events then come later than its snapshots). Past it the camera's
/// closed intervals waiting for encodes are published at once; only if that is not enough is its oldest let go,
/// counted as dropped, never its running interval ([`Writer::hold_within_bound`]). Another camera's intervals are
/// never touched.
const MOTION_HELD_PER_CAMERA: usize = 3;
/// Motion incidents published, and intervals dropped, the writer remembers (the newest of each): a snapshot encoded
/// after its interval closed is stored late for a published one and discarded for a dropped one.
const MOTION_IDS: usize = 256;
/// The longest the writer waits, by the outputs' clock, for a snapshot encode still in flight for a motion interval
/// before it publishes the interval's incident, so the row, the mirror's end and the notices name the same snapshot;
/// one stored after that is stored late, naming itself on the row.
pub(crate) const MOTION_ENCODE_WAIT_US: Us = 2_000_000;

const SQLITE_INTERRUPT: i32 = 9;
const SQLITE_IOERR: i32 = 10;
const SQLITE_CORRUPT: i32 = 11;
const SQLITE_FULL: i32 = 13;
const SQLITE_CANTOPEN: i32 = 14;
const SQLITE_PROTOCOL: i32 = 15;
const SQLITE_BUSY: i32 = 5;
const SQLITE_LOCKED: i32 = 6;
const SQLITE_NOMEM: i32 = 7;
const SQLITE_READONLY: i32 = 8;
const SQLITE_NOTADB: i32 = 26;

/// The path of an `apply` error: `Io`, and `Sql` with a primary code of a failing database (full, I/O error, cannot
/// open, read-only, busy, locked, out of memory, corrupt, not a database, protocol, interrupted), retry; every other
/// error is a fault of the batch's content (`UnknownTrack`, `BadChunk`, any other SQLite code such as CONSTRAINT,
/// TOOBIG, MISMATCH or ERROR, and errors rusqlite raises before SQLite runs a statement, such as a failed
/// conversion).
pub(crate) fn write_path(error: &StoreError) -> WritePath {
    match error {
        StoreError::Io(_) => WritePath::Retry,
        StoreError::Sql(e) => code_path(e.sqlite_extended_error_code().map(|c| c & 0xff)),
        _ => WritePath::Fault,
    }
}

/// [`write_path`] for a SQLite primary result code (`None`: not a SQLite failure).
pub(crate) fn code_path(primary: Option<i32>) -> WritePath {
    match primary {
        Some(
            SQLITE_FULL | SQLITE_IOERR | SQLITE_CANTOPEN | SQLITE_READONLY | SQLITE_BUSY
            | SQLITE_LOCKED | SQLITE_NOMEM | SQLITE_CORRUPT | SQLITE_NOTADB | SQLITE_PROTOCOL
            | SQLITE_INTERRUPT,
        ) => WritePath::Retry,
        _ => WritePath::Fault,
    }
}

/// Batch commit: 500 ms or 2,000 ops.
const BATCH_AGE: Duration = Duration::from_millis(500);
const BATCH_OPS: usize = 2_000;
/// Retry backoff.
const BACKOFF_FIRST_US: Us = 100_000;
const BACKOFF_MAX_US: Us = 5_000_000;
/// Packs are sealed this often (wall clock).
const SEAL_EVERY_US: Us = 60_000_000;

/// One op and the camera it is counted against.
#[derive(Clone, Debug)]
pub(crate) struct Entry {
    pub(crate) camera: Arc<str>,
    pub(crate) op: WriteOp,
}

type Batch = VecDeque<Entry>;

/// What waits behind the kept batch, in order.
enum Item {
    Batch(Batch),
    Task(StoreTask),
}

/// What an op belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Track(Uuid),
    Incident(Uuid),
}

fn key(op: &WriteOp) -> Option<Key> {
    match op {
        WriteOp::Track(row) => Some(Key::Track(row.uuid)),
        WriteOp::TrackZone { track, .. } | WriteOp::Samples { track, .. } => {
            Some(Key::Track(*track))
        }
        WriteOp::Incident(row) => Some(Key::Incident(row.uuid)),
        WriteOp::CameraSettings { .. }
        | WriteOp::LeftZoneStates { .. }
        | WriteOp::Movement { .. } => None,
    }
}

/// The op that ends its track or incident (`end_us` set).
fn ending(op: &WriteOp) -> bool {
    match op {
        WriteOp::Track(row) => row.end_us.is_some(),
        WriteOp::Incident(row) => row.end_us.is_some(),
        _ => false,
    }
}

/// A live track as the writer knows it, for the `Track` upserts that keep its row's `last_us` current.
struct LiveTrack {
    camera: Arc<str>,
    row: TrackRow,
    zones: Vec<Uuid>,
    /// Measured since its last `Track` op.
    dirty: bool,
}

pub(crate) struct Writer {
    inner: Arc<Inner>,
    store: Box<dyn WriteStore>,
    batcher: WriteBatcher,
    /// The camera of each op in the batcher, in order.
    batch_cameras: Vec<Arc<str>>,
    /// `WriteBatcher` reads `Instant`s; they are made from the injected clock so batching follows it.
    base: (Instant, Us),
    /// The batch being retried (or about to be applied).
    kept: Option<Batch>,
    retry_at_us: Us,
    backoff_us: Us,
    waiting: VecDeque<Item>,
    live: HashMap<Uuid, LiveTrack>,
    /// The run each open incident was born in.
    incident_runs: HashMap<Uuid, RunId>,
    /// Tracks stored and not yet ended, with their camera.
    stored_tracks: HashMap<Uuid, Arc<str>>,
    /// Incidents stored and not yet ended.
    stored_incidents: HashSet<Uuid>,
    /// The dropped list: later ops discarded until the ending op has passed.
    dropped_tracks: HashSet<Uuid>,
    dropped_incidents: HashSet<Uuid>,
    /// Every track ever dropped, for the incident links (16 bytes each, growing only on a fault).
    dropped_ever: HashSet<Uuid>,
    notices: Notices,
    /// Encoded snapshots of motion intervals not yet published, by interval, oldest first: an interval's incident has
    /// no row until it closes, and an interval that ends as no incident must leave nothing stored. At most
    /// [`MOTION_HELD_PER_CAMERA`] intervals of one camera.
    held_motion: VecDeque<(Uuid, Vec<SnapshotMsg>)>,
    /// Motion incidents waiting for snapshot encodes still in flight for their interval, in the order they closed:
    /// published once those are with the writer, or [`MOTION_ENCODE_WAIT_US`] after they closed.
    waiting_motion: VecDeque<WaitingMotion>,
    /// Left-object incidents whose row and zone state already committed (or are batched), waiting briefly
    /// for their in-flight snapshot encode before publishing their mirror end.
    left_mirror_wait: VecDeque<(Uuid, Us)>,
    /// The newest motion incidents published ([`MOTION_IDS`]).
    motion_published: VecDeque<Uuid>,
    /// Motion incidents whose row is pushed and whose mirror end is not published yet: the end
    /// goes out once the row has committed and the incident's held snapshots are stored, so a client that reads on
    /// seeing it finds the row, naming the same snapshot.
    motion_unpublished: HashMap<Uuid, MotionEnd>,
    /// The newest motion intervals dropped ([`MOTION_IDS`]).
    motion_dropped: VecDeque<Uuid>,
    next_seal_us: Us,
    /// Logged once per failing streak.
    failing: bool,
    dropping: bool,
    image_failing: bool,
}

impl Writer {
    pub(crate) fn new(inner: Arc<Inner>, store: Box<dyn WriteStore>, notices: Notices) -> Writer {
        let now = inner.now();
        inner.writer_done.store(false, Ordering::Release);
        Writer {
            base: (Instant::now(), now),
            inner,
            store,
            batcher: WriteBatcher::new(BATCH_AGE, BATCH_OPS),
            batch_cameras: Vec::new(),
            kept: None,
            retry_at_us: now,
            backoff_us: 0,
            waiting: VecDeque::new(),
            live: HashMap::new(),
            incident_runs: HashMap::new(),
            stored_tracks: HashMap::new(),
            stored_incidents: HashSet::new(),
            dropped_tracks: HashSet::new(),
            dropped_incidents: HashSet::new(),
            dropped_ever: HashSet::new(),
            notices,
            held_motion: VecDeque::new(),
            waiting_motion: VecDeque::new(),
            left_mirror_wait: VecDeque::new(),
            motion_published: VecDeque::new(),
            motion_unpublished: HashMap::new(),
            motion_dropped: VecDeque::new(),
            next_seal_us: now.saturating_add(SEAL_EVERY_US),
            failing: false,
            dropping: false,
            image_failing: false,
        }
    }

    fn instant(&self, now_us: Us) -> Instant {
        let since = u64::try_from(now_us.saturating_sub(self.base.1)).unwrap_or(0);
        self.base.0 + Duration::from_micros(since)
    }

    /// Until the outputs stop: wait for input, take it, batch, apply, and tick the notices.
    pub(crate) fn run(mut self) {
        loop {
            let stopping = self.inner.stopping();
            let wait = if self.idle() && self.notices.idle() {
                IDLE
            } else {
                POLL
            };
            let msgs = {
                let mut inbox = self.inner.lock_inbox();
                // Asked under the lock the stop takes before it wakes this thread, so that wake is never missed.
                if inbox.items.is_empty() && !self.inner.stopping() {
                    inbox = self
                        .inner
                        .inbox_wake
                        .wait_timeout(inbox, wait)
                        .map_or_else(|e| e.into_inner().0, |(g, _)| g);
                }
                inbox.take()
            };
            let now = self.inner.now();
            for msg in msgs {
                self.message(msg, now);
            }
            if stopping {
                self.finish();
                self.inner.writer_done.store(true, Ordering::Release);
                return;
            }
            self.publish_waiting_motion(now);
            self.turn(now);
            self.notices.tick(now, &self.inner);
            if now >= self.next_seal_us {
                self.next_seal_us = now.saturating_add(SEAL_EVERY_US);
                if let Err(e) = self.store.seal_due(now) {
                    eprintln!("analysis: sealing image packs failed: {e}");
                }
            }
            self.inner.writer_held.store(self.held(), Ordering::Release);
            let waiting = self
                .waiting_batches()
                .saturating_add(usize::from(self.kept.is_some()));
            self.inner.writer_waiting.store(waiting, Ordering::Release);
            self.inner.writer_idle.store(self.idle(), Ordering::Release);
        }
    }

    /// Entries in the writer's per-track and per-incident maps, and pending notices.
    pub(super) fn held(&self) -> usize {
        [
            self.live.len(),
            self.incident_runs.len(),
            self.stored_tracks.len(),
            self.stored_incidents.len(),
            self.dropped_tracks.len(),
            self.dropped_incidents.len(),
            self.notices.pending(),
            self.held_motion.len(),
            self.waiting_motion.len(),
            self.motion_unpublished.len(),
        ]
        .iter()
        .fold(0usize, |a, b| a.saturating_add(*b))
    }

    /// Queues `ops` of `camera` as one batch, as the batcher would take them (for the tests).
    #[cfg(test)]
    pub(super) fn queue_ops(&mut self, camera: &Arc<str>, ops: Vec<WriteOp>) {
        for op in ops {
            self.push(camera, op);
        }
        self.take_batch();
    }

    /// The dropped list: tracks and incidents (for the tests).
    #[cfg(test)]
    pub(super) fn dropped_list(&self) -> (HashSet<Uuid>, HashSet<Uuid>) {
        (self.dropped_tracks.clone(), self.dropped_incidents.clone())
    }

    /// Batches waiting behind the kept one, and whether one is kept (for the tests).
    #[cfg(test)]
    pub(super) fn backlog(&self) -> (usize, bool) {
        (self.waiting.len(), self.kept.is_some())
    }

    /// Batches waiting behind the kept one.
    fn waiting_batches(&self) -> usize {
        self.waiting
            .iter()
            .filter(|i| matches!(i, Item::Batch(_)))
            .count()
    }

    /// The store is failing: a batch is kept for a retry, or batches wait behind one.
    fn failing(&self) -> bool {
        self.kept.is_some() || self.waiting.iter().any(|i| matches!(i, Item::Batch(_)))
    }

    /// Nothing queued anywhere in the writer.
    fn idle(&self) -> bool {
        self.batcher.len() == 0
            && self.kept.is_none()
            && self.waiting.is_empty()
            && self.waiting_motion.is_empty()
            && self.left_mirror_wait.is_empty()
            && self.inner.lock_inbox().items.is_empty()
    }

    /// Shutdown: everything held is applied, ignoring the backoff, until the budget runs out; what is left is
    /// counted as dropped. Then the notices due are sent.
    pub(super) fn finish(&mut self) {
        let deadline = Instant::now() + SHUTDOWN_BUDGET.saturating_sub(Duration::from_millis(100));
        let msgs = self.inner.lock_inbox().take();
        let now = self.inner.now();
        for msg in msgs {
            self.message(msg, now);
        }
        // Stopping: what the image thread has not handed over will not come.
        self.publish_waiting_motion(Us::MAX);
        self.take_batch();
        while (self.kept.is_some() || !self.waiting.is_empty()) && Instant::now() < deadline {
            self.retry_at_us = Us::MIN;
            self.pump(now);
            if self.kept.is_some() {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let mut left: Vec<Batch> = self.kept.take().into_iter().collect();
        for item in self.waiting.drain(..) {
            if let Item::Batch(b) = item {
                left.push(b);
            }
        }
        for batch in left {
            for e in batch {
                self.inner.count_dropped(&e.camera, 1);
            }
        }
        self.notices.tick(now, &self.inner);
        self.inner.writer_idle.store(true, Ordering::Release);
    }

    /// One wake's batching: the batch is taken once it is due (`BATCH_AGE` or `BATCH_OPS`), then what waits is applied.
    pub(super) fn turn(&mut self, now: Us) {
        if self.batcher.due(self.instant(now)) {
            self.take_batch();
        }
        self.pump(now);
    }

    pub(super) fn message(&mut self, msg: Msg, now: Us) {
        match msg {
            Msg::Step(m) => {
                self.step(m);
                // After each step, not once per wake: a stall's backlog does not build one batch past the bound.
                if self.batcher.due(self.instant(now)) {
                    self.take_batch();
                }
            }
            Msg::Preview {
                camera,
                at_us,
                still,
            } => {
                // While the store fails, a preview is dropped as a snapshot is, not left to wait on the database.
                if self.failing() {
                    bump(&self.inner.counts.previews_dropped);
                    return;
                }
                let image = Image {
                    width: still.width,
                    height: still.height,
                    bytes: still.bytes,
                };
                match self
                    .store
                    .append_preview(&camera, at_us, image, still.media_type)
                {
                    Ok(()) => {
                        self.image_failing = false;
                        bump(&self.inner.counts.previews_stored);
                    }
                    Err(e) => {
                        self.image_failed("preview", &e);
                        bump(&self.inner.counts.previews_dropped);
                    }
                }
            }
            Msg::Snapshot(s) => self.snapshot(s, now),
            Msg::Movement {
                camera,
                at_us,
                squares,
            } => {
                // While the store fails, movement takes a quarter of the waiting batches at most: something always moves
                // somewhere, and it must not push out the events that wait there.
                if self.failing() && self.waiting_batches() >= self.inner.limits.waiting_batches / 4
                {
                    self.inner.count_dropped(&camera, 1);
                    return;
                }
                let op = WriteOp::Movement {
                    camera: camera.to_string(),
                    at_us,
                    squares,
                };
                self.push(&camera, op);
                if self.batcher.due(self.instant(now)) {
                    self.take_batch();
                }
            }
            Msg::Task(task) => {
                self.take_batch();
                self.waiting.push_back(Item::Task(task));
                self.pump(now);
            }
            Msg::CameraRemoved(camera) => self.force_waiting_motion(&camera),
        }
    }

    fn image_failed(&mut self, what: &str, e: &StoreError) {
        if matches!(e, StoreError::ImageVolumeAway(_)) {
            bump(&self.inner.counts.images_skipped);
        }
        if !self.image_failing {
            self.image_failing = true;
            eprintln!("analysis: storing a {what} failed, dropped: {e}");
        }
    }

    /// A step output as ops, in an order the store accepts: each track's `Track` op (and new zones) before its
    /// samples, its ending `Track` op after them, and the incidents last.
    fn step(&mut self, m: StepMsg) {
        let camera = Arc::clone(&m.camera);
        let mut ended = Vec::new();
        let mut touched: HashSet<Uuid> = HashSet::new();
        for record in &m.lifecycle {
            match record {
                Lifecycle::Started(s) | Lifecycle::Confirmed(s) | Lifecycle::Changed(s) => {
                    touched.insert(s.id);
                    let row = convert::track_row(&camera, m.run.id, s);
                    let live = self.live.entry(s.id).or_insert_with(|| LiveTrack {
                        camera: Arc::clone(&camera),
                        row: row.clone(),
                        zones: Vec::new(),
                        dirty: false,
                    });
                    // The run it was born in, whatever run this output carries.
                    live.row = TrackRow {
                        last_us: row.last_us.max(live.row.last_us),
                        max_confidence: row.max_confidence.max(live.row.max_confidence),
                        run: live.row.run,
                        ..row
                    };
                    live.dirty = false;
                    let op = WriteOp::Track(live.row.clone());
                    let zones = new_zones(live, &s.zones);
                    self.push(&camera, op);
                    for (zone, entered_us) in zones {
                        self.push(
                            &camera,
                            WriteOp::TrackZone {
                                track: s.id,
                                zone: zone.hyphenated().to_string(),
                                entered_us,
                            },
                        );
                    }
                }
                Lifecycle::Ended(s) => ended.push(s),
            }
        }
        for &(id, confidence) in &m.measured {
            if let Some(live) = self.live.get_mut(&id) {
                live.row.last_us = live.row.last_us.max(m.sample_us);
                live.row.max_confidence =
                    live.row.max_confidence.max(sw_geom::quantise(confidence));
                if !touched.contains(&id) {
                    live.dirty = true;
                }
            }
        }
        let mut i = 0;
        while let Some(&(track, _)) = m.stored.get(i) {
            let samples: Vec<SampleRow> = m.stored[i..]
                .iter()
                .take_while(|(t, _)| *t == track)
                .map(|(_, s)| {
                    SampleRow::from_box(s.at_us, s.rect, s.confidence, s.measured, s.still)
                })
                .collect();
            i = i.saturating_add(samples.len().max(1));
            self.push(&camera, WriteOp::Samples { track, samples });
        }
        for s in ended {
            let mut row = convert::track_row(&camera, m.run.id, s);
            let zones = match self.live.remove(&s.id) {
                Some(mut live) => {
                    row.max_confidence = row.max_confidence.max(live.row.max_confidence);
                    row.run = live.row.run;
                    new_zones(&mut live, &s.zones)
                }
                None => s.zones.clone(),
            };
            for (zone, entered_us) in zones {
                self.push(
                    &camera,
                    WriteOp::TrackZone {
                        track: s.id,
                        zone: zone.hyphenated().to_string(),
                        entered_us,
                    },
                );
            }
            self.push(&camera, WriteOp::Track(row));
        }
        let mut published = Vec::new();
        let mut published_left = Vec::new();
        for event in &m.incidents {
            let state = match event {
                IncidentEvent::Opened(s) | IncidentEvent::Changed(s) | IncidentEvent::Closed(s) => {
                    s
                }
                IncidentEvent::Motion(s) => {
                    // Snapshot encodes still in flight for the interval: the incident waits for them.
                    if self.inner.motion_jobs_pending(s.id) {
                        self.waiting_motion.push_back(WaitingMotion {
                            camera: Arc::clone(&camera),
                            run: Arc::clone(&m.run),
                            received_us: m.received_us,
                            until_us: self.inner.now().saturating_add(MOTION_ENCODE_WAIT_US),
                            state: s.clone(),
                        });
                        continue;
                    }
                    published.push(s.clone());
                    s
                }
                IncidentEvent::LeftObject(s) => {
                    // Left-object and object-removed incident rows commit in the same
                    // store transaction as their zone state update and never wait on the encoder.
                    published_left.push(s.clone());
                    s
                }
                IncidentEvent::MotionDropped(id) => {
                    self.drop_motion(*id);
                    continue;
                }
                IncidentEvent::Cue(_) => continue,
            };
            self.push_incident(&camera, &m.run, (m.received_us, m.sample_us), event, state);
        }
        if let Some(states) = m.left_states {
            self.push(
                &camera,
                WriteOp::LeftZoneStates {
                    camera: camera.to_string(),
                    states,
                },
            );
        }
        for state in published {
            self.publish_motion(&camera, state);
        }
        for state in published_left {
            self.publish_left(&camera, state);
        }
    }

    /// The incident's row to the batcher (with the run it was born in, kept while it is open) and its event to the
    /// notices, with when the sink received it and the time of its detector run.
    fn push_incident(
        &mut self,
        camera: &Arc<str>,
        run: &RunRow,
        (received_us, run_us): (Us, Us),
        event: &IncidentEvent,
        state: &IncidentState,
    ) {
        let mut row = convert::incident_row(camera, run.id, state);
        row.run = *self.incident_runs.entry(state.id).or_insert(row.run);
        if row.end_us.is_some() {
            self.incident_runs.remove(&state.id);
        }
        self.push(camera, WriteOp::Incident(row));
        if matches!(
            event,
            IncidentEvent::Motion(_) | IncidentEvent::LeftObject(_)
        ) && self.inner.mirror.is_some()
        {
            self.motion_unpublished.insert(
                state.id,
                MotionEnd {
                    camera: Arc::clone(camera),
                    state: state.clone(),
                    ready: false,
                    committed: false,
                },
            );
        }
        self.notices.event(camera, received_us, run_us, event);
    }

    /// Publishes the motion incidents waiting for their interval's snapshot encodes once those are with the writer,
    /// or once `now` is past their wait, in the order they closed. Also releases any committed left-object mirror
    /// ends whose snapshot encode has resolved or timed out.
    pub(super) fn publish_waiting_motion(&mut self, now: Us) {
        self.publish_waiting(|inner, w| {
            now >= w.until_us || !inner.motion_jobs_pending(w.state.id)
        });
        let mut i = 0;
        while let Some(&(id, until_us)) = self.left_mirror_wait.get(i) {
            if now >= until_us || !self.inner.motion_jobs_pending(id) {
                self.left_mirror_wait.remove(i);
                let ready_to_send = if let Some(end) = self.motion_unpublished.get_mut(&id) {
                    end.ready = true;
                    end.committed
                } else {
                    false
                };
                if ready_to_send {
                    self.publish_motion_end(id);
                }
            } else {
                i = i.saturating_add(1);
            }
        }
    }

    /// Publishes, in the order they closed, the waiting motion incidents `due` picks.
    fn publish_waiting(&mut self, due: impl Fn(&Inner, &WaitingMotion) -> bool) {
        let mut i = 0;
        while let Some(w) = self.waiting_motion.get(i) {
            if !due(&self.inner, w) {
                i = i.saturating_add(1);
                continue;
            }
            let Some(w) = self.waiting_motion.remove(i) else {
                break;
            };
            self.publish_waited(w);
        }
    }

    /// A waiting motion or left-object incident's row to the batcher, then its publication ([`Writer::publish_motion`]).
    fn publish_waited(&mut self, w: WaitingMotion) {
        let event = if w.state.kind == sw_incident::Kind::Motion {
            IncidentEvent::Motion(w.state.clone())
        } else {
            IncidentEvent::LeftObject(w.state.clone())
        };
        // The run's time only matters for a zone reached, which motion never does.
        let times = (w.received_us, w.state.activity_end_us);
        self.push_incident(&w.camera, &w.run, times, &event, &w.state);
        self.publish_motion(&w.camera, w.state);
    }

    /// The camera was removed: its motion incidents waiting for snapshot encodes are published now, as at shutdown,
    /// whatever is still in flight. Each row is in the batcher, so ahead of anything queued after the removal (the
    /// task that closes the camera to writes), with the snapshots already held stored after it; one encoded later is
    /// stored late if the camera still takes writes, and refused if not.
    fn force_waiting_motion(&mut self, camera: &str) {
        self.publish_waiting(|_, w| &*w.camera == camera);
    }

    /// A motion incident's row is in the batcher: it is applied, the snapshots held for the interval are stored
    /// after it in the order they were taken (each naming itself on the row, so the row ends naming the newest), and
    /// the incident is published to the mirror naming that one, as an object incident's end names its newest. The
    /// mirror end goes out only once the row has committed, from [`Writer::committed`]: a row
    /// stored with its snapshots is applied as the first one is stored, as before; one with none rides the normal
    /// batch, so closes in a store outage fill no more waiting batches than other rows do. A row
    /// the store never takes publishes nothing.
    fn publish_motion(&mut self, camera: &Arc<str>, mut state: IncidentState) {
        remember(&mut self.motion_published, state.id);
        let held = self
            .held_motion
            .iter()
            .position(|(id, _)| *id == state.id)
            .and_then(|pos| self.held_motion.remove(pos))
            .map(|(_, held)| held)
            .unwrap_or_default();
        let now = self.inner.now();
        for snapshot in held {
            if let Some(stored) = self.store_snapshot(snapshot, now) {
                state.snapshot = Some(stored);
            }
        }
        let id = state.id;
        let Some(end) = self.motion_unpublished.get_mut(&id) else {
            // No mirror, or the row will never be stored.
            return;
        };
        end.camera = Arc::clone(camera);
        end.state = state;
        end.ready = true;
        if end.committed {
            self.publish_motion_end(id);
        }
    }

    /// Publishes a left-object / object-removed incident whose row and `LeftZoneStates` are already in the
    /// batcher together: any already-encoded snapshot is stored at once; if its snapshot encode is
    /// still in flight, the DB commit does not wait, and the mirror end waits briefly for the snapshot to attach.
    fn publish_left(&mut self, camera: &Arc<str>, mut state: IncidentState) {
        remember(&mut self.motion_published, state.id);
        let held = self
            .held_motion
            .iter()
            .position(|(id, _)| *id == state.id)
            .and_then(|pos| self.held_motion.remove(pos))
            .map(|(_, held)| held)
            .unwrap_or_default();
        let now = self.inner.now();
        for snapshot in held {
            if let Some(stored) = self.store_snapshot(snapshot, now) {
                state.snapshot = Some(stored);
            }
        }
        let id = state.id;
        let wait_mirror = state.snapshot.is_none() && self.inner.motion_jobs_pending(id);
        let Some(end) = self.motion_unpublished.get_mut(&id) else {
            return;
        };
        end.camera = Arc::clone(camera);
        end.state = state;
        if wait_mirror {
            self.left_mirror_wait
                .push_back((id, now.saturating_add(MOTION_ENCODE_WAIT_US)));
        } else {
            end.ready = true;
            if end.committed {
                self.publish_motion_end(id);
            }
        }
    }

    /// The motion incident's row has committed: its mirror end is published once its snapshots are stored too.
    fn motion_committed(&mut self, id: Uuid) {
        let Some(end) = self.motion_unpublished.get_mut(&id) else {
            return;
        };
        end.committed = true;
        if end.ready {
            self.publish_motion_end(id);
        }
    }

    fn publish_motion_end(&mut self, id: Uuid) {
        let Some(end) = self.motion_unpublished.remove(&id) else {
            return;
        };
        if let Some(mirror) = &self.inner.mirror {
            let mut queue = mirror.lock().unwrap_or_else(PoisonError::into_inner);
            super::mirror::push_motion(&mut queue, &self.inner, &end.camera, &end.state);
        }
    }

    /// A motion incident's row will never be stored (dropped by the queue's bound, faulty, or filtered out): its
    /// mirror end is not published, since a client would find no row behind it.
    fn unpublish_motion(&mut self, id: Uuid) {
        if self.motion_unpublished.remove(&id).is_some() {
            bump(&self.inner.counts.mirror_dropped);
        }
    }

    /// A motion interval ended as no incident: the snapshots held for it are let go unstored.
    fn drop_motion(&mut self, interval: Uuid) {
        remember(&mut self.motion_dropped, interval);
        if let Some(pos) = self.held_motion.iter().position(|(id, _)| *id == interval)
            && let Some((_, held)) = self.held_motion.remove(pos)
        {
            add(&self.inner.counts.snapshots_unwanted, count(held.len()));
        }
    }

    /// An encoded snapshot of a motion interval not yet published: held until it is (or let go if it is dropped, or
    /// was already); one of an interval already published is stored late, as any other.
    fn hold_motion(&mut self, s: SnapshotMsg, now: Us) {
        if self.motion_published.contains(&s.incident) {
            let incident = s.incident;
            if let Some(stored) = self.store_snapshot(s, now)
                && let Some(end) = self.motion_unpublished.get_mut(&incident)
            {
                end.state.snapshot = Some(stored);
                end.ready = true;
                let committed = end.committed;
                if let Some(pos) = self
                    .left_mirror_wait
                    .iter()
                    .position(|&(id, _)| id == incident)
                {
                    self.left_mirror_wait.remove(pos);
                }
                if committed {
                    self.publish_motion_end(incident);
                }
            }
            return;
        }
        if self.motion_dropped.contains(&s.incident) {
            bump(&self.inner.counts.snapshots_unwanted);
            return;
        }
        match self
            .held_motion
            .iter_mut()
            .find(|(id, _)| *id == s.incident)
        {
            Some((_, held)) => held.push(s),
            None => {
                let camera = s.camera_index;
                self.held_motion.push_back((s.incident, vec![s]));
                self.hold_within_bound(camera);
            }
        }
    }

    /// Brings the camera's held intervals back within [`MOTION_HELD_PER_CAMERA`]: its closed
    /// intervals waiting for an encode are published first, oldest first, as if their wait had ended (the row, then
    /// the snapshots held, a later encode stored late), so nothing is dropped. Only while the camera's records are
    /// held back by a full writer (closed intervals whose events have not come yet) is its oldest held interval let
    /// go, counted as dropped, and never the running one: the interval with the newest snapshot, since a camera's
    /// intervals follow one another.
    fn hold_within_bound(&mut self, camera: usize) {
        let of_camera = |held: &(Uuid, Vec<SnapshotMsg>)| {
            held.1.first().is_some_and(|s| s.camera_index == camera)
        };
        let over = |held: &VecDeque<(Uuid, Vec<SnapshotMsg>)>| {
            held.iter().filter(|h| of_camera(h)).count() > MOTION_HELD_PER_CAMERA
        };
        while over(&self.held_motion) {
            let Some(pos) = self.waiting_motion.iter().position(|w| {
                self.held_motion
                    .iter()
                    .any(|h| h.0 == w.state.id && of_camera(h))
            }) else {
                break;
            };
            if let Some(w) = self.waiting_motion.remove(pos) {
                self.publish_waited(w);
            }
        }
        while over(&self.held_motion) {
            let newest = |h: &(Uuid, Vec<SnapshotMsg>)| h.1.iter().map(|s| s.at_us).max();
            let running = self
                .held_motion
                .iter()
                .enumerate()
                .filter(|(_, h)| of_camera(h))
                .max_by_key(|&(i, h)| (newest(h), i))
                .map(|(i, _)| i);
            let Some(pos) = self
                .held_motion
                .iter()
                .enumerate()
                .filter(|&(i, h)| of_camera(h) && Some(i) != running)
                .min_by_key(|(_, h)| newest(h))
                .map(|(pos, _)| pos)
            else {
                break;
            };
            if let Some((_, old)) = self.held_motion.remove(pos) {
                add(&self.inner.counts.snapshots_dropped, count(old.len()));
            }
        }
    }

    fn push(&mut self, camera: &Arc<str>, op: WriteOp) {
        self.batcher.push(op, self.instant(self.inner.now()));
        self.batch_cameras.push(Arc::clone(camera));
    }

    /// Takes the batcher's ops (with an upsert of every live track measured since its last `Track` op, so its row's
    /// `last_us` stays current) into the waiting queue, dropping the oldest waiting batch past the bound.
    pub(super) fn take_batch(&mut self) {
        let dirty: Vec<(Arc<str>, TrackRow)> = self
            .live
            .values_mut()
            .filter(|l| l.dirty)
            .map(|l| {
                l.dirty = false;
                (Arc::clone(&l.camera), l.row.clone())
            })
            .collect();
        for (camera, row) in dirty {
            self.push(&camera, WriteOp::Track(row));
        }
        if self.batcher.len() == 0 {
            return;
        }
        let ops = self.batcher.take();
        let cameras = std::mem::take(&mut self.batch_cameras);
        let batch: Batch = cameras
            .into_iter()
            .zip(ops)
            .map(|(camera, op)| Entry { camera, op })
            .collect();
        self.waiting.push_back(Item::Batch(batch));
        if self.waiting_batches() > self.inner.limits.waiting_batches
            && let Some(pos) = self
                .waiting
                .iter()
                .position(|i| matches!(i, Item::Batch(_)))
            && let Some(Item::Batch(oldest)) = self.waiting.remove(pos)
        {
            self.drop_batch(oldest);
        }
    }

    /// The queue's bound dropped `batch`: every op is counted; a track whose first `Track` op was in it goes on the
    /// dropped list; ending ops in it end the writer's knowledge of their rows (which stay open until recovery).
    // Accepted: a row opened in the kept batch whose end this drops stays in `stored_*` (bounded by an outage).
    fn drop_batch(&mut self, batch: Batch) {
        bump(&self.inner.counts.batches_dropped);
        if !self.dropping {
            self.dropping = true;
            eprintln!(
                "analysis: the store is still failing; dropping the oldest of {} waiting batches",
                self.inner.limits.waiting_batches
            );
        }
        let in_kept: HashSet<Uuid> = self
            .kept
            .iter()
            .flatten()
            .filter_map(|e| match &e.op {
                WriteOp::Track(row) => Some(row.uuid),
                _ => None,
            })
            .collect();
        for e in batch {
            self.inner.count_dropped(&e.camera, 1);
            match &e.op {
                WriteOp::Track(row) if row.end_us.is_none() => {
                    if !self.stored_tracks.contains_key(&row.uuid)
                        && !in_kept.contains(&row.uuid)
                        && !self.dropped_ever.contains(&row.uuid)
                    {
                        self.dropped_tracks.insert(row.uuid);
                        self.dropped_ever.insert(row.uuid);
                    }
                }
                WriteOp::Track(row) => {
                    self.stored_tracks.remove(&row.uuid);
                    self.dropped_tracks.remove(&row.uuid);
                }
                WriteOp::Incident(row) if row.end_us.is_some() => {
                    self.stored_incidents.remove(&row.uuid);
                    self.dropped_incidents.remove(&row.uuid);
                    self.unpublish_motion(row.uuid);
                }
                _ => {}
            }
        }
    }

    /// Applies the kept batch and what waits behind it, in order, until one is kept for a retry.
    pub(super) fn pump(&mut self, now: Us) {
        loop {
            if self.kept.is_none() {
                match self.waiting.pop_front() {
                    None => return,
                    Some(Item::Task(task)) => {
                        self.store.run_task(task);
                        bump(&self.inner.counts.tasks_run);
                        continue;
                    }
                    Some(Item::Batch(batch)) => self.kept = Some(batch),
                }
            }
            if now < self.retry_at_us {
                return;
            }
            let Some(mut batch) = self.kept.take() else {
                return;
            };
            self.filter(&mut batch);
            if batch.is_empty() {
                continue;
            }
            let ops: Vec<WriteOp> = batch.iter().map(|e| e.op.clone()).collect();
            match self.store.apply(ops) {
                Ok(()) => {
                    for e in &batch {
                        self.committed(e);
                    }
                    self.applied();
                }
                Err(e) => match write_path(&e) {
                    WritePath::Retry => {
                        self.kept = Some(batch);
                        self.back_off(now, &e);
                        return;
                    }
                    WritePath::Fault => {
                        if !self.fault_search(batch, now) {
                            return;
                        }
                        self.applied();
                    }
                },
            }
        }
    }

    fn applied(&mut self) {
        bump(&self.inner.counts.batches_applied);
        if self.failing {
            eprintln!("analysis: the store accepts writes again");
        }
        self.failing = false;
        self.dropping = false;
        self.backoff_us = 0;
    }

    fn back_off(&mut self, now: Us, e: &StoreError) {
        bump(&self.inner.counts.retries);
        if !self.failing {
            self.failing = true;
            eprintln!("analysis: the store is failing, retrying: {e}");
        }
        self.backoff_us = if self.backoff_us == 0 {
            BACKOFF_FIRST_US
        } else {
            self.backoff_us.saturating_mul(2).min(BACKOFF_MAX_US)
        };
        self.retry_at_us = now.saturating_add(self.backoff_us);
    }

    /// The fault path: the batch one op at a time, in order. A faulty op puts its track or incident on the dropped
    /// list, so its later ops are filtered out as they come. Returns false when a retry-path error stopped the search
    /// (the rest is then the kept batch).
    fn fault_search(&mut self, mut batch: Batch, now: Us) -> bool {
        while let Some(e) = batch.pop_front() {
            let mut one = VecDeque::from([e]);
            self.filter(&mut one);
            let Some(e) = one.pop_front() else {
                continue;
            };
            match self.store.apply(vec![e.op.clone()]) {
                Ok(()) => self.committed(&e),
                Err(err) => match write_path(&err) {
                    WritePath::Retry => {
                        batch.push_front(e);
                        self.kept = Some(batch);
                        self.back_off(now, &err);
                        return false;
                    }
                    WritePath::Fault => self.faulty(e, &err),
                },
            }
        }
        true
    }

    /// A faulty op: logged once, counted, and its track or incident dropped.
    fn faulty(&mut self, e: Entry, err: &StoreError) {
        bump(&self.inner.counts.faulty_ops);
        self.inner.count_dropped(&e.camera, 1);
        let end = ending(&e.op);
        match key(&e.op) {
            Some(Key::Track(id)) => {
                eprintln!(
                    "analysis: camera {}: a write of track {id} failed ({err}); its later writes are dropped",
                    e.camera
                );
                self.dropped_ever.insert(id);
                if end {
                    self.stored_tracks.remove(&id);
                } else {
                    self.dropped_tracks.insert(id);
                }
            }
            Some(Key::Incident(id)) => {
                eprintln!(
                    "analysis: camera {}: a write of incident {id} failed ({err}); its later writes are dropped",
                    e.camera
                );
                if end {
                    self.stored_incidents.remove(&id);
                    self.unpublish_motion(id);
                } else {
                    self.dropped_incidents.insert(id);
                }
            }
            None => eprintln!("analysis: camera {}: a write failed ({err})", e.camera),
        }
    }

    /// Before an `apply`: discards the ops of tracks and incidents on the dropped list (an ending op leaves the list,
    /// and is kept when the row was stored), and removes dropped tracks from incident links.
    fn filter(&mut self, batch: &mut Batch) {
        if self.dropped_tracks.is_empty()
            && self.dropped_incidents.is_empty()
            && self.dropped_ever.is_empty()
        {
            return;
        }
        let mut kept = VecDeque::with_capacity(batch.len());
        for mut e in batch.drain(..) {
            let end = ending(&e.op);
            let keep = match key(&e.op) {
                Some(Key::Track(id)) if self.dropped_tracks.contains(&id) => {
                    if end {
                        self.dropped_tracks.remove(&id);
                        self.stored_tracks.contains_key(&id)
                    } else {
                        false
                    }
                }
                Some(Key::Incident(id)) if self.dropped_incidents.contains(&id) => {
                    if end {
                        self.dropped_incidents.remove(&id);
                        self.stored_incidents.contains(&id)
                    } else {
                        false
                    }
                }
                _ => true,
            };
            if !keep {
                if end {
                    match key(&e.op) {
                        Some(Key::Track(id)) => {
                            self.stored_tracks.remove(&id);
                        }
                        Some(Key::Incident(id)) => {
                            self.stored_incidents.remove(&id);
                            self.unpublish_motion(id);
                        }
                        None => {}
                    }
                }
                self.inner.count_dropped(&e.camera, 1);
                continue;
            }
            if let WriteOp::Incident(row) = &mut e.op {
                row.tracks.retain(|t| !self.dropped_ever.contains(t));
            }
            kept.push_back(e);
        }
        *batch = kept;
    }

    /// Bookkeeping for an op the store accepted.
    fn committed(&mut self, e: &Entry) {
        match &e.op {
            WriteOp::Track(row) if row.end_us.is_none() => {
                self.stored_tracks
                    .entry(row.uuid)
                    .or_insert_with(|| Arc::clone(&e.camera));
            }
            WriteOp::Track(row) => {
                self.stored_tracks.remove(&row.uuid);
            }
            WriteOp::Incident(row) if row.end_us.is_none() => {
                self.stored_incidents.insert(row.uuid);
            }
            WriteOp::Incident(row) => {
                self.stored_incidents.remove(&row.uuid);
                self.motion_committed(row.uuid);
            }
            _ => {}
        }
    }

    /// An encoded snapshot: a motion interval's is held until its incident is published ([`Writer::hold_motion`]),
    /// and its job is resolved once it is; any other is stored at once ([`Writer::store_snapshot`]).
    fn snapshot(&mut self, s: SnapshotMsg, now: Us) {
        if s.motion {
            let interval = s.incident;
            self.hold_motion(s, now);
            self.inner.motion_job_resolved(interval);
        } else {
            self.store_snapshot(s, now);
        }
    }

    /// Everything batched so far is applied first (the snapshot's incident's row with it); when the store is not
    /// failing the snapshot is appended, then announced to the camera's step, the mirror's snapshot references and
    /// the notices. Returns the snapshot's id once it is stored.
    fn store_snapshot(&mut self, s: SnapshotMsg, now: Us) -> Option<Uuid> {
        self.take_batch();
        self.pump(now);
        if self.failing() {
            bump(&self.inner.counts.snapshots_dropped);
            return None;
        }
        let media_type = s
            .stills
            .first()
            .map_or("image/webp", |still| still.media_type);
        // Ascending, as `StoreReader::incident` gives them.
        let mut widths: Vec<u16> = s.stills.iter().map(|still| still.width).collect();
        widths.sort_unstable();
        let notice_image = s.stills.last().map(|still| NoticeImage {
            snapshot: s.snapshot,
            subject: false,
            bytes: still.bytes.clone().into(),
            media_type: still.media_type.to_string(),
            width: u32::from(still.width),
            height: u32::from(still.height),
        });
        let subject_notice_image = s.subject.as_ref().map(|(_, still)| NoticeImage {
            snapshot: s.snapshot,
            subject: true,
            bytes: still.bytes.clone().into(),
            media_type: still.media_type.to_string(),
            width: u32::from(still.width),
            height: u32::from(still.height),
        });
        let images = s
            .stills
            .into_iter()
            .map(|still| Image {
                width: still.width,
                height: still.height,
                bytes: still.bytes,
            })
            .collect();
        let subject_meta = s
            .subject
            .as_ref()
            .map(|(region, still)| (*region, still.width));
        let snapshot = NewSnapshot {
            uuid: s.snapshot,
            incident: s.incident,
            camera: s.camera.to_string(),
            at_us: s.at_us,
            media_type: media_type.to_string(),
            boxes_json: s.boxes_json,
            subject: s.subject.map(|(region, still)| NewSubject {
                region,
                image: Image {
                    width: still.width,
                    height: still.height,
                    bytes: still.bytes,
                },
            }),
        };
        // Late: its incident has closed (the writer has seen its end), so the incident's row is told of it here.
        let stored = if self.incident_runs.contains_key(&s.incident) {
            self.store.append_snapshot(snapshot, images)
        } else {
            self.store.append_late_snapshot(snapshot, images)
        };
        match stored {
            Ok(()) => {
                self.image_failing = false;
                bump(&self.inner.counts.snapshots_stored);
                self.inner.snapshot_stored(
                    s.camera_index,
                    StoredSnapshot {
                        incident: s.incident,
                        snapshot: s.snapshot,
                    },
                    SnapshotMeta {
                        at_us: s.at_us,
                        widths,
                        subject: subject_meta,
                    },
                );
                if notice_image.is_some() || subject_notice_image.is_some() {
                    self.notices
                        .snapshot(s.incident, s.at_us, notice_image, subject_notice_image);
                }
                Some(s.snapshot)
            }
            Err(e) => {
                self.image_failed("snapshot", &e);
                bump(&self.inner.counts.snapshots_dropped);
                None
            }
        }
    }
}

/// A motion incident's mirror end, waiting for its row's commit and its snapshots ([`Writer::publish_motion`]).
struct MotionEnd {
    camera: Arc<str>,
    state: IncidentState,
    /// Its held snapshots are stored and `state` names the newest.
    ready: bool,
    /// Its row has committed.
    committed: bool,
}

/// A motion incident waiting for its interval's snapshot encodes ([`Writer::publish_waiting_motion`]).
struct WaitingMotion {
    camera: Arc<str>,
    run: Arc<RunRow>,
    received_us: Us,
    /// Published at this time (the outputs' clock) whatever is still in flight.
    until_us: Us,
    state: IncidentState,
}

/// Adds `id` to a bounded list of the newest ids.
fn remember(ids: &mut VecDeque<Uuid>, id: Uuid) {
    ids.push_back(id);
    while ids.len() > MOTION_IDS {
        ids.pop_front();
    }
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// The zones of `zones` the writer has not written for the track yet, remembered as written.
fn new_zones(live: &mut LiveTrack, zones: &[(Uuid, Us)]) -> Vec<(Uuid, Us)> {
    let mut new = Vec::new();
    for &(zone, entered_us) in zones {
        if !live.zones.contains(&zone) {
            live.zones.push(zone);
            new.push((zone, entered_us));
        }
    }
    new
}

#[cfg(test)]
pub(crate) fn sqlite_retry_codes() -> [i32; 11] {
    [
        SQLITE_FULL,
        SQLITE_IOERR,
        SQLITE_CANTOPEN,
        SQLITE_READONLY,
        SQLITE_BUSY,
        SQLITE_LOCKED,
        SQLITE_NOMEM,
        SQLITE_CORRUPT,
        SQLITE_NOTADB,
        SQLITE_PROTOCOL,
        SQLITE_INTERRUPT,
    ]
}
