//! Serialize the logins that use one camera account: its two stream handshakes and a settings plan's management
//! login.
use crate::{Monitor, State};
use serde::{Deserialize, Serialize};
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use sw_media::StreamKind;
use tokio::sync::{Mutex, MutexGuard, OwnedMutexGuard, watch};

/// Durable account retry state, scoped to one configuration and credential.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct AuthState {
    failures: u8,
    owner: Option<StreamKind>,
    retry_at: u64,
    #[serde(default)]
    events_refused: bool,
}

/// Who holds or last spent the account's login budget.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Party {
    Stream(StreamKind),
    Plan,
    Events,
}
#[derive(Clone, Default)]
struct Gate {
    budget: AuthState,
    reservation: Option<(Party, u64)>,
    barrier: Option<u64>,
}
/// A settings plan may not log in: the account has a counted refusal. Plans never wait it out; the recorder's
/// own retry or a person's [`CameraAuth::retry`] clears it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Suspended;
/// One management login by a settings plan, reserved on disk as a refusal before it is handed out. It holds the
/// camera's handshake gate, so no stream handshake runs until it is finished or dropped. Dropped unfinished (a
/// timeout, an unknown outcome, a cancelled request), the reservation stays counted as a refusal. A reservation
/// dropped before it was handed out (the plan stopped waiting while it was being saved) sent nothing, and is
/// refunded.
pub struct Attempt<'a> {
    // Declared first so the reservation is settled while the gate is still held.
    pending: Pending<'a>,
    _gate: MutexGuard<'a, ()>,
}
impl Attempt<'_> {
    /// The camera accepted the login: the same effect on the gate as an accepted stream handshake.
    pub fn accepted(self) {
        self.pending.auth.completed(true);
    }
    /// The camera refused the login: counted as a stream refusal is, and a second refusal suspends the account.
    pub fn refused(self) {
        self.pending.auth.refuse(Party::Plan);
    }
    /// The camera answered without accepting or refusing the login, or could not be reached before it was sent
    /// (it offers only Basic, an endpoint was not approved, the connection failed). The reservation is returned,
    /// as it is after a stream handshake fails for a reason other than its login. Never use this for an outcome
    /// that might have been a refusal.
    pub fn not_refused(self) {
        self.pending.auth.completed(false);
    }
}
/// Owned counterpart of [`Attempt`] holding an `Arc<CameraAuth>` and its handshake gate across a
/// `'static` async exchange (such as a camera-events session's first credentialed request).
pub struct OwnedAttempt {
    // Declared first so the reservation is settled while the gate is still held.
    pending: OwnedPending,
    _gate: OwnedMutexGuard<()>,
}
impl OwnedAttempt {
    /// The camera accepted the login: the same effect on the gate as an accepted stream handshake.
    pub fn accepted(self) {
        self.pending.auth.completed(true);
    }
    /// The camera refused the login: counted as a definite events refusal, suspending RTSP
    /// retries as well until an explicit reset or an in-flight handshake that succeeds.
    pub fn refused(self) {
        self.pending.auth.refuse(Party::Events);
    }
    /// The camera answered without accepting or refusing the login; the reservation is returned.
    pub fn not_refused(self) {
        self.pending.auth.completed(false);
    }
}
struct OwnedPending {
    auth: Arc<CameraAuth>,
    ticket: u64,
    handed_out: bool,
}
impl Drop for OwnedPending {
    fn drop(&mut self) {
        if self.handed_out {
            self.auth.plan_unfinished(self.ticket);
        } else {
            self.auth.plan_withdrawn(self.ticket);
        }
    }
}
/// A plan's reservation, from being queued until it is finished.
struct Pending<'a> {
    auth: &'a CameraAuth,
    ticket: u64,
    /// Set as the [`Attempt`] is handed out: only from then can a login have been sent.
    handed_out: bool,
}
impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if self.handed_out {
            self.auth.plan_unfinished(self.ticket);
        } else {
            self.auth.plan_withdrawn(self.ticket);
        }
    }
}
/// Why [`CameraAuth::aside`] didn't come to the end of its work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Aside {
    /// The account has a counted refusal: nothing was sent.
    Suspended,
    /// One of the camera's streams wanted the turn.
    GaveWay,
}
/// A stream that waits for its turn, counted for as long as it does.
struct Waiting<'a>(&'a watch::Sender<usize>);
impl<'a> Waiting<'a> {
    fn new(streams: &'a watch::Sender<usize>) -> Self {
        streams.send_modify(|n| *n += 1);
        Self(streams)
    }
}
impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n -= 1);
    }
}
type Save = std::sync::Arc<dyn Fn(&AuthState) -> bool + Send + Sync>;
struct Persistence {
    desired: watch::Sender<(u64, AuthState)>,
    written: watch::Receiver<u64>,
}
impl Persistence {
    fn start(save: Save) -> Self {
        let (desired, mut rx) = watch::channel((0, AuthState::default()));
        let (ack, written) = watch::channel(0);
        tokio::spawn(async move {
            while rx.changed().await.is_ok() {
                loop {
                    let (version, state) = rx.borrow_and_update().clone();
                    let callback = save.clone();
                    if tokio::task::spawn_blocking(move || callback(&state))
                        .await
                        .unwrap_or(false)
                    {
                        ack.send_replace(version);
                        break;
                    }
                    eprintln!("camera retry state save deferred");
                    tokio::select! {
                        result=rx.changed()=>if result.is_err(){return},
                        _=tokio::time::sleep(Duration::from_secs(1))=>{}
                    }
                }
            }
        });
        Self { desired, written }
    }
    fn queue(&self, state: AuthState) -> u64 {
        self.desired.send_modify(|(version, s)| {
            *version += 1;
            *s = state;
        });
        self.desired.borrow().0
    }
}

