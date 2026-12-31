//! The mirror publisher: confirmed tracks and incidents as [`AnalysisChange`]s on the publisher's own control
//! connection, with coalescing.
//!
//! The sink puts each step output's changes into [`MirrorQueue`] under its lock (no I/O); the publisher thread takes
//! them every 20 ms. One entry per track or incident, at most 4,096 (past that the oldest entry goes, idle entries
//! first, its unpublished changes counted as dropped). Per entry, the publisher keeps its start (`TrackUpsert` on
//! confirmation, `IncidentUpsert` on opening), its newest update, and its end (`TrackEnd`, `IncidentEnd`: the terminal
//! upsert and the removal in one transaction). An update replaces the update before it, and is published at most
//! once a second per entry; an end replaces any update waiting. Starts and ends are never coalesced away. Once an
//! entry's end is published, or refused, the entry is never published again.
//!
//! Changes are published in the order their entries became due, at most 256 a transaction. A refused transaction
//! (`Error::Rule`, `Error::Stale`) is retried one change at a time and the changes refused alone are dropped and
//! counted; an unavailable database keeps the changes and backs off (100 ms doubling to 5 s).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};
use std::time::Instant;

use sw_analysis_store::RunRow;
use sw_control::AnalysisChange;
use sw_geom::Us;
use sw_incident::{IncidentEvent, IncidentState};
use sw_track::report::Lifecycle;
use uuid::Uuid;

use super::{IDLE, Inner, Mirror, POLL, SHUTDOWN_BUDGET, StepMsg, add, bump, convert};

/// Non-terminal updates of one entry: at most one a second.
const UPDATE_EVERY_US: Us = 1_000_000;
/// Changes in one transaction.
const PUBLISH_MAX: usize = 256;
/// Ended entries remembered, so a late change never brings one back.
const ENDED_KEPT: usize = 65_536;
const BACKOFF_FIRST_US: Us = 100_000;
const BACKOFF_MAX_US: Us = 5_000_000;

#[derive(Default)]
struct Entry {
    /// When the entry last became due, for the publishing order.
    order: u64,
    first: Option<AnalysisChange>,
    latest: Option<AnalysisChange>,
    end: Option<AnalysisChange>,
    /// The wall clock of its last published change.
    published_us: Option<Us>,
}

impl Entry {
    fn pending(&self) -> u64 {
        u64::from(self.first.is_some())
            .saturating_add(u64::from(self.latest.is_some()))
            .saturating_add(u64::from(self.end.is_some()))
    }
}

/// What the sink hands the publisher.
#[derive(Default)]
pub(crate) struct MirrorQueue {
    entries: HashMap<Uuid, Entry>,
    seq: u64,
    ended: HashSet<Uuid>,
    ended_order: VecDeque<Uuid>,
    /// The run each confirmed live track was born in.
    births: HashMap<Uuid, Arc<RunRow>>,
}

enum Change {
    Start(AnalysisChange),
    Update(AnalysisChange),
    End(AnalysisChange),
}

impl MirrorQueue {
    fn put(&mut self, inner: &Inner, key: Uuid, change: Change) {
        if self.ended.contains(&key) {
            return;
        }
        let seq = self.seq;
        let entry = self.entries.entry(key).or_default();
        if entry.end.is_some() {
            return;
        }
        if entry.pending() == 0 {
            entry.order = seq;
            self.seq = self.seq.saturating_add(1);
        }
        match change {
            Change::Start(c) => {
                if entry.first.is_none() && entry.published_us.is_none() {
                    entry.first = Some(c);
                } else {
                    entry.latest = Some(c);
                }
            }
            Change::Update(c) => entry.latest = Some(c),
            Change::End(c) => {
                entry.latest = None;
                entry.end = Some(c);
            }
        }
        self.bound(inner);
        // While others wait their turn the publisher looks by itself.
        if self.entries.values().map(Entry::pending).sum::<u64>() == 1 {
            inner.mirror_wake.notify_one();
        }
    }

