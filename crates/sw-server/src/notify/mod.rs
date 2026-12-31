//! Notification delivery: incident notices from the analysis outputs are matched against the notification rules
//! (`sw_rules::Matcher`), each match is queued as a delivery per channel in the configuration database, and one task per channel
//! sends its queue in order through `sw-notify`.
//!
//! - **Matching** runs on a blocking worker for each notice: the rules are read again (they are few and notices are
//!   rare) and given to the matcher, which keeps its cooldowns and open (rule, incident) pairs across rule edits and
//!   loses them at a restart. A match is queued with the channels its rule names at that moment.
//! - **Delivery** is at least once: a pending delivery survives a restart, and one in flight when the server stopped is
//!   sent again (the notification id, `<incident>-start`, `<incident>-zone-<time>` or `<incident>-end`, lets a receiver drop the repeat).
//! - **Retries** follow [`policy::Policy`]. A channel that refuses a notification's picture as too large gets the same
//!   notification once more without it.
//! - **Channels do not wait for each other**: each has its own task, and a slow or failing one holds up only its own
//!   queue.
//! - **Secrets**: a channel's settings are read from their private file only to build its `sw-notify` channel, and
//!   never logged. Log lines name the delivery's sequence number, the channel's ID and an error code.
mod apple;
pub mod policy;
pub mod send;
#[cfg(test)]
mod tests;

use anyhow::{Context, Result};
use policy::{Picture, Policy};
use send::{Connect, Message, Sender};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use sw_api::ChannelTestResult;
use sw_control::Control;
use sw_control::notifications::{Admission, NewDelivery, Outcome, Queued};
use sw_control::secrets::FileSecrets;
use sw_notify::{AccountEmail, Delivered, Notification, SendError};
use sw_rules::{IncidentNotice, Matcher, NoticePhase};
use tokio::sync::{Notify, mpsc, oneshot};

/// Notices waiting in the channel before the analysis outputs keep them in their own outbox.
pub const CHANNEL: usize = 256;
/// How long a channel's task waits after the database failed before it reads its queue again.
const DATABASE_PAUSE: std::time::Duration = std::time::Duration::from_secs(5);

/// What a sender was made from: the receiver's generation, its settings file and how its messages write a time of day.
/// Another key makes a new sender.
type SenderKey = (i64, String, sw_api::TimeFormat);

/// Gives the server's chosen spywake.me address, while that works.
type OwnOrigin = Arc<dyn Fn() -> Option<url::Url> + Send + Sync>;

/// The server's notification delivery. Cheap to clone.
#[derive(Clone)]
pub struct Delivery {
    inner: Arc<Inner>,
}

struct Inner {
    db: Mutex<Control>,
    secrets: FileSecrets,
    apple: apple::Delivery,
    /// The server's origin: the base of a notification's link while there is no better one.
    origin: url::Url,
    /// Its chosen spywake.me address, while that works.
    own_origin: std::sync::OnceLock<OwnOrigin>,
    connect: Connect,
    policy: Policy,
    matcher: Mutex<Option<Matcher>>,
    received: AtomicU64,
    /// One task per channel with deliveries to send, and its wake-up; a task ends after [`Policy::idle_after`] with
    /// nothing to send, and the next delivery starts a new one.
    workers: Mutex<HashMap<String, Worker>>,
    /// The last matching error logged, so a broken rule set is logged once, not at every notice.
    logged: Mutex<Option<String>>,
    /// Set at the server's stop: no channel task is started after it.
    stopped: std::sync::atomic::AtomicBool,
    /// The task that prunes the record of finished deliveries every [`Policy::prune_every`].
    pruner: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Each channel's request gate, while it has one.
    gates: Mutex<HashMap<String, Arc<Gate>>>,
    /// Camera removals waiting for the gates or holding them: while any is, an attempt on
    /// any channel gives way without starting a request, and reads its queue again once they are done.
    camera_removals: tokio::sync::watch::Sender<usize>,
    /// Tests: where a request waits, once, after its checks and before it starts.
    #[cfg(test)]
    pause: Mutex<Option<Pause>>,
}

/// A channel's request gate. A request starts only under it, right after the delivery's last
/// checks, and a removal holds it from before its commit until any request in flight is dropped, so no request goes to
/// a removed channel's receiver.
#[derive(Default)]
struct Gate {
    /// The request in flight: a send on it, or dropping it, drops the request.
    in_flight: Arc<tokio::sync::Mutex<Option<oneshot::Sender<()>>>>,
    /// Removals waiting for the gate or holding it: an attempt that sees one gives way without starting a request.
    removing: std::sync::atomic::AtomicUsize,
}

