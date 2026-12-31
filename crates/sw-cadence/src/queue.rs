use std::fmt;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use sw_geom::Us;

/// The jobs that go before the next promoted one while urgent ones wait and the detector can't keep up
/// ([`DetectorQueue::set_patience`]).
const URGENT_BETWEEN: u32 = 3;

/// Merges a replaced pending job into the newer job that takes its slot.
pub trait Absorb {
    /// `self` is newer; take what the older job carries.
    ///
    /// [`DetectorQueue::offer`] calls this while holding the queue's lock, so it must be cheap and
    /// must not call back into the queue; anything `absorb` drops is freed under that lock.
    fn absorb(&mut self, older: Self)
    where
        Self: Sized;
}

/// Scheduling priority of a queued detector job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Urgency {
    /// Served ahead of routine jobs (motion, follow-up, and boost tickets).
    Urgent,
    /// Served when no urgent job is eligible (base-rate and refresh tickets).
    Routine,
}

impl Urgency {
    fn higher(self, other: Self) -> Self {
        match (self, other) {
            (Self::Urgent, _) | (_, Self::Urgent) => Self::Urgent,
            (Self::Routine, Self::Routine) => Self::Routine,
        }
    }
}

/// Cumulative counters for a [`DetectorQueue`].
///
/// At every moment, before and after [`DetectorQueue::close`]:
/// `offered == taken + replaced + stale_urgent + stale_routine + closed + pending()`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QueueStats {
    /// Jobs accepted by [`DetectorQueue::offer`].
    pub offered: u64,
    /// Pending jobs absorbed by a newer offer for the same camera.
    pub replaced: u64,
    /// Of those, the ones whose camera had no job in flight: every worker was busy with other cameras. The rest waited
    /// for their own camera's last job, which more workers or fewer cameras would not change.
    pub crowded_out: u64,
    /// Jobs handed to a worker by [`DetectorQueue::next`] or [`DetectorQueue::next_wait`].
    pub taken: u64,
    /// Pending urgent jobs discarded as stale.
    pub stale_urgent: u64,
    /// Pending routine jobs discarded as stale.
    pub stale_routine: u64,
    /// Pending jobs handed back because the queue was closed or their camera slot was retired
    /// (not counted in `stale_urgent` or `stale_routine`).
    pub closed: u64,
    /// Jobs taken while promoted (counted in `taken` too).
    pub promoted: u64,
}

/// A job removed from a [`DetectorQueue`], either taken to run, discarded as stale, or handed back
/// when the queue closed or its camera slot was removed.
#[derive(Debug, PartialEq, Eq)]
pub struct Taken<J> {
    /// Zero-based camera index that owns this job.
    pub camera: usize,
    /// Picture timestamp of the job in microseconds.
    pub at_us: Us,
    /// Effective urgency of the job (upgraded if an older urgent job was absorbed; remains
    /// [`Urgency::Routine`] even when taken while promoted).
    pub urgency: Urgency,
    /// The job payload.
    pub job: J,
}

/// Result of polling or waiting on a [`DetectorQueue`].
#[derive(Debug, PartialEq, Eq)]
pub struct Next<J> {
    /// Next eligible job to run, if any.
    pub job: Option<Taken<J>>,
    /// Jobs not run and to hand back to their cameras: stale jobs, or pending jobs drained after
    /// [`DetectorQueue::close`] in camera index order.
    pub discarded: Vec<Taken<J>>,
}

struct Pending<J> {
    at_us: Us,
    since_us: Us,
    urgency: Urgency,
    job: J,
}

struct Slot<J> {
    pending: Option<Pending<J>>,
    in_flight: bool,
    served_us: Option<Us>,
    retired: bool,
}

impl<J> Default for Slot<J> {
    fn default() -> Self {
        Self {
            pending: None,
            in_flight: false,
            served_us: None,
            retired: false,
        }
    }
}

impl<J> Slot<J> {
    fn is_promoted(&self, now_us: Us, promote_after_us: Us) -> bool {
        let Some(pending) = self.pending.as_ref() else {
            return false;
        };
        if pending.urgency != Urgency::Routine {
            return false;
        }
        let now = i128::from(now_us);
        let threshold = i128::from(promote_after_us);
        match self.served_us {
            Some(served_us) => now_us < served_us || now - i128::from(served_us) >= threshold,
            None => now - i128::from(pending.since_us) >= threshold,
        }
    }
}

struct QueueState<J> {
    slots: Vec<Slot<J>>,
    next_start: usize,
    /// See [`DetectorQueue::set_patience`].
    patience_us: Option<Us>,
    /// Jobs taken since the last promoted one.
    since_promoted: u32,
    closed: bool,
    stats: QueueStats,
}

impl<J> QueueState<J> {
    fn discard_stale(&mut self, now_us: Us, stale_after_us: Us, out: &mut Vec<Taken<J>>) {
        let now = i128::from(now_us);
        let limit = i128::from(stale_after_us);
        for (camera, slot) in self.slots.iter_mut().enumerate() {
            let is_stale = slot
                .pending
                .as_ref()
                .is_some_and(|pending| now - i128::from(pending.at_us) > limit);
            if is_stale && let Some(pending) = slot.pending.take() {
                match pending.urgency {
                    Urgency::Urgent => {
                        self.stats.stale_urgent = self.stats.stale_urgent.saturating_add(1);
                    }
                    Urgency::Routine => {
                        self.stats.stale_routine = self.stats.stale_routine.saturating_add(1);
                    }
                }
                out.push(Taken {
                    camera,
                    at_us: pending.at_us,
                    urgency: pending.urgency,
                    job: pending.job,
                });
            }
        }
    }

    fn drain_closed(&mut self, out: &mut Vec<Taken<J>>) {
        for (camera, slot) in self.slots.iter_mut().enumerate() {
            if let Some(pending) = slot.pending.take() {
                self.stats.closed = self.stats.closed.saturating_add(1);
                out.push(Taken {
                    camera,
                    at_us: pending.at_us,
                    urgency: pending.urgency,
                    job: pending.job,
                });
            }
        }
    }

    fn find_eligible_urgent_or_promoted(
        &self,
        start: usize,
        now_us: Us,
        promote_after_us: Us,
    ) -> Option<(usize, bool)> {
        let n = self.slots.len();
        for camera in (start..n).chain(0..start) {
            if let Some(slot) = self.slots.get(camera)
                && !slot.retired
                && !slot.in_flight
                && let Some(pending) = slot.pending.as_ref()
            {
                if pending.urgency == Urgency::Urgent {
                    return Some((camera, false));
                }
                if slot.is_promoted(now_us, promote_after_us) {
                    return Some((camera, true));
                }
            }
        }
        None
    }

    fn find_eligible_routine(&self, start: usize) -> Option<usize> {
        let n = self.slots.len();
        for camera in (start..n).chain(0..start) {
            if let Some(slot) = self.slots.get(camera)
                && !slot.retired
                && !slot.in_flight
                && slot
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.urgency == Urgency::Routine)
            {
                return Some(camera);
            }
        }
        None
    }

    /// The next camera while the detector can't keep up, and whether its job is promoted: urgent ones in turn, and of the
    /// others the one that has waited longest.
    fn find_behind(&self, start: usize, now_us: Us, patience_us: Us) -> Option<(usize, bool)> {
        let waits = |slot: &Slot<J>, urgency| {
            !slot.retired
                && !slot.in_flight
                && (slot.pending.as_ref()).is_some_and(|pending| pending.urgency == urgency)
        };
        let n = self.slots.len();
        let urgent = (start..n)
            .chain(0..start)
            .find(|&camera| (self.slots.get(camera)).is_some_and(|s| waits(s, Urgency::Urgent)))
            .map(|camera| (camera, false));
        let quiet = (self.slots.iter().enumerate())
            .filter(|(_, slot)| waits(slot, Urgency::Routine))
            .min_by_key(|(_, slot)| slot.served_us);
        // Many quiet cameras together must not take the looks that a few with movement need.
        let its_turn = urgent.is_none() || self.since_promoted >= URGENT_BETWEEN;
        let promoted = quiet
            // One never looked at, as a camera just added, is due: its jobs go stale before they are that old.
            .filter(|(_, slot)| {
                its_turn && (slot.served_us.is_none() || slot.is_promoted(now_us, patience_us))
            })
            .map(|(camera, _)| (camera, true));
        promoted
            .or(urgent)
            .or(quiet.map(|(camera, _)| (camera, false)))
    }

    fn take_next(&mut self, now_us: Us, promote_after_us: Us) -> Option<Taken<J>> {
        let n = self.slots.len();
        if n == 0 {
            return None;
        }
        let start = self.next_start % n;
        let (chosen, promoted) = match self.patience_us {
            Some(patience_us) => self.find_behind(start, now_us, patience_us),
            None => self
                .find_eligible_urgent_or_promoted(start, now_us, promote_after_us)
                .or_else(|| self.find_eligible_routine(start).map(|cam| (cam, false))),
        }?;
        let slot = self.slots.get_mut(chosen)?;
        let pending = slot.pending.take()?;
        slot.in_flight = true;
        slot.served_us = Some(now_us);
        // A quiet camera's look in between leaves the turn with the cameras that share the others.
        if self.patience_us.is_none() || pending.urgency == Urgency::Urgent {
            self.next_start = chosen.checked_add(1).filter(|&next| next < n).unwrap_or(0);
        }
        self.stats.taken = self.stats.taken.saturating_add(1);
        self.since_promoted = if promoted {
            0
        } else {
            self.since_promoted.saturating_add(1)
        };
        if promoted {
            self.stats.promoted = self.stats.promoted.saturating_add(1);
        }
        Some(Taken {
            camera: chosen,
            at_us: pending.at_us,
            urgency: pending.urgency,
            job: pending.job,
        })
    }
}