    fn bound(&mut self, inner: &Inner) {
        while self.entries.len() > inner.limits.mirror_entries {
            let idle = self
                .entries
                .iter()
                .filter(|(_, e)| e.pending() == 0)
                .min_by_key(|(_, e)| e.order)
                .map(|(k, _)| *k);
            let oldest = idle.or_else(|| {
                self.entries
                    .iter()
                    .min_by_key(|(_, e)| e.order)
                    .map(|(k, _)| *k)
            });
            let Some(key) = oldest else {
                return;
            };
            if let Some(e) = self.entries.remove(&key) {
                add(&inner.counts.mirror_dropped, e.pending());
            }
            self.births.remove(&key);
        }
    }

    fn ended(&mut self, key: Uuid) {
        self.entries.remove(&key);
        if self.ended.insert(key) {
            self.ended_order.push_back(key);
            while self.ended_order.len() > ENDED_KEPT {
                if let Some(old) = self.ended_order.pop_front() {
                    self.ended.remove(&old);
                }
            }
        }
    }

    /// No change waits to be published.
    fn idle(&self) -> bool {
        self.entries.values().all(|e| e.pending() == 0)
    }

    /// The changes due at `now`, in order, at most [`PUBLISH_MAX`]; `all` ignores the update rate (shutdown).
    pub(super) fn take(&mut self, now: Us, all: bool) -> Vec<(Uuid, AnalysisChange)> {
        let mut due: Vec<(u64, Uuid)> = self
            .entries
            .iter()
            .filter(|(_, e)| {
                e.first.is_some()
                    || e.end.is_some()
                    || (e.latest.is_some() && (all || update_due(e, now)))
            })
            .map(|(k, e)| (e.order, *k))
            .collect();
        due.sort_unstable();
        let mut out = Vec::new();
        for (_, key) in due {
            if out.len() >= PUBLISH_MAX {
                break;
            }
            let Some(e) = self.entries.get_mut(&key) else {
                continue;
            };
            if let Some(c) = e.first.take() {
                out.push((key, c));
                if !all {
                    // Its update waits a second after its start.
                    if e.end.is_none() {
                        continue;
                    }
                }
            }
            if e.end.is_none()
                && e.latest.is_some()
                && (all || update_due(e, now))
                && let Some(c) = e.latest.take()
            {
                out.push((key, c));
            }
            if let Some(c) = e.end.take() {
                out.push((key, c));
            }
        }
        out
    }

    /// Changes taken for a transaction that could not be made go back, unless newer ones replaced them.
    fn restore(&mut self, changes: Vec<(Uuid, AnalysisChange)>) {
        for (key, change) in changes.into_iter().rev() {
            if self.ended.contains(&key) {
                continue;
            }
            let entry = self.entries.entry(key).or_default();
            match change {
                AnalysisChange::TrackEnd { .. } | AnalysisChange::IncidentEnd { .. } => {
                    entry.end = Some(change);
                }
                _ if entry.published_us.is_none() && entry.first.is_none() => {
                    entry.first = Some(change);
                }
                _ => {
                    if entry.latest.is_none() && entry.end.is_none() {
                        entry.latest = Some(change);
                    }
                }
            }
        }
    }

    /// Bookkeeping for a change the control database took.
    pub(super) fn done(&mut self, key: Uuid, change: &AnalysisChange, now: Us) {
        if terminal(change) {
            self.ended(key);
        } else if let Some(e) = self.entries.get_mut(&key) {
            e.published_us = Some(now);
        }
    }

    /// Entries kept (for the tests).
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}

fn update_due(e: &Entry, now: Us) -> bool {
    e.published_us
        .is_none_or(|at| now >= at.saturating_add(UPDATE_EVERY_US))
}

fn terminal(change: &AnalysisChange) -> bool {
    matches!(
        change,
        AnalysisChange::TrackEnd { .. } | AnalysisChange::IncidentEnd { .. }
    )
}