/// A channel's removal, from before its commit (`removal_hook`).
struct Removal {
    inner: Arc<Inner>,
    channel: String,
    gate: Arc<Gate>,
    held: Option<tokio::sync::OwnedMutexGuard<Option<oneshot::Sender<()>>>>,
}

impl Removal {
    /// The removal is committed: the request in flight is dropped, and the channel's task wakes to end with its sender.
    fn removed(mut self) {
        if let Some(stop) = self.held.as_mut().and_then(|held| held.take()) {
            let _ = stop.send(());
        }
        {
            let mut gates = self.inner.lock_gates();
            if gates
                .get(&self.channel)
                .is_some_and(|g| Arc::ptr_eq(g, &self.gate))
            {
                gates.remove(&self.channel);
            }
        }
        if let Some(worker) = self.inner.lock_workers().get(&self.channel) {
            worker.wake.notify_one();
        }
    }
}

impl Drop for Removal {
    fn drop(&mut self) {
        // No longer waiting before the gate opens, so an attempt that takes it next goes on.
        self.gate.removing.fetch_sub(1, Ordering::SeqCst);
        drop(self.held.take());
    }
}

/// A camera removal counted on the sender (`camera_removal_hook`), until it is let go.
struct CameraRemovalCount(Arc<Inner>);

impl Drop for CameraRemovalCount {
    fn drop(&mut self) {
        self.0
            .camera_removals
            .send_modify(|n| *n = n.saturating_sub(1));
    }
}

/// What came of starting a request under the gate.
enum Request {
    Answered(std::result::Result<Delivered, SendError>),
    /// Not started: the delivery was no longer due (the code says why).
    NotDue(&'static str),
    /// Not started, as a removal of the channel was waiting: nothing is recorded, and the delivery is read again.
    GaveWay,
    /// Started, then dropped by the channel's removal.
    Dropped,
}

/// Tests: a point where a request waits once, telling `reached` and waiting for `go`.
#[cfg(test)]
pub(super) struct Pause {
    pub(super) reached: oneshot::Sender<()>,
    pub(super) go: oneshot::Receiver<()>,
}

/// Prunes the record of finished deliveries every [`Policy::prune_every`], until the delivery service is gone (the
/// task holds it only weakly) or stopped.
async fn prune_on_a_timer(inner: std::sync::Weak<Inner>) {
    let Some(every) = inner.upgrade().map(|i| i.policy.prune_every) else {
        return;
    };
    let mut timer = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        timer.tick().await;
        let Some(inner) = inner.upgrade() else {
            return;
        };
        if inner
            .blocking(|db| {
                let now = sw_control::now_us()?;
                db.prune_deliveries(now)?;
                db.prune_mode_switches(now)?;
                db.prune_apple(now)
            })
            .await
            .is_none()
        {
            inner.log_once("pruning the record of deliveries failed".to_owned());
        }
    }
}

/// A mode as the matcher takes it.
pub(crate) fn to_mode(mode: sw_api::HouseMode) -> sw_rules::HouseMode {
    match mode {
        sw_api::HouseMode::Home => sw_rules::HouseMode::Home,
        sw_api::HouseMode::Away => sw_rules::HouseMode::Away,
    }
}

/// A stored rule as the matcher takes it.
pub(crate) fn to_match(
    id: &str,
    rule: &sw_api::NotificationRule,
) -> sw_control::Result<sw_rules::Rule> {
    Ok(sw_rules::Rule {
        id: id.to_owned(),
        enabled: rule.enabled,
        cameras: rule.cameras.iter().map(|c| c.as_str().to_owned()).collect(),
        classes: rule.classes.clone(),
        zones: rule.zones.iter().map(|z| z.as_str().to_owned()).collect(),
        kinds: rule.kinds.clone(),
        left_objects: rule.left_objects,
        modes: rule
            .modes
            .iter()
            .flatten()
            .map(|mode| to_mode(*mode))
            .collect(),
        schedule: rule
            .schedule
            .as_ref()
            .map(sw_control::notifications::schedule)
            .transpose()?,
        cooldown_us: i64::try_from(u64::from(rule.cooldown_us)).unwrap_or(i64::MAX),
    })
}

struct Worker {
    wake: Arc<Notify>,
    task: tokio::task::JoinHandle<()>,
}

impl Delivery {
    /// Starts delivery for the server at `data` with links from `origin`, and the tasks of the channels whose deliveries
    /// a previous run left pending. An email writes its times in `zone`, the server's time zone, and names the server by
    /// `computer`, what its computer is called. Must run inside the server's tokio runtime.
    pub fn start(
        data: &Path,
        origin: url::Url,
        zone: jiff::tz::TimeZone,
        computer: Option<String>,
    ) -> Result<Delivery> {
        let connect = send::connect(zone, send::server_name(computer, &origin));
        Delivery::with(data, origin, connect, Policy::default())
    }