/// Shared detector job queue across cameras and worker threads.
///
/// Keeps at most one pending job and at most one in-flight job per camera. Newer offers for a
/// camera absorb the pending job for that camera, keeping the higher urgency. Workers receive
/// urgent jobs and promoted routine jobs before other routine jobs, round-robin from the camera
/// after the last one served, while discarding jobs older than `stale_after_us`.
pub struct DetectorQueue<J> {
    state: Mutex<QueueState<J>>,
    ready: Condvar,
    stale_after_us: Us,
    promote_after_us: Us,
}

impl<J> fmt::Debug for DetectorQueue<J> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = match self.state.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(err)) => err.into_inner(),
            Err(TryLockError::WouldBlock) => {
                return f
                    .debug_struct("DetectorQueue")
                    .field("stale_after_us", &self.stale_after_us)
                    .field("state", &format_args!("<locked>"))
                    .finish();
            }
        };
        let pending = state.slots.iter().filter(|s| s.pending.is_some()).count();
        let in_flight = state.slots.iter().filter(|s| s.in_flight).count();
        f.debug_struct("DetectorQueue")
            .field("cameras", &state.slots.len())
            .field("stale_after_us", &self.stale_after_us)
            .field("closed", &state.closed)
            .field("pending", &pending)
            .field("in_flight", &in_flight)
            .field("stats", &state.stats)
            .finish()
    }
}

impl<J: Absorb + Send> DetectorQueue<J> {
    fn lock(&self) -> MutexGuard<'_, QueueState<J>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Creates a queue for `cameras` analysed cameras (indexed `0..cameras`) where pending jobs
    /// older than `stale_after_us` are discarded unrun and routine jobs are promoted after
    /// `stale_after_us / 2`.
    ///
    /// Allocates one slot per camera at once. A negative `stale_after_us` is clamped to `0` so a
    /// job with `at_us >= now_us` is never treated as stale; with `stale_after_us` clamped to `0`,
    /// `promote_after_us` is `0` and routine jobs are promoted at once (except when a never-served
    /// camera has a future `since_us > now_us`, which remains eligible as routine). A `cameras`
    /// count of `0` creates an empty queue that accepts no jobs until [`DetectorQueue::add_camera`]
    /// is called and never panics.
    pub fn new(cameras: usize, stale_after_us: Us) -> DetectorQueue<J> {
        let clamped_stale = stale_after_us.max(0);
        Self::new_with_thresholds(cameras, clamped_stale, clamped_stale / 2)
    }

    fn new_with_thresholds(
        cameras: usize,
        stale_after_us: Us,
        promote_after_us: Us,
    ) -> DetectorQueue<J> {
        let mut slots = Vec::with_capacity(cameras);
        for _ in 0..cameras {
            slots.push(Slot::default());
        }
        Self {
            state: Mutex::new(QueueState {
                slots,
                next_start: 0,
                patience_us: None,
                since_promoted: 0,
                closed: false,
                stats: QueueStats::default(),
            }),
            ready: Condvar::new(),
            stale_after_us,
            promote_after_us,
        }
    }

    /// While the detector can't keep up, urgent jobs go first: a routine job is promoted only once its camera was last
    /// served `patience_us` ago, the longest wait first, and is one job in four at most while urgent ones wait. `None`
    /// goes back to promoting after `stale_after_us / 2`, whichever camera's turn it is.
    pub fn set_patience(&self, patience_us: Option<Us>) {
        self.lock().patience_us = patience_us;
    }

    /// Offers a job for `camera`, replacing any pending job for that camera.
    ///
    /// The new job absorbs the replaced pending job, keeps the older job's initial enqueue
    /// timestamp (`since_us`, used for promotion before the camera's first take), and takes the
    /// higher of the two urgencies whether or not [`Absorb::absorb`] kept anything from the older
    /// job (for example, a ticket from another clock epoch is ignored by `Ticket::absorb`, and the
    /// urgency is still raised; that is accepted and costs at most one early run). If a routine
    /// job is replaced by an urgent offer, its urgency becomes [`Urgency::Urgent`] and it is not
    /// counted in [`QueueStats::promoted`] when taken. Returns `None` when the queue accepted the
    /// job. Returns `Some(job)` unchanged (with nothing absorbed, without changing stats, and
    /// without waking waiters) when the queue is closed, `camera` is out of range, or `camera` was
    /// retired by [`DetectorQueue::remove_camera`].
    #[must_use]
    pub fn offer(&self, camera: usize, at_us: Us, urgency: Urgency, mut job: J) -> Option<J> {
        let mut state = self.lock();
        if state.closed {
            return Some(job);
        }
        let Some(slot) = state.slots.get_mut(camera) else {
            return Some(job);
        };
        if slot.retired {
            return Some(job);
        }
        let replaced = if let Some(older) = slot.pending.take() {
            job.absorb(older.job);
            let combined = older.urgency.higher(urgency);
            slot.pending = Some(Pending {
                at_us,
                since_us: older.since_us,
                urgency: combined,
                job,
            });
            true
        } else {
            slot.pending = Some(Pending {
                at_us,
                since_us: at_us,
                urgency,
                job,
            });
            false
        };
        let should_notify = !slot.in_flight;
        state.stats.offered = state.stats.offered.saturating_add(1);
        if replaced {
            state.stats.replaced = state.stats.replaced.saturating_add(1);
            if should_notify {
                state.stats.crowded_out = state.stats.crowded_out.saturating_add(1);
            }
        }
        drop(state);
        if should_notify {
            self.ready.notify_one();
        }
        None
    }

    /// Non-blocking. Discards pending jobs older than `stale_after_us` at `now_us`, then returns
    /// the next job: urgent and promoted routine jobs before other routine jobs, round-robin from
    /// the camera after the last one served, skipping cameras with a job in flight.
    ///
    /// After [`DetectorQueue::close`], the first call to `next` or [`DetectorQueue::next_wait`]
    /// drains every remaining pending job into `discarded` in camera index order (without checking
    /// age, counted in [`QueueStats::closed`]) and returns `job: None`. Every later call returns
    /// `job: None` and an empty `discarded`.
    pub fn next(&self, now_us: Us) -> Next<J> {
        let mut state = self.lock();
        let mut discarded = Vec::new();
        if state.closed {
            state.drain_closed(&mut discarded);
            return Next {
                job: None,
                discarded,
            };
        }
        state.discard_stale(now_us, self.stale_after_us, &mut discarded);
        let job = state.take_next(now_us, self.promote_after_us);
        Next { job, discarded }
    }

    /// As [`DetectorQueue::next`], waiting up to `timeout` for a job; `now` reads the clock.
    ///
    /// Returns at once when stale jobs are discarded, even if no job is eligible (`job: None`), so
    /// callers whose jobs hold pictures get them back immediately instead of waiting with discarded
    /// jobs. When both stale jobs are discarded and an eligible job is ready on the same poll,
    /// returns both together. The first `next` or `next_wait` to acquire the lock after
    /// [`DetectorQueue::close`] drains every remaining pending job into `discarded` (in camera
    /// index order, without checking age, counted in [`QueueStats::closed`]) and returns
    /// `job: None`. If adding `timeout` to the current instant overflows, waits without a deadline
    /// until a job is available, a stale job is discarded, or the queue is closed.
    pub fn next_wait(&self, now: &dyn Fn() -> Us, timeout: Duration) -> Next<J> {
        let deadline = if timeout.is_zero() {
            None
        } else {
            Some(Instant::now().checked_add(timeout))
        };
        let mut discarded = Vec::new();
        let mut timed_out = false;
        loop {
            let now_us = now();
            let mut state = self.lock();
            if state.closed {
                state.drain_closed(&mut discarded);
                return Next {
                    job: None,
                    discarded,
                };
            }
            state.discard_stale(now_us, self.stale_after_us, &mut discarded);
            if let Some(job) = state.take_next(now_us, self.promote_after_us) {
                return Next {
                    job: Some(job),
                    discarded,
                };
            }
            if !discarded.is_empty() || timed_out {
                return Next {
                    job: None,
                    discarded,
                };
            }
            let Some(maybe_deadline) = deadline else {
                return Next {
                    job: None,
                    discarded,
                };
            };
            match maybe_deadline {
                Some(until) => {
                    let Some(remaining) = until.checked_duration_since(Instant::now()) else {
                        return Next {
                            job: None,
                            discarded,
                        };
                    };
                    if remaining.is_zero() {
                        return Next {
                            job: None,
                            discarded,
                        };
                    }
                    let (mut guard, wait_res) = self
                        .ready
                        .wait_timeout(state, remaining)
                        .unwrap_or_else(PoisonError::into_inner);
                    if guard.closed {
                        guard.drain_closed(&mut discarded);
                        return Next {
                            job: None,
                            discarded,
                        };
                    }
                    timed_out = wait_res.timed_out();
                }
                None => {
                    let mut guard = self
                        .ready
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                    if guard.closed {
                        guard.drain_closed(&mut discarded);
                        return Next {
                            job: None,
                            discarded,
                        };
                    }
                }
            }
        }
    }