/// A step output's mirror changes: confirmed tracks (`Confirmed` starts, `Changed` updates, `Ended` ends) and
/// incidents (`Opened`, `Changed`, `Closed`, and a motion incident's single end). A value outside the API's range (a
/// camera id that is not a uuid) is dropped and counted.
pub(crate) fn push_step(queue: &mut MirrorQueue, inner: &Inner, msg: &StepMsg, _now: Us) {
    let camera: &str = &msg.camera;
    for record in &msg.lifecycle {
        let (s, kind) = match record {
            Lifecycle::Started(_) => continue,
            Lifecycle::Confirmed(s) => (s, 0),
            Lifecycle::Changed(s) if s.confirmed_us.is_some() => (s, 1),
            Lifecycle::Ended(s) if s.confirmed_us.is_some() => (s, 2),
            Lifecycle::Changed(_) | Lifecycle::Ended(_) => continue,
        };
        if queue.ended.contains(&s.id) {
            continue;
        }
        // The run the track was born in (its confirmation), kept until its end.
        let run = Arc::clone(
            queue
                .births
                .entry(s.id)
                .or_insert_with(|| Arc::clone(&msg.run)),
        );
        if kind == 2 {
            queue.births.remove(&s.id);
        }
        let Some(track) = convert::api_track(camera, &run, s) else {
            bump(&inner.counts.mirror_dropped);
            continue;
        };
        let Some(id) = convert::api_id(s.id) else {
            bump(&inner.counts.mirror_dropped);
            continue;
        };
        let change = match kind {
            0 => Change::Start(AnalysisChange::TrackUpsert { id, track }),
            1 => Change::Update(AnalysisChange::TrackUpsert { id, track }),
            _ => Change::End(AnalysisChange::TrackEnd { id, track }),
        };
        queue.put(inner, s.id, change);
    }
    for event in &msg.incidents {
        let (s, kind) = match event {
            IncidentEvent::Opened(s) => (s, 0),
            IncidentEvent::Changed(s) => (s, 1),
            IncidentEvent::Closed(s) => (s, 2),
            // A motion incident is published by the writer once it has stored the snapshots held for it
            // ([`push_motion`]); a dropped interval was never published.
            IncidentEvent::Motion(_)
            | IncidentEvent::LeftObject(_)
            | IncidentEvent::MotionDropped(_)
            | IncidentEvent::Cue(_) => {
                continue;
            }
        };
        push_incident(queue, inner, camera, s, kind);
    }
}

/// A motion incident's single end, naming the newest of its snapshots the writer stored (`s.snapshot`).
pub(crate) fn push_motion(queue: &mut MirrorQueue, inner: &Inner, camera: &str, s: &IncidentState) {
    push_incident(queue, inner, camera, s, 2);
}

/// An incident's change: 0 its start, 1 an update, 2 its end.
fn push_incident(
    queue: &mut MirrorQueue,
    inner: &Inner,
    camera: &str,
    s: &IncidentState,
    kind: u8,
) {
    let meta = s.snapshot.and_then(|id| inner.snapshot_meta(id));
    let Some(incident) = convert::api_incident(camera, s, meta.as_ref()) else {
        bump(&inner.counts.mirror_dropped);
        return;
    };
    let Some(id) = convert::api_id(s.id) else {
        bump(&inner.counts.mirror_dropped);
        return;
    };
    let change = match kind {
        0 => Change::Start(AnalysisChange::IncidentUpsert { id, incident }),
        1 => Change::Update(AnalysisChange::IncidentUpsert { id, incident }),
        _ => Change::End(AnalysisChange::IncidentEnd { id, incident }),
    };
    queue.put(inner, s.id, change);
}

/// The wait before the next try after `backoff_us`: 100 ms first, then doubling up to 5 s.
fn next_backoff(backoff_us: Us) -> Us {
    if backoff_us == 0 {
        BACKOFF_FIRST_US
    } else {
        backoff_us.saturating_mul(2).min(BACKOFF_MAX_US)
    }
}