    /// [`Delivery::start`] with the channels made by `connect` and the given policy, for tests.
    pub fn with(
        data: &Path,
        origin: url::Url,
        connect: Connect,
        policy: Policy,
    ) -> Result<Delivery> {
        let mut db = Control::open(data).context("opening the configuration for notifications")?;
        // The matcher starts empty, so no End comes for a Start from before: those may go.
        db.release_open_starts()
            .context("reading the record of notification deliveries")?;
        db.prune_deliveries(sw_control::now_us()?)
            .context("pruning the record of notification deliveries")?;
        db.prune_apple(sw_control::now_us()?)?;
        let secrets = FileSecrets::open(data).context("opening the private settings directory")?;
        let pending = db
            .pending_delivery_channels()
            .context("reading pending notification deliveries")?;
        let delivery = Delivery {
            inner: Arc::new(Inner {
                db: Mutex::new(db),
                secrets,
                apple: apple::Delivery::new(data),
                origin,
                own_origin: Default::default(),
                connect,
                policy,
                matcher: Mutex::new(None),
                received: AtomicU64::new(0),
                workers: Mutex::new(HashMap::new()),
                logged: Mutex::new(None),
                stopped: std::sync::atomic::AtomicBool::new(false),
                pruner: Mutex::new(None),
                gates: Mutex::new(HashMap::new()),
                camera_removals: tokio::sync::watch::channel(0).0,
                #[cfg(test)]
                pause: Mutex::new(None),
            }),
        };
        for channel in pending {
            delivery.inner.wake(&channel);
        }
        let pruner = tokio::spawn(prune_on_a_timer(Arc::downgrade(&delivery.inner)));
        *delivery
            .inner
            .pruner
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(pruner);
        delivery.inner.apple.start(Arc::downgrade(&delivery.inner));
        Ok(delivery)
    }

    /// Whom to tell when the push relay refuses an alert because this server has no Spywake+. The first one counts.
    pub fn set_plus_refused(&self, tell: Arc<dyn Fn() + Send + Sync>) {
        let _ = self.inner.apple.plus_refused.set(tell);
    }

    /// What to ask for the server's chosen spywake.me address, which links then lead to. The first one counts.
    pub fn set_own_origin(&self, own: OwnOrigin) {
        let _ = self.inner.own_origin.set(own);
    }

    /// Notices received so far.
    pub fn received(&self) -> u64 {
        self.inner.received.load(Ordering::Relaxed)
    }

    /// A channel for the analysis outputs to hand notices to, and the task that matches each one and queues its
    /// deliveries. Must run inside the server's tokio runtime.
    pub fn notices(&self) -> mpsc::Sender<IncidentNotice> {
        let (tx, mut rx) = mpsc::channel::<IncidentNotice>(CHANNEL);
        let inner = self.inner.clone();
        tokio::spawn(async move {
            while let Some(notice) = rx.recv().await {
                inner.received.fetch_add(1, Ordering::Relaxed);
                let matching = inner.clone();
                match tokio::task::spawn_blocking(move || matching.accept(&notice)).await {
                    Ok(channels) => {
                        for channel in channels {
                            inner.wake(&channel);
                        }
                    }
                    Err(_) => eprintln!("notifications: matching a notice stopped"),
                }
            }
        });
        tx
    }

    /// What `POST /v0/notification-channels/{id}/test` sends through: one attempt, not queued, not retried.
    pub fn test_hook(&self) -> sw_serve::NotifyTest {
        let inner = self.inner.clone();
        Arc::new(move |id: sw_api::Id| {
            let inner = inner.clone();
            Box::pin(async move {
                let reading = inner.clone();
                let channel = id.as_str().to_owned();
                let sender = tokio::task::spawn_blocking(move || reading.sender(&channel, None))
                    .await
                    .map_err(|_| sw_control::Error::Unavailable)?;
                let sender = match sender {
                    Ok(sender) => sender,
                    Err("channel_removed") => return Err(sw_control::Error::Rule("not_found")),
                    // Stopped before a send: nothing left the server.
                    Err(code) => {
                        return Ok(sw_serve::ChannelTestRun {
                            result: ChannelTestResult {
                                delivered: false,
                                status: None,
                                error: Some(code.into()),
                            },
                            attempted: false,
                        });
                    }
                };
                let now = sw_control::now_us()?;
                let result = inner
                    .send(&sender, send::test_notification(now).into())
                    .await;
                let result = match result {
                    Ok(d) => ChannelTestResult {
                        delivered: true,
                        // MQTT has no reply code: 0.
                        status: (d.status != 0).then_some(d.status),
                        error: None,
                    },
                    Err(e) => {
                        let (code, status) = policy::failure(&e);
                        ChannelTestResult {
                            delivered: false,
                            status,
                            error: Some(code),
                        }
                    }
                };
                Ok(sw_serve::ChannelTestRun {
                    result,
                    attempted: true,
                })
            })
        })
    }