    /// Marks `camera`'s in-flight job finished so the camera may be served again.
    ///
    /// Out-of-range camera indices and calls for a camera with no job in flight are ignored. A
    /// retired camera's in-flight job still finishes via `done`, clearing its in-flight flag
    /// without waking waiters.
    pub fn done(&self, camera: usize) {
        let mut state = self.lock();
        let closed = state.closed;
        let should_notify = if let Some(slot) = state.slots.get_mut(camera) {
            let was_in_flight = slot.in_flight;
            slot.in_flight = false;
            was_in_flight && !closed && !slot.retired && slot.pending.is_some()
        } else {
            false
        };
        drop(state);
        if should_notify {
            self.ready.notify_one();
        }
    }

    /// Wakes every waiter; later calls return no job.
    ///
    /// The first [`DetectorQueue::next`] or [`DetectorQueue::next_wait`] to run after `close`
    /// hands back every remaining pending job in `discarded`, in camera index order, without
    /// checking age (counted in [`QueueStats::closed`]); every later call returns `job: None` and
    /// an empty `discarded`. Jobs already in flight are untouched and finish via
    /// [`DetectorQueue::done`] as before.
    pub fn close(&self) {
        let mut state = self.lock();
        state.closed = true;
        drop(state);
        self.ready.notify_all();
    }

    /// Returns a snapshot of the queue's counters.
    pub fn stats(&self) -> QueueStats {
        self.lock().stats
    }

    /// Returns the number of cameras that currently have a pending job.
    pub fn pending(&self) -> usize {
        self.lock()
            .slots
            .iter()
            .filter(|slot| slot.pending.is_some())
            .count()
    }

    /// When the last job was taken, once nothing waits and nothing runs: `None` while something does, and `Some(Us::MIN)`
    /// when no job was ever taken. What can wait goes by it ([`Spare`](crate::Spare)).
    pub fn quiet_since(&self) -> Option<Us> {
        let state = self.lock();
        let busy = state
            .slots
            .iter()
            .any(|slot| slot.in_flight || slot.pending.is_some());
        let taken = state.slots.iter().filter_map(|slot| slot.served_us).max();
        (!busy).then(|| taken.unwrap_or(Us::MIN))
    }

    /// Returns the number of cameras whose pending job a worker could take now. A camera with a job in flight is not
    /// one: its next job waits for that one, not for a worker.
    pub fn waiting(&self) -> usize {
        self.lock()
            .slots
            .iter()
            .filter(|slot| slot.pending.is_some() && !slot.in_flight)
            .count()
    }

    /// Appends a new camera slot and returns its zero-based index.
    ///
    /// Indexes are never reused after [`DetectorQueue::remove_camera`]. A closed queue still
    /// appends a slot and returns its index, while continuing to refuse offers as before.
    pub fn add_camera(&self) -> usize {
        let mut state = self.lock();
        let index = state.slots.len();
        state.slots.push(Slot::default());
        index
    }

    /// Retires `camera`'s slot and returns its pending job, if any, counted in
    /// [`QueueStats::closed`].
    ///
    /// Later [`DetectorQueue::offer`] calls for a retired slot return `Some(job)` unchanged, as
    /// for an out-of-range camera. An in-flight job for the retired slot still finishes via
    /// [`DetectorQueue::done`]. If called after [`DetectorQueue::close`] before the queue has been
    /// drained, it still retires the slot and hands back its pending job once (counted in
    /// [`QueueStats::closed`]), preserving the stats invariant. An out-of-range or already retired
    /// `camera` returns `None` and changes nothing.
    pub fn remove_camera(&self, camera: usize) -> Option<Taken<J>> {
        let mut state = self.lock();
        let slot = state.slots.get_mut(camera)?;
        if slot.retired {
            return None;
        }
        slot.retired = true;
        let pending = slot.pending.take()?;
        state.stats.closed = state.stats.closed.saturating_add(1);
        Some(Taken {
            camera,
            at_us: pending.at_us,
            urgency: pending.urgency,
            job: pending.job,
        })
    }