/// Until the outputs stop (then publishes what it holds, within the shutdown budget).
pub(crate) fn run(inner: &Arc<Inner>, mut target: Box<dyn Mirror>) {
    let Some(queue) = &inner.mirror else {
        return;
    };
    let lock = || queue.lock().unwrap_or_else(PoisonError::into_inner);
    let mut retry_at_us: Us = Us::MIN;
    let mut backoff_us: Us = 0;
    let mut failing = false;
    let mut stop_deadline: Option<Instant> = None;
    loop {
        let stopping = inner.stopping();
        if stopping && stop_deadline.is_none() {
            stop_deadline = Some(Instant::now() + SHUTDOWN_BUDGET.saturating_sub(POLL * 5));
        }
        let now = inner.now();
        if !stopping && now < retry_at_us {
            std::thread::sleep(POLL);
            continue;
        }
        // Read before the queue is taken: the writer queues its last change before it says it is done, so a queue
        // found empty after the writer was seen done holds nothing more to come.
        let writer_done = inner.writer_done.load(Ordering::Acquire);
        let changes = lock().take(now, stopping);
        if changes.is_empty() {
            #[cfg(test)]
            if stopping
                && let Some(hook) = inner
                    .mirror_found_empty
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take()
            {
                hook();
            }
            // Stopping: once the writer has stopped too (it publishes motion incidents), or the budget is spent.
            if stopping && (writer_done || stop_deadline.is_some_and(|d| Instant::now() >= d)) {
                return;
            }
            let queue = lock();
            // Asked under the lock the stop takes before it wakes this thread, so that wake is never missed.
            let wait = if queue.idle() && !inner.stopping() {
                IDLE
            } else {
                POLL
            };
            drop(inner.mirror_wake.wait_timeout(queue, wait));
            continue;
        }
        let batch: Vec<AnalysisChange> = changes.iter().map(|(_, c)| c.clone()).collect();
        match target.publish(batch) {
            Ok(()) => {
                let mut q = lock();
                for (key, change) in &changes {
                    q.done(*key, change, now);
                }
                drop(q);
                add(
                    &inner.counts.mirror_published,
                    u64::try_from(changes.len()).unwrap_or(u64::MAX),
                );
                if failing {
                    eprintln!("analysis: the control database takes the mirror's changes again");
                }
                failing = false;
                backoff_us = 0;
            }
            Err(sw_control::Error::Unavailable) => {
                if !failing {
                    failing = true;
                    eprintln!("analysis: publishing to the mirror failed, retrying");
                }
                lock().restore(changes);
                backoff_us = next_backoff(backoff_us);
                retry_at_us = now.saturating_add(backoff_us);
                if stopping {
                    if stop_deadline.is_some_and(|d| Instant::now() >= d) {
                        return;
                    }
                    std::thread::sleep(POLL);
                }
            }
            Err(_) => {
                // Refused: one at a time, so only the changes refused alone are lost.
                let mut rest = changes.into_iter();
                while let Some((key, change)) = rest.next() {
                    match target.publish(vec![change.clone()]) {
                        Ok(()) => {
                            lock().done(key, &change, now);
                            bump(&inner.counts.mirror_published);
                        }
                        Err(sw_control::Error::Unavailable) => {
                            let mut back = vec![(key, change)];
                            back.extend(rest);
                            lock().restore(back);
                            if !failing {
                                failing = true;
                                eprintln!("analysis: publishing to the mirror failed, retrying");
                            }
                            backoff_us = next_backoff(backoff_us);
                            retry_at_us = now.saturating_add(backoff_us);
                            break;
                        }
                        Err(one) => {
                            eprintln!(
                                "analysis: the mirror refused a change of {key} ({one}), dropped"
                            );
                            bump(&inner.counts.mirror_dropped);
                            let mut q = lock();
                            if terminal(&change) {
                                q.ended(key);
                            } else if let Some(entry) = q.entries.get_mut(&key) {
                                entry.published_us = Some(now);
                            }
                        }
                    }
                }
            }
        }
        if stopping && stop_deadline.is_some_and(|d| Instant::now() >= d) {
            return;
        }
    }
}