    /// Account email uses the selected receiver directly, with the person's address in place of its usual To.
    pub fn account_mail_hook(&self) -> sw_serve::AccountMail {
        let inner = self.inner.clone();
        Arc::new(move |to, email| {
            let inner = inner.clone();
            Box::pin(async move {
                let channel = to.channel.clone();
                let sign_in = matches!(email, AccountEmail::SignedIn { .. });
                let result: sw_control::Result<()> = async {
                    let reading = inner.clone();
                    let sender = tokio::task::spawn_blocking(move || {
                        reading.sender(to.channel.as_str(), Some(to.email))
                    })
                    .await
                    .map_err(|_| sw_control::Error::Unavailable)?
                    .map_err(|_| sw_control::Error::Rule("account_email_unavailable"))?;
                    let message = Message::Account {
                        id: format!("account-{}", uuid::Uuid::new_v4()),
                        time_us: sw_control::now_us()?,
                        email,
                    };
                    inner
                        .send(&sender, message)
                        .await
                        .map_err(|_| sw_control::Error::Rule("account_email_failed"))?;
                    Ok(())
                }
                .await;
                if sign_in && let Err(error) = &result {
                    inner.log_once(format!(
                        "account sign-in notice via {} failed ({})",
                        channel.as_str(),
                        error.code().unwrap_or("unavailable")
                    ));
                }
                result
            })
        })
    }

    /// What a channel's removal takes before its commit: the channel's request gate, so no request through it starts
    /// meanwhile. Once the removal is committed, a request in flight is dropped and the channel's task wakes and ends
    /// at once, its sender with it.
    pub fn removal_hook(&self) -> sw_serve::ChannelRemoval {
        let inner = self.inner.clone();
        Arc::new(move |id: sw_api::Id| {
            let inner = inner.clone();
            Box::pin(async move {
                let channel = id.as_str().to_owned();
                let gate = inner.gate(&channel);
                // Counted before waiting, so an attempt about to start a request gives way.
                gate.removing.fetch_add(1, Ordering::SeqCst);
                let mut removal = Removal {
                    inner,
                    channel,
                    gate: gate.clone(),
                    held: None,
                };
                removal.held = Some(gate.in_flight.clone().lock_owned().await);
                sw_serve::RemovalGuard::new(move || removal.removed())
            })
        })
    }

    /// What a camera's removal takes before its commit: it counts itself, so an attempt on
    /// any channel about to start a request gives way, and takes every channel's request gate, so no request is
    /// between its last checks and its start. Once the removal is committed (or refused) the gates are let go and the
    /// attempts that gave way read their queues again, where a delivery of the removed camera is gone. A request
    /// already in flight is not dropped: it may finish, and its outcome finds no row to record.
    pub fn camera_removal_hook(&self) -> sw_serve::removal::CameraRemoval {
        let inner = self.inner.clone();
        Arc::new(move || {
            let inner = inner.clone();
            Box::pin(async move {
                // Counted before waiting, so an attempt about to start a request gives way.
                inner.camera_removals.send_modify(|n| *n += 1);
                let counted = CameraRemovalCount(inner.clone());
                let mut channels: Vec<String> = inner.lock_workers().keys().cloned().collect();
                channels.extend(inner.lock_gates().keys().cloned());
                channels.sort();
                channels.dedup();
                let mut held = Vec::with_capacity(channels.len());
                for channel in channels {
                    let gate = inner.gate(&channel);
                    held.push(gate.in_flight.clone().lock_owned().await);
                }
                sw_serve::RemovalGuard::new(move || {
                    drop(held);
                    drop(counted);
                })
            })
        })
    }

    /// Stops every channel's task at the server's stop; what they had in flight stays pending.
    pub fn stop(&self) {
        let workers = self.inner.lock_workers();
        self.inner.stopped.store(true, Ordering::SeqCst);
        for worker in workers.values() {
            worker.task.abort();
        }
        drop(workers);
        self.inner.apple.stop();
        if let Some(pruner) = self
            .inner
            .pruner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            pruner.abort();
        }
    }
}