/// Shared handshake gate for both streams of a camera.
pub struct CameraAuth {
    pub(super) sessions: Arc<retina::client::SessionGroup>,
    lock: Arc<Mutex<()>>,
    /// How many stream handshakes wait for their turn.
    streams_waiting: watch::Sender<usize>,
    state: watch::Sender<Gate>,
    save: Save,
    disk: std::sync::OnceLock<Persistence>,
}
impl CameraAuth {
    /// Restore the state and register its durable update function.
    pub fn new(
        state: AuthState,
        persist: impl Fn(&AuthState) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            sessions: Default::default(),
            lock: Arc::new(Mutex::new(())),
            streams_waiting: watch::Sender::new(0),
            state: watch::channel(Gate {
                budget: state,
                ..Default::default()
            })
            .0,
            save: Arc::new(persist),
            disk: Default::default(),
        }
    }
    fn disk(&self) -> &Persistence {
        self.disk
            .get_or_init(|| Persistence::start(self.save.clone()))
    }
    /// Wait for pending RTSP teardown attempts on this camera after both supervisors stop.
    pub async fn finish_sessions(&self) {
        if self.sessions.await_teardown().await.is_err() {
            eprintln!("camera session teardown was not acknowledged");
        }
        if let Some(disk) = self.disk.get() {
            let target = disk.desired.borrow().0;
            let _ = disk.written.clone().wait_for(|v| *v >= target).await;
        }
    }
    /// Whether the account currently has a counted login refusal.
    pub fn has_refusal(&self) -> bool {
        let b = &self.state.borrow().budget;
        b.failures > 0 || b.events_refused
    }
    /// Wait until the account has no counted login refusal (cleared by an accepted stream handshake
    /// or by [`CameraAuth::retry`]).
    pub async fn wait_clear(&self) {
        let mut rx = self.state.subscribe();
        loop {
            let clear = {
                let b = &rx.borrow_and_update().budget;
                b.failures == 0 && !b.events_refused
            };
            if clear {
                return;
            }
            if rx.changed().await.is_err() {
                return;
            }
        }
    }
    /// Atomically count a definite refusal from an already-authenticated camera-events session
    /// without waiting for the handshake lock, returning the persistence version queued for
    /// durability. Suspends automatic RTSP retry too until an explicit reset or an in-flight
    /// handshake succeeds.
    pub fn record_refusal_now(&self) -> u64 {
        let mut ticket = 0;
        self.state.send_modify(|g| {
            self.refusal_into(g, Party::Events);
            ticket = g.barrier.unwrap_or(0);
        });
        ticket
    }
    /// Count a definite refusal from an already-authenticated session (such as camera events),
    /// registering it before any cancellable wait and then waiting until it is durable on disk.
    pub async fn record_refusal(&self) -> bool {
        let ticket = self.record_refusal_now();
        self.disk()
            .written
            .clone()
            .wait_for(|v| *v >= ticket)
            .await
            .is_ok()
    }
    /// Atomically check the live budget, reserve a plan login if clear, or approve handout.
    fn reserve_or_take_plan(&self, pending_ticket: &mut Option<u64>, saved: u64) -> PlanStep {
        let mut step = PlanStep::Wait;
        self.state.send_if_modified(|g| {
            let mut modified = false;
            if pending_ticket.is_some_and(|t| g.reservation != Some((Party::Plan, t))) {
                *pending_ticket = None;
            }
            if g.budget.failures > 0 || g.budget.events_refused {
                if let Some(t) = pending_ticket.take()
                    && g.reservation == Some((Party::Plan, t))
                {
                    self.disk().queue(g.budget.clone());
                    g.reservation = None;
                    modified = true;
                }
                step = PlanStep::Suspended;
                return modified;
            }
            if g.barrier.is_some_and(|v| saved < v) {
                return false;
            }
            match (g.reservation, *pending_ticket) {
                (Some((Party::Plan, ticket)), Some(t)) if ticket == t && saved >= ticket => {
                    step = PlanStep::HandedOut;
                    false
                }
                (None, None) => {
                    let ticket = self.disk().queue(g.budget.refusal(Party::Plan));
                    g.reservation = Some((Party::Plan, ticket));
                    *pending_ticket = Some(ticket);
                    true
                }
                _ => false,
            }
        });
        step
    }
    /// Owned counterpart of [`CameraAuth::attempt`], holding the handshake gate across a `'static`
    /// exchange.
    pub async fn attempt_owned(self: &Arc<Self>) -> Result<OwnedAttempt, Suspended> {
        let mut rx = self.state.subscribe();
        let mut ack = self.disk().written.clone();
        let mut pending: Option<OwnedPending> = None;
        loop {
            let guard = self.lock.clone().lock_owned().await;
            let _ = rx.borrow_and_update();
            let saved = *ack.borrow_and_update();
            let mut ticket = pending.as_ref().map(|p| p.ticket);
            match self.reserve_or_take_plan(&mut ticket, saved) {
                PlanStep::Suspended => return Err(Suspended),
                PlanStep::HandedOut => {
                    let mut p = pending.take().expect("pending reservation present");
                    p.handed_out = true;
                    return Ok(OwnedAttempt {
                        pending: p,
                        _gate: guard,
                    });
                }
                PlanStep::Wait => match (pending.as_ref().map(|p| p.ticket), ticket) {
                    (Some(_), None) => pending = None,
                    (None, Some(t)) => {
                        pending = Some(OwnedPending {
                            auth: Arc::clone(self),
                            ticket: t,
                            handed_out: false,
                        });
                    }
                    _ => {}
                },
            }
            drop(guard);
            tokio::select! {
                _=rx.changed()=>{},
                _=ack.changed()=>{},
            }
        }
    }
    /// Clear a login suspension. The command acknowledges the durable reset.
    pub async fn retry(&self) -> bool {
        let guard = self.lock.lock().await;
        let mut ticket = 0;
        self.state.send_modify(|g| {
            ticket = self.disk().queue(AuthState::default());
            *g = Gate {
                barrier: Some(ticket),
                ..Default::default()
            };
        });
        drop(guard);
        self.disk()
            .written
            .clone()
            .wait_for(|v| *v >= ticket)
            .await
            .is_ok()
    }
    /// Reserve one management login for a settings plan. It waits for the gate as a stream handshake does, and
    /// refuses at once with [`Suspended`] while the account has any counted refusal. The reservation is durable
    /// before this returns, so even process loss cannot refund a login that was sent.
    pub async fn attempt(&self) -> Result<Attempt<'_>, Suspended> {
        let mut rx = self.state.subscribe();
        let mut ack = self.disk().written.clone();
        let mut pending: Option<Pending<'_>> = None;
        loop {
            let guard = self.lock.lock().await;
            let _ = rx.borrow_and_update();
            let saved = *ack.borrow_and_update();
            let mut ticket = pending.as_ref().map(|p| p.ticket);
            match self.reserve_or_take_plan(&mut ticket, saved) {
                PlanStep::Suspended => return Err(Suspended),
                PlanStep::HandedOut => {
                    let mut p = pending.take().expect("pending reservation present");
                    p.handed_out = true;
                    return Ok(Attempt {
                        pending: p,
                        _gate: guard,
                    });
                }
                PlanStep::Wait => match (pending.as_ref().map(|p| p.ticket), ticket) {
                    (Some(_), None) => pending = None,
                    (None, Some(t)) => {
                        pending = Some(Pending {
                            auth: self,
                            ticket: t,
                            handed_out: false,
                        });
                    }
                    _ => {}
                },
            }
            drop(guard);
            tokio::select! {
                _=rx.changed()=>{},
                _=ack.changed()=>{},
            }
        }
    }
    // A plan's reservation that was never finished becomes a counted refusal. A no-op once it was finished, or
    // after a retry cleared it. It runs without the handshake gate (a cancelled attempt drops it while waiting), so
    // the check and the change are one step under the state's own lock, as every other change is.
    fn plan_unfinished(&self, ticket: u64) {
        self.state.send_if_modified(|g| {
            if g.reservation != Some((Party::Plan, ticket)) {
                return false;
            }
            self.refusal_into(g, Party::Plan);
            true
        });
    }
    // A plan's reservation that was never handed out sent nothing: it is refunded, the budget it found queued to
    // disk again in place of the refusal, as a stream handshake that failed for a reason other than its login
    // returns its reservation. A no-op after a retry cleared it. Without the handshake gate, as above.
    fn plan_withdrawn(&self, ticket: u64) {
        self.state.send_if_modified(|g| {
            if g.reservation != Some((Party::Plan, ticket)) {
                return false;
            }
            self.disk().queue(g.budget.clone());
            g.reservation = None;
            true
        });
    }
    /// Does `work`, which logs in to the camera for something the recording doesn't need, in the camera's turn. Whatever
    /// becomes of it, a refusal, a timeout or being dropped in the middle, nothing is counted against the account and
    /// nothing is written: only what has just seen the camera take this very login may come this way. It isn't begun while
    /// a refusal is counted, and is dropped as soon as one of the camera's streams wants the turn.
    pub(super) async fn aside<T>(&self, work: impl Future<Output = T>) -> Result<T, Aside> {
        let mut streams = self.streams_waiting.subscribe();
        let _turn = self.lock.lock().await;
        if self.has_refusal() {
            return Err(Aside::Suspended);
        }
        tokio::select! {
            biased;
            _ = streams.wait_for(|waiting| *waiting > 0) => Err(Aside::GaveWay),
            done = work => Ok(done),
        }
    }
    #[cfg(test)]
    async fn acquire(&self, kind: StreamKind, monitor: &Monitor) -> MutexGuard<'_, ()> {
        self.enter(kind, monitor, true).await
    }
    /// The camera's handshake gate for one stream. With a `login` to send, the refusal it might cause is on disk first,
    /// so a server that ends in the middle can't lock an account by trying again and again. A camera without a login has
    /// no account to lock: nothing is reserved, or two restarts while it is offline would stop it for good.
    pub(super) async fn enter(
        &self,
        kind: StreamKind,
        monitor: &Monitor,
        login: bool,
    ) -> MutexGuard<'_, ()> {
        let mut rx = self.state.subscribe();
        let mut ack = self.disk().written.clone();
        loop {
            let guard = {
                let _waiting = Waiting::new(&self.streams_waiting);
                self.lock.lock().await
            };
            let _ = rx.borrow_and_update();
            let saved = *ack.borrow_and_update();
            let mut handed_out = false;
            let mut show_failed = false;
            let mut sleep_ms = 0;
            self.state.send_if_modified(|g| {
                let state = &g.budget;
                let wait = state.retry_at.saturating_sub(now());
                let eligible = (state.failures == 0 && !state.events_refused)
                    || (state.retries(kind) && wait == 0);
                let ready = g.barrier.is_none_or(|v| saved >= v);
                if eligible && ready {
                    match g.reservation {
                        Some((owner, ticket))
                            if owner == Party::Stream(kind) && saved >= ticket =>
                        {
                            handed_out = true;
                            false
                        }
                        None if !login => {
                            handed_out = true;
                            false
                        }
                        None => {
                            // Reserve this possible refusal before contacting the camera. Even
                            // process loss during an unavailable database cannot refund a login.
                            let ticket = self.disk().queue(g.budget.refusal(Party::Stream(kind)));
                            g.reservation = Some((Party::Stream(kind), ticket));
                            true
                        }
                        _ => false,
                    }
                } else {
                    show_failed = state.failures > 0 || state.events_refused;
                    if state.retries(kind) && wait > 0 {
                        sleep_ms = wait;
                    }
                    false
                }
            });
            if handed_out {
                monitor.state(State::Connecting);
                return guard;
            }
            monitor.state(if show_failed {
                State::AuthenticationFailed
            } else {
                State::Connecting
            });
            drop(guard);
            tokio::select! {
                _=rx.changed()=>{},
                _=ack.changed()=>{},
                _=tokio::time::sleep(Duration::from_millis(sleep_ms)), if sleep_ms > 0 =>{}
            }
        }
    }
    /// End the wait after a refused login now, as if its 30 s had passed. The refusal stays counted.
    #[cfg(test)]
    pub(super) fn end_login_wait(&self) {
        self.state.send_modify(|g| g.budget.retry_at = 0);
    }
    // Called with the handshake gate held. Only enqueue a save; the independent
    // worker serializes writes and retries disk failures outside that gate.
    pub(super) fn failed(&self, kind: StreamKind) {
        self.refuse(Party::Stream(kind));
    }
    // Every change to the gate queues its save inside the same step under the state's lock, so the disk receives
    // the changes in the order the gate made them, and no check can be overtaken between reading and writing.
    fn refuse(&self, party: Party) {
        self.state.send_modify(|g| self.refusal_into(g, party));
    }
    fn refusal_into(&self, g: &mut Gate, party: Party) {
        let budget = g.budget.refusal(party);
        let version = self.disk().queue(budget.clone());
        *g = Gate {
            budget,
            barrier: Some(version),
            reservation: None,
        };
    }
    pub(super) fn completed(&self, accepted: bool) {
        self.state.send_modify(|g| {
            let budget = if accepted {
                AuthState::default()
            } else {
                g.budget.clone()
            };
            let version = self.disk().queue(budget.clone());
            *g = Gate {
                barrier: (budget.failures > 0 || budget.events_refused).then_some(version),
                budget,
                ..Default::default()
            };
        });
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum PlanStep {
    HandedOut,
    Suspended,
    Wait,
}
impl AuthState {
    // A plan's refusal has no owning stream, so after the wait either stream may make the one retry; a second
    // refusal by anyone suspends the account. A definite events refusal suspends RTSP too until an explicit
    // reset or an in-flight handshake that succeeds.
    fn refusal(&self, party: Party) -> Self {
        Self {
            failures: self.failures.saturating_add(1),
            owner: match party {
                Party::Stream(kind) => Some(kind),
                Party::Plan | Party::Events => None,
            },
            retry_at: now().saturating_add(30_000),
            events_refused: self.events_refused || party == Party::Events,
        }
    }
    /// Whether `kind` may make the one retry after a single non-events refusal.
    fn retries(&self, kind: StreamKind) -> bool {
        self.failures == 1 && !self.events_refused && self.owner.is_none_or(|o| o == kind)
    }
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    type Saved = Arc<std::sync::Mutex<Vec<AuthState>>>;
    fn recorded(state: AuthState) -> (Arc<CameraAuth>, Saved) {
        let saved: Saved = Default::default();
        let log = saved.clone();
        let auth = CameraAuth::new(state, move |s| {
            log.lock().unwrap().push(s.clone());
            true
        });
        (Arc::new(auth), saved)
    }
    fn refused_once(owner: Option<StreamKind>) -> AuthState {
        AuthState {
            failures: 1,
            owner,
            retry_at: 0,
            events_refused: false,
        }
    }
    const BRIEF: Duration = Duration::from_millis(300);
    #[tokio::test]
    async fn a_suspended_account_refuses_a_plan_at_once_and_reserves_nothing() {
        for state in [
            refused_once(Some(StreamKind::Main)),
            refused_once(None),
            AuthState {
                failures: 2,
                owner: Some(StreamKind::Sub),
                retry_at: 0,
                events_refused: false,
            },
        ] {
            let (auth, saved) = recorded(state);
            let sent = AtomicBool::new(false);
            let result = tokio::time::timeout(BRIEF, auth.attempt()).await.unwrap();
            if let Ok(attempt) = result {
                sent.store(true, Ordering::Release);
                attempt.accepted();
            }
            assert!(!sent.load(Ordering::Acquire), "a login was handed out");
            auth.finish_sessions().await;
            assert!(saved.lock().unwrap().is_empty(), "a reservation was queued");
        }
    }
    #[tokio::test]
    async fn a_plan_attempt_is_reserved_on_disk_before_it_is_handed_out() {
        let (auth, saved) = recorded(AuthState::default());
        let attempt = auth.attempt().await.unwrap();
        // Nothing has been sent yet; the refusal the login might cause is already written.
        let last = saved.lock().unwrap().last().cloned().unwrap();
        assert_eq!((last.failures, last.owner), (1, None));
        attempt.accepted();
        auth.finish_sessions().await;
        let last = saved.lock().unwrap().last().cloned().unwrap();
        assert_eq!(last.failures, 0);
    }
    // A camera that was offline while the server was updated twice stayed "login refused" after it came back.
    #[tokio::test]
    async fn a_camera_without_a_login_is_not_stopped_by_restarts_while_it_is_offline() {
        let mut state = AuthState::default();
        for _ in 0..3 {
            let (auth, saved) = recorded(state.clone());
            let m = Monitor::default();
            let permit = tokio::time::timeout(BRIEF, auth.enter(StreamKind::Main, &m, false)).await;
            assert!(permit.is_ok(), "the camera isn't tried any more");
            // The server ends in the middle of the handshake: what is on disk is what the next one starts with.
            drop(permit);
            auth.finish_sessions().await;
            state = saved.lock().unwrap().last().cloned().unwrap_or(state);
        }
        assert_eq!(state.failures, 0);
    }
    #[tokio::test]
    async fn a_plan_refusal_counts_and_suspends_at_the_stream_threshold() {
        let (auth, saved) = recorded(AuthState::default());
        auth.attempt().await.unwrap().refused();
        assert_eq!(auth.state.borrow().budget.failures, 1);
        // One refusal leaves the one stream retry (after the wait) and no further plan.
        assert!(auth.state.borrow().budget.retries(StreamKind::Main));
        assert!(auth.state.borrow().budget.retries(StreamKind::Sub));
        assert_eq!(auth.attempt().await.err(), Some(Suspended));
        // A second refusal, by a stream, suspends the account as two stream refusals do.
        auth.state.send_modify(|g| g.budget.retry_at = 0);
        let m = Monitor::default();
        let permit = tokio::time::timeout(BRIEF, auth.acquire(StreamKind::Sub, &m))
            .await
            .unwrap();
        auth.failed(StreamKind::Sub);
        drop(permit);
        assert_eq!(auth.state.borrow().budget.failures, 2);
        assert!(
            tokio::time::timeout(BRIEF, auth.acquire(StreamKind::Main, &m))
                .await
                .is_err()
        );
        assert!(
            tokio::time::timeout(BRIEF, auth.acquire(StreamKind::Sub, &m))
                .await
                .is_err()
        );
        auth.finish_sessions().await;
        assert_eq!(saved.lock().unwrap().last().unwrap().failures, 2);
    }
    #[tokio::test]
    async fn a_plan_attempt_dropped_unfinished_stays_counted() {
        let (auth, saved) = recorded(AuthState::default());
        drop(auth.attempt().await.unwrap());
        assert_eq!(auth.state.borrow().budget.failures, 1);
        assert!(auth.state.borrow().reservation.is_none());
        assert_eq!(auth.attempt().await.err(), Some(Suspended));
        auth.finish_sessions().await;
        assert_eq!(saved.lock().unwrap().last().unwrap().failures, 1);
    }
    #[tokio::test]
    async fn a_plan_reservation_dropped_before_it_was_handed_out_is_refunded() {
        // The disk refuses every save until told otherwise, so the reservation is never written and the plan gives
        // up waiting for it, as a read does after RESERVATION_WAIT. Nothing was sent.
        let failing = Arc::new(AtomicBool::new(true));
        let saved: Saved = Default::default();
        let (fail, log) = (failing.clone(), saved.clone());
        let auth = CameraAuth::new(AuthState::default(), move |s| {
            if fail.load(Ordering::Acquire) {
                return false;
            }
            log.lock().unwrap().push(s.clone());
            true
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(100), auth.attempt())
                .await
                .is_err()
        );
        assert_eq!(auth.state.borrow().budget.failures, 0);
        assert!(auth.state.borrow().reservation.is_none());
        // Once the disk recovers, what it holds is the budget as it was, and the next plan may log in.
        failing.store(false, Ordering::Release);
        auth.finish_sessions().await;
        assert_eq!(saved.lock().unwrap().last().unwrap().failures, 0);
        tokio::time::timeout(BRIEF, auth.attempt())
            .await
            .unwrap()
            .unwrap()
            .accepted();
        auth.finish_sessions().await;
    }
    #[tokio::test]
    async fn a_plan_attempt_and_a_stream_handshake_never_overlap() {
        let (auth, _) = recorded(AuthState::default());
        let m = Monitor::default();
        let attempt = auth.attempt().await.unwrap();
        assert!(
            tokio::time::timeout(BRIEF, auth.acquire(StreamKind::Main, &m))
                .await
                .is_err()
        );
        attempt.accepted();
        let permit = tokio::time::timeout(BRIEF, auth.acquire(StreamKind::Main, &m))
            .await
            .unwrap();
        assert!(tokio::time::timeout(BRIEF, auth.attempt()).await.is_err());
        auth.completed(true);
        drop(permit);
        tokio::time::timeout(BRIEF, auth.attempt())
            .await
            .unwrap()
            .unwrap()
            .accepted();
        auth.finish_sessions().await;
    }
    #[tokio::test]
    async fn an_accepted_plan_attempt_acts_on_the_gate_as_an_accepted_handshake() {
        let m = Monitor::default();
        let (by_plan, plan_saved) = recorded(AuthState::default());
        let (by_stream, stream_saved) = recorded(AuthState::default());
        by_plan.attempt().await.unwrap().accepted();
        let permit = by_stream.acquire(StreamKind::Main, &m).await;
        by_stream.completed(true);
        drop(permit);
        by_plan.finish_sessions().await;
        by_stream.finish_sessions().await;
        for auth in [&by_plan, &by_stream] {
            let gate = auth.state.borrow().clone();
            assert_eq!(
                (
                    gate.budget.failures,
                    gate.budget.owner,
                    gate.budget.retry_at
                ),
                (0, None, 0)
            );
            assert!(gate.reservation.is_none() && gate.barrier.is_none());
        }
        let last = |s: &Saved| {
            let v = s.lock().unwrap().last().cloned().unwrap();
            (v.failures, v.owner, v.retry_at)
        };
        assert_eq!(last(&plan_saved), last(&stream_saved));
        assert_eq!(last(&plan_saved), (0, None, 0));
    }
    #[tokio::test]
    async fn blocked_persistence_does_not_own_the_handshake_gate() {
        let entered = Arc::new(tokio::sync::Notify::new());
        let called = entered.clone();
        let (release, wait) = std::sync::mpsc::channel();
        let wait = std::sync::Mutex::new(Some(wait));
        let auth = Arc::new(CameraAuth::new(AuthState::default(), move |_| {
            if let Some(wait) = wait.lock().unwrap().take() {
                called.notify_one();
                wait.recv_timeout(Duration::from_secs(3)).unwrap();
            }
            true
        }));
        let contender = auth.clone();
        let task = tokio::spawn(async move {
            let monitor = Monitor::default();
            let _permit = contender.acquire(StreamKind::Main, &monitor).await;
            contender.completed(true);
        });
        tokio::time::timeout(Duration::from_secs(2), entered.notified())
            .await
            .unwrap();
        assert!(auth.lock.try_lock().is_ok());
        release.send(()).unwrap();
        task.await.unwrap();
        auth.finish_sessions().await;
    }
    #[tokio::test]
    async fn accepted_login_stays_available_during_failed_reset_save() {
        let fail = Arc::new(AtomicBool::new(true));
        let attempted = Arc::new(tokio::sync::Notify::new());
        let inject = fail.clone();
        let called = attempted.clone();
        let auth = CameraAuth::new(
            AuthState {
                failures: 1,
                owner: Some(StreamKind::Main),
                retry_at: 0,
                events_refused: false,
            },
            move |s| {
                if s.failures == 0 && inject.load(Ordering::Acquire) {
                    called.notify_one();
                    false
                } else {
                    true
                }
            },
        );
        let m = Monitor::default();
        let guard = auth.acquire(StreamKind::Main, &m).await;
        auth.completed(true);
        drop(guard);
        tokio::time::timeout(Duration::from_secs(3), attempted.notified())
            .await
            .unwrap();
        assert_eq!(auth.state.borrow().budget.failures, 0);
        let guard = tokio::time::timeout(Duration::from_secs(3), auth.acquire(StreamKind::Sub, &m))
            .await
            .unwrap();
        fail.store(false, Ordering::Release);
        auth.completed(true);
        drop(guard);
        auth.finish_sessions().await;
    }
    #[tokio::test]
    async fn has_refusal_wait_clear_and_record_refusal_share_the_account_gate() {
        let (auth, saved) = recorded(AuthState::default());
        assert!(!auth.has_refusal());
        assert!(auth.record_refusal().await);
        assert!(auth.has_refusal());
        assert_eq!(saved.lock().unwrap().last().unwrap().failures, 1);
        assert_eq!(auth.attempt().await.err(), Some(Suspended));

        let waiter = {
            let auth = auth.clone();
            tokio::spawn(async move { auth.wait_clear().await })
        };
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished());
        assert!(auth.retry().await);
        tokio::time::timeout(BRIEF, waiter).await.unwrap().unwrap();
        assert!(!auth.has_refusal());

        // A second refusal via record_refusal suspends even streams (threshold 2).
        assert!(auth.record_refusal().await);
        assert!(auth.record_refusal().await);
        assert_eq!(saved.lock().unwrap().last().unwrap().failures, 2);
        let m = Monitor::default();
        assert!(
            tokio::time::timeout(BRIEF, auth.acquire(StreamKind::Main, &m))
                .await
                .is_err()
        );
        auth.finish_sessions().await;
    }
    #[tokio::test]
    async fn owned_attempt_reserves_counts_on_drop_and_refunds_on_not_refused() {
        let (auth, saved) = recorded(AuthState::default());
        let attempt = auth.attempt_owned().await.unwrap();
        assert_eq!(saved.lock().unwrap().last().unwrap().failures, 1);
        attempt.not_refused();
        auth.finish_sessions().await;
        assert!(!auth.has_refusal());
        assert_eq!(saved.lock().unwrap().last().unwrap().failures, 0);

        // Dropping unfinished counts a refusal and suspends plans.
        drop(auth.attempt_owned().await.unwrap());
        assert!(auth.has_refusal());
        assert_eq!(auth.attempt().await.err(), Some(Suspended));
        assert_eq!(auth.attempt_owned().await.err(), Some(Suspended));
        auth.finish_sessions().await;
        assert_eq!(saved.lock().unwrap().last().unwrap().failures, 1);
    }
    #[tokio::test]
    async fn refusal_while_handshake_lock_held_survives_cancel_and_plan_refund() {
        let (auth, saved) = recorded(AuthState::default());
        // A settings plan holds the handshake lock with an active attempt.
        let plan_attempt = auth.attempt().await.unwrap();
        // Reset disk log marker so we see the refusal persist.
        saved.lock().unwrap().clear();
        // A cleanup Unsubscribe receives a definite refusal and times out waiting on durability.
        let refusal_res =
            tokio::time::timeout(Duration::from_millis(80), auth.record_refusal()).await;
        // Even if the cleanup wait was cancelled (or completed), the refusal MUST already be counted.
        let _ = refusal_res;
        assert!(
            auth.has_refusal(),
            "definite refusal dropped while handshake lock was held"
        );
        // The plan finishes with not_refused() — must NOT refund the observed refusal.
        plan_attempt.not_refused();
        assert!(auth.has_refusal());
        assert_eq!(auth.attempt().await.err(), Some(Suspended));
        auth.finish_sessions().await;
        assert!(
            saved.lock().unwrap().last().unwrap().failures >= 1,
            "refusal must be saved on disk even when cleanup wait timed out"
        );
    }
    #[tokio::test]
    async fn review241_finding4_events_refusal_blocks_rtsp_and_handout_rechecks_live_budget() {
        // 1. A single definite events refusal suspends RTSP auto-retry even with retry_at = 0.
        let (auth, saved) = recorded(AuthState::default());
        auth.record_refusal_now();
        auth.state.send_modify(|g| g.budget.retry_at = 0);
        let m = Monitor::default();
        assert!(
            tokio::time::timeout(BRIEF, auth.acquire(StreamKind::Main, &m))
                .await
                .is_err(),
            "single events refusal must suspend RTSP retry until explicit reset"
        );
        assert!(auth.retry().await);
        let permit = tokio::time::timeout(BRIEF, auth.acquire(StreamKind::Main, &m))
            .await
            .unwrap();
        auth.completed(true);
        drop(permit);
        auth.finish_sessions().await;

        // 2. An OwnedAttempt refusal from camera events also suspends RTSP auto-retry.
        let (auth, _) = recorded(AuthState::default());
        auth.attempt_owned().await.unwrap().refused();
        auth.state.send_modify(|g| g.budget.retry_at = 0);
        assert!(
            tokio::time::timeout(BRIEF, auth.acquire(StreamKind::Sub, &m))
                .await
                .is_err(),
            "OwnedAttempt refusal must suspend RTSP retry until explicit reset"
        );
        auth.finish_sessions().await;

        // 3. An in-flight stream handshake that succeeds clears an events refusal.
        let (auth, _) = recorded(AuthState::default());
        let permit = auth.acquire(StreamKind::Main, &m).await;
        auth.record_refusal_now();
        assert!(auth.has_refusal());
        auth.completed(true);
        drop(permit);
        assert!(!auth.has_refusal());
        auth.attempt().await.unwrap().accepted();
        auth.finish_sessions().await;

        // 4. Stalled reservation followed by an events refusal before handout must return Suspended.
        let allow_save = Arc::new(AtomicBool::new(false));
        let allow = allow_save.clone();
        let saved_ref = saved.clone();
        saved_ref.lock().unwrap().clear();
        let auth = Arc::new(CameraAuth::new(AuthState::default(), move |s| {
            if !allow.load(Ordering::Acquire) {
                return false;
            }
            saved_ref.lock().unwrap().push(s.clone());
            true
        }));
        let waiter = {
            let auth = auth.clone();
            tokio::spawn(async move { auth.attempt().await.is_err() })
        };
        tokio::time::sleep(Duration::from_millis(40)).await;
        auth.record_refusal_now();
        allow_save.store(true, Ordering::Release);
        let refused_handout = tokio::time::timeout(Duration::from_secs(3), waiter)
            .await
            .unwrap()
            .unwrap();
        assert!(
            refused_handout,
            "attempt must not hand out a login after an events refusal landed while waiting"
        );
        auth.finish_sessions().await;
    }
}