    #[cfg(test)]
    fn with_promote_after(cameras: usize, stale_after_us: Us, promote_after_us: Us) -> Self {
        Self::new_with_thresholds(cameras, stale_after_us.max(0), promote_after_us.max(0))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::thread;

    use super::*;

    const STALE_US: Us = 1_000_000;

    #[derive(Debug, PartialEq, Eq)]
    struct TestJob {
        id: u64,
        absorbed: Vec<u64>,
    }

    impl TestJob {
        fn new(id: u64) -> Self {
            Self {
                id,
                absorbed: Vec::new(),
            }
        }

        fn all_ids(&self) -> Vec<u64> {
            let mut ids = self.absorbed.clone();
            ids.push(self.id);
            ids
        }
    }

    impl Absorb for TestJob {
        fn absorb(&mut self, mut older: Self) {
            older.absorbed.push(older.id);
            older.absorbed.append(&mut self.absorbed);
            self.absorbed = older.absorbed;
        }
    }

    fn offer_ok<J: Absorb + Send>(
        q: &DetectorQueue<J>,
        camera: usize,
        at_us: Us,
        urgency: Urgency,
        job: J,
    ) {
        assert!(q.offer(camera, at_us, urgency, job).is_none());
    }

    // --- Acceptance ---

    #[test]
    fn replace_absorbs_older() {
        let q = DetectorQueue::new(1, STALE_US);
        offer_ok(&q, 0, 0, Urgency::Routine, TestJob::new(1));
        offer_ok(&q, 0, 50_000, Urgency::Routine, TestJob::new(2));

        let next = q.next(50_000);
        assert!(next.discarded.is_empty());
        let taken = next.job.expect("expected job");
        assert_eq!(taken.camera, 0);
        assert_eq!(taken.at_us, 50_000);
        assert_eq!(taken.job.id, 2);
        assert_eq!(taken.job.absorbed, vec![1]);

        let stats = q.stats();
        assert_eq!(stats.offered, 2);
        assert_eq!(stats.replaced, 1);
        assert_eq!(stats.taken, 1);
        assert_eq!(q.pending(), 0);
    }

    #[test]
    fn urgent_first() {
        let q = DetectorQueue::new(2, STALE_US);
        let t = 100_000;
        offer_ok(&q, 0, t, Urgency::Routine, TestJob::new(1));
        offer_ok(&q, 1, t, Urgency::Urgent, TestJob::new(2));

        let first = q.next(t);
        assert!(first.discarded.is_empty());
        let taken = first.job.expect("expected urgent job first");
        assert_eq!(taken.camera, 1);
        assert_eq!(taken.urgency, Urgency::Urgent);
        assert_eq!(taken.job.id, 2);

        let second = q.next(t);
        let taken = second.job.expect("expected routine job second");
        assert_eq!(taken.camera, 0);
        assert_eq!(taken.urgency, Urgency::Routine);
        assert_eq!(taken.job.id, 1);
    }

    #[test]
    fn round_robin() {
        let q = DetectorQueue::new(3, STALE_US);
        for cam in 0..3 {
            offer_ok(&q, cam, 0, Urgency::Routine, TestJob::new(cam as u64));
        }

        let mut order = Vec::new();
        for (step, next_id) in (0..9_i64).zip(3_u64..) {
            let t = step * 10_000;
            let taken = q.next(t).job.expect("expected a job");
            order.push(taken.camera);
            q.done(taken.camera);
            offer_ok(&q, taken.camera, t, Urgency::Routine, TestJob::new(next_id));
        }
        assert_eq!(order, vec![0, 1, 2, 0, 1, 2, 0, 1, 2]);
    }

    #[test]
    fn one_in_flight_per_camera() {
        let q = DetectorQueue::new(1, STALE_US);
        offer_ok(&q, 0, 0, Urgency::Routine, TestJob::new(1));
        let first = q.next(0).job.expect("expected first job");
        assert_eq!(first.job.id, 1);

        offer_ok(&q, 0, 50_000, Urgency::Urgent, TestJob::new(2));
        assert_eq!(q.pending(), 1);
        let blocked = q.next(50_000);
        assert!(blocked.job.is_none());
        assert!(blocked.discarded.is_empty());

        q.done(0);
        let second = q.next(50_000).job.expect("expected second job after done");
        assert_eq!(second.camera, 0);
        assert_eq!(second.job.id, 2);
        assert_eq!(q.pending(), 0);
    }

    #[test]
    fn stale_jobs_are_discarded() {
        let q = DetectorQueue::new(1, STALE_US);
        offer_ok(&q, 0, 0, Urgency::Routine, TestJob::new(1));

        let next = q.next(1_000_001);
        assert!(next.job.is_none());
        assert_eq!(next.discarded.len(), 1);
        assert_eq!(next.discarded[0].camera, 0);
        assert_eq!(next.discarded[0].at_us, 0);
        assert_eq!(next.discarded[0].urgency, Urgency::Routine);
        assert_eq!(next.discarded[0].job.id, 1);

        let stats = q.stats();
        assert_eq!(stats.stale_routine, 1);
        assert_eq!(stats.stale_urgent, 0);
        assert_eq!(stats.taken, 0);
        assert_eq!(q.pending(), 0);
    }

    #[test]
    fn fresh_at_the_limit() {
        let q = DetectorQueue::new(1, STALE_US);
        offer_ok(&q, 0, 0, Urgency::Urgent, TestJob::new(1));

        let next = q.next(1_000_000);
        assert!(next.discarded.is_empty());
        let taken = next.job.expect("expected job at exact stale limit");
        assert_eq!(taken.camera, 0);
        assert_eq!(taken.job.id, 1);
        assert_eq!(q.stats().taken, 1);
        assert_eq!(q.stats().stale_urgent, 0);
    }

    #[test]
    fn urgency_upgrades_on_replace() {
        let q = DetectorQueue::new(1, STALE_US);
        offer_ok(&q, 0, 0, Urgency::Urgent, TestJob::new(1));
        offer_ok(&q, 0, 50_000, Urgency::Routine, TestJob::new(2));

        let next = q.next(50_000);
        assert!(next.discarded.is_empty());
        let taken = next.job.expect("expected upgraded job");
        assert_eq!(taken.camera, 0);
        assert_eq!(taken.at_us, 50_000);
        assert_eq!(taken.urgency, Urgency::Urgent);
        assert_eq!(taken.job.id, 2);
        assert_eq!(taken.job.absorbed, vec![1]);
    }

    #[test]
    fn close_wakes_waiters() {
        let q = Arc::new(DetectorQueue::<TestJob>::new(2, STALE_US));
        let entered = Arc::new((Mutex::new(false), Condvar::new()));

        let q_worker = Arc::clone(&q);
        let entered_worker = Arc::clone(&entered);
        let handle = thread::spawn(move || {
            let now = || {
                let (lock, cvar) = &*entered_worker;
                let mut started = lock.lock().unwrap();
                if !*started {
                    *started = true;
                    cvar.notify_one();
                }
                0
            };
            q_worker.next_wait(&now, Duration::from_secs(10))
        });

        {
            let (lock, cvar) = &*entered;
            let mut started = lock.lock().unwrap();
            while !*started {
                started = cvar.wait(started).unwrap();
            }
        }
        // Give the waiter a moment after the handshake to enter the condvar wait.
        thread::sleep(Duration::from_millis(10));

        let closed_at = Instant::now();
        q.close();
        let res = handle.join().unwrap();
        let elapsed = closed_at.elapsed();

        assert!(res.job.is_none());
        assert!(res.discarded.is_empty());
        assert!(
            elapsed < Duration::from_millis(100),
            "close took {elapsed:?} to wake waiter"
        );
    }

    #[test]
    fn two_workers_never_share_a_camera() {
        const CAMERAS: usize = 10;
        let q = Arc::new(DetectorQueue::<TestJob>::new(CAMERAS, STALE_US));
        let in_flight: Arc<Vec<AtomicBool>> = Arc::new(
            (0..CAMERAS)
                .map(|_| AtomicBool::new(false))
                .collect::<Vec<_>>(),
        );
        let next_id = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let start = Instant::now();

        let workers: Vec<_> = (0..2)
            .map(|_| {
                let q = Arc::clone(&q);
                let in_flight = Arc::clone(&in_flight);
                let stop = Arc::clone(&stop);
                thread::spawn(move || {
                    let mut seen_ids = Vec::new();
                    let now = || start.elapsed().as_micros() as Us;
                    loop {
                        let next = q.next_wait(&now, Duration::from_millis(20));
                        for dropped in next.discarded {
                            seen_ids.extend(dropped.job.all_ids());
                        }
                        let Some(taken) = next.job else {
                            if stop.load(Ordering::Acquire) {
                                break;
                            }
                            continue;
                        };
                        let already_held = in_flight[taken.camera].swap(true, Ordering::AcqRel);
                        assert!(
                            !already_held,
                            "camera {} held by both workers concurrently",
                            taken.camera
                        );
                        thread::yield_now();
                        seen_ids.extend(taken.job.all_ids());
                        let was_held = in_flight[taken.camera].swap(false, Ordering::AcqRel);
                        assert!(was_held);
                        q.done(taken.camera);
                    }
                    seen_ids
                })
            })
            .collect();

        let producers: Vec<_> = (0..CAMERAS)
            .map(|camera| {
                let q = Arc::clone(&q);
                let next_id = Arc::clone(&next_id);
                thread::spawn(move || {
                    let deadline = start + Duration::from_secs(1);
                    while Instant::now() < deadline {
                        let id = next_id.fetch_add(1, Ordering::Relaxed);
                        let at_us = start.elapsed().as_micros() as Us;
                        let urgency = if id.is_multiple_of(3) {
                            Urgency::Urgent
                        } else {
                            Urgency::Routine
                        };
                        offer_ok(&q, camera, at_us, urgency, TestJob::new(id));
                        thread::sleep(Duration::from_millis(1));
                    }
                })
            })
            .collect();

        for producer in producers {
            producer.join().unwrap();
        }

        // Let the workers finish taking or discarding every pending job before closing.
        let drain_deadline = Instant::now() + Duration::from_secs(30);
        while q.pending() > 0 {
            if workers.iter().any(thread::JoinHandle::is_finished)
                || Instant::now() >= drain_deadline
            {
                let pending = q.pending();
                let stats = q.stats();
                stop.store(true, Ordering::Release);
                q.close();
                panic!(
                    "pending jobs did not drain within 30 s: pending={pending}, stats={stats:?}"
                );
            }
            thread::sleep(Duration::from_millis(1));
        }
        stop.store(true, Ordering::Release);
        q.close();

        let mut all_ids = Vec::new();
        for worker in workers {
            all_ids.extend(worker.join().unwrap());
        }

        let total_offered = next_id.load(Ordering::Acquire);
        assert!(total_offered > 0);
        let stats = q.stats();
        assert_eq!(stats.offered, total_offered);
        assert_eq!(q.pending(), 0);
        assert_eq!(
            stats.offered,
            stats.replaced
                + stats.taken
                + stats.stale_urgent
                + stats.stale_routine
                + stats.closed
                + q.pending() as u64
        );

        all_ids.sort_unstable();
        let expected: Vec<u64> = (0..total_offered).collect();
        assert_eq!(all_ids, expected);
    }

    // --- Additional edge-case and invariant tests ---

    #[test]
    fn crate_root_reexports_match_module_paths() {
        use std::any::TypeId;

        assert_eq!(
            TypeId::of::<crate::Urgency>(),
            TypeId::of::<crate::queue::Urgency>()
        );
        assert_eq!(
            TypeId::of::<crate::QueueStats>(),
            TypeId::of::<crate::queue::QueueStats>()
        );
        assert_eq!(
            TypeId::of::<crate::Taken<TestJob>>(),
            TypeId::of::<crate::queue::Taken<TestJob>>()
        );
        assert_eq!(
            TypeId::of::<crate::Next<TestJob>>(),
            TypeId::of::<crate::queue::Next<TestJob>>()
        );
        assert_eq!(
            TypeId::of::<crate::DetectorQueue<TestJob>>(),
            TypeId::of::<crate::queue::DetectorQueue<TestJob>>()
        );
        fn assert_absorb<T: crate::Absorb + crate::queue::Absorb>() {}
        assert_absorb::<TestJob>();
    }

    #[test]
    fn future_timestamp_and_backwards_clock_are_not_stale() {
        let q = DetectorQueue::new(1, STALE_US);
        offer_ok(&q, 0, 2_000_000, Urgency::Routine, TestJob::new(1));

        let next = q.next(1_000_000);
        assert!(next.discarded.is_empty());
        let taken = next.job.expect("future job must not be stale");
        assert_eq!(taken.at_us, 2_000_000);
        assert_eq!(taken.job.id, 1);
        q.done(0);

        // Clock steps backwards between two offers for the same camera.
        offer_ok(&q, 0, 500_000, Urgency::Routine, TestJob::new(2));
        offer_ok(&q, 0, 100_000, Urgency::Routine, TestJob::new(3));
        let next = q.next(200_000);
        assert!(next.discarded.is_empty());
        let taken = next.job.expect("backwards-clock offer must be accepted");
        assert_eq!(taken.at_us, 100_000);
        assert_eq!(taken.job.id, 3);
        assert_eq!(taken.job.absorbed, vec![2]);
    }

    #[test]
    fn extreme_timestamps_and_negative_stale_limit_do_not_overflow() {
        let q = DetectorQueue::new(1, -500);
        offer_ok(&q, 0, 100, Urgency::Routine, TestJob::new(1));
        let taken = q
            .next(100)
            .job
            .expect("exact timestamp is fresh at 0 limit");
        assert_eq!(taken.job.id, 1);
        q.done(0);

        offer_ok(&q, 0, 100, Urgency::Routine, TestJob::new(2));
        let taken = q
            .next(50)
            .job
            .expect("future timestamp is fresh at 0 limit");
        assert_eq!(taken.job.id, 2);
        q.done(0);

        offer_ok(&q, 0, 100, Urgency::Routine, TestJob::new(3));
        let stale = q.next(101);
        assert!(stale.job.is_none());
        assert_eq!(stale.discarded.len(), 1);
        assert_eq!(stale.discarded[0].job.id, 3);

        let wide = DetectorQueue::new(1, Us::MAX);
        offer_ok(&wide, 0, Us::MIN, Urgency::Urgent, TestJob::new(10));
        let stale = wide.next(Us::MAX);
        assert!(stale.job.is_none());
        assert_eq!(stale.discarded.len(), 1);
        assert_eq!(wide.stats().stale_urgent, 1);

        offer_ok(&wide, 0, Us::MAX, Urgency::Routine, TestJob::new(11));
        let taken = wide.next(Us::MIN).job.expect("future extreme job is fresh");
        assert_eq!(taken.job.id, 11);
    }

    #[test]
    fn stale_urgent_is_discarded_even_while_in_flight_and_fresh_camera_still_served() {
        let q = DetectorQueue::new(2, STALE_US);
        offer_ok(&q, 0, 0, Urgency::Routine, TestJob::new(1));
        let first = q.next(0).job.expect("expected cam 0 job 1");
        assert_eq!(first.job.id, 1);

        // Cam 0 is still in flight; its pending job gets upgraded to Urgent and then goes stale.
        offer_ok(&q, 0, 0, Urgency::Urgent, TestJob::new(2));
        offer_ok(&q, 0, 10_000, Urgency::Routine, TestJob::new(3));
        offer_ok(&q, 1, 1_000_000, Urgency::Routine, TestJob::new(4));

        let next = q.next(1_010_001);
        assert_eq!(next.discarded.len(), 1);
        assert_eq!(next.discarded[0].camera, 0);
        assert_eq!(next.discarded[0].urgency, Urgency::Urgent);
        assert_eq!(next.discarded[0].at_us, 10_000);
        assert_eq!(next.discarded[0].job.id, 3);
        assert_eq!(next.discarded[0].job.absorbed, vec![2]);

        let taken = next.job.expect("fresh cam 1 job should still be taken");
        assert_eq!(taken.camera, 1);
        assert_eq!(taken.job.id, 4);

        let stats = q.stats();
        assert_eq!(stats.stale_urgent, 1);
        assert_eq!(stats.stale_routine, 0);
        assert_eq!(stats.replaced, 1);
        assert_eq!(stats.taken, 2);
        assert_eq!(q.pending(), 0);
    }

    #[test]
    fn round_robin_advances_past_urgent_and_skips_in_flight() {
        let q = DetectorQueue::new(3, STALE_US);
        offer_ok(&q, 0, 0, Urgency::Routine, TestJob::new(0));
        offer_ok(&q, 1, 0, Urgency::Urgent, TestJob::new(1));
        offer_ok(&q, 2, 0, Urgency::Urgent, TestJob::new(2));

        assert_eq!(q.next(0).job.unwrap().camera, 1);
        assert_eq!(q.next(0).job.unwrap().camera, 2);

        // Re-offer urgent on both in-flight cameras; routine cam 0 should still run.
        offer_ok(&q, 1, 10, Urgency::Urgent, TestJob::new(11));
        offer_ok(&q, 2, 10, Urgency::Urgent, TestJob::new(12));
        assert_eq!(q.next(10).job.unwrap().camera, 0);

        q.done(2);
        assert_eq!(q.next(10).job.unwrap().camera, 2);
        q.done(1);
        assert_eq!(q.next(10).job.unwrap().camera, 1);
    }

    #[test]
    fn next_wait_wakes_on_offer_on_done_and_times_out() {
        let q = Arc::new(DetectorQueue::<TestJob>::new(2, STALE_US));

        // Zero timeout returns immediately.
        let zero = q.next_wait(&|| 0, Duration::ZERO);
        assert!(zero.job.is_none());
        assert!(zero.discarded.is_empty());

        // Short timeout expires with no job.
        let timed = q.next_wait(&|| 0, Duration::from_millis(10));
        assert!(timed.job.is_none());

        // Wakes when an offer arrives.
        let entered = Arc::new((Mutex::new(false), Condvar::new()));
        let q_w = Arc::clone(&q);
        let e_w = Arc::clone(&entered);
        let handle = thread::spawn(move || {
            let now = || {
                let (lock, cvar) = &*e_w;
                let mut started = lock.lock().unwrap();
                if !*started {
                    *started = true;
                    cvar.notify_one();
                }
                50_000
            };
            q_w.next_wait(&now, Duration::from_secs(5))
        });
        {
            let (lock, cvar) = &*entered;
            let mut started = lock.lock().unwrap();
            while !*started {
                started = cvar.wait(started).unwrap();
            }
        }
        thread::sleep(Duration::from_millis(10));
        offer_ok(&q, 0, 50_000, Urgency::Routine, TestJob::new(1));
        let taken = handle.join().unwrap().job.expect("expected job on offer");
        assert_eq!(taken.camera, 0);
        assert_eq!(taken.job.id, 1);

        // Cam 0 is in flight; offer a pending job on cam 0 and verify `done(0)` wakes the waiter.
        offer_ok(&q, 0, 60_000, Urgency::Urgent, TestJob::new(2));
        let entered_done = Arc::new((Mutex::new(false), Condvar::new()));
        let q_w2 = Arc::clone(&q);
        let e_w2 = Arc::clone(&entered_done);
        let handle2 = thread::spawn(move || {
            let now = || {
                let (lock, cvar) = &*e_w2;
                let mut started = lock.lock().unwrap();
                if !*started {
                    *started = true;
                    cvar.notify_one();
                }
                60_000
            };
            q_w2.next_wait(&now, Duration::from_secs(5))
        });
        {
            let (lock, cvar) = &*entered_done;
            let mut started = lock.lock().unwrap();
            while !*started {
                started = cvar.wait(started).unwrap();
            }
        }
        thread::sleep(Duration::from_millis(10));
        q.done(0);
        let taken2 = handle2.join().unwrap().job.expect("expected job on done");
        assert_eq!(taken2.camera, 0);
        assert_eq!(taken2.job.id, 2);
        q.done(0);

        // Stale jobs discarded when nothing is eligible are returned at once instead of waiting.
        offer_ok(&q, 1, 0, Urgency::Routine, TestJob::new(3));
        let start = Instant::now();
        let res3 = q.next_wait(&|| 2_000_000, Duration::from_secs(5));
        assert!(start.elapsed() < Duration::from_millis(100));
        assert!(res3.job.is_none());
        assert_eq!(res3.discarded.len(), 1);
        assert_eq!(res3.discarded[0].job.id, 3);
    }

    #[test]
    fn close_hands_back_pending_jobs() {
        let q = DetectorQueue::new(2, STALE_US);
        offer_ok(&q, 0, 0, Urgency::Urgent, TestJob::new(1));
        offer_ok(&q, 1, 0, Urgency::Routine, TestJob::new(2));
        offer_ok(&q, 1, 0, Urgency::Routine, TestJob::new(3));

        q.close();
        q.close();

        let first = q.next(0);
        assert!(first.job.is_none());
        assert_eq!(first.discarded.len(), 2);

        assert_eq!(first.discarded[0].camera, 0);
        assert_eq!(first.discarded[0].urgency, Urgency::Urgent);
        assert_eq!(first.discarded[0].job.id, 1);
        assert!(first.discarded[0].job.absorbed.is_empty());

        assert_eq!(first.discarded[1].camera, 1);
        assert_eq!(first.discarded[1].urgency, Urgency::Routine);
        assert_eq!(first.discarded[1].job.id, 3);
        assert_eq!(first.discarded[1].job.absorbed, vec![2]);

        assert_eq!(q.pending(), 0);

        let second = q.next(0);
        assert!(second.job.is_none());
        assert!(second.discarded.is_empty());

        let start = Instant::now();
        let waited = q.next_wait(&|| 0, Duration::from_secs(10));
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(waited.job.is_none());
        assert!(waited.discarded.is_empty());

        assert_eq!(
            q.stats(),
            QueueStats {
                offered: 3,
                replaced: 1,
                crowded_out: 1,
                taken: 0,
                stale_urgent: 0,
                stale_routine: 0,
                closed: 2,
                promoted: 0,
            }
        );
    }

    #[test]
    fn close_hands_back_old_jobs_as_closed_not_stale() {
        let q = DetectorQueue::new(1, STALE_US);
        offer_ok(&q, 0, 0, Urgency::Routine, TestJob::new(1));

        q.close();

        let next = q.next(5_000_000);
        assert!(next.job.is_none());
        assert_eq!(next.discarded.len(), 1);
        assert_eq!(next.discarded[0].camera, 0);
        assert_eq!(next.discarded[0].job.id, 1);

        let stats = q.stats();
        assert_eq!(stats.closed, 1);
        assert_eq!(stats.stale_urgent, 0);
        assert_eq!(stats.stale_routine, 0);
    }

    #[test]
    fn close_wakes_a_waiter_with_the_pending_jobs() {
        let q = Arc::new(DetectorQueue::<TestJob>::new(1, STALE_US));
        offer_ok(&q, 0, 0, Urgency::Routine, TestJob::new(1));
        let taken = q.next(0).job.expect("expected job 1");
        assert_eq!(taken.job.id, 1);

        // Camera 0 is in flight so job 2 cannot be taken until done(0).
        offer_ok(&q, 0, 50_000, Urgency::Urgent, TestJob::new(2));

        let entered = Arc::new((Mutex::new(false), Condvar::new()));
        let q_worker = Arc::clone(&q);
        let entered_worker = Arc::clone(&entered);
        let handle = thread::spawn(move || {
            let now = || {
                let (lock, cvar) = &*entered_worker;
                let mut started = lock.lock().unwrap();
                if !*started {
                    *started = true;
                    cvar.notify_one();
                }
                50_000
            };
            q_worker.next_wait(&now, Duration::from_secs(10))
        });

        {
            let (lock, cvar) = &*entered;
            let mut started = lock.lock().unwrap();
            while !*started {
                started = cvar.wait(started).unwrap();
            }
        }
        thread::sleep(Duration::from_millis(10));

        let closed_at = Instant::now();
        q.close();
        let res = handle.join().unwrap();
        assert!(closed_at.elapsed() < Duration::from_secs(1));

        assert!(res.job.is_none());
        assert_eq!(res.discarded.len(), 1);
        assert_eq!(res.discarded[0].camera, 0);
        assert_eq!(res.discarded[0].job.id, 2);

        q.done(0);
        let after = q.next(50_000);
        assert!(after.job.is_none());
        assert!(after.discarded.is_empty());

        assert_eq!(
            q.stats(),
            QueueStats {
                offered: 2,
                replaced: 0,
                crowded_out: 0,
                taken: 1,
                stale_urgent: 0,
                stale_routine: 0,
                closed: 1,
                promoted: 0,
            }
        );
    }

    #[test]
    fn close_returns_stale_discards_before_closed_jobs() {
        let q = DetectorQueue::<TestJob>::new(2, STALE_US);
        // Camera 0 is in flight with a fresh pending job; camera 1 has a stale pending job.
        offer_ok(&q, 0, 0, Urgency::Routine, TestJob::new(1));
        assert_eq!(q.next(0).job.expect("expected job 1").job.id, 1);
        offer_ok(&q, 0, 2_000_000, Urgency::Routine, TestJob::new(2));
        offer_ok(&q, 1, 0, Urgency::Urgent, TestJob::new(3));

        // Stale cam 1 job comes back at once without waiting for close.
        let start = Instant::now();
        let stale = q.next_wait(&|| 2_000_000, Duration::from_secs(10));
        assert!(start.elapsed() < Duration::from_millis(100));
        assert!(stale.job.is_none());
        assert_eq!(stale.discarded.len(), 1);
        assert_eq!(stale.discarded[0].camera, 1);
        assert_eq!(stale.discarded[0].job.id, 3);
        assert_eq!(q.stats().stale_urgent, 1);

        // Close then hands back cam 0's pending job on the next poll.
        q.close();
        let closed = q.next_wait(&|| 2_000_000, Duration::from_secs(10));
        assert!(closed.job.is_none());
        assert_eq!(closed.discarded.len(), 1);
        assert_eq!(closed.discarded[0].camera, 0);
        assert_eq!(closed.discarded[0].job.id, 2);
        assert_eq!(
            q.stats(),
            QueueStats {
                offered: 3,
                replaced: 0,
                crowded_out: 0,
                taken: 1,
                stale_urgent: 1,
                stale_routine: 0,
                closed: 1,
                promoted: 0,
            }
        );
    }

    #[test]
    fn offer_after_close_returns_the_job() {
        let q = DetectorQueue::new(2, STALE_US);
        offer_ok(&q, 0, 0, Urgency::Urgent, TestJob::new(1));

        q.close();

        let returned = q
            .offer(0, 10_000, Urgency::Routine, TestJob::new(4))
            .expect("offer after close must return the job");
        assert_eq!(returned.id, 4);
        assert!(returned.absorbed.is_empty());
        assert_eq!(q.stats().offered, 1);
        assert_eq!(q.pending(), 1);

        let next = q.next(10_000);
        assert!(next.job.is_none());
        assert_eq!(next.discarded.len(), 1);
        assert_eq!(next.discarded[0].camera, 0);
        assert_eq!(next.discarded[0].job.id, 1);
        assert!(next.discarded[0].job.absorbed.is_empty());
        assert_eq!(q.stats().offered, 1);
        assert_eq!(q.stats().closed, 1);
        assert_eq!(q.pending(), 0);
    }

    #[test]
    fn offer_out_of_range_returns_the_job() {
        let empty = DetectorQueue::<TestJob>::new(0, STALE_US);
        assert_eq!(
            empty.offer(0, 0, Urgency::Urgent, TestJob::new(1)),
            Some(TestJob::new(1))
        );
        assert!(empty.next(0).job.is_none());
        assert!(empty.next_wait(&|| 0, Duration::ZERO).job.is_none());
        empty.done(0);
        assert_eq!(empty.pending(), 0);
        assert_eq!(empty.stats(), QueueStats::default());
        empty.close();

        let q = DetectorQueue::new(2, STALE_US);
        assert_eq!(
            q.offer(2, 0, Urgency::Urgent, TestJob::new(2)),
            Some(TestJob::new(2))
        );
        assert_eq!(
            q.offer(usize::MAX, 0, Urgency::Routine, TestJob::new(3)),
            Some(TestJob::new(3))
        );
        q.done(2);
        q.done(usize::MAX);
        q.done(0);
        assert_eq!(q.pending(), 0);
        assert_eq!(q.stats(), QueueStats::default());
    }

    #[test]
    fn multiple_replacements_absorb_in_offer_order() {
        let q = DetectorQueue::new(1, STALE_US);
        offer_ok(&q, 0, 0, Urgency::Routine, TestJob::new(1));
        offer_ok(&q, 0, 10_000, Urgency::Urgent, TestJob::new(2));
        offer_ok(&q, 0, 20_000, Urgency::Routine, TestJob::new(3));
        offer_ok(&q, 0, 30_000, Urgency::Routine, TestJob::new(4));

        let taken = q.next(30_000).job.expect("expected merged job");
        assert_eq!(taken.at_us, 30_000);
        assert_eq!(taken.urgency, Urgency::Urgent);
        assert_eq!(taken.job.id, 4);
        assert_eq!(taken.job.absorbed, vec![1, 2, 3]);
        assert_eq!(q.stats().offered, 4);
        assert_eq!(q.stats().replaced, 3);
        assert_eq!(q.stats().taken, 1);
    }

    #[test]
    fn debug_format_reports_summary_without_requiring_job_debug() {
        struct OpaqueJob;
        impl Absorb for OpaqueJob {
            fn absorb(&mut self, _older: Self) {}
        }

        let q = DetectorQueue::new(2, STALE_US);
        offer_ok(&q, 0, 0, Urgency::Routine, OpaqueJob);
        let text = format!("{q:?}");
        assert!(text.contains("DetectorQueue"));
        assert!(text.contains("cameras: 2"));
        assert!(text.contains("pending: 1"));
    }

    #[test]
    fn debug_does_not_wait_for_the_lock() {
        let q = DetectorQueue::<TestJob>::new(2, STALE_US);
        let _guard = q.state.lock().unwrap();
        let text = format!("{q:?}");
        assert!(text.contains("DetectorQueue"));
        assert!(text.contains("stale_after_us: 1000000"));
        assert!(text.contains("<locked>"));
    }

    // --- Acceptance: promotion ---

    struct OverloadOutcome {
        cam0_take_times: Vec<Us>,
        takes_per_cam: [u64; 10],
    }

    fn run_overload_scenario(q: &DetectorQueue<TestJob>) -> OverloadOutcome {
        const CAMERAS: usize = 10;
        const STEP_US: Us = 20_000;
        const BASE_PERIOD_US: Us = 500_000;
        const DURATION_US: Us = 12_000_000;

        let mut next_id = 1_u64;
        for cam in 1..CAMERAS {
            offer_ok(q, cam, 0, Urgency::Urgent, TestJob::new(next_id));
            next_id += 1;
        }

        let mut cam0_take_times = Vec::new();
        let mut takes_per_cam = [0_u64; CAMERAS];

        let mut t = 0_i64;
        while t < DURATION_US {
            if t % BASE_PERIOD_US == 0 {
                offer_ok(q, 0, t, Urgency::Routine, TestJob::new(next_id));
                next_id += 1;
            }
            let next = q.next(t);
            let taken = next.job.expect("expected an eligible job at every tick");
            takes_per_cam[taken.camera] += 1;
            if taken.camera == 0 {
                assert_eq!(taken.urgency, Urgency::Routine);
                cam0_take_times.push(t);
            }
            q.done(taken.camera);
            if taken.camera != 0 {
                offer_ok(q, taken.camera, t, Urgency::Urgent, TestJob::new(next_id));
                next_id += 1;
            }
            t += STEP_US;
        }

        OverloadOutcome {
            cam0_take_times,
            takes_per_cam,
        }
    }

    fn assert_stats_invariant<J: Absorb + Send>(q: &DetectorQueue<J>) {
        let stats = q.stats();
        assert_eq!(
            stats.offered,
            stats.taken
                + stats.replaced
                + stats.stale_urgent
                + stats.stale_routine
                + stats.closed
                + q.pending() as u64
        );
        assert!(stats.promoted <= stats.taken);
    }

    #[test]
    fn quiet_camera_is_served_under_overload() {
        let q = DetectorQueue::new(10, STALE_US);
        let outcome = run_overload_scenario(&q);

        assert!(
            outcome.cam0_take_times.len() >= 17,
            "expected camera 0 to be taken at least 17 times, got {}",
            outcome.cam0_take_times.len()
        );
        assert!(
            outcome.cam0_take_times[0] <= 700_000,
            "expected camera 0 first take by 700 ms, got {} us",
            outcome.cam0_take_times[0]
        );
        for pair in outcome.cam0_take_times.windows(2) {
            let gap = pair[1] - pair[0];
            assert!(
                gap <= 700_000,
                "expected camera 0 takes at most 700 ms apart, got {gap} us between {} and {}",
                pair[0],
                pair[1]
            );
        }

        let stats = q.stats();
        assert_eq!(stats.stale_routine, 0);
        assert_eq!(stats.promoted, outcome.cam0_take_times.len() as u64);
        for (cam, &takes) in outcome.takes_per_cam.iter().enumerate().skip(1) {
            assert!(
                takes >= 60,
                "expected camera {cam} to be taken at least 60 times, got {takes}"
            );
        }
        assert_stats_invariant(&q);
    }

    #[test]
    fn quiet_camera_is_starved_without_promotion() {
        let q = DetectorQueue::with_promote_after(10, STALE_US, Us::MAX);
        let outcome = run_overload_scenario(&q);

        assert!(
            outcome.cam0_take_times.is_empty(),
            "expected camera 0 to be starved without promotion, got {} takes",
            outcome.cam0_take_times.len()
        );
        assert_eq!(q.stats().promoted, 0);
        assert_stats_invariant(&q);
    }

    #[test]
    fn urgent_first_before_the_promotion_time() {
        let q = DetectorQueue::new(2, STALE_US);
        offer_ok(&q, 0, 0, Urgency::Routine, TestJob::new(1));
        offer_ok(&q, 1, 0, Urgency::Urgent, TestJob::new(2));

        let first = q.next(499_999).job.expect("expected cam 1 urgent first");
        assert_eq!(first.camera, 1);
        assert_eq!(first.urgency, Urgency::Urgent);

        let second = q.next(499_999).job.expect("expected cam 0 routine second");
        assert_eq!(second.camera, 0);
        assert_eq!(second.urgency, Urgency::Routine);
        assert_eq!(q.stats().promoted, 0);
        assert_stats_invariant(&q);
    }

    #[test]
    fn a_promoted_job_takes_its_round_robin_turn() {
        let q = DetectorQueue::new(3, STALE_US);
        offer_ok(&q, 0, 0, Urgency::Routine, TestJob::new(1));
        offer_ok(&q, 1, 0, Urgency::Urgent, TestJob::new(2));
        offer_ok(&q, 2, 0, Urgency::Urgent, TestJob::new(3));

        let first = q.next(500_000).job.expect("expected promoted cam 0 first");
        assert_eq!(first.camera, 0);
        assert_eq!(first.urgency, Urgency::Routine);
        assert_eq!(q.stats().promoted, 1);

        let second = q.next(500_000).job.expect("expected cam 1 second");
        assert_eq!(second.camera, 1);
        assert_eq!(second.urgency, Urgency::Urgent);

        let third = q.next(500_000).job.expect("expected cam 2 third");
        assert_eq!(third.camera, 2);
        assert_eq!(third.urgency, Urgency::Urgent);
        assert_eq!(q.stats().promoted, 1);
        assert_stats_invariant(&q);
    }

    #[test]
    fn promotion_counts_from_the_last_take() {
        let q = DetectorQueue::new(2, STALE_US);
        offer_ok(&q, 0, 0, Urgency::Routine, TestJob::new(1));
        let first = q.next(0).job.expect("expected cam 0 initial take");
        assert_eq!(first.camera, 0);
        q.done(0);
        assert_eq!(q.stats().promoted, 0);

        offer_ok(&q, 1, 400_000, Urgency::Urgent, TestJob::new(2));
        offer_ok(&q, 0, 400_000, Urgency::Routine, TestJob::new(3));

        let second = q
            .next(400_000)
            .job
            .expect("expected cam 1 urgent at 400 ms");
        assert_eq!(second.camera, 1);
        q.done(1);

        offer_ok(&q, 1, 500_000, Urgency::Urgent, TestJob::new(4));
        let third = q
            .next(500_000)
            .job
            .expect("expected promoted cam 0 at 500 ms");
        assert_eq!(third.camera, 0);
        assert_eq!(third.urgency, Urgency::Routine);
        assert_eq!(third.job.id, 3);
        assert_eq!(q.stats().promoted, 1);
        assert_stats_invariant(&q);
    }

    /// The detector is behind: whoever moves goes first, a quiet camera is looked at once it has waited long enough, and
    /// however many of them have, they take one look in four, the longest wait first.
    #[test]
    fn behind_movement_goes_first_and_no_quiet_camera_is_forgotten() {
        let looks = |patience_us: Option<Us>, cameras: usize| {
            let q = DetectorQueue::new(cameras, STALE_US);
            q.set_patience(patience_us);
            let mut looks = Vec::new();
            // A look takes half a second. Something moves at camera 1, and at camera 2 too after a minute.
            for n in 0..240 {
                let t = n * 500_000;
                for camera in 0..cameras {
                    let moves = camera == 1 || (camera == 2 && n >= 120);
                    let urgency = if moves {
                        Urgency::Urgent
                    } else {
                        Urgency::Routine
                    };
                    offer_ok(&q, camera, t, urgency, TestJob::new(0));
                }
                let taken = q.next(t).job.expect("somebody always waits");
                q.done(taken.camera);
                looks.push(taken.camera);
            }
            assert_stats_invariant(&q);
            looks
        };
        let of = |looks: &[usize], camera| looks.iter().filter(|&&c| c == camera).count();
        let longest_wait = |looks: &[usize], camera| {
            let at: Vec<_> = (0..looks.len()).filter(|&n| looks[n] == camera).collect();
            at.windows(2).map(|w| w[1] - w[0]).max().unwrap()
        };

        // Each look by turns, as long as nobody says it is behind.
        let usual = looks(None, 5);
        assert_eq!(of(&usual[..120], 1), 24);

        // Four quiet cameras: 5 s are up for one of them every fourth look, or a little later.
        let few = looks(Some(5_000_000), 5);
        assert!((90..=93).contains(&of(&few[..120], 1)), "one moves");
        assert!(longest_wait(&few, 0) <= 16);
        let (one, other) = (of(&few[120..], 1), of(&few[120..], 2));
        assert_eq!(one + other, 90, "two move");
        assert!(one.abs_diff(other) <= 2, "{one} and {other}");

        // Eleven: still one look in four, which is 22 s for all of them to have theirs.
        let many = looks(Some(5_000_000), 12);
        assert!((90..=93).contains(&of(&many[..120], 1)));
        for camera in [0, 3, 7, 11] {
            assert!(longest_wait(&many, camera) <= 44, "camera {camera}");
        }
    }

    /// Behind, with movement that never ends: a camera just added has its first look at once and keeps no other quiet camera
    /// from its own, and after the clock steps back the quiet ones still take one look in four.
    #[test]
    fn behind_a_new_camera_and_a_clock_step_back_hold_nobody_up() {
        let q = DetectorQueue::new(6, STALE_US);
        q.set_patience(Some(5_000_000));
        let look = |t: Us, cameras: usize| {
            for camera in 0..cameras {
                let urgency = if camera == 1 {
                    Urgency::Urgent
                } else {
                    Urgency::Routine
                };
                offer_ok(&q, camera, t, urgency, TestJob::new(0));
            }
            let taken = q.next(t).job.expect("somebody always waits");
            q.done(taken.camera);
            taken.camera
        };
        let start = 100_000_000;
        for n in 0..40 {
            look(start + n * 500_000, 5);
        }
        let with_new: Vec<_> = (40..80).map(|n| look(start + n * 500_000, 6)).collect();
        assert!(with_new[..4].contains(&5), "{with_new:?}");
        for camera in [0, 2, 3, 4, 5] {
            assert!(with_new.contains(&camera), "{camera} in {with_new:?}");
        }
        let back: Vec<_> = (0..12).map(|n| look(n * 500_000, 6)).collect();
        assert!(back.iter().filter(|&&c| c == 1).count() >= 8, "{back:?}");
        assert_stats_invariant(&q);
    }

    #[test]
    fn a_clock_step_back_promotes() {
        let q = DetectorQueue::new(2, STALE_US);
        offer_ok(&q, 0, 5_000_000, Urgency::Routine, TestJob::new(1));
        assert_eq!(q.next(5_000_000).job.expect("expected cam 0").camera, 0);
        q.done(0);

        // Round-robin is now at camera 1; clock steps back to 0.
        offer_ok(&q, 0, 0, Urgency::Routine, TestJob::new(2));
        offer_ok(&q, 1, 0, Urgency::Urgent, TestJob::new(3));

        let first = q.next(0).job.expect("expected cam 1 first");
        assert_eq!(first.camera, 1);
        assert_eq!(q.stats().promoted, 0);

        let second = q.next(0).job.expect("expected promoted cam 0 second");
        assert_eq!(second.camera, 0);
        assert_eq!(second.urgency, Urgency::Routine);
        assert_eq!(q.stats().promoted, 1);
        assert_stats_invariant(&q);
    }

    #[test]
    fn add_and_remove_camera_slots() {
        let q = DetectorQueue::new(2, STALE_US);
        assert_eq!(q.add_camera(), 2);

        offer_ok(&q, 2, 0, Urgency::Routine, TestJob::new(1));
        let taken = q.next(0).job.expect("expected cam 2 job");
        assert_eq!(taken.camera, 2);
        assert_eq!(taken.job.id, 1);

        offer_ok(&q, 1, 0, Urgency::Urgent, TestJob::new(2));
        let removed = q.remove_camera(1).expect("expected cam 1 pending job");
        assert_eq!(removed.camera, 1);
        assert_eq!(removed.urgency, Urgency::Urgent);
        assert_eq!(removed.job.id, 2);
        assert_eq!(q.stats().closed, 1);

        assert_eq!(
            q.offer(1, 10_000, Urgency::Routine, TestJob::new(3)),
            Some(TestJob::new(3))
        );
        assert!(q.remove_camera(1).is_none());
        assert!(q.remove_camera(99).is_none());
        assert_eq!(q.stats().closed, 1);

        offer_ok(&q, 2, 10_000, Urgency::Routine, TestJob::new(4));
        assert!(q.next(10_000).job.is_none());
        q.done(2);
        let freed = q.next(10_000).job.expect("expected cam 2 freed by done");
        assert_eq!(freed.camera, 2);
        assert_eq!(freed.job.id, 4);
        assert_stats_invariant(&q);
    }

    #[test]
    fn next_wait_hands_back_stale_jobs_at_once() {
        let q = DetectorQueue::new(2, STALE_US);
        offer_ok(&q, 1, 0, Urgency::Routine, TestJob::new(1));
        assert_eq!(q.next(0).job.expect("expected cam 1 in flight").camera, 1);
        offer_ok(&q, 1, 2_000_000, Urgency::Routine, TestJob::new(2));
        offer_ok(&q, 0, 0, Urgency::Routine, TestJob::new(3));

        let start = Instant::now();
        let res = q.next_wait(&|| 2_000_000, Duration::from_secs(10));
        let elapsed = start.elapsed();

        assert!(
            elapsed < Duration::from_millis(100),
            "next_wait took {elapsed:?} to return stale job"
        );
        assert!(res.job.is_none());
        assert_eq!(res.discarded.len(), 1);
        assert_eq!(res.discarded[0].camera, 0);
        assert_eq!(res.discarded[0].job.id, 3);
        assert_eq!(q.stats().stale_routine, 1);
        assert_eq!(q.pending(), 1);
        assert_stats_invariant(&q);
    }

    // --- Additional edge-case tests ---

    #[test]
    fn replacement_keeps_since_us_for_first_promotion() {
        let q = DetectorQueue::new(2, STALE_US);
        offer_ok(&q, 0, 0, Urgency::Routine, TestJob::new(1));
        // Replace cam 0's routine job at 400 ms; since_us stays 0.
        offer_ok(&q, 0, 400_000, Urgency::Routine, TestJob::new(2));
        offer_ok(&q, 1, 400_000, Urgency::Urgent, TestJob::new(3));

        // At 500 ms, cam 0 is promoted based on since_us = 0 (not at_us = 400 ms).
        let first = q.next(500_000).job.expect("expected promoted cam 0");
        assert_eq!(first.camera, 0);
        assert_eq!(first.at_us, 400_000);
        assert_eq!(first.urgency, Urgency::Routine);
        assert_eq!(first.job.id, 2);
        assert_eq!(first.job.absorbed, vec![1]);
        assert_eq!(q.stats().promoted, 1);
        q.done(0);
        q.done(1);

        // Replacing a routine job with an urgent job upgrades it to Urgent (not counted as promoted).
        let q2 = DetectorQueue::new(1, STALE_US);
        offer_ok(&q2, 0, 0, Urgency::Routine, TestJob::new(10));
        offer_ok(&q2, 0, 400_000, Urgency::Urgent, TestJob::new(11));
        let taken = q2.next(600_000).job.expect("expected upgraded urgent job");
        assert_eq!(taken.urgency, Urgency::Urgent);
        assert_eq!(q2.stats().promoted, 0);
        assert_stats_invariant(&q);
        assert_stats_invariant(&q2);
    }

    #[test]
    fn promoted_routine_job_that_goes_stale_counts_as_stale_routine() {
        let q = DetectorQueue::new(1, STALE_US);
        offer_ok(&q, 0, 0, Urgency::Routine, TestJob::new(1));

        // Past both promote_after_us (500 ms) and stale_after_us (1 s).
        let res = q.next(1_000_001);
        assert!(res.job.is_none());
        assert_eq!(res.discarded.len(), 1);
        assert_eq!(res.discarded[0].urgency, Urgency::Routine);
        let stats = q.stats();
        assert_eq!(stats.stale_routine, 1);
        assert_eq!(stats.stale_urgent, 0);
        assert_eq!(stats.promoted, 0);
        assert_stats_invariant(&q);
    }

    #[test]
    fn add_camera_on_empty_and_closed_queue() {
        let q = DetectorQueue::<TestJob>::new(0, STALE_US);
        assert_eq!(q.add_camera(), 0);
        offer_ok(&q, 0, 0, Urgency::Routine, TestJob::new(1));
        let taken = q.next(0).job.expect("expected cam 0 job");
        assert_eq!(taken.camera, 0);
        assert_eq!(taken.job.id, 1);
        q.done(0);

        q.close();
        assert_eq!(q.add_camera(), 1);
        assert_eq!(
            q.offer(1, 10_000, Urgency::Urgent, TestJob::new(2)),
            Some(TestJob::new(2))
        );
        assert_stats_invariant(&q);
    }

    #[test]
    fn remove_camera_while_in_flight_and_after_close() {
        let q = DetectorQueue::new(2, STALE_US);
        offer_ok(&q, 0, 0, Urgency::Routine, TestJob::new(1));
        assert_eq!(q.next(0).job.expect("cam 0 in flight").job.id, 1);
        offer_ok(&q, 0, 50_000, Urgency::Urgent, TestJob::new(2));

        // Removing cam 0 while in flight returns its pending job and leaves done(0) safe.
        let removed = q.remove_camera(0).expect("cam 0 pending job");
        assert_eq!(removed.camera, 0);
        assert_eq!(removed.job.id, 2);
        assert_eq!(
            q.offer(0, 60_000, Urgency::Urgent, TestJob::new(3)),
            Some(TestJob::new(3))
        );
        q.done(0);
        // Indexes are never reused.
        assert_eq!(q.add_camera(), 2);

        // Removing cam 1 after close (before next drains) hands back its pending job once.
        offer_ok(&q, 1, 70_000, Urgency::Routine, TestJob::new(4));
        q.close();
        let removed_after_close = q.remove_camera(1).expect("cam 1 pending after close");
        assert_eq!(removed_after_close.camera, 1);
        assert_eq!(removed_after_close.job.id, 4);
        assert!(q.remove_camera(1).is_none());

        let drained = q.next(70_000);
        assert!(drained.job.is_none());
        assert!(drained.discarded.is_empty());
        assert_eq!(q.stats().closed, 2);
        assert_stats_invariant(&q);
    }

    #[test]
    fn next_wait_returns_eligible_job_with_stale_discards() {
        let q = DetectorQueue::new(2, STALE_US);
        offer_ok(&q, 0, 0, Urgency::Routine, TestJob::new(1));
        offer_ok(&q, 1, 2_000_000, Urgency::Routine, TestJob::new(2));

        let res = q.next_wait(&|| 2_000_000, Duration::from_secs(10));
        assert_eq!(res.discarded.len(), 1);
        assert_eq!(res.discarded[0].camera, 0);
        assert_eq!(res.discarded[0].job.id, 1);
        let taken = res.job.expect("expected fresh cam 1 job");
        assert_eq!(taken.camera, 1);
        assert_eq!(taken.job.id, 2);
        assert_eq!(q.stats().stale_routine, 1);
        assert_stats_invariant(&q);
    }

    /// A pending job waits for a worker only while its camera has none in flight.
    #[test]
    fn waiting_counts_the_jobs_a_worker_could_take_now() {
        let q = DetectorQueue::new(2, STALE_US);
        assert_eq!(q.waiting(), 0);
        offer_ok(&q, 0, 0, Urgency::Routine, TestJob::new(1));
        assert_eq!(q.waiting(), 1);
        assert_eq!(q.next(0).job.map(|t| t.camera), Some(0));
        offer_ok(&q, 0, 1, Urgency::Urgent, TestJob::new(1));
        assert_eq!((q.waiting(), q.pending()), (0, 1));
        offer_ok(&q, 1, 1, Urgency::Routine, TestJob::new(1));
        assert_eq!((q.waiting(), q.pending()), (1, 2));
        q.done(0);
        assert_eq!(q.waiting(), 2);
        q.remove_camera(1);
        assert_eq!(q.waiting(), 1);
    }
}