impl Inner {
    fn lock_workers(&self) -> std::sync::MutexGuard<'_, HashMap<String, Worker>> {
        self.workers.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_gates(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<Gate>>> {
        self.gates.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A channel's request gate, made when it has none.
    fn gate(&self, channel: &str) -> Arc<Gate> {
        self.lock_gates()
            .entry(channel.to_owned())
            .or_default()
            .clone()
    }

    /// Starts one request of `d` under its channel's gate: only while no removal of the channel waits, and only after
    /// checking, immediately before, that the delivery is still due (pending for the same receiver) and within its
    /// bounds with `made` attempts made. A removal that commits while the request is in flight drops it.
    async fn request(
        self: &Arc<Self>,
        channel: &str,
        d: &Queued,
        made: u32,
        sender: &Sender,
        n: Notification,
    ) -> Request {
        let gate = self.gate(channel);
        let mut in_flight = gate.in_flight.clone().lock_owned().await;
        if gate.removing.load(Ordering::SeqCst) > 0 {
            return Request::GaveWay;
        }
        if *self.camera_removals.borrow() > 0 {
            drop(in_flight);
            self.camera_removals_done().await;
            return Request::GaveWay;
        }
        if !self.still_due(d).await {
            return Request::NotDue("receiver_changed");
        }
        if !self.within_bounds(d, made) {
            return Request::NotDue("expired");
        }
        #[cfg(test)]
        self.paused().await;
        // A removal that began during the checks goes first.
        if gate.removing.load(Ordering::SeqCst) > 0 {
            return Request::GaveWay;
        }
        if *self.camera_removals.borrow() > 0 {
            drop(in_flight);
            self.camera_removals_done().await;
            return Request::GaveWay;
        }
        let (stop, stopped) = oneshot::channel();
        *in_flight = Some(stop);
        drop(in_flight);
        tokio::select! {
            biased;
            _ = stopped => Request::Dropped,
            result = self.send(sender, n.into()) => Request::Answered(result),
        }
    }

    /// Waits until no camera removal waits for the gates or holds them.
    async fn camera_removals_done(&self) {
        let mut done = self.camera_removals.subscribe();
        let _ = done.wait_for(|n| *n == 0).await;
    }

    #[cfg(test)]
    async fn paused(&self) {
        let pause = self.pause.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(Pause { reached, go }) = pause {
            let _ = reached.send(());
            let _ = go.await;
        }
    }

    fn log_once(&self, message: String) {
        let mut logged = self.logged.lock().unwrap_or_else(|e| e.into_inner());
        if logged.as_ref() != Some(&message) {
            eprintln!("notifications: {message}");
            *logged = Some(message);
        }
    }

    /// Wakes a channel's task, starting it if the channel has none yet.
    fn wake(self: &Arc<Self>, channel: &str) {
        let mut workers = self.lock_workers();
        if self.stopped.load(Ordering::SeqCst) {
            return;
        }
        let worker = workers.entry(channel.to_owned()).or_insert_with(|| {
            let wake = Arc::new(Notify::new());
            let task = tokio::spawn(self.clone().work(channel.to_owned(), wake.clone()));
            Worker { wake, task }
        });
        worker.wake.notify_one();
    }

    /// Matches a notice and queues its deliveries; returns the channels that got one.
    fn accept(&self, notice: &IncidentNotice) -> Vec<String> {
        match self.try_accept(notice) {
            Ok(channels) => channels,
            Err(error) => {
                self.log_once(format!(
                    "a notice could not be matched or queued: {error:#}"
                ));
                vec![]
            }
        }
    }

    fn try_accept(&self, notice: &IncidentNotice) -> Result<Vec<String>> {
        let mut db = self.db.lock().unwrap_or_else(|e| e.into_inner());
        let stored = db.notification_rules()?;
        let mut rules = Vec::with_capacity(stored.len());
        for (id, rule) in &stored {
            rules.push(to_match(id.as_str(), rule)?);
        }
        // The mode at the moment the notice is about. One that can't be read is not known, and then the alert is sent.
        let mode = if rules.iter().all(|rule| rule.modes.is_empty()) {
            None
        } else {
            match db.mode_history() {
                Ok(history) => Some(to_mode(history.live(notice.moment_us()))),
                Err(_) => {
                    self.log_once(
                        "Home or Away could not be read; every rule is taken to work".into(),
                    );
                    None
                }
            }
        };
        let matched = {
            let mut matcher = self.matcher.lock().unwrap_or_else(|e| e.into_inner());
            match matcher.as_mut() {
                Some(m) => m.set_rules(rules)?,
                None => *matcher = Some(Matcher::new(rules)?),
            }
            match matcher.as_mut() {
                Some(m) => m.matches_in(notice, mode),
                None => vec![],
            }
        };
        if matched.is_empty() {
            return Ok(vec![]);
        }
        let own = self.own_origin.get().and_then(|own| own());
        let notification = sw_rules::notification(notice, own.as_ref().unwrap_or(&self.origin));
        let (text, image) = send::store(&notification);
        let now = sw_control::now_us()?;
        let incident = notice.incident.hyphenated().to_string();
        let phase = match notice.phase {
            NoticePhase::Start
            | NoticePhase::Reached
            | NoticePhase::Named
            | NoticePhase::Turned => "start",
            NoticePhase::End => "end",
        };
        let mut channels = Vec::new();
        let bounded = |text: &str, limit| {
            text.chars()
                .filter(|ch| !ch.is_control())
                .take(limit)
                .collect::<String>()
        };
        let apple_camera = bounded(&notice.camera_name, 48);
        let apple_class = bounded(apple::class(notice), 24);
        let apple_description = bounded(&sw_rules::description(notice), 80);
        let apple_event = sw_control::apple_push::Event {
            camera_id: &notice.camera_id,
            camera_name: &apple_camera,
            class: &apple_class,
            description: &apple_description,
            incident_id: &incident,
            start_us: notice.start_us,
            phase,
            reached_us: notice.reached_us,
            // The channels leave out a picture of another type, and so do the devices.
            picture: notice
                .snapshot
                .as_ref()
                .filter(|_| notification.image.is_some())
                .map(|image| sw_control::apple_push::Picture {
                    snapshot: image.snapshot,
                    subject: image.subject,
                }),
        };
        for rule_id in matched {
            let Some((_, rule)) = stored.iter().find(|(id, _)| id.as_str() == rule_id) else {
                continue;
            };
            if let Some(recipients) = rule
                .apple_devices
                .as_ref()
                .filter(|r| !r.account_ids.is_empty())
            {
                let queued = self
                    .apple
                    .keys()
                    .and_then(|keys| db.queue_apple(keys, &rule_id, recipients, &apple_event));
                if queued.is_ok() {
                    self.apple.wake.notify_one();
                } else {
                    self.log_once("an Apple notification could not be queued".into());
                }
            }
            if notice.phase == NoticePhase::End && (!rule.send_end || rule.channel_ids.is_empty()) {
                // A start kept too long costs one record until the restart; the other rules still get their end.
                if db.release_starts(&rule_id, &incident, now).is_err() {
                    self.log_once("a finished notification could not be let go".into());
                }
                continue;
            }
            let mut deliveries = Vec::with_capacity(rule.channel_ids.len());
            for channel in &rule.channel_ids {
                deliveries.push(NewDelivery {
                    rule_id: &rule_id,
                    channel_id: channel.as_str(),
                    incident_id: &incident,
                    phase,
                    created_us: now,
                    notification: &text,
                    image: image.as_ref(),
                });
            }
            for (delivery, admission) in deliveries
                .iter()
                .zip(db.queue_rule_deliveries(&deliveries)?)
            {
                match admission {
                    Admission::Queued(_) => channels.push(delivery.channel_id.to_owned()),
                    Admission::Refused("queue_full") => self.log_once(
                        "the delivery queue is full; a notification was not queued".into(),
                    ),
                    Admission::Refused(_) => {}
                }
            }
        }
        Ok(channels)
    }

    /// The sender of a channel, made from its stored settings, with the (receiver generation, reference) it was made
    /// from.
    /// Whether another request for `d`, after `made` attempts, keeps to the attempt bound and the age limit now.
    fn within_bounds(&self, d: &Queued, made: u32) -> bool {
        let now = sw_control::now_us().unwrap_or(i64::MAX);
        made < self.policy.max_attempts && now <= d.created_us.saturating_add(self.policy.expiry_us)
    }

    /// Whether `d` may still be sent: [`Control::still_due`] for the generation its sender was made from (the attempt
    /// already checked that it is `d`'s). An unreadable database is read again after a pause rather than guessed.
    async fn still_due(self: &Arc<Self>, d: &Queued) -> bool {
        let (sequence, generation) = (d.sequence, d.generation);
        loop {
            if let Some(due) = self
                .blocking(move |db| db.still_due(sequence, generation))
                .await
            {
                return due;
            }
            self.log_once(format!(
                "delivery {sequence} could not be checked before sending; trying again"
            ));
            tokio::time::sleep(DATABASE_PAUSE).await;
        }
    }

    /// A new sender for the channel as it is now, for `recipient` in place of its own when given.
    fn sender(
        &self,
        channel: &str,
        recipient: Option<String>,
    ) -> std::result::Result<Sender, &'static str> {
        let (kind, key) = self.receiver(channel)?;
        self.make_sender(kind, &key, recipient)
    }

    /// The channel's type, and the key of the sender its settings make.
    fn receiver(
        &self,
        channel: &str,
    ) -> std::result::Result<(sw_api::ChannelType, SenderKey), &'static str> {
        let db = self.db.lock().unwrap_or_else(|e| e.into_inner());
        let stored = db
            .notification_channel(channel)
            .map_err(|_| "channel_invalid")?
            .ok_or("channel_removed")?;
        let time_format = db.time_format().map_err(|_| "channel_invalid")?;
        let reference = stored.reference.ok_or("channel_invalid")?;
        Ok((
            stored.channel.channel_type,
            (stored.generation, reference, time_format),
        ))
    }

    fn make_sender(
        &self,
        kind: sw_api::ChannelType,
        (_, reference, time_format): &SenderKey,
        recipient: Option<String>,
    ) -> std::result::Result<Sender, &'static str> {
        let mut text = self
            .secrets
            .get_channel(reference)
            .map_err(|_| "channel_invalid")?;
        if let Some(email) = recipient {
            if !matches!(kind, sw_api::ChannelType::Email) {
                return Err("channel_invalid");
            }
            text = send::account_recipient(&text, email)?;
        }
        (self.connect)(kind, &text, *time_format)
    }

    /// One attempt, bounded by the policy's timeout.
    async fn send(
        &self,
        sender: &Sender,
        message: Message,
    ) -> std::result::Result<Delivered, SendError> {
        match tokio::time::timeout(self.policy.send_timeout, sender(message)).await {
            Ok(result) => result,
            Err(_) => Err(SendError::Retryable {
                reason: sw_notify::Reason::Timeout,
                retry_after: None,
            }),
        }
    }

    async fn blocking<T: Send + 'static>(
        self: &Arc<Self>,
        f: impl FnOnce(&mut Control) -> sw_control::Result<T> + Send + 'static,
    ) -> Option<T> {
        let inner = self.clone();
        let result = tokio::task::spawn_blocking(move || {
            f(&mut inner.db.lock().unwrap_or_else(|e| e.into_inner()))
        })
        .await;
        match result {
            Ok(Ok(value)) => Some(value),
            _ => None,
        }
    }

    /// A channel's task: sends its pending deliveries in order, each when it is due.
    async fn work(self: Arc<Self>, channel: String, wake: Arc<Notify>) {
        let mut cached: Option<(Sender, SenderKey)> = None;
        loop {
            let reading = channel.clone();
            let Some(next) = self.blocking(move |db| db.next_delivery(&reading)).await else {
                self.log_once(format!(
                    "the delivery queue of channel {channel} could not be read"
                ));
                tokio::time::sleep(DATABASE_PAUSE).await;
                continue;
            };
            let Some(d) = next else {
                // A removed channel's task ends now, and its sender with it: removal wakes it (`removal_hook`).
                let reading = channel.clone();
                let removed = self
                    .blocking(move |db| db.notification_channel(&reading).map(|c| c.is_none()))
                    .await;
                if removed == Some(true) {
                    drop(cached.take());
                    self.retire(&channel, &wake).await;
                    return;
                }
                // A wake that came since the read left a permit, so this returns at once.
                if tokio::time::timeout(self.policy.idle_after, wake.notified())
                    .await
                    .is_ok()
                {
                    continue;
                }
                self.retire(&channel, &wake).await;
                return;
            };
            let now = sw_control::now_us().unwrap_or(d.next_at_us);
            if d.next_at_us > now {
                let wait = std::time::Duration::from_micros((d.next_at_us - now) as u64);
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {}
                    _ = wake.notified() => {}
                }
                continue;
            }
            let outcome = if d.start_state.as_deref() == Some("pending") {
                // Its Start is still waiting (on another channel's order): look again shortly.
                tokio::select! {
                    _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
                    _ = wake.notified() => {}
                }
                continue;
            } else if d.start_state.as_deref().is_some_and(|s| s != "delivered") {
                // An End whose Start never reached the receiver is not sent.
                (
                    d.attempts,
                    Outcome::Failed {
                        status: None,
                        error: "start_not_delivered".into(),
                    },
                )
            } else if now > d.created_us.saturating_add(self.policy.expiry_us) {
                (
                    d.attempts,
                    Outcome::Failed {
                        status: None,
                        error: "expired".into(),
                    },
                )
            } else if d.auth_refused {
                (
                    d.attempts,
                    Outcome::Failed {
                        status: None,
                        error: "auth".into(),
                    },
                )
            } else {
                match self.attempt(&channel, &d, &mut cached).await {
                    Some(outcome) => outcome,
                    // It gave way to the channel's removal: read the queue again once the removal has decided.
                    None => continue,
                }
            };
            if let (
                attempts,
                Outcome::Failed { status, error } | Outcome::Retry { status, error, .. },
            ) = &outcome
            {
                let status = status.map(|s| format!(" ({s})")).unwrap_or_default();
                eprintln!(
                    "notification delivery {} through channel {channel}, attempt {attempts}: {error}{status}",
                    d.sequence
                );
            }
            let (attempts, outcome) = outcome;
            let sequence = d.sequence;
            let generation = d.generation;
            let refused = attempts > d.attempts
                && matches!(&outcome, Outcome::Failed { error, .. } if error == "auth");
            let finished = sw_control::now_us().unwrap_or(now);
            // The outcome is saved before anything else is sent, so a delivery is never sent again for want of its
            // record.
            loop {
                let saving = outcome.clone();
                let login = refused.then(|| channel.clone());
                if self
                    .blocking(move |db| {
                        let login = login.as_deref().map(|id| (id, generation));
                        db.record_delivery(sequence, attempts, finished, &saving, login)
                    })
                    .await
                    .is_some()
                {
                    break;
                }
                self.log_once(format!(
                    "the outcome of delivery {sequence} could not be recorded; trying again"
                ));
                tokio::time::sleep(DATABASE_PAUSE).await;
            }
        }
    }

    /// Ends an idle channel's task: it leaves the map, so the next wake starts a new one, and its `sw-notify` channel
    /// goes with it. A delivery queued just before it left woke this task, not a new one, so the queue is read once
    /// more after leaving, and a new task is started for anything found.
    async fn retire(self: &Arc<Self>, channel: &str, wake: &Arc<Notify>) {
        {
            let mut workers = self.lock_workers();
            if workers
                .get(channel)
                .is_some_and(|w| Arc::ptr_eq(&w.wake, wake))
            {
                workers.remove(channel);
            }
        }
        let reading = channel.to_owned();
        let left = self.blocking(move |db| db.next_delivery(&reading)).await;
        // Unreadable counts as something left: a new task keeps trying.
        if !matches!(left, Some(None)) {
            self.wake(channel);
        }
    }

    /// One attempt of a due delivery (two when the channel refuses its picture as too large): the attempts made in all
    /// and the outcome, or `None` when it gave way to the channel's removal and nothing is to be recorded.
    async fn attempt(
        self: &Arc<Self>,
        channel: &str,
        d: &Queued,
        cached: &mut Option<(Sender, SenderKey)>,
    ) -> Option<(u32, Outcome)> {
        let failed = |error: &str| Outcome::Failed {
            status: None,
            error: error.into(),
        };
        let reading = self.clone();
        let (name, generation, last) = (channel.to_owned(), d.generation, cached.take());
        let made = tokio::task::spawn_blocking(move || {
            let (kind, key) = reading.receiver(&name)?;
            // The receiver changed after this delivery was read: it was cancelled with the change and is not sent to
            // the new one.
            if key.0 != generation {
                return Err("receiver_changed");
            }
            // The same settings as last time: keep the channel already made (and its connections).
            match last {
                Some((sender, k)) if k == key => Ok((sender, key)),
                _ => Ok((reading.make_sender(kind, &key, None)?, key)),
            }
        })
        .await;
        let sender = match made {
            Ok(Ok(made)) => cached.insert(made).0.clone(),
            Ok(Err(code)) => return Some((d.attempts, failed(code))),
            Err(_) => return Some((d.attempts, failed("channel_invalid"))),
        };
        let Some(notification) = send::load(&d.notification, d.image.as_ref()) else {
            return Some((d.attempts, failed("invalid")));
        };
        let mut attempts = d.attempts.saturating_add(1);
        let mut picture = match (notification.image.is_some(), d.picture_dropped) {
            (true, _) => Picture::Attached,
            (false, true) => Picture::Dropped,
            (false, false) => Picture::None,
        };
        let mut bare = notification.clone();
        bare.image = None;
        // Checked immediately before each request, under the channel's gate: an edit or a removal may have cancelled
        // the delivery meanwhile, and making the sender may have taken it past its age limit.
        let mut result = match self
            .request(channel, d, d.attempts, &sender, notification)
            .await
        {
            Request::Answered(result) => result,
            Request::NotDue(code) => return Some((d.attempts, failed(code))),
            Request::GaveWay => return None,
            Request::Dropped => return Some((attempts, failed("channel_removed"))),
        };
        // The resend without the picture is an attempt like any other: within the attempt bound and the age limit.
        if picture == Picture::Attached && policy::too_large(&result) {
            match self.request(channel, d, attempts, &sender, bare).await {
                Request::Answered(resent) => {
                    attempts = attempts.saturating_add(1);
                    picture = Picture::Dropped;
                    result = resent;
                }
                // Past its bounds: the refusal stands.
                Request::NotDue("expired") => {}
                Request::NotDue(code) => return Some((attempts, failed(code))),
                Request::GaveWay => return None,
                Request::Dropped => {
                    return Some((attempts.saturating_add(1), failed("channel_removed")));
                }
            }
        }
        let now = sw_control::now_us().unwrap_or(d.next_at_us);
        Some((
            attempts,
            policy::outcome(&self.policy, attempts, d.created_us, now, &result, picture),
        ))
    }
}
