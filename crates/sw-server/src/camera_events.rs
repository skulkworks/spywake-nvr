//! Per-camera ONVIF PullPoint event subscribers.
//!
//! Each enabled camera with `camera_events` set to `observe`, `incidents` or `hint` has one
//! background task that owns its subscription, grouping state, timers, pending terminal writes and
//! open incidents, completely off the recording path.
//!
//! Safety rules:
//! - One subscription attempt per camera per server run: prove the login with a short request first
//!   (never a long pull as the first credentialed exchange), then create one subscription.
//! - On any refusal, ambiguous reply, unsupported response, or lost subscription, stop for that
//!   camera with `"Camera events stopped: <reason>"` in its status and do not retry automatically.
//!   Turning `camera_events` `off` and back on (or restarting the server, or running
//!   `spywake camera retry <id>`) is the only retry.
//! - All logins go through the shared `CameraAuth` gate looked up by the camera's login
//!   fingerprint (`auth_config`); definite refusals are counted synchronously before any
//!   cancellable wait; the gate is never held across a long pull.
//! - Leases are accepted up to 10 minutes, renewed before expiry, and unsubscribed on stop or
//!   shutdown; a restart waits out the saved lease end before creating a new subscription.
use crate::secrets::SecretStore;
use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use sw_analysis_store::{AnalysisStore, ImageRoot, IncidentRow, NewRun, RunKind};
use sw_api::{
    CameraEventTopicMapping, CameraEventsHealth, CameraEventsHealthState, CameraEventsMode, Id,
    Incident, TimeUs,
};
use sw_control::{AnalysisChange, CameraEventsPlan, Control, Credential, events_endpoint_key};
use sw_incident::camera::{
    CameraCloseReason, CameraIncidentEvent, CameraIncidentState, CameraIncidents, CameraSignal,
};
use sw_ingest::{CameraAuth, OwnedAttempt, Suspended};
use sw_serve::sw_camera::events::{
    CameraEventKind, EventSendHooks, EventSignal, EventsClient, HookFuture, ItemLabel,
    ItemValueState, LoginAttemptGuard, MAX_SUB_LEASE, MIN_PULL_EXCHANGE, MIN_PULL_SOAP, MapOutcome,
    PULL_HTTP_SLACK, PullBatch, SHORT_REQUEST_BUDGET, TopicLabel, TopicLabeler, TopicMap,
    TopicOverride, UnsubscribeHandle, event_time_us,
};
use sw_serve::sw_camera::{Error as CameraError, Login};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use url::Url;
use uuid::Uuid;

/// Maximum PullMessages long-poll timeout requested from the camera.
const MAX_PULL_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum messages requested per PullMessages call.
const PULL_LIMIT: u32 = 32;
/// Initial and renewed PullPoint termination lifetime requested from the camera.
const SUB_LIFETIME: Duration = Duration::from_secs(60);
/// Maximum time allowed for an Unsubscribe call on stop or shutdown.
const UNSUB_TIMEOUT: Duration = Duration::from_secs(2);
/// Extra safety margin added to write-ahead `lease_until` reservations (30 seconds).
const LEASE_SAFETY_MARGIN: Duration = Duration::from_secs(30);
/// Maximum time [`CameraEventsManager::finish`] waits for workers to unsubscribe and close open incidents.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(3);
/// Minimum interval between `PullMessages` starts in every mode (time inside the pull counts).
const MIN_PULL_INTERVAL: Duration = Duration::from_secs(1);
/// Cap on distinct unmapped topic keys tracked in per-camera diagnostics.
const MAX_UNMAPPED_TOPICS: usize = 256;
/// Maximum number of distinct item labels tracked per topic in diagnostics.
const MAX_DIAG_ITEMS_PER_TOPIC: usize = 64;

/// Outcome of delivering a wake hint to analysis cadence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HintDelivery {
    /// Hint arrived inside the boost window and was accepted by analysis cadence.
    Applied,
    /// Hint event time was already past the boost window and was not applied.
    Late,
    /// Analysis is not running for this camera.
    Inactive,
}

/// Callback forwarding a wake hint `(camera_id, at_us, now_us)` to the analysis runtime.
pub type HintCallback = Arc<dyn Fn(&str, i64, i64) -> HintDelivery + Send + Sync>;

/// Planned next operation for an active PullPoint subscription, budgeting the whole HTTP exchange
/// against the lease's expiry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LeasePlan {
    Pull {
        soap_timeout: Duration,
        exchange_budget: Duration,
    },
    Renew {
        exchange_budget: Duration,
    },
    Unusable,
}

/// Plan the next subscription step for nominal `lease` and `remaining` time left.
pub(crate) fn lease_pull_plan(
    lease: Duration,
    remaining: Duration,
    just_renewed: bool,
) -> LeasePlan {
    let slack = PULL_HTTP_SLACK;
    if lease >= Duration::from_secs(15) {
        let max_exchange = (lease / 3).min(MAX_PULL_TIMEOUT + slack);
        let renew_budget = SHORT_REQUEST_BUDGET;
        let renew_margin = max_exchange
            .saturating_mul(2)
            .saturating_add(Duration::from_secs(1))
            .min(lease.saturating_sub(Duration::from_secs(1)));
        if remaining <= renew_margin {
            return if just_renewed {
                LeasePlan::Unusable
            } else {
                LeasePlan::Renew {
                    exchange_budget: renew_budget.min(remaining.max(Duration::from_millis(200))),
                }
            };
        }
        let avail = remaining.saturating_sub(renew_budget + Duration::from_secs(1));
        let exchange_budget = max_exchange.min(avail);
        if exchange_budget < MIN_PULL_EXCHANGE {
            return if just_renewed {
                LeasePlan::Unusable
            } else {
                LeasePlan::Renew {
                    exchange_budget: renew_budget.min(remaining.max(Duration::from_millis(200))),
                }
            };
        }
        let soap_timeout = exchange_budget
            .saturating_sub(slack)
            .clamp(MIN_PULL_SOAP, MAX_PULL_TIMEOUT);
        LeasePlan::Pull {
            soap_timeout,
            exchange_budget: soap_timeout + slack,
        }
    } else if lease >= Duration::from_millis(5500) {
        let renew_budget = Duration::from_secs(2);
        let renew_margin = Duration::from_secs(3);
        let max_exchange = lease
            .saturating_sub(renew_margin)
            .min(Duration::from_secs(4));
        if remaining <= renew_margin {
            return if just_renewed {
                LeasePlan::Unusable
            } else {
                LeasePlan::Renew {
                    exchange_budget: renew_budget.min(remaining.max(Duration::from_millis(200))),
                }
            };
        }
        let avail = remaining.saturating_sub(renew_budget + Duration::from_millis(200));
        let exchange_budget = max_exchange.min(avail);
        if exchange_budget < MIN_PULL_EXCHANGE {
            return if just_renewed {
                LeasePlan::Unusable
            } else {
                LeasePlan::Renew {
                    exchange_budget: renew_budget.min(remaining.max(Duration::from_millis(200))),
                }
            };
        }
        let soap_timeout = exchange_budget
            .saturating_sub(slack)
            .clamp(MIN_PULL_SOAP, MAX_PULL_TIMEOUT);
        LeasePlan::Pull {
            soap_timeout,
            exchange_budget: soap_timeout + slack,
        }
    } else if !just_renewed && remaining >= Duration::from_millis(200) {
        LeasePlan::Renew {
            exchange_budget: remaining,
        }
    } else {
        LeasePlan::Unusable
    }
}

/// Apply pull pacing: sleep up to `pace_wait` before the next pull, unless sleeping would eat into
/// the renewal margin — in which case renew immediately instead of waiting.
fn paced_pull_plan(
    lease: Duration,
    remaining: Duration,
    just_renewed: bool,
    pace_wait: Duration,
) -> (Duration, LeasePlan) {
    let plan_now = lease_pull_plan(lease, remaining, just_renewed);
    if pace_wait.is_zero() || !matches!(plan_now, LeasePlan::Pull { .. }) {
        return (Duration::ZERO, plan_now);
    }
    let plan_after = lease_pull_plan(lease, remaining.saturating_sub(pace_wait), just_renewed);
    if matches!(plan_after, LeasePlan::Pull { .. }) {
        (pace_wait, plan_after)
    } else {
        (Duration::ZERO, plan_after)
    }
}

/// Maps an error from camera discovery or subscription operations into a health state and
/// `"Camera events stopped: <reason>"` status message.
fn stop_status(err: &CameraError, gate_refused: bool) -> (CameraEventsHealthState, &'static str) {
    use CameraEventsHealthState::{AuthFailed, NotSupported, Retrying};
    let (state, reason) = match err {
        CameraError::NoCredential => (AuthFailed, "login needed"),
        CameraError::PullAuthUnproven => (AuthFailed, "the camera can't confirm the login first"),
        CameraError::Refused => (AuthFailed, "login refused"),
        CameraError::Locked => (AuthFailed, "account locked"),
        CameraError::BasicOnly => (AuthFailed, "basic auth only"),
        CameraError::LoginUnknown => (
            if gate_refused { AuthFailed } else { Retrying },
            "ambiguous login reply",
        ),
        CameraError::TopicsTooLarge => (NotSupported, "topics too large"),
        CameraError::Unsupported => (NotSupported, "events not supported"),
        CameraError::Expired => (Retrying, "subscription expired"),
        CameraError::Temporary => (Retrying, "temporary error"),
        CameraError::Offline => (Retrying, "camera unreachable"),
        CameraError::Protocol => (Retrying, "invalid reply"),
        CameraError::Storage => (Retrying, "storage error"),
        _ => (Retrying, "unexpected error"),
    };
    let (state, reason) = if gate_refused && state != AuthFailed {
        (AuthFailed, "login refused")
    } else {
        (state, reason)
    };
    let msg = match reason {
        "login needed" => "Camera events stopped: login needed",
        "the camera can't confirm the login first" => {
            "Camera events stopped: the camera can't confirm the login first"
        }
        "login refused" => "Camera events stopped: login refused",
        "account locked" => "Camera events stopped: account locked",
        "basic auth only" => "Camera events stopped: basic auth only",
        "ambiguous login reply" => "Camera events stopped: ambiguous login reply",
        "topics too large" => "Camera events stopped: topics too large",
        "events not supported" => "Camera events stopped: events not supported",
        "subscription expired" => "Camera events stopped: subscription expired",
        "temporary error" => "Camera events stopped: temporary error",
        "camera unreachable" => "Camera events stopped: camera unreachable",
        "invalid reply" => "Camera events stopped: invalid reply",
        "storage error" => "Camera events stopped: storage error",
        _ => "Camera events stopped: unexpected error",
    };
    (state, msg)
}

/// Fixed per-item state counts (no received value is ever printed or stored, integers included).
#[derive(Clone, Debug, Default, serde::Serialize)]
struct ItemStateCounts {
    on: u64,
    off: u64,
    other: u64,
}

impl ItemStateCounts {
    fn note(&mut self, state: ItemValueState) {
        match state {
            ItemValueState::On => self.on = self.on.saturating_add(1),
            ItemValueState::Off => self.off = self.off.saturating_add(1),
            ItemValueState::Other => self.other = self.other.saturating_add(1),
        }
    }
}

/// Per-topic diagnostic summary (configured label in `topics` or opaque alias in `unknown_topics`).
#[derive(Clone, Debug, Default, serde::Serialize)]
struct TopicDiag {
    mapping: String,
    count: u64,
    items: BTreeMap<String, ItemStateCounts>,
    items_overflow: u64,
}

impl TopicDiag {
    fn note_items(&mut self, items: &[(ItemLabel, ItemValueState)]) {
        for (item_label, state) in items {
            let key = match item_label {
                ItemLabel::Declared(name) => name.clone(),
                ItemLabel::Alias(id) => ItemLabel::alias_name(*id),
                ItemLabel::Overflow => {
                    self.items_overflow = self.items_overflow.saturating_add(1);
                    continue;
                }
            };
            if let Some(counts) = self.items.get_mut(&key) {
                counts.note(*state);
            } else if self.items.len() < MAX_DIAG_ITEMS_PER_TOPIC {
                let mut counts = ItemStateCounts::default();
                counts.note(*state);
                self.items.insert(key, counts);
            } else {
                self.items_overflow = self.items_overflow.saturating_add(1);
            }
        }
    }
}

/// Shared health and diagnostic counters for one camera's event subscriber.
struct CameraSlot {
    health: Mutex<CameraEventsHealth>,
    mode: Mutex<CameraEventsMode>,
    offers_events: Mutex<Option<bool>>,
    topic_set: Mutex<BTreeMap<String, String>>,
    unknown_topic_set: Mutex<Vec<String>>,
    topics: Mutex<BTreeMap<String, TopicDiag>>,
    unknown_topics: Mutex<BTreeMap<String, TopicDiag>>,
    hints: AtomicU64,
    late_hints: AtomicU64,
    malformed: AtomicU64,
    malformed_replies: AtomicU64,
    partial_batches: AtomicU64,
    overflow: AtomicU64,
    topics_over_limit: AtomicBool,
    unmapped: Mutex<BTreeMap<String, u64>>,
}

impl Default for CameraSlot {
    fn default() -> Self {
        Self {
            health: Mutex::new(CameraEventsHealth {
                state: CameraEventsHealthState::Off,
                error: None,
            }),
            mode: Mutex::new(CameraEventsMode::Off),
            offers_events: Mutex::new(None),
            topic_set: Mutex::new(BTreeMap::new()),
            unknown_topic_set: Mutex::new(Vec::new()),
            topics: Mutex::new(BTreeMap::new()),
            unknown_topics: Mutex::new(BTreeMap::new()),
            hints: AtomicU64::new(0),
            late_hints: AtomicU64::new(0),
            malformed: AtomicU64::new(0),
            malformed_replies: AtomicU64::new(0),
            partial_batches: AtomicU64::new(0),
            overflow: AtomicU64::new(0),
            topics_over_limit: AtomicBool::new(false),
            unmapped: Mutex::new(BTreeMap::new()),
        }
    }
}

impl CameraSlot {
    fn set_health(&self, state: CameraEventsHealthState, error: Option<&'static str>) {
        let mut h = self.health.lock().unwrap_or_else(|e| e.into_inner());
        h.state = state;
        h.error = error.map(str::to_owned);
    }

    fn set_mode(&self, mode: CameraEventsMode) {
        *self.mode.lock().unwrap_or_else(|e| e.into_inner()) = mode;
    }

    fn set_offers_events(&self, offers: Option<bool>) {
        *self.offers_events.lock().unwrap_or_else(|e| e.into_inner()) = offers;
    }

    fn set_topic_set(&self, entries: Vec<(TopicLabel, String)>) {
        let mut configured = BTreeMap::new();
        let mut unknown = BTreeSet::new();
        for (label, mapping) in entries {
            match label {
                TopicLabel::Configured(name) => {
                    if configured.contains_key(&name) || configured.len() < MAX_UNMAPPED_TOPICS {
                        configured.insert(name, mapping);
                    } else {
                        self.topics_over_limit.store(true, Ordering::Relaxed);
                    }
                }
                TopicLabel::Alias(id) => {
                    let alias = TopicLabel::alias_name(id);
                    if unknown.contains(&alias) || unknown.len() < MAX_UNMAPPED_TOPICS {
                        unknown.insert(alias);
                    } else {
                        self.topics_over_limit.store(true, Ordering::Relaxed);
                    }
                }
                TopicLabel::Overflow => {
                    self.topics_over_limit.store(true, Ordering::Relaxed);
                }
            }
        }
        *self.topic_set.lock().unwrap_or_else(|e| e.into_inner()) = configured;
        *self
            .unknown_topic_set
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = unknown.into_iter().collect();
    }

    fn reset_observations(&self) {
        self.set_offers_events(None);
        self.topic_set
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.unknown_topic_set
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.topics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.unknown_topics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.partial_batches.store(0, Ordering::Relaxed);
        self.overflow.store(0, Ordering::Relaxed);
        self.topics_over_limit.store(false, Ordering::Relaxed);
        self.unmapped
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    fn health(&self) -> CameraEventsHealth {
        self.health
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn note_unmapped(&self, label: TopicLabel) {
        let alias = match label {
            TopicLabel::Alias(id) => TopicLabel::alias_name(id),
            TopicLabel::Overflow => {
                self.topics_over_limit.store(true, Ordering::Relaxed);
                return;
            }
            TopicLabel::Configured(_) => return,
        };
        let mut map = self.unmapped.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = map.get_mut(&alias) {
            *count = count.saturating_add(1);
        } else if map.len() < MAX_UNMAPPED_TOPICS {
            map.insert(alias, 1);
        } else {
            self.topics_over_limit.store(true, Ordering::Relaxed);
        }
    }

    fn note_received(
        &self,
        topic_label: TopicLabel,
        mapping: &str,
        items: &[(ItemLabel, ItemValueState)],
    ) -> bool {
        let (target_mutex, key) = match topic_label {
            TopicLabel::Configured(name) => (&self.topics, name),
            TopicLabel::Alias(id) => (&self.unknown_topics, TopicLabel::alias_name(id)),
            TopicLabel::Overflow => {
                self.overflow.fetch_add(1, Ordering::Relaxed);
                self.topics_over_limit.store(true, Ordering::Relaxed);
                return false;
            }
        };
        let mut map = target_mutex.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = map.get_mut(&key) {
            entry.mapping = mapping.to_owned();
            entry.count = entry.count.saturating_add(1);
            entry.note_items(items);
            true
        } else if map.len() < MAX_UNMAPPED_TOPICS {
            let mut entry = TopicDiag {
                mapping: mapping.to_owned(),
                count: 1,
                items: BTreeMap::new(),
                items_overflow: 0,
            };
            entry.note_items(items);
            map.insert(key, entry);
            true
        } else {
            self.overflow.fetch_add(1, Ordering::Relaxed);
            self.topics_over_limit.store(true, Ordering::Relaxed);
            false
        }
    }

    fn diagnostics(&self) -> serde_json::Value {
        let health = self.health();
        let mode = *self.mode.lock().unwrap_or_else(|e| e.into_inner());
        let offers_events = *self.offers_events.lock().unwrap_or_else(|e| e.into_inner());
        let topic_set = self
            .topic_set
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let unknown_topic_set = self
            .unknown_topic_set
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let topics = self
            .topics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let unknown_topics = self
            .unknown_topics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let unmapped = self
            .unmapped
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        serde_json::json!({
            "state": health.state,
            "error": health.error,
            "mode": mode.as_str(),
            "offers_events": offers_events,
            "topic_set": topic_set,
            "unknown_topic_set": unknown_topic_set,
            "topics": topics,
            "unknown_topics": unknown_topics,
            "topics_over_limit": self.topics_over_limit.load(Ordering::Relaxed),
            "overflow": self.overflow.load(Ordering::Relaxed),
            "hints": self.hints.load(Ordering::Relaxed),
            "late_hints": self.late_hints.load(Ordering::Relaxed),
            "malformed_events": self.malformed.load(Ordering::Relaxed),
            "malformed_replies": self.malformed_replies.load(Ordering::Relaxed),
            "partial_batches": self.partial_batches.load(Ordering::Relaxed),
            "unmapped_topics": unmapped,
        })
    }
}

#[derive(Clone)]
struct CameraSpec {
    active: bool,
    mode: CameraEventsMode,
    management_url: Option<String>,
    login: Option<Login>,
    missing_login: bool,
    auth_config: String,
    auth_gate: Option<Arc<CameraAuth>>,
    overrides: BTreeMap<String, TopicOverride>,
}

enum WorkerCmd {
    Update(CameraSpec),
    Retry,
    Remove,
    Shutdown,
}

struct WorkerHandle {
    archive_name: String,
    cmd_tx: mpsc::UnboundedSender<WorkerCmd>,
    task: JoinHandle<()>,
}

/// Owns all per-camera ONVIF PullPoint subscriber tasks (at most one task per camera) and exposes
/// brief health reads to the engine.
pub struct CameraEventsManager {
    data: PathBuf,
    view: sw_serve::Recorder,
    server_started: Instant,
    hint: Arc<Mutex<Option<HintCallback>>>,
    workers: BTreeMap<Id, WorkerHandle>,
    slots: BTreeMap<Id, Arc<CameraSlot>>,
    leases_mono: BTreeMap<String, Arc<Mutex<Option<Instant>>>>,
    last_plan: Option<CameraEventsPlan>,
    last_gate_keys: BTreeMap<Id, (String, usize)>,
    synced: bool,
    control: Arc<SharedControl>,
    startup_recovered: bool,
    pending_recovery_terminal: Option<Vec<(Id, Incident)>>,
}

impl CameraEventsManager {
    pub fn new(data: PathBuf, view: sw_serve::Recorder) -> Self {
        Self {
            view,
            server_started: Instant::now(),
            hint: Arc::new(Mutex::new(None)),
            workers: BTreeMap::new(),
            slots: BTreeMap::new(),
            leases_mono: BTreeMap::new(),
            last_plan: None,
            last_gate_keys: BTreeMap::new(),
            synced: false,
            control: Arc::new(SharedControl {
                data: data.clone(),
                open: Mutex::default(),
            }),
            startup_recovered: false,
            pending_recovery_terminal: None,
            data,
        }
    }

    /// Closes open `camera` incidents left over from a previous server run in `analysis.sqlite`
    /// first, then reconciles the control mirror, with reason `server_restart`.
    pub fn recover_on_start(&mut self, control: &mut Control) -> bool {
        if self.startup_recovered {
            return true;
        }
        let active_camera_ids: Vec<Id> = match control.read(Credential::Owner, "unix", |a| {
            let (_, incidents) = a.active_analysis()?;
            Ok(incidents
                .into_iter()
                .filter(|(_, inc)| inc.kind == "camera")
                .map(|(id, _)| id)
                .collect())
        }) {
            Ok(ids) => ids,
            Err(err) => {
                eprintln!("camera events startup mirror read failed: {err}");
                return false;
            }
        };
        if self.pending_recovery_terminal.is_none() {
            let (db_path, packs_dir) = crate::analysis_config::store_paths(&self.data);
            let mut terminal_map: BTreeMap<Id, Incident> = BTreeMap::new();
            if db_path.exists() {
                let mut store = match AnalysisStore::open_current_images(
                    &db_path,
                    &ImageRoot::data(&packs_dir),
                ) {
                    Ok(s) => s,
                    Err(err) => {
                        eprintln!("camera events startup recovery could not open store: {err}");
                        return false;
                    }
                };
                let rows = match store.recover_camera_incidents() {
                    Ok(rows) => rows,
                    Err(err) => {
                        eprintln!("camera events startup recovery failed: {err}");
                        return false;
                    }
                };
                for row in rows {
                    if let Ok(inc_id) = Id::try_from(row.uuid.hyphenated().to_string())
                        && let Ok(api) = api_from_row(&row)
                    {
                        terminal_map.insert(inc_id, api);
                    }
                }
                if !active_camera_ids.is_empty() {
                    let reader = match store.reader() {
                        Ok(r) => r,
                        Err(err) => {
                            eprintln!("camera events startup store reader failed: {err}");
                            return false;
                        }
                    };
                    for id in &active_camera_ids {
                        let Ok(uuid) = Uuid::parse_str(id.as_str()) else {
                            continue;
                        };
                        match reader.incident(uuid) {
                            Ok(Some(record)) if record.row.end_us.is_some() => {
                                terminal_map.insert(
                                    id.clone(),
                                    sw_serve::incident_to_api(&record).incident,
                                );
                            }
                            Ok(_) => {}
                            Err(err) => {
                                eprintln!(
                                    "camera events startup store lookup failed for {}: {err}",
                                    id.as_str()
                                );
                                return false;
                            }
                        }
                    }
                }
            }
            self.pending_recovery_terminal = Some(terminal_map.into_iter().collect());
        }
        let terminal = self.pending_recovery_terminal.clone().unwrap_or_default();
        let had_work = !terminal.is_empty() || !active_camera_ids.is_empty();
        if let Err(err) = control.authorized(Credential::Owner, "unix", |a| {
            a.reconcile_camera_incidents(terminal)
        }) {
            eprintln!("camera events startup mirror reconcile failed: {err}");
            return false;
        }
        self.pending_recovery_terminal = None;
        self.startup_recovered = true;
        if had_work {
            self.view.journal_grew();
        }
        true
    }

    /// Attaches the analysis cadence hint callback once analysis starts.
    pub fn attach_hint(&self, callback: HintCallback) {
        *self.hint.lock().unwrap_or_else(|e| e.into_inner()) = Some(callback);
    }

    /// Current `camera_events` health for one camera (`off` if unknown).
    pub fn health(&self, id: &Id) -> CameraEventsHealth {
        self.slots
            .get(id)
            .map(|s| s.health())
            .unwrap_or(CameraEventsHealth {
                state: CameraEventsHealthState::Off,
                error: None,
            })
    }

    /// Per-camera diagnostics map for `/local/status` and `spywake status --diagnostic`.
    pub fn diagnostics(&self) -> serde_json::Value {
        let mut out = serde_json::Map::new();
        for (id, slot) in &self.slots {
            out.insert(id.as_str().to_owned(), slot.diagnostics());
        }
        serde_json::Value::Object(out)
    }

    /// Manual retry for `camera` (matching archive key or UUID), after `spywake camera retry`.
    pub fn retry_camera(&mut self, camera: &str) {
        let matched: Option<Id> = self
            .workers
            .iter()
            .find(|(id, w)| id.as_str() == camera || w.archive_name == camera)
            .map(|(id, _)| id.clone())
            .or_else(|| Id::try_from(camera.to_owned()).ok());
        if let Some(id) = matched
            && let Some(worker) = self.workers.get(&id)
        {
            let _ = worker.cmd_tx.send(WorkerCmd::Retry);
        }
    }

    /// Whether the last [`Self::sync`] went through. The engine calls it again until it does, and after every apply.
    pub fn synced(&self) -> bool {
        self.synced
    }

    /// Reconciles per-camera subscriber tasks with the committed control configuration, matching
    /// each camera's `CameraAuth` gate by its login fingerprint (`auth_config`).
    pub async fn sync(
        &mut self,
        control: &mut Control,
        vault: &impl SecretStore,
        gates: &BTreeMap<String, (String, Arc<CameraAuth>)>,
    ) {
        self.synced = false;
        if !self.startup_recovered && !self.recover_on_start(control) {
            return;
        }
        let plan = match control.read(Credential::Owner, "unix", |a| a.camera_events_plan()) {
            Ok(plan) => plan,
            Err(_) => return,
        };
        let gate_keys: BTreeMap<Id, (String, usize)> = plan
            .cameras
            .iter()
            .filter_map(|t| {
                gates
                    .get(&t.archive_name)
                    .filter(|(fp, _)| fp == &t.auth_config)
                    .map(|(fp, g)| (t.camera.clone(), (fp.clone(), Arc::as_ptr(g) as usize)))
            })
            .collect();
        self.synced = true;
        if self.last_plan.as_ref() == Some(&plan) && self.last_gate_keys == gate_keys {
            return;
        }
        self.last_plan = Some(plan.clone());
        self.last_gate_keys = gate_keys;
        self.apply_plan(plan, vault, gates);
    }

    fn apply_plan(
        &mut self,
        plan: CameraEventsPlan,
        vault: &impl SecretStore,
        gates: &BTreeMap<String, (String, Arc<CameraAuth>)>,
    ) {
        let overrides = convert_topic_overrides(&plan.topics);
        let mut wanted_ids = BTreeSet::new();
        let mut claimed_endpoints = BTreeSet::new();

        for target in plan.cameras {
            wanted_ids.insert(target.camera.clone());
            let slot = self.slots.entry(target.camera.clone()).or_default().clone();
            let active = plan.running && target.enabled && target.mode != CameraEventsMode::Off;
            let ep_key = target
                .management_url
                .as_deref()
                .and_then(events_endpoint_key);
            if active
                && let Some(ref key) = ep_key
                && !claimed_endpoints.insert(key.clone())
            {
                if let Some(old) = self.workers.remove(&target.camera) {
                    let _ = old.cmd_tx.send(WorkerCmd::Remove);
                }
                slot.set_mode(target.mode);
                slot.set_health(
                    CameraEventsHealthState::NotSupported,
                    Some("Camera events stopped: another camera uses this endpoint"),
                );
                continue;
            }
            let auth_gate = gates
                .get(&target.archive_name)
                .filter(|(fp, _)| fp == &target.auth_config)
                .map(|(_, g)| Arc::clone(g));
            let (login, missing_login) = if target.missing_login {
                (None, true)
            } else {
                match target.credential.as_deref() {
                    Some(vref) => match vault.get(vref) {
                        Ok((user, pass)) => (Some(Login::new(user, pass)), false),
                        Err(_) => (None, true),
                    },
                    None => (None, false),
                }
            };
            let spec = CameraSpec {
                active,
                mode: target.mode,
                management_url: target.management_url.clone(),
                login,
                missing_login,
                auth_config: target.auth_config,
                auth_gate,
                overrides: overrides.clone(),
            };

            if let Some(worker) = self.workers.get_mut(&target.camera) {
                worker.archive_name = target.archive_name;
                let _ = worker.cmd_tx.send(WorkerCmd::Update(spec));
                continue;
            }
            if !active {
                slot.set_mode(target.mode);
                slot.set_health(CameraEventsHealthState::Off, None);
                continue;
            }

            let lease: Arc<dyn LeaseStore> = self.control.clone();
            let sink: Arc<dyn IncidentSink> = Arc::new(RealIncidentSink {
                control: self.control.clone(),
                view: self.view.clone(),
            });
            let lease_mono = ep_key
                .map(|k| self.leases_mono.entry(k).or_default().clone())
                .unwrap_or_default();
            let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
            let hint = self.hint.clone();
            let camera = target.camera.clone();
            let server_started = self.server_started;
            let task = tokio::spawn(async move {
                run_camera_worker(
                    camera,
                    spec,
                    slot,
                    sink,
                    lease,
                    hint,
                    server_started,
                    lease_mono,
                    cmd_rx,
                )
                .await;
            });
            self.workers.insert(
                target.camera,
                WorkerHandle {
                    archive_name: target.archive_name,
                    cmd_tx,
                    task,
                },
            );
        }

        let removed: Vec<Id> = self
            .workers
            .keys()
            .filter(|id| !wanted_ids.contains(*id))
            .cloned()
            .collect();
        let mut removed_tasks = Vec::new();
        for id in removed {
            if let Some(old) = self.workers.remove(&id) {
                let _ = old.cmd_tx.send(WorkerCmd::Remove);
                removed_tasks.push(old.task);
            }
            self.slots.remove(&id);
        }
        self.slots.retain(|id, _| wanted_ids.contains(id));

        if !removed_tasks.is_empty() {
            tokio::spawn(async move {
                for task in removed_tasks {
                    let _ = tokio::time::timeout(Duration::from_secs(15), task).await;
                }
            });
        }
    }

    /// Signals every active subscriber that the server is shutting down: workers cancel any
    /// in-flight pull, send a bounded `Unsubscribe` (clearing the lease only on confirmation),
    /// close open incidents with `server_restart`, and flush terminal writes.
    pub async fn finish(&mut self) {
        let workers = std::mem::take(&mut self.workers);
        if workers.is_empty() {
            return;
        }
        let mut join_set = tokio::task::JoinSet::new();
        for (_, w) in workers {
            let _ = w.cmd_tx.send(WorkerCmd::Shutdown);
            join_set.spawn(async move {
                let _ = w.task.await;
            });
        }
        let _ = tokio::time::timeout(SHUTDOWN_WAIT, join_set.join_all()).await;
    }
}

/// Converts control-plane `[camera_events.topics]` entries into `sw-camera` [`TopicOverride`]s.
pub(crate) fn convert_topic_overrides(
    topics: &BTreeMap<String, CameraEventTopicMapping>,
) -> BTreeMap<String, TopicOverride> {
    let mut out = BTreeMap::new();
    for (topic, mapping) in topics {
        let (kind_str, item) = match mapping {
            CameraEventTopicMapping::Kind(k) => (k.as_str(), None),
            CameraEventTopicMapping::Rule(r) => (r.kind.as_str(), r.item.clone()),
        };
        if let Some(kind) = CameraEventKind::parse(kind_str) {
            out.insert(topic.clone(), TopicOverride { kind, item });
        }
    }
    out
}

/// Resolves a camera's HTTP(S) management URL to a pinned socket address without leaking the URL
/// or host in errors.
pub(crate) async fn resolve_management(raw: &str) -> Result<(Url, SocketAddr), &'static str> {
    let url = Url::parse(raw).map_err(|_| "invalid_url")?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("invalid_url");
    }
    let host = url.host_str().ok_or("invalid_url")?;
    let port = url.port_or_known_default().ok_or("invalid_url")?;
    let addr = tokio::net::lookup_host((host, port))
        .await
        .map_err(|_| "unreachable")?
        .next()
        .ok_or("unreachable")?;
    Ok((url, addr))
}

fn now_epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

#[derive(Clone, Debug)]
struct PendingClose {
    state: CameraIncidentState,
    store_written: bool,
    mirror_written: bool,
}

trait IncidentSink: Send + Sync {
    fn write_non_terminal(&self, camera: &Id, events: &[CameraIncidentEvent])
    -> anyhow::Result<()>;
    fn write_close_store(&self, camera: &Id, state: &CameraIncidentState) -> anyhow::Result<()>;
    fn write_close_mirror(&self, camera: &Id, state: &CameraIncidentState) -> anyhow::Result<()>;
}

trait LeaseStore: Send + Sync {
    fn load_lease_until(&self, endpoint: &str) -> anyhow::Result<i64>;
    fn reserve_lease(&self, endpoint: &str, until_ms: i64) -> anyhow::Result<()>;
    fn clear_lease(&self, endpoint: &str) -> anyhow::Result<()>;
}

/// The one connection every camera's lease and incident writes use, opened at the first of them.
struct SharedControl {
    data: PathBuf,
    open: Mutex<Option<Control>>,
}

impl SharedControl {
    fn with<T>(&self, f: impl FnOnce(&mut Control) -> sw_control::Result<T>) -> anyhow::Result<T> {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        let control = match &mut *open {
            Some(control) => control,
            None => {
                let mut control = Control::open(&self.data)?;
                control.busy_timeout(Duration::from_secs(2))?;
                open.insert(control)
            }
        };
        Ok(f(control)?)
    }
}

impl LeaseStore for SharedControl {
    fn load_lease_until(&self, endpoint: &str) -> anyhow::Result<i64> {
        self.with(|c| {
            c.read(Credential::Owner, "unix", |a| {
                a.camera_events_lease_until(endpoint)
            })
        })
    }

    fn reserve_lease(&self, endpoint: &str, until_ms: i64) -> anyhow::Result<()> {
        self.with(|c| {
            c.authorized(Credential::Owner, "unix", |a| {
                a.camera_events_reserve_lease(endpoint, until_ms)
            })
        })
    }

    fn clear_lease(&self, endpoint: &str) -> anyhow::Result<()> {
        self.with(|c| {
            c.authorized(Credential::Owner, "unix", |a| {
                a.camera_events_clear_lease(endpoint)
            })
        })
    }
}

struct AuthAttemptGuard(OwnedAttempt);

impl LoginAttemptGuard for AuthAttemptGuard {
    fn accepted(self: Box<Self>) {
        self.0.accepted();
    }
    fn refused(self: Box<Self>) {
        self.0.refused();
    }
    fn not_refused(self: Box<Self>) {
        self.0.not_refused();
    }
}

/// Per-attempt send hooks updated synchronously when an attempt exits, checked before every
/// outbound HTTP request and again after waiting on the account gate.
struct WorkerSendHooks {
    lease_key: String,
    allow_sends: Arc<AtomicBool>,
    auth_gate: Arc<CameraAuth>,
    lease: Arc<dyn LeaseStore>,
    lease_until_mono: Arc<Mutex<Option<Instant>>>,
    lease_safety_margin: Duration,
    max_lease: Duration,
}

impl EventSendHooks for WorkerSendHooks {
    fn before_http_send(&self, _method: &str, is_cleanup: bool) -> Result<(), CameraError> {
        if !is_cleanup && !self.allow_sends.load(Ordering::Acquire) {
            return Err(CameraError::Stale);
        }
        Ok(())
    }

    fn begin_first_login<'a>(
        &'a self,
        _method: &'a str,
        is_cleanup: bool,
    ) -> HookFuture<'a, Result<Box<dyn LoginAttemptGuard>, CameraError>> {
        Box::pin(async move {
            if !is_cleanup && !self.allow_sends.load(Ordering::Acquire) {
                return Err(CameraError::Stale);
            }
            match self.auth_gate.attempt_owned().await {
                Ok(attempt) => {
                    Ok(Box::new(AuthAttemptGuard(attempt)) as Box<dyn LoginAttemptGuard>)
                }
                Err(Suspended) => Err(CameraError::Refused),
            }
        })
    }

    fn check_gate_clear(&self, _method: &str, is_cleanup: bool) -> Result<(), CameraError> {
        if !is_cleanup && !self.allow_sends.load(Ordering::Acquire) {
            return Err(CameraError::Stale);
        }
        if self.auth_gate.has_refusal() {
            return Err(CameraError::Refused);
        }
        Ok(())
    }

    fn record_later_refusal_now(&self) {
        let _ = self.auth_gate.record_refusal_now();
    }

    fn reserve_lease(
        &self,
        t0_epoch_ms: i64,
        lease_span: Duration,
        exchange_deadline: Duration,
    ) -> Result<(), CameraError> {
        if !self.allow_sends.load(Ordering::Acquire) {
            return Err(CameraError::Stale);
        }
        let span = lease_span
            .saturating_add(exchange_deadline.saturating_mul(2))
            .saturating_add(self.lease_safety_margin);
        let until_ms = t0_epoch_ms.saturating_add(span.as_millis().min(i64::MAX as u128) as i64);
        if let Err(err) = self.lease.reserve_lease(&self.lease_key, until_ms) {
            eprintln!(
                "camera events write-ahead lease_until failed for {}: {err}",
                self.lease_key
            );
            return Err(CameraError::Storage);
        }
        let until_mono = Instant::now() + span;
        let mut slot = self
            .lease_until_mono
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *slot = Some(slot.map_or(until_mono, |prev| prev.max(until_mono)));
        Ok(())
    }

    fn max_lease(&self) -> Duration {
        self.max_lease
    }

    fn clear_lease(&self) -> Result<(), CameraError> {
        if let Err(err) = self.lease.clear_lease(&self.lease_key) {
            eprintln!(
                "camera events clear lease_until failed for {}: {err}",
                self.lease_key
            );
            return Err(CameraError::Storage);
        }
        *self
            .lease_until_mono
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        Ok(())
    }
}

struct RealIncidentSink {
    control: Arc<SharedControl>,
    view: sw_serve::Recorder,
}

impl IncidentSink for RealIncidentSink {
    fn write_non_terminal(
        &self,
        camera: &Id,
        events: &[CameraIncidentEvent],
    ) -> anyhow::Result<()> {
        if events.is_empty() {
            return Ok(());
        }
        let (db_path, packs_dir) = crate::analysis_config::store_paths(&self.control.data);
        let mut store = AnalysisStore::open_current_images(&db_path, &ImageRoot::data(&packs_dir))?;
        let run = ensure_live_run(&mut store)?;
        let mut rows = Vec::with_capacity(events.len());
        let mut changes = Vec::with_capacity(events.len());
        for ev in events {
            if let CameraIncidentEvent::Opened(s) | CameraIncidentEvent::Changed(s) = ev {
                rows.push(row_from_state(camera, run.id, s));
                let inc_id = Id::try_from(s.id.hyphenated().to_string())?;
                let api = api_from_state(camera, s)?;
                changes.push(AnalysisChange::IncidentUpsert {
                    id: inc_id,
                    incident: api,
                });
            }
        }
        if rows.is_empty() {
            return Ok(());
        }
        for row in &rows {
            store.write_camera_incident(row)?;
        }
        self.control
            .with(|c| c.authorized(Credential::Owner, "unix", |a| a.publish_analysis(changes)))?;
        self.view.journal_grew();
        Ok(())
    }

    fn write_close_store(&self, camera: &Id, state: &CameraIncidentState) -> anyhow::Result<()> {
        let (db_path, packs_dir) = crate::analysis_config::store_paths(&self.control.data);
        let mut store = AnalysisStore::open_current_images(&db_path, &ImageRoot::data(&packs_dir))?;
        let run = ensure_live_run(&mut store)?;
        store.write_camera_incident(&row_from_state(camera, run.id, state))?;
        Ok(())
    }

    fn write_close_mirror(&self, camera: &Id, state: &CameraIncidentState) -> anyhow::Result<()> {
        let inc_id = Id::try_from(state.id.hyphenated().to_string())?;
        let api = api_from_state(camera, state)?;
        self.control.with(|c| {
            c.authorized(Credential::Owner, "unix", |a| {
                a.publish_camera_incident_end(inc_id, api)
            })
        })?;
        self.view.journal_grew();
        Ok(())
    }
}

fn ensure_live_run(store: &mut AnalysisStore) -> anyhow::Result<sw_analysis_store::RunRow> {
    match store.current_live_run()? {
        Some(run) => Ok(run),
        None => Ok(store.live_run(NewRun {
            kind: RunKind::Live,
            model: "none".to_owned(),
            model_sha256: String::new(),
            compute: "none".to_owned(),
            label: None,
            started_us: sw_control::now_us().unwrap_or(0),
        })?),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkerPhase {
    Off,
    WaitingForGate,
    Stopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExitReason {
    Continue,
    Exit,
}

enum StopKind {
    Off,
    SettingsChanged,
    Remove,
    Shutdown,
    InvalidUrl,
    Unreachable,
    OverCap,
    UnusableLease,
    Error(CameraError),
}

enum UpdateEffect {
    InPlace {
        reset_proof: bool,
        mode_or_topics: bool,
    },
    Off,
    SettingsChanged,
    Start,
}

trait Clock: Send + Sync {
    fn now_us(&self) -> i64;
}

struct WallClock;
impl Clock for WallClock {
    fn now_us(&self) -> i64 {
        sw_control::now_us().unwrap_or(0)
    }
}

struct Worker {
    camera: Id,
    spec: CameraSpec,
    labeler: TopicLabeler,
    topic_map: TopicMap,
    incidents: CameraIncidents,
    pending_closes: Vec<PendingClose>,
    sub_lifetime: Duration,
    create_budget: Duration,
    lease_safety_margin: Duration,
    max_lease: Duration,
    server_started: Instant,
    lease_until_mono: Arc<Mutex<Option<Instant>>>,
    phase: WorkerPhase,
    slot: Arc<CameraSlot>,
    sink: Arc<dyn IncidentSink>,
    lease: Arc<dyn LeaseStore>,
    hint: Arc<Mutex<Option<HintCallback>>>,
    clock_offset_us: Option<i64>,
    clock: Arc<dyn Clock>,
}

impl Worker {
    fn new(
        camera: Id,
        spec: CameraSpec,
        slot: Arc<CameraSlot>,
        sink: Arc<dyn IncidentSink>,
        lease: Arc<dyn LeaseStore>,
        hint: Arc<Mutex<Option<HintCallback>>>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self::new_with_lease(
            camera,
            spec,
            slot,
            sink,
            lease,
            hint,
            clock,
            SUB_LIFETIME,
            MAX_SUB_LEASE,
            LEASE_SAFETY_MARGIN,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn new_with_lease(
        camera: Id,
        spec: CameraSpec,
        slot: Arc<CameraSlot>,
        sink: Arc<dyn IncidentSink>,
        lease: Arc<dyn LeaseStore>,
        hint: Arc<Mutex<Option<HintCallback>>>,
        clock: Arc<dyn Clock>,
        sub_lifetime: Duration,
        max_lease: Duration,
        lease_safety_margin: Duration,
    ) -> Self {
        let topic_map = TopicMap::with_overrides(spec.overrides.clone());
        slot.set_mode(spec.mode);
        Self {
            camera,
            spec,
            labeler: TopicLabeler::new(),
            topic_map,
            incidents: CameraIncidents::new(),
            pending_closes: Vec::new(),
            sub_lifetime,
            create_budget: SHORT_REQUEST_BUDGET,
            lease_safety_margin,
            max_lease,
            server_started: Instant::now(),
            lease_until_mono: Arc::new(Mutex::new(None)),
            phase: WorkerPhase::Off,
            slot,
            sink,
            lease,
            hint,
            clock_offset_us: None,
            clock,
        }
    }

    fn now_us(&self) -> i64 {
        self.clock.now_us()
    }

    fn gate_suspended(&self) -> bool {
        self.spec.login.is_some()
            && self
                .spec
                .auth_gate
                .as_ref()
                .is_some_and(|g| g.has_refusal())
    }

    async fn apply_update(&mut self, new_spec: CameraSpec, in_attempt: bool) -> UpdateEffect {
        let old = std::mem::replace(&mut self.spec, new_spec);
        self.slot.set_mode(self.spec.mode);
        let gate_changed = match (&old.auth_gate, &self.spec.auth_gate) {
            (Some(a), Some(b)) => !Arc::ptr_eq(a, b),
            (None, None) => false,
            _ => true,
        };
        let login_changed = gate_changed
            || old.auth_config != self.spec.auth_config
            || old.missing_login != self.spec.missing_login
            || old.login.is_some() != self.spec.login.is_some();
        let url_changed = old.management_url != self.spec.management_url;
        let mode_changed = old.mode != self.spec.mode;
        let topics_changed = old.overrides != self.spec.overrides;

        if topics_changed {
            self.topic_map = TopicMap::with_overrides(self.spec.overrides.clone());
        }
        if !self.spec.active {
            if !in_attempt {
                self.close_open_incidents(CameraCloseReason::CameraEventsStopped)
                    .await;
                if self.spec.mode == CameraEventsMode::Off {
                    self.slot.reset_observations();
                }
                self.slot.set_health(CameraEventsHealthState::Off, None);
                self.phase = WorkerPhase::Off;
            }
            return UpdateEffect::Off;
        }
        if self.spec.mode == CameraEventsMode::Observe && old.mode != CameraEventsMode::Observe {
            self.close_open_incidents(CameraCloseReason::CameraEventsStopped)
                .await;
        }
        if !in_attempt {
            if old.mode == CameraEventsMode::Off || self.phase == WorkerPhase::Off {
                return UpdateEffect::Start;
            }
            if self.phase == WorkerPhase::WaitingForGate && self.spec.auth_gate.is_some() {
                return UpdateEffect::Start;
            }
            return UpdateEffect::InPlace {
                reset_proof: false,
                mode_or_topics: false,
            };
        }
        if login_changed || url_changed {
            UpdateEffect::SettingsChanged
        } else if mode_changed || topics_changed {
            UpdateEffect::InPlace {
                reset_proof: true,
                mode_or_topics: true,
            }
        } else {
            UpdateEffect::InPlace {
                reset_proof: false,
                mode_or_topics: false,
            }
        }
    }

    /// Single bounded exit path for every attempt: stops new sends, closes open incidents, runs
    /// `Unsubscribe` without letting channel closure cancel it, updates health, and flushes writes.
    async fn exit_attempt(
        &mut self,
        allow_sends: &AtomicBool,
        unsub: Option<UnsubscribeHandle>,
        stop: StopKind,
    ) -> ExitReason {
        allow_sends.store(false, Ordering::Release);
        let close_reason = match stop {
            StopKind::Shutdown => CameraCloseReason::ServerRestart,
            _ => CameraCloseReason::CameraEventsStopped,
        };
        let exit = matches!(stop, StopKind::Remove | StopKind::Shutdown);
        self.close_open_incidents(close_reason).await;

        let gate_refused = self.gate_suspended();
        let (status, skip_unsub, next_phase) = match stop {
            StopKind::Off => {
                if self.spec.mode == CameraEventsMode::Off {
                    self.slot.reset_observations();
                }
                (
                    Some((CameraEventsHealthState::Off, None)),
                    false,
                    WorkerPhase::Off,
                )
            }
            StopKind::SettingsChanged => (
                Some((
                    CameraEventsHealthState::Retrying,
                    Some("Camera events stopped: settings changed"),
                )),
                false,
                WorkerPhase::Stopped,
            ),
            StopKind::Remove | StopKind::Shutdown => (None, false, WorkerPhase::Stopped),
            StopKind::InvalidUrl => (
                Some((
                    CameraEventsHealthState::NotSupported,
                    Some("Camera events stopped: invalid management URL"),
                )),
                true,
                WorkerPhase::Stopped,
            ),
            StopKind::Unreachable => (
                Some((
                    CameraEventsHealthState::Retrying,
                    Some("Camera events stopped: camera unreachable"),
                )),
                true,
                WorkerPhase::Stopped,
            ),
            StopKind::OverCap => (
                Some((
                    CameraEventsHealthState::NotSupported,
                    Some("Camera events stopped: the camera's subscription time is too long"),
                )),
                false,
                WorkerPhase::Stopped,
            ),
            StopKind::UnusableLease => (
                Some((
                    CameraEventsHealthState::NotSupported,
                    Some("Camera events stopped: lease too short"),
                )),
                false,
                WorkerPhase::Stopped,
            ),
            StopKind::Error(err) => {
                let (state, msg) = stop_status(&err, gate_refused);
                let skip = gate_refused
                    || matches!(
                        err,
                        CameraError::Expired
                            | CameraError::Protocol
                            | CameraError::Refused
                            | CameraError::Locked
                            | CameraError::LoginUnknown
                            | CameraError::BasicOnly
                            | CameraError::NoCredential
                            | CameraError::PullAuthUnproven
                    );
                (Some((state, Some(msg))), skip, WorkerPhase::Stopped)
            }
        };

        if let Some((state, msg)) = status {
            self.slot.set_health(state, msg);
            self.phase = next_phase;
        }
        if !skip_unsub && let Some(handle) = unsub {
            let _ = tokio::time::timeout(UNSUB_TIMEOUT, handle.unsubscribe()).await;
            if !exit && self.gate_suspended() {
                self.slot.set_health(
                    CameraEventsHealthState::AuthFailed,
                    Some("Camera events stopped: login refused"),
                );
                self.phase = WorkerPhase::Stopped;
            }
        }
        self.flush_pending_closes().await;
        if exit {
            ExitReason::Exit
        } else {
            ExitReason::Continue
        }
    }

    async fn run_attempt(
        &mut self,
        cmd_rx: &mut mpsc::UnboundedReceiver<WorkerCmd>,
        tick_interval: &mut tokio::time::Interval,
    ) -> ExitReason {
        let allow_sends = Arc::new(AtomicBool::new(true));
        let Some(auth_gate) = self.spec.auth_gate.clone() else {
            self.phase = WorkerPhase::WaitingForGate;
            return ExitReason::Continue;
        };
        let Some(mgmt_url) = self.spec.management_url.clone() else {
            self.slot.set_offers_events(Some(false));
            self.slot.set_health(
                CameraEventsHealthState::NotSupported,
                Some("Camera events stopped: no management URL"),
            );
            self.phase = WorkerPhase::Stopped;
            return ExitReason::Continue;
        };
        if self.spec.missing_login {
            self.slot.set_health(
                CameraEventsHealthState::AuthFailed,
                Some("Camera events stopped: login needed"),
            );
            self.phase = WorkerPhase::Stopped;
            return ExitReason::Continue;
        }
        if self.gate_suspended() {
            self.slot.set_health(
                CameraEventsHealthState::AuthFailed,
                Some("Camera events stopped: login refused"),
            );
            self.phase = WorkerPhase::Stopped;
            return ExitReason::Continue;
        }

        // Wait out any saved or in-process endpoint lease end before creating a subscription.
        let Some(lease_key) = events_endpoint_key(&mgmt_url) else {
            self.slot.set_health(
                CameraEventsHealthState::NotSupported,
                Some("Camera events stopped: invalid management URL"),
            );
            self.phase = WorkerPhase::Stopped;
            return ExitReason::Continue;
        };
        let lease_until_ms = match self.lease.load_lease_until(&lease_key) {
            Ok(ms) => ms,
            Err(err) => {
                eprintln!(
                    "camera events lease read failed for {}: {err}",
                    self.camera.as_str()
                );
                self.slot.set_health(
                    CameraEventsHealthState::Retrying,
                    Some("Camera events stopped: storage error"),
                );
                self.phase = WorkerPhase::Stopped;
                return ExitReason::Continue;
            }
        };
        let wall_wait_ms = lease_until_ms.saturating_sub(now_epoch_ms()).max(0) as u64;
        let cap_wait = if lease_until_ms > 0 {
            (self.server_started + self.max_lease).saturating_duration_since(Instant::now())
        } else {
            Duration::ZERO
        };
        let mono_wait = self
            .lease_until_mono
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map_or(Duration::ZERO, |until| {
                until.saturating_duration_since(Instant::now())
            });
        let wait = Duration::from_millis(wall_wait_ms)
            .max(cap_wait)
            .max(mono_wait);
        if !wait.is_zero() {
            self.slot.set_health(
                CameraEventsHealthState::Retrying,
                Some("waiting for previous lease"),
            );
            if let Some(stop) = self.sleep_or_stop(wait, cmd_rx, tick_interval).await {
                return self.exit_attempt(&allow_sends, None, stop).await;
            }
        }

        let login = self.spec.login.clone();
        let sub_lifetime = self.sub_lifetime;
        let create_budget = self.create_budget;
        let hooks: Arc<dyn EventSendHooks> = Arc::new(WorkerSendHooks {
            lease_key,
            allow_sends: Arc::clone(&allow_sends),
            auth_gate,
            lease: Arc::clone(&self.lease),
            lease_until_mono: Arc::clone(&self.lease_until_mono),
            lease_safety_margin: self.lease_safety_margin,
            max_lease: self.max_lease,
        });

        // Discover and read event metadata on this attempt's single client.
        let client_fut = async {
            let (device_url, addr) = resolve_management(&mgmt_url).await.map_err(|kind| {
                if kind == "invalid_url" {
                    StopKind::InvalidUrl
                } else {
                    StopKind::Unreachable
                }
            })?;
            let mut client = EventsClient::new_with_hooks(addr, device_url, login, Some(hooks))
                .map_err(StopKind::Error)?;
            client.discover().await.map_err(StopKind::Error)?;
            let clock_offset_us = client.clock_offset_us();
            let caps = client.capabilities().await.map_err(StopKind::Error)?;
            if !caps.pull_point_support {
                return Err(StopKind::Error(CameraError::Unsupported));
            }
            let advertised = client.properties().await.map_err(StopKind::Error)?;
            Ok((client, clock_offset_us, advertised))
        };
        let (client, clock_offset_us, advertised) = {
            let mut fut = std::pin::pin!(client_fut);
            loop {
                tokio::select! {
                    _ = tick_interval.tick() => self.handle_tick().await,
                    cmd = cmd_rx.recv() => if let Some(stop) = self.handle_attempt_cmd(cmd).await {
                        return self.exit_attempt(&allow_sends, None, stop).await;
                    },
                    res = fut.as_mut() => match res {
                        Ok(ok) => break ok,
                        Err(stop) => return self.exit_attempt(&allow_sends, None, stop).await,
                    },
                }
            }
        };
        self.apply_connect_metadata(clock_offset_us, Some(advertised));

        // CreatePullPointSubscription: if a stop command arrives while Create is in flight, wait
        // briefly for the reply so a granted subscription can still be unsubscribed cleanly.
        let mut sub = {
            let mut fut = std::pin::pin!(client.subscribe_with_budget(sub_lifetime, create_budget));
            loop {
                tokio::select! {
                    _ = tick_interval.tick() => self.handle_tick().await,
                    cmd = cmd_rx.recv() => if let Some(stop) = self.handle_attempt_cmd(cmd).await {
                        allow_sends.store(false, Ordering::Release);
                        let unsub = tokio::time::timeout(UNSUB_TIMEOUT, fut.as_mut())
                            .await
                            .ok()
                            .and_then(Result::ok)
                            .map(|s| s.unsubscribe_handle());
                        return self.exit_attempt(&allow_sends, unsub, stop).await;
                    },
                    res = fut.as_mut() => match res {
                        Ok(sub) => break sub,
                        Err(err) => return self.exit_attempt(&allow_sends, None, StopKind::Error(err)).await,
                    },
                }
            }
        };
        if sub.exceeds_max_lease() {
            return self
                .exit_attempt(
                    &allow_sends,
                    Some(sub.unsubscribe_handle()),
                    StopKind::OverCap,
                )
                .await;
        }
        self.slot.set_health(CameraEventsHealthState::Ok, None);

        // Single-owner renew/pull loop: `sub` lives here until `exit_attempt` runs.
        let mut just_renewed = false;
        let mut reset_proof = false;
        let mut next_pull_at: Option<Instant> = None;
        loop {
            if reset_proof {
                sub.reset_auth_proof();
                reset_proof = false;
                if !sub.is_anonymous_only() {
                    let unsub = sub.unsubscribe_handle();
                    let outcome = {
                        let mut fut = std::pin::pin!(sub.prove_login());
                        loop {
                            tokio::select! {
                                _ = tick_interval.tick() => self.handle_tick().await,
                                cmd = cmd_rx.recv() => match self.handle_attempt_cmd_in_sub(cmd).await {
                                    Ok((rp, _)) => reset_proof |= rp,
                                    Err(stop) => break Err(stop),
                                },
                                res = fut.as_mut() => break Ok(res),
                            }
                        }
                    };
                    match outcome {
                        Err(stop) => {
                            return self.exit_attempt(&allow_sends, Some(unsub), stop).await;
                        }
                        Ok(Err(err)) => {
                            return self
                                .exit_attempt(&allow_sends, Some(unsub), StopKind::Error(err))
                                .await;
                        }
                        Ok(Ok(_)) => {}
                    }
                }
            }
            let unsub = sub.unsubscribe_handle();
            let now = Instant::now();
            let remaining = sub.remaining(now);
            let pace_wait = next_pull_at
                .and_then(|at| at.checked_duration_since(now))
                .unwrap_or(Duration::ZERO);
            let (sleep_first, plan) =
                paced_pull_plan(sub.lifetime(), remaining, just_renewed, pace_wait);
            if !sleep_first.is_zero() {
                if let Some(stop) = self.sleep_or_stop(sleep_first, cmd_rx, tick_interval).await {
                    return self.exit_attempt(&allow_sends, Some(unsub), stop).await;
                }
                continue;
            }
            match plan {
                LeasePlan::Unusable => {
                    return self
                        .exit_attempt(&allow_sends, Some(unsub), StopKind::UnusableLease)
                        .await;
                }
                LeasePlan::Renew { exchange_budget } => {
                    let outcome = {
                        let mut fut = std::pin::pin!(
                            sub.renew_with_budget(self.sub_lifetime, exchange_budget)
                        );
                        loop {
                            tokio::select! {
                                _ = tick_interval.tick() => self.handle_tick().await,
                                cmd = cmd_rx.recv() => match self.handle_attempt_cmd_in_sub(cmd).await {
                                    Ok((rp, _)) => reset_proof |= rp,
                                    Err(stop) => break Err(stop),
                                },
                                res = fut.as_mut() => break Ok(res),
                            }
                        }
                    };
                    match outcome {
                        Err(stop) => {
                            return self.exit_attempt(&allow_sends, Some(unsub), stop).await;
                        }
                        Ok(Err(err)) => {
                            return self
                                .exit_attempt(&allow_sends, Some(unsub), StopKind::Error(err))
                                .await;
                        }
                        Ok(Ok(())) => {}
                    }
                    if sub.exceeds_max_lease() {
                        return self
                            .exit_attempt(&allow_sends, Some(unsub), StopKind::OverCap)
                            .await;
                    }
                    just_renewed = true;
                }
                LeasePlan::Pull {
                    soap_timeout,
                    exchange_budget,
                } => {
                    next_pull_at = Some(Instant::now() + MIN_PULL_INTERVAL);
                    let mut stale_batch = false;
                    let outcome = {
                        let mut fut = std::pin::pin!(sub.pull_with_budget(
                            soap_timeout,
                            exchange_budget,
                            PULL_LIMIT
                        ));
                        loop {
                            tokio::select! {
                                _ = tick_interval.tick() => self.handle_tick().await,
                                cmd = cmd_rx.recv() => match self.handle_attempt_cmd_in_sub(cmd).await {
                                    Ok((rp, mot)) => {
                                        reset_proof |= rp;
                                        stale_batch |= mot;
                                    }
                                    Err(stop) => break Err(stop),
                                },
                                res = fut.as_mut() => break Ok(res),
                            }
                        }
                    };
                    let batch = match outcome {
                        Err(stop) => {
                            return self.exit_attempt(&allow_sends, Some(unsub), stop).await;
                        }
                        Ok(Err(err)) => {
                            return self
                                .exit_attempt(&allow_sends, Some(unsub), StopKind::Error(err))
                                .await;
                        }
                        Ok(Ok(batch)) => batch,
                    };
                    if sub.exceeds_max_lease() {
                        return self
                            .exit_attempt(&allow_sends, Some(unsub), StopKind::OverCap)
                            .await;
                    }
                    if !stale_batch {
                        self.handle_pull_batch(batch).await;
                    }
                    just_renewed = false;
                }
            }
        }
    }

    async fn handle_attempt_cmd(&mut self, cmd: Option<WorkerCmd>) -> Option<StopKind> {
        self.handle_attempt_cmd_in_sub(cmd).await.err()
    }

    async fn handle_attempt_cmd_in_sub(
        &mut self,
        cmd: Option<WorkerCmd>,
    ) -> Result<(bool, bool), StopKind> {
        match cmd {
            Some(WorkerCmd::Update(spec)) => match self.apply_update(spec, true).await {
                UpdateEffect::InPlace {
                    reset_proof,
                    mode_or_topics,
                } => Ok((reset_proof, mode_or_topics)),
                UpdateEffect::Off => Err(StopKind::Off),
                UpdateEffect::SettingsChanged => Err(StopKind::SettingsChanged),
                UpdateEffect::Start => Ok((false, false)),
            },
            Some(WorkerCmd::Retry) => Ok((false, false)),
            Some(WorkerCmd::Remove) => Err(StopKind::Remove),
            Some(WorkerCmd::Shutdown) | None => Err(StopKind::Shutdown),
        }
    }

    async fn sleep_or_stop(
        &mut self,
        duration: Duration,
        cmd_rx: &mut mpsc::UnboundedReceiver<WorkerCmd>,
        tick_interval: &mut tokio::time::Interval,
    ) -> Option<StopKind> {
        let mut sleep = std::pin::pin!(tokio::time::sleep(duration));
        loop {
            tokio::select! {
                _ = tick_interval.tick() => self.handle_tick().await,
                cmd = cmd_rx.recv() => {
                    if let Some(stop) = self.handle_attempt_cmd(cmd).await {
                        return Some(stop);
                    }
                }
                _ = sleep.as_mut() => return None,
            }
        }
    }

    async fn close_open_incidents(&mut self, reason: CameraCloseReason) {
        let closed = self.incidents.close_all(reason);
        self.persist_events(closed).await;
    }

    async fn persist_events(&mut self, events: Vec<CameraIncidentEvent>) {
        if events.is_empty() {
            return;
        }
        let mut non_terminal = Vec::new();
        for ev in events {
            match ev {
                CameraIncidentEvent::Opened(_) | CameraIncidentEvent::Changed(_) => {
                    non_terminal.push(ev);
                }
                CameraIncidentEvent::Closed(state) => {
                    self.pending_closes.push(PendingClose {
                        state,
                        store_written: false,
                        mirror_written: false,
                    });
                }
            }
        }
        if !non_terminal.is_empty() {
            let sink = Arc::clone(&self.sink);
            let camera = self.camera.clone();
            let _ = tokio::task::spawn_blocking(move || {
                if let Err(err) = sink.write_non_terminal(&camera, &non_terminal) {
                    eprintln!("camera events write failed for {}: {err}", camera.as_str());
                }
            })
            .await;
        }
        self.flush_pending_closes().await;
    }

    async fn flush_pending_closes(&mut self) {
        if self.pending_closes.is_empty() {
            return;
        }
        let mut idx = 0usize;
        while idx < self.pending_closes.len() {
            if !self.pending_closes[idx].store_written {
                let sink = Arc::clone(&self.sink);
                let camera = self.camera.clone();
                let state = self.pending_closes[idx].state.clone();
                let res =
                    tokio::task::spawn_blocking(move || sink.write_close_store(&camera, &state))
                        .await;
                match res {
                    Ok(Ok(())) => self.pending_closes[idx].store_written = true,
                    Ok(Err(err)) => {
                        eprintln!(
                            "camera events close store write failed for {}: {err}",
                            self.camera.as_str()
                        );
                        idx += 1;
                        continue;
                    }
                    Err(_) => {
                        idx += 1;
                        continue;
                    }
                }
            }
            if self.pending_closes[idx].store_written && !self.pending_closes[idx].mirror_written {
                let sink = Arc::clone(&self.sink);
                let camera = self.camera.clone();
                let state = self.pending_closes[idx].state.clone();
                let res =
                    tokio::task::spawn_blocking(move || sink.write_close_mirror(&camera, &state))
                        .await;
                match res {
                    Ok(Ok(())) => self.pending_closes[idx].mirror_written = true,
                    Ok(Err(err)) => {
                        eprintln!(
                            "camera events close mirror write failed for {}: {err}",
                            self.camera.as_str()
                        );
                    }
                    Err(_) => {}
                }
            }
            idx += 1;
        }
        self.pending_closes
            .retain(|p| !p.store_written || !p.mirror_written);
    }

    async fn handle_tick(&mut self) {
        let now_us = self.now_us();
        let due = self.incidents.tick(now_us);
        self.persist_events(due).await;
        self.flush_pending_closes().await;
    }

    fn apply_connect_metadata(
        &mut self,
        clock_offset_us: Option<i64>,
        advertised_topics: Option<Vec<String>>,
    ) {
        self.clock_offset_us = clock_offset_us;
        if let Some(advertised) = advertised_topics {
            let mut entries = Vec::with_capacity(advertised.len());
            for raw_topic in &advertised {
                let (label, mapped) = self.labeler.label_topic(&self.topic_map, raw_topic);
                let mapping = mapped.map(|k| k.as_str()).unwrap_or("unmapped").to_owned();
                entries.push((label, mapping));
            }
            self.slot.set_offers_events(Some(true));
            self.slot.set_topic_set(entries);
        }
    }

    async fn handle_pull_batch(&mut self, batch: PullBatch) {
        if self.spec.active {
            self.slot.set_health(CameraEventsHealthState::Ok, None);
        }
        let receive_us = self.now_us();
        if batch.malformed_notifications > 0 {
            self.slot
                .malformed
                .fetch_add(batch.malformed_notifications, Ordering::Relaxed);
        }
        if batch.malformed_reply {
            self.slot.malformed_replies.fetch_add(1, Ordering::Relaxed);
            self.slot.partial_batches.fetch_add(1, Ordering::Relaxed);
        }
        let mut out_events = Vec::new();
        let mode = self.spec.mode;

        for raw in batch.events {
            let (topic_label, mapped_kind) = self.labeler.label_topic(&self.topic_map, &raw.topic);
            let mapping_str = mapped_kind.map(|k| k.as_str()).unwrap_or("unmapped");
            let labeled_items: Vec<(ItemLabel, ItemValueState)> = raw
                .data
                .iter()
                .map(|(k, v)| self.labeler.label_item(&self.topic_map, &raw.topic, k, v))
                .collect();
            let tracked = self
                .slot
                .note_received(topic_label.clone(), mapping_str, &labeled_items);

            let display_us = event_time_us(receive_us, raw.utc_time_us, self.clock_offset_us);
            match self.topic_map.map_event(&raw) {
                MapOutcome::Mapped(mapped) => {
                    if mode == CameraEventsMode::Observe {
                        continue;
                    }
                    let signal = match mapped.signal {
                        EventSignal::Start => CameraSignal::Start,
                        EventSignal::End => CameraSignal::End,
                        EventSignal::Pulse => CameraSignal::Pulse,
                    };
                    if mode == CameraEventsMode::Hint && mapped.signal != EventSignal::End {
                        let cb = self.hint.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        if let Some(cb) = cb {
                            match cb(self.camera.as_str(), receive_us, receive_us) {
                                HintDelivery::Applied => {
                                    self.slot.hints.fetch_add(1, Ordering::Relaxed);
                                }
                                HintDelivery::Late => {
                                    self.slot.late_hints.fetch_add(1, Ordering::Relaxed);
                                }
                                HintDelivery::Inactive => {}
                            }
                        }
                    }
                    out_events.extend(self.incidents.event_with_display(
                        receive_us,
                        display_us,
                        mapped.kind.as_str(),
                        &mapped.topic,
                        &raw.source,
                        signal,
                        Uuid::new_v4,
                    ));
                }
                MapOutcome::Ignored { .. } => {}
                MapOutcome::Malformed { .. } => {
                    self.slot.malformed.fetch_add(1, Ordering::Relaxed);
                }
                MapOutcome::Unmapped { .. } => {
                    if tracked {
                        self.slot.note_unmapped(topic_label);
                    }
                }
            }
        }
        if mode != CameraEventsMode::Observe {
            out_events.extend(self.incidents.tick(receive_us));
            self.persist_events(out_events).await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_camera_worker(
    camera: Id,
    initial_spec: CameraSpec,
    slot: Arc<CameraSlot>,
    sink: Arc<dyn IncidentSink>,
    lease: Arc<dyn LeaseStore>,
    hint: Arc<Mutex<Option<HintCallback>>>,
    server_started: Instant,
    lease_until_mono: Arc<Mutex<Option<Instant>>>,
    cmd_rx: mpsc::UnboundedReceiver<WorkerCmd>,
) {
    let mut worker = Worker::new(
        camera,
        initial_spec,
        slot,
        sink,
        lease,
        hint,
        Arc::new(WallClock),
    );
    worker.server_started = server_started;
    worker.lease_until_mono = lease_until_mono;
    run_worker_loop(worker, cmd_rx).await;
}

async fn run_worker_loop(mut worker: Worker, mut cmd_rx: mpsc::UnboundedReceiver<WorkerCmd>) {
    let mut tick_interval = tokio::time::interval_at(
        tokio::time::Instant::now() + Duration::from_secs(1),
        Duration::from_secs(1),
    );
    tick_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut start_attempt = worker.spec.active;
    if !start_attempt {
        worker.phase = WorkerPhase::Off;
        worker.slot.set_health(CameraEventsHealthState::Off, None);
    }
    loop {
        if start_attempt {
            start_attempt = false;
            if worker.run_attempt(&mut cmd_rx, &mut tick_interval).await == ExitReason::Exit {
                return;
            }
            continue;
        }
        tokio::select! {
            _ = tick_interval.tick() => worker.handle_tick().await,
            cmd = cmd_rx.recv() => match cmd {
                Some(WorkerCmd::Update(spec)) => {
                    if matches!(worker.apply_update(spec, false).await, UpdateEffect::Start) {
                        start_attempt = true;
                    }
                }
                Some(WorkerCmd::Retry) => {
                    if worker.spec.active
                        && !worker.gate_suspended()
                        && worker.phase == WorkerPhase::Stopped
                    {
                        start_attempt = true;
                    }
                }
                Some(WorkerCmd::Remove) => {
                    worker.close_open_incidents(CameraCloseReason::CameraEventsStopped).await;
                    worker.flush_pending_closes().await;
                    return;
                }
                Some(WorkerCmd::Shutdown) | None => {
                    worker.close_open_incidents(CameraCloseReason::ServerRestart).await;
                    worker.flush_pending_closes().await;
                    return;
                }
            },
        }
    }
}

fn row_from_state(
    camera: &Id,
    run: sw_analysis_store::RunId,
    s: &CameraIncidentState,
) -> IncidentRow {
    IncidentRow {
        uuid: s.id,
        run,
        camera: camera.as_str().to_owned(),
        kind: "camera".to_owned(),
        start_us: s.start_us,
        end_us: s.end_us,
        activity_start_us: s.activity_start_us,
        activity_end_us: s.activity_end_us,
        snapshot: None,
        motion_peak: None,
        motion_grid: None,
        detector_ran: None,
        camera_kind: Some(s.camera_kind.clone()),
        topic: Some(s.topic.clone()),
        end_reason: s.close.map(|r| r.as_str().to_owned()),
        tracks: Vec::new(),
        classes: Vec::new(),
        zones: Vec::new(),
        region: None,
        with_person: None,
    }
}

fn api_from_state(camera: &Id, s: &CameraIncidentState) -> anyhow::Result<Incident> {
    let clamp = |us: i64| TimeUs::try_from(us.clamp(-sw_api::MAX_EXACT, sw_api::MAX_EXACT));
    Ok(Incident {
        camera_id: camera.clone(),
        kind: "camera".to_owned(),
        start_us: clamp(s.start_us)?,
        end_us: s.end_us.map(clamp).transpose()?,
        activity_start_us: clamp(s.activity_start_us)?,
        activity_end_us: clamp(s.activity_end_us)?,
        track_ids: Vec::new(),
        classes: Vec::new(),
        zone_ids: Vec::new(),
        snapshot: None,
        motion_peak: None,
        detector_ran: None,
        camera_kind: Some(s.camera_kind.clone()),
        topic: Some(s.topic.clone()),
        related: Vec::new(),
        region: None,
        with_person: None,
        found_later: None,
    })
}

fn api_from_row(row: &IncidentRow) -> anyhow::Result<Incident> {
    let clamp = |us: i64| TimeUs::try_from(us.clamp(-sw_api::MAX_EXACT, sw_api::MAX_EXACT));
    Ok(Incident {
        camera_id: Id::try_from(row.camera.clone())?,
        kind: row.kind.clone(),
        start_us: clamp(row.start_us)?,
        end_us: row.end_us.map(clamp).transpose()?,
        activity_start_us: clamp(row.activity_start_us)?,
        activity_end_us: clamp(row.activity_end_us)?,
        track_ids: Vec::new(),
        classes: Vec::new(),
        zone_ids: Vec::new(),
        snapshot: None,
        motion_peak: None,
        detector_ran: None,
        camera_kind: row.camera_kind.clone(),
        topic: row.topic.clone(),
        related: Vec::new(),
        region: None,
        with_person: None,
        found_later: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};

    struct LocalFakecam {
        child: Child,
        trace: tempfile::TempDir,
        http: u16,
    }

    impl LocalFakecam {
        fn start(args: &[&str]) -> Self {
            Self::start_with_password(args, "fixture-secret")
        }

        fn start_with_password(args: &[&str], password: &str) -> Self {
            let trace = tempfile::tempdir().unwrap();
            let mut child = Command::new("python3")
                .arg(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../../tools/fakecam/camera.py"
                ))
                .arg("--single-stream")
                .args(args)
                .env("FAKECAM_AUDIT", trace.path().join("events"))
                .env("FAKECAM_USERNAME", "fixture")
                .env("FAKECAM_PASSWORD", password)
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let mut line = String::new();
            BufReader::new(child.stdout.take().unwrap())
                .read_line(&mut line)
                .unwrap();
            let ports: BTreeMap<String, u16> = serde_json::from_str(&line).unwrap();
            Self {
                child,
                trace,
                http: ports["http"],
            }
        }

        fn audit(&self) -> String {
            std::fs::read_to_string(self.trace.path().join("events")).unwrap_or_default()
        }

        fn url(&self) -> String {
            format!("http://127.0.0.1:{}/onvif/device_service", self.http)
        }

        fn kill_now(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    impl Drop for LocalFakecam {
        fn drop(&mut self) {
            self.kill_now();
        }
    }

    #[derive(Default)]
    struct MemLeaseStore {
        until_ms: Mutex<BTreeMap<String, i64>>,
    }

    impl LeaseStore for MemLeaseStore {
        fn load_lease_until(&self, endpoint: &str) -> anyhow::Result<i64> {
            Ok(*self.until_ms.lock().unwrap().get(endpoint).unwrap_or(&0))
        }
        fn reserve_lease(&self, endpoint: &str, until_ms: i64) -> anyhow::Result<()> {
            let mut map = self.until_ms.lock().unwrap();
            let prev = *map.get(endpoint).unwrap_or(&0);
            map.insert(endpoint.to_owned(), prev.max(until_ms));
            Ok(())
        }
        fn clear_lease(&self, endpoint: &str) -> anyhow::Result<()> {
            self.until_ms.lock().unwrap().remove(endpoint);
            Ok(())
        }
    }

    fn test_auth() -> Arc<CameraAuth> {
        Arc::new(CameraAuth::new(Default::default(), |_| true))
    }

    fn test_spec(
        url: &str,
        mode: CameraEventsMode,
        fp: &str,
        gate: Option<Arc<CameraAuth>>,
    ) -> CameraSpec {
        CameraSpec {
            active: mode != CameraEventsMode::Off,
            mode,
            management_url: Some(url.to_owned()),
            login: Some(Login::new("fixture".into(), "fixture-secret".into())),
            missing_login: false,
            auth_config: fp.to_owned(),
            auth_gate: gate,
            overrides: BTreeMap::new(),
        }
    }

    fn count_cred_calls(audit: &str) -> usize {
        audit
            .lines()
            .filter(|l| l.ends_with("-digest") || l.ends_with("-basic") || l.ends_with("-token"))
            .count()
    }

    fn count_creates(audit: &str) -> usize {
        audit
            .lines()
            .filter(|l| *l == "CreatePullPointSubscription-digest")
            .count()
    }

    fn count_event_cred_calls(audit: &str) -> usize {
        audit
            .lines()
            .filter(|l| {
                (l.starts_with("GetServiceCapabilities-")
                    || l.starts_with("GetEventProperties-")
                    || l.starts_with("CreatePullPointSubscription-")
                    || l.starts_with("PullMessages-")
                    || l.starts_with("Renew-")
                    || l.starts_with("Unsubscribe-"))
                    && (l.ends_with("-digest") || l.ends_with("-basic") || l.ends_with("-token"))
            })
            .count()
    }

    #[derive(Default)]
    struct NoopSink;
    impl IncidentSink for NoopSink {
        fn write_non_terminal(&self, _: &Id, _: &[CameraIncidentEvent]) -> anyhow::Result<()> {
            Ok(())
        }
        fn write_close_store(&self, _: &Id, _: &CameraIncidentState) -> anyhow::Result<()> {
            Ok(())
        }
        fn write_close_mirror(&self, _: &Id, _: &CameraIncidentState) -> anyhow::Result<()> {
            Ok(())
        }
    }

    async fn wait_until(msg: &str, timeout: Duration, mut pred: impl FnMut() -> bool) {
        let dl = Instant::now() + timeout;
        loop {
            if pred() {
                return;
            }
            assert!(Instant::now() < dl, "timed out waiting for: {msg}");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    fn spawn_worker(worker: Worker) -> (mpsc::UnboundedSender<WorkerCmd>, JoinHandle<()>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(run_worker_loop(worker, rx));
        (tx, task)
    }

    async fn stop_worker(tx: mpsc::UnboundedSender<WorkerCmd>, task: JoinHandle<()>) {
        let _ = tx.send(WorkerCmd::Shutdown);
        let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
    }

    #[test]
    fn lease_pull_plan_never_lets_15s_or_60s_leases_expire() {
        for lease in [Duration::from_secs(15), Duration::from_secs(60)] {
            let mut rem = lease;
            let mut renewed = false;
            for _ in 0..10 {
                match lease_pull_plan(lease, rem, renewed) {
                    LeasePlan::Pull {
                        soap_timeout,
                        exchange_budget,
                    } => {
                        assert_eq!(exchange_budget, soap_timeout + PULL_HTTP_SLACK);
                        assert!(exchange_budget < rem);
                        rem = rem.saturating_sub(exchange_budget);
                        renewed = false;
                    }
                    LeasePlan::Renew { exchange_budget } => {
                        assert!(exchange_budget <= rem);
                        rem = lease;
                        renewed = true;
                    }
                    LeasePlan::Unusable => panic!("lease {lease:?} must be usable"),
                }
            }
        }
        assert_eq!(
            lease_pull_plan(Duration::from_secs(3), Duration::from_secs(3), true),
            LeasePlan::Unusable
        );
    }

    #[tokio::test]
    async fn rule1_refusal_or_lost_sub_stops_once_until_off_and_on() {
        let cam = LocalFakecam::start(&["--events-fail-pull"]);
        let camera = Id::try_from("00000000-0000-4000-8000-000000000001".to_owned()).unwrap();
        let gate = test_auth();
        let slot = Arc::new(CameraSlot::default());
        let (tx, task) = spawn_worker(Worker::new(
            camera,
            test_spec(
                &cam.url(),
                CameraEventsMode::Incidents,
                "fp1",
                Some(gate.clone()),
            ),
            slot.clone(),
            Arc::new(NoopSink),
            Arc::new(MemLeaseStore::default()),
            Arc::new(Mutex::new(None)),
            Arc::new(WallClock),
        ));
        wait_until(
            "stopped after pull failure",
            Duration::from_secs(10),
            || {
                slot.health()
                    .error
                    .as_deref()
                    .is_some_and(|e| e.starts_with("Camera events stopped: "))
            },
        )
        .await;
        assert!(!gate.has_refusal());
        assert_eq!(count_creates(&cam.audit()), 1);

        // No automatic retry while sitting stopped.
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(count_creates(&cam.audit()), 1);

        // Mode edit while stopped does NOT retry either.
        tx.send(WorkerCmd::Update(test_spec(
            &cam.url(),
            CameraEventsMode::Hint,
            "fp1",
            Some(gate.clone()),
        )))
        .unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(count_creates(&cam.audit()), 1);

        // Off -> on is the retry (makes exactly 1 more Create, then stops again).
        tx.send(WorkerCmd::Update(test_spec(
            &cam.url(),
            CameraEventsMode::Off,
            "fp1",
            Some(gate.clone()),
        )))
        .unwrap();
        tx.send(WorkerCmd::Update(test_spec(
            &cam.url(),
            CameraEventsMode::Incidents,
            "fp1",
            Some(gate.clone()),
        )))
        .unwrap();
        wait_until(
            "second Create after off/on retry",
            Duration::from_secs(10),
            || count_creates(&cam.audit()) == 2,
        )
        .await;
        stop_worker(tx, task).await;
    }

    #[tokio::test]
    async fn rule1_http_503_on_create_stops_without_charging_gate_or_retrying() {
        let cam = LocalFakecam::start(&["--events-create-503", "1"]);
        let camera = Id::try_from("00000000-0000-4000-8000-000000000002".to_owned()).unwrap();
        let gate = test_auth();
        let slot = Arc::new(CameraSlot::default());
        let (tx, task) = spawn_worker(Worker::new(
            camera,
            test_spec(
                &cam.url(),
                CameraEventsMode::Incidents,
                "fp1",
                Some(gate.clone()),
            ),
            slot.clone(),
            Arc::new(NoopSink),
            Arc::new(MemLeaseStore::default()),
            Arc::new(Mutex::new(None)),
            Arc::new(WallClock),
        ));
        wait_until("stopped after 503", Duration::from_secs(10), || {
            slot.health().error.as_deref() == Some("Camera events stopped: temporary error")
        })
        .await;
        assert_eq!(slot.health().state, CameraEventsHealthState::Retrying);
        assert!(!gate.has_refusal());
        assert_eq!(count_creates(&cam.audit()), 1);
        stop_worker(tx, task).await;
    }

    #[tokio::test]
    async fn rule1_first_login_refused_stops_and_suspends_shared_gate() {
        let cam = LocalFakecam::start(&["--events-auth-refuse"]);
        let camera = Id::try_from("00000000-0000-4000-8000-000000000003".to_owned()).unwrap();
        let saved = Arc::new(Mutex::new(Vec::new()));
        let log = saved.clone();
        let gate = Arc::new(CameraAuth::new(Default::default(), move |s| {
            log.lock().unwrap().push(s.clone());
            true
        }));
        let slot = Arc::new(CameraSlot::default());
        let (tx, task) = spawn_worker(Worker::new(
            camera,
            test_spec(
                &cam.url(),
                CameraEventsMode::Incidents,
                "fp1",
                Some(gate.clone()),
            ),
            slot.clone(),
            Arc::new(NoopSink),
            Arc::new(MemLeaseStore::default()),
            Arc::new(Mutex::new(None)),
            Arc::new(WallClock),
        ));
        wait_until("stopped on refusal", Duration::from_secs(10), || {
            slot.health().state == CameraEventsHealthState::AuthFailed
        })
        .await;
        assert!(
            slot.health()
                .error
                .as_deref()
                .is_some_and(|e| e.starts_with("Camera events stopped: "))
        );
        assert!(gate.has_refusal());
        assert_eq!(gate.attempt().await.err(), Some(sw_ingest::Suspended));
        assert_eq!(count_event_cred_calls(&cam.audit()), 1);

        // Off -> on preserves the shared refusal and sends zero new requests.
        tx.send(WorkerCmd::Update(test_spec(
            &cam.url(),
            CameraEventsMode::Off,
            "fp1",
            Some(gate.clone()),
        )))
        .unwrap();
        wait_until("slot off", Duration::from_secs(5), || {
            slot.health().state == CameraEventsHealthState::Off
        })
        .await;
        tx.send(WorkerCmd::Update(test_spec(
            &cam.url(),
            CameraEventsMode::Incidents,
            "fp1",
            Some(gate.clone()),
        )))
        .unwrap();
        wait_until(
            "back to auth_failed without sending",
            Duration::from_secs(5),
            || slot.health().state == CameraEventsHealthState::AuthFailed,
        )
        .await;
        assert_eq!(count_event_cred_calls(&cam.audit()), 1);
        stop_worker(tx, task).await;
        gate.finish_sessions().await;
    }

    #[derive(Default)]
    struct EmptySecrets;
    impl SecretStore for EmptySecrets {
        fn get(&self, _reference: &str) -> anyhow::Result<(String, String)> {
            anyhow::bail!("missing")
        }
    }

    #[tokio::test]
    async fn rule2_mismatched_gate_fingerprint_sends_nothing() {
        let cam = LocalFakecam::start(&["--events-auth-refuse"]);
        let camera = Id::try_from("00000000-0000-4000-8000-000000000004".to_owned()).unwrap();
        let old_gate = test_auth();
        let data = tempfile::tempdir().unwrap();
        let view = sw_serve::Recorder::default();
        let mut mgr = CameraEventsManager::new(data.path().to_path_buf(), view);
        mgr.startup_recovered = true;
        let plan = CameraEventsPlan {
            version: 1,
            running: true,
            topics: BTreeMap::new(),
            cameras: vec![sw_control::CameraEventsTarget {
                camera: camera.clone(),
                archive_name: "cam-a".to_owned(),
                enabled: true,
                mode: CameraEventsMode::Incidents,
                management_url: Some(cam.url()),
                management_driver: Some("onvif".to_owned()),
                credential: None,
                auth_config: "new-fingerprint".to_owned(),
                missing_login: false,
            }],
        };
        let mut gates = BTreeMap::new();
        gates.insert(
            "cam-a".to_owned(),
            ("old-fingerprint".to_owned(), old_gate.clone()),
        );
        mgr.apply_plan(plan, &EmptySecrets, &gates);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!old_gate.has_refusal());
        assert_eq!(count_cred_calls(&cam.audit()), 0);
        mgr.finish().await;
    }

    #[tokio::test]
    async fn rule3_granted_lease_up_to_10m_saved_and_unsub_sent_on_shutdown() {
        let cam = LocalFakecam::start(&["--events-termination-s", "120"]);
        let camera = Id::try_from("00000000-0000-4000-8000-000000000005".to_owned()).unwrap();
        let lease = Arc::new(MemLeaseStore::default());
        let slot = Arc::new(CameraSlot::default());
        let (tx, task) = spawn_worker(Worker::new(
            camera.clone(),
            test_spec(
                &cam.url(),
                CameraEventsMode::Incidents,
                "fp1",
                Some(test_auth()),
            ),
            slot.clone(),
            Arc::new(NoopSink),
            lease.clone(),
            Arc::new(Mutex::new(None)),
            Arc::new(WallClock),
        ));
        wait_until("active with 120s grant", Duration::from_secs(10), || {
            slot.health().state == CameraEventsHealthState::Ok
        })
        .await;
        let ep = events_endpoint_key(&cam.url()).unwrap();
        let saved = lease.load_lease_until(&ep).unwrap();
        assert!(
            saved >= now_epoch_ms() + 115_000,
            "saved lease must cover granted 120s: {saved}"
        );
        stop_worker(tx, task).await;
        assert!(cam.audit().contains("Unsubscribe-"));
        assert_eq!(lease.load_lease_until(&ep).unwrap(), 0);
    }

    #[tokio::test]
    async fn rule3_restart_waits_out_saved_lease_before_creating_second_sub() {
        let cam = LocalFakecam::start(&["--events-termination-s", "120"]);
        let camera = Id::try_from("00000000-0000-4000-8000-000000000006".to_owned()).unwrap();
        let lease = Arc::new(MemLeaseStore::default());
        let ep = events_endpoint_key(&cam.url()).unwrap();
        lease.reserve_lease(&ep, now_epoch_ms() + 1_200).unwrap();
        let slot = Arc::new(CameraSlot::default());
        let mut worker = Worker::new(
            camera.clone(),
            test_spec(
                &cam.url(),
                CameraEventsMode::Incidents,
                "fp1",
                Some(test_auth()),
            ),
            slot.clone(),
            Arc::new(NoopSink),
            lease.clone(),
            Arc::new(Mutex::new(None)),
            Arc::new(WallClock),
        );
        worker.max_lease = Duration::from_secs(120);
        worker.server_started = Instant::now() - Duration::from_secs(120);
        let (tx, task) = spawn_worker(worker);
        wait_until("waiting for previous lease", Duration::from_secs(2), || {
            slot.health().error.as_deref() == Some("waiting for previous lease")
        })
        .await;
        assert_eq!(count_creates(&cam.audit()), 0);
        wait_until(
            "connected after lease wait",
            Duration::from_secs(10),
            || slot.health().state == CameraEventsHealthState::Ok,
        )
        .await;
        assert_eq!(count_creates(&cam.audit()), 1);
        stop_worker(tx, task).await;
    }

    #[tokio::test]
    async fn rule3_grant_over_10_minutes_unsubscribes_and_stops() {
        let cam = LocalFakecam::start(&["--events-termination-s", "650"]);
        let camera = Id::try_from("00000000-0000-4000-8000-000000000007".to_owned()).unwrap();
        let slot = Arc::new(CameraSlot::default());
        let (tx, task) = spawn_worker(Worker::new(
            camera,
            test_spec(
                &cam.url(),
                CameraEventsMode::Incidents,
                "fp1",
                Some(test_auth()),
            ),
            slot.clone(),
            Arc::new(NoopSink),
            Arc::new(MemLeaseStore::default()),
            Arc::new(Mutex::new(None)),
            Arc::new(WallClock),
        ));
        wait_until("stopped on lease over 10m", Duration::from_secs(10), || {
            slot.health().state == CameraEventsHealthState::NotSupported
                && cam.audit().contains("Unsubscribe-")
        })
        .await;
        assert_eq!(
            slot.health().error.as_deref(),
            Some("Camera events stopped: the camera's subscription time is too long")
        );
        stop_worker(tx, task).await;
    }

    #[tokio::test]
    async fn finding6_active_mode_edit_resets_proof_without_second_create() {
        let cam = LocalFakecam::start(&["--events-termination-s", "6"]);
        let camera = Id::try_from("00000000-0000-4000-8000-000000000008".to_owned()).unwrap();
        let saved = Arc::new(Mutex::new(Vec::new()));
        let log = saved.clone();
        let gate = Arc::new(CameraAuth::new(Default::default(), move |s| {
            log.lock().unwrap().push(s.clone());
            true
        }));
        let slot = Arc::new(CameraSlot::default());
        let (tx, task) = spawn_worker(Worker::new_with_lease(
            camera,
            test_spec(
                &cam.url(),
                CameraEventsMode::Incidents,
                "fp1",
                Some(gate.clone()),
            ),
            slot.clone(),
            Arc::new(NoopSink),
            Arc::new(MemLeaseStore::default()),
            Arc::new(Mutex::new(None)),
            Arc::new(WallClock),
            Duration::from_secs(6),
            Duration::from_secs(6),
            Duration::from_millis(500),
        ));
        wait_until("active in incidents", Duration::from_secs(10), || {
            slot.health().state == CameraEventsHealthState::Ok
        })
        .await;
        wait_until("initial auth saves", Duration::from_secs(3), || {
            saved.lock().unwrap().len() >= 2
        })
        .await;
        let saves_before = saved.lock().unwrap().len();
        tx.send(WorkerCmd::Update(test_spec(
            &cam.url(),
            CameraEventsMode::Observe,
            "fp1",
            Some(gate.clone()),
        )))
        .unwrap();
        wait_until(
            "next request reserves attempt under observe",
            Duration::from_secs(10),
            || saved.lock().unwrap().len() >= saves_before + 2,
        )
        .await;
        assert_eq!(count_creates(&cam.audit()), 1);
        stop_worker(tx, task).await;
        gate.finish_sessions().await;
    }

    #[tokio::test]
    async fn finding2_refusal_during_unsub_survives_held_handshake_lock() {
        let cam = LocalFakecam::start(&["--events-termination-s", "60"]);
        let saved = Arc::new(Mutex::new(Vec::new()));
        let log = saved.clone();
        let gate = Arc::new(CameraAuth::new(Default::default(), move |s| {
            log.lock().unwrap().push(s.clone());
            true
        }));
        let hooks = WorkerSendHooks {
            lease_key: "127.0.0.1:1".to_owned(),
            allow_sends: Arc::new(AtomicBool::new(true)),
            auth_gate: gate.clone(),
            lease: Arc::new(MemLeaseStore::default()),
            lease_until_mono: Arc::new(Mutex::new(None)),
            lease_safety_margin: LEASE_SAFETY_MARGIN,
            max_lease: MAX_SUB_LEASE,
        };
        let plan_attempt = gate.attempt().await.unwrap();
        hooks.record_later_refusal_now();
        assert!(gate.has_refusal());
        plan_attempt.not_refused();
        assert!(gate.has_refusal());
        gate.finish_sessions().await;
        let last_json = serde_json::to_value(saved.lock().unwrap().last().unwrap()).unwrap();
        assert!(last_json["failures"].as_u64().unwrap() >= 1);
        drop(cam);
    }

    #[tokio::test]
    async fn finding4_dropped_renew_waits_out_lease_and_never_creates_second_sub() {
        let cam = LocalFakecam::start(&[
            "--events-termination-s",
            "6",
            "--events-renew-drop",
            "--events-renew-extend-s",
            "6",
            "--events-unsub-mode",
            "hang",
        ]);
        let camera = Id::try_from("00000000-0000-4000-8000-00000000000a".to_owned()).unwrap();
        let lease = Arc::new(MemLeaseStore::default());
        let slot = Arc::new(CameraSlot::default());
        let (tx, task) = spawn_worker(Worker::new_with_lease(
            camera.clone(),
            test_spec(
                &cam.url(),
                CameraEventsMode::Incidents,
                "fp1",
                Some(test_auth()),
            ),
            slot.clone(),
            Arc::new(NoopSink),
            lease.clone(),
            Arc::new(Mutex::new(None)),
            Arc::new(WallClock),
            Duration::from_secs(6),
            Duration::from_secs(6),
            Duration::from_millis(500),
        ));
        wait_until("renew dropped", Duration::from_secs(15), || {
            cam.audit().contains("Renew-dropped-after-extend")
        })
        .await;
        // Simulate hard crash (abort task without sending Unsubscribe).
        task.abort();
        let _ = task.await;
        drop(tx);

        let slot2 = Arc::new(CameraSlot::default());
        let (tx2, task2) = spawn_worker(Worker::new_with_lease(
            camera,
            test_spec(
                &cam.url(),
                CameraEventsMode::Incidents,
                "fp1",
                Some(test_auth()),
            ),
            slot2.clone(),
            Arc::new(NoopSink),
            lease,
            Arc::new(Mutex::new(None)),
            Arc::new(WallClock),
            Duration::from_secs(6),
            Duration::from_secs(6),
            Duration::from_millis(500),
        ));
        wait_until(
            "second worker waits for lease",
            Duration::from_secs(2),
            || slot2.health().error.as_deref() == Some("waiting for previous lease"),
        )
        .await;
        wait_until(
            "second worker ok after lease wait",
            Duration::from_secs(25),
            || slot2.health().state == CameraEventsHealthState::Ok,
        )
        .await;
        let audit = cam.audit();
        assert!(
            !audit
                .lines()
                .any(|l| l.starts_with("sub-live=") && l != "sub-live=0" && l != "sub-live=1"),
            "must never have two live subscriptions:\n{audit}"
        );
        stop_worker(tx2, task2).await;
    }

    #[tokio::test]
    async fn finding4_mono_holdoff_survives_cleared_wall_clock_deadline() {
        let cam = LocalFakecam::start(&["--events-termination-s", "6"]);
        let camera = Id::try_from("00000000-0000-4000-8000-00000000000c".to_owned()).unwrap();
        let slot = Arc::new(CameraSlot::default());
        let worker = Worker::new(
            camera,
            test_spec(&cam.url(), CameraEventsMode::Off, "fp1", Some(test_auth())),
            slot.clone(),
            Arc::new(NoopSink),
            Arc::new(MemLeaseStore::default()),
            Arc::new(Mutex::new(None)),
            Arc::new(WallClock),
        );
        *worker.lease_until_mono.lock().unwrap() =
            Some(Instant::now() + Duration::from_millis(800));
        let (tx, task) = spawn_worker(worker);
        tx.send(WorkerCmd::Update(test_spec(
            &cam.url(),
            CameraEventsMode::Incidents,
            "fp1",
            Some(test_auth()),
        )))
        .unwrap();
        wait_until("waiting for mono holdoff", Duration::from_secs(2), || {
            slot.health().error.as_deref() == Some("waiting for previous lease")
        })
        .await;
        assert_eq!(count_creates(&cam.audit()), 0);
        wait_until(
            "waits out mono holdoff then connects",
            Duration::from_secs(10),
            || slot.health().state == CameraEventsHealthState::Ok,
        )
        .await;
        assert_eq!(count_creates(&cam.audit()), 1);
        stop_worker(tx, task).await;
    }

    #[tokio::test]
    async fn finding7_ambiguous_after_proof_and_bare_501_do_not_charge_or_mark_unsupported() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for mode in ["401-no-chal", "501"] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                while let Ok((mut sock, _)) = listener.accept().await {
                    let mut buf = vec![0u8; 8192];
                    let got = sock.read(&mut buf).await.unwrap_or(0);
                    if got == 0 {
                        continue;
                    }
                    let req = String::from_utf8_lossy(&buf[..got]).to_string();
                    let has_auth = req.to_ascii_lowercase().contains("authorization:");
                    let (status, hdr, body) = if req.contains("GetSystemDateAndTime") {
                        ("200 OK", "", r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:d="http://www.onvif.org/ver10/device/wsdl"><s:Body><d:GetSystemDateAndTimeResponse><d:SystemDateAndTime><UTCDateTime><Time><Hour>12</Hour><Minute>0</Minute><Second>0</Second></Time><Date><Year>2026</Year><Month>12</Month><Day>19</Day></Date></UTCDateTime></d:SystemDateAndTime></d:GetSystemDateAndTimeResponse></s:Body></s:Envelope>"#.to_owned())
                    } else if !has_auth
                        && (req.contains("GetDeviceInformation")
                            || req.contains("GetCapabilities")
                            || req.contains("GetEventProperties")
                            || req.contains("CreatePullPointSubscription"))
                    {
                        (
                            "401 Unauthorized",
                            "WWW-Authenticate: Digest realm=\"fixture\", qop=\"auth\", nonce=\"abc\", algorithm=MD5\r\n",
                            String::new(),
                        )
                    } else if req.contains("GetDeviceInformation") {
                        ("200 OK", "", r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:d="http://www.onvif.org/ver10/device/wsdl"><s:Body><d:GetDeviceInformationResponse/></s:Body></s:Envelope>"#.to_owned())
                    } else if req.contains("GetCapabilities") {
                        (
                            "200 OK",
                            "",
                            format!(
                                r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:d="http://www.onvif.org/ver10/device/wsdl"><s:Body><d:GetCapabilitiesResponse><Capabilities><Events><XAddr>http://{addr}/onvif/event_service</XAddr></Events></Capabilities></d:GetCapabilitiesResponse></s:Body></s:Envelope>"#
                            ),
                        )
                    } else if req.contains("GetServiceCapabilities") {
                        ("200 OK", "", r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:m="http://www.onvif.org/ver10/events/wsdl"><s:Body><m:GetServiceCapabilitiesResponse><m:Capabilities WSPullPointSupport="true"/></m:GetServiceCapabilitiesResponse></s:Body></s:Envelope>"#.to_owned())
                    } else if req.contains("GetEventProperties") {
                        ("200 OK", "", r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:m="http://www.onvif.org/ver10/events/wsdl"><s:Body><m:GetEventPropertiesResponse><TopicSet/></m:GetEventPropertiesResponse></s:Body></s:Envelope>"#.to_owned())
                    } else if mode == "501" {
                        ("501 Not Implemented", "", String::new())
                    } else {
                        ("401 Unauthorized", "", String::new())
                    };
                    let resp = format!(
                        "HTTP/1.1 {status}\r\n{hdr}Content-Type: application/soap+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            });
            let camera = Id::try_from("00000000-0000-4000-8000-00000000000b".to_owned()).unwrap();
            let gate = test_auth();
            let slot = Arc::new(CameraSlot::default());
            let (tx, task) = spawn_worker(Worker::new(
                camera,
                test_spec(
                    &format!("http://{addr}/onvif/device_service"),
                    CameraEventsMode::Incidents,
                    "fp1",
                    Some(gate.clone()),
                ),
                slot.clone(),
                Arc::new(NoopSink),
                Arc::new(MemLeaseStore::default()),
                Arc::new(Mutex::new(None)),
                Arc::new(WallClock),
            ));
            let expected = if mode == "501" {
                "Camera events stopped: temporary error"
            } else {
                "Camera events stopped: ambiguous login reply"
            };
            wait_until("stopped", Duration::from_secs(10), || {
                slot.health().error.as_deref() == Some(expected)
            })
            .await;
            assert!(!gate.has_refusal(), "{mode} must not charge shared refusal");
            assert_eq!(slot.health().state, CameraEventsHealthState::Retrying);
            stop_worker(tx, task).await;
            server.abort();
        }
    }

    #[tokio::test]
    async fn restart_reconcile_and_labeler_privacy_checks() {
        // Labeler keeps configured labels separate from aliases and never leaks raw values.
        let mut labeler = TopicLabeler::new();
        let map = TopicMap::with_overrides(BTreeMap::from([(
            "topic-1".to_owned(),
            TopicOverride {
                kind: CameraEventKind::Motion,
                item: Some("State".to_owned()),
            },
        )]));
        let slot = CameraSlot::default();
        let (cfg_label, _) = labeler.label_topic(&map, "topic-1");
        let (alias_label, _) = labeler.label_topic(&map, "secret-vendor-topic");
        assert_eq!(cfg_label, TopicLabel::Configured("topic-1".to_owned()));
        assert_eq!(alias_label, TopicLabel::Alias(1));
        assert!(slot.note_received(
            cfg_label,
            "motion",
            &[(ItemLabel::Declared("State".into()), ItemValueState::On)]
        ));
        assert!(slot.note_received(
            alias_label,
            "unmapped",
            &[(ItemLabel::Alias(1), ItemValueState::Other)]
        ));
        let diag = slot.diagnostics().to_string();
        assert!(!diag.contains("secret-vendor-topic"));
        assert!(diag.contains("\"topics\""));
        assert!(diag.contains("\"unknown_topics\""));

        // Startup recovery closes store before mirror.
        let dir = tempfile::tempdir().unwrap();
        let mut control = Control::open(dir.path()).unwrap();
        let (db_path, packs_dir) = crate::analysis_config::store_paths(dir.path());
        let mut store = AnalysisStore::open(&db_path, &packs_dir).unwrap();
        let run = store
            .live_run(NewRun {
                kind: RunKind::Live,
                model: "none".into(),
                model_sha256: String::new(),
                compute: "none".into(),
                label: None,
                started_us: 0,
            })
            .unwrap();
        let inc_uuid = Uuid::new_v4();
        let cam_id = Id::try_from("00000000-0000-4000-8000-0000000000aa".to_owned()).unwrap();
        store
            .write_camera_incident(&IncidentRow {
                uuid: inc_uuid,
                run: run.id,
                camera: cam_id.as_str().to_owned(),
                kind: "camera".into(),
                start_us: 1_000_000,
                end_us: None,
                activity_start_us: 1_000_000,
                activity_end_us: 2_000_000,
                snapshot: None,
                motion_peak: None,
                motion_grid: None,
                detector_ran: None,
                camera_kind: Some("person".into()),
                topic: Some("tns1:RuleEngine/MyRuleDetector/PeopleDetect".into()),
                end_reason: None,
                tracks: vec![],
                classes: vec![],
                zones: vec![],
                region: None,
                with_person: None,
            })
            .unwrap();
        drop(store);
        let mut mgr =
            CameraEventsManager::new(dir.path().to_path_buf(), sw_serve::Recorder::default());
        assert!(mgr.recover_on_start(&mut control));
        let store = AnalysisStore::open(&db_path, &packs_dir).unwrap();
        let row = store
            .reader()
            .unwrap()
            .incident(inc_uuid)
            .unwrap()
            .unwrap()
            .row;
        assert_eq!(row.end_reason.as_deref(), Some("server_restart"));
    }

    #[tokio::test]
    async fn review241_finding2_remove_sends_unsubscribe_and_url_edit_stops() {
        // 1. Removing a healthy camera via CameraEventsManager::apply_plan sends Remove and drops
        //    cmd_tx; the worker must STILL complete Unsubscribe before exiting.
        let cam = LocalFakecam::start(&["--events-termination-s", "60"]);
        let camera = Id::try_from("00000000-0000-4000-8000-0000000000d1".to_owned()).unwrap();
        let gate = test_auth();
        let data = tempfile::tempdir().unwrap();
        let mut mgr =
            CameraEventsManager::new(data.path().to_path_buf(), sw_serve::Recorder::default());
        mgr.startup_recovered = true;
        struct TestSecret;
        impl SecretStore for TestSecret {
            fn get(&self, _reference: &str) -> anyhow::Result<(String, String)> {
                Ok(("fixture".to_owned(), "fixture-secret".to_owned()))
            }
        }
        let control = Control::open(data.path()).unwrap();
        drop(control);
        let plan_with = CameraEventsPlan {
            version: 1,
            running: true,
            topics: BTreeMap::new(),
            cameras: vec![sw_control::CameraEventsTarget {
                camera: camera.clone(),
                archive_name: "cam-rm".to_owned(),
                enabled: true,
                mode: CameraEventsMode::Incidents,
                management_url: Some(cam.url()),
                management_driver: Some("onvif".to_owned()),
                credential: Some("vault-ref".to_owned()),
                auth_config: "fp-rm".to_owned(),
                missing_login: false,
            }],
        };
        let mut gates = BTreeMap::new();
        gates.insert("cam-rm".to_owned(), ("fp-rm".to_owned(), gate.clone()));
        mgr.apply_plan(plan_with, &TestSecret, &gates);
        wait_until(
            "camera healthy before remove",
            Duration::from_secs(10),
            || mgr.health(&camera).state == CameraEventsHealthState::Ok,
        )
        .await;
        let plan_without = CameraEventsPlan {
            version: 2,
            running: true,
            topics: BTreeMap::new(),
            cameras: Vec::new(),
        };
        mgr.apply_plan(plan_without, &TestSecret, &gates);
        wait_until(
            "Unsubscribe sent after camera removal",
            Duration::from_secs(5),
            || cam.audit().contains("Unsubscribe-"),
        )
        .await;
        mgr.finish().await;

        // 2. Active URL edit unsubscribes the old camera and stops (no automatic Create on new URL).
        let cam_a = LocalFakecam::start(&["--events-termination-s", "60"]);
        let cam_b = LocalFakecam::start(&["--events-termination-s", "60"]);
        let camera2 = Id::try_from("00000000-0000-4000-8000-0000000000d2".to_owned()).unwrap();
        let slot = Arc::new(CameraSlot::default());
        let (tx, task) = spawn_worker(Worker::new(
            camera2,
            test_spec(
                &cam_a.url(),
                CameraEventsMode::Incidents,
                "fp1",
                Some(test_auth()),
            ),
            slot.clone(),
            Arc::new(NoopSink),
            Arc::new(MemLeaseStore::default()),
            Arc::new(Mutex::new(None)),
            Arc::new(WallClock),
        ));
        wait_until("cam_a ok", Duration::from_secs(10), || {
            slot.health().state == CameraEventsHealthState::Ok
        })
        .await;
        tx.send(WorkerCmd::Update(test_spec(
            &cam_b.url(),
            CameraEventsMode::Incidents,
            "fp1",
            Some(test_auth()),
        )))
        .unwrap();
        wait_until("stopped after url edit", Duration::from_secs(5), || {
            slot.health().error.as_deref() == Some("Camera events stopped: settings changed")
                && cam_a.audit().contains("Unsubscribe-")
        })
        .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(count_creates(&cam_b.audit()), 0);
        stop_worker(tx, task).await;
    }

    #[tokio::test]
    async fn review241_finding1_over_cap_grant_and_clock_jump_wait_across_restart() {
        // Case A: 8s grant over 3s cap with hanging Unsubscribe must persist full 8s grant end
        // before cleanup and prevent sub-live=2 on immediate restart.
        let cam =
            LocalFakecam::start(&["--events-termination-s", "8", "--events-unsub-mode", "hang"]);
        let camera = Id::try_from("00000000-0000-4000-8000-0000000000e1".to_owned()).unwrap();
        let lease = Arc::new(MemLeaseStore::default());
        let slot1 = Arc::new(CameraSlot::default());
        let mut worker1 = Worker::new_with_lease(
            camera.clone(),
            test_spec(
                &cam.url(),
                CameraEventsMode::Incidents,
                "fp1",
                Some(test_auth()),
            ),
            slot1.clone(),
            Arc::new(NoopSink),
            lease.clone(),
            Arc::new(Mutex::new(None)),
            Arc::new(WallClock),
            Duration::from_secs(2),
            Duration::from_secs(3),
            Duration::from_millis(500),
        );
        // Write-ahead reservation is 3 + 2*1 + 0.5 = 5.5s, shorter than the 8s grant.
        worker1.create_budget = Duration::from_secs(1);
        let (tx1, task1) = spawn_worker(worker1);
        let created_at = Instant::now();
        wait_until(
            "worker 1 stops on over-cap",
            Duration::from_secs(10),
            || {
                slot1.health().error.as_deref()
                    == Some("Camera events stopped: the camera's subscription time is too long")
            },
        )
        .await;
        let ep = events_endpoint_key(&cam.url()).unwrap();
        let saved = lease.load_lease_until(&ep).unwrap();
        assert!(
            saved >= now_epoch_ms() + 7_000,
            "full over-cap 8s grant end must be persisted before cleanup: {saved}"
        );
        stop_worker(tx1, task1).await;

        let slot2 = Arc::new(CameraSlot::default());
        let mut worker2 = Worker::new_with_lease(
            camera.clone(),
            test_spec(
                &cam.url(),
                CameraEventsMode::Incidents,
                "fp1",
                Some(test_auth()),
            ),
            slot2.clone(),
            Arc::new(NoopSink),
            lease.clone(),
            Arc::new(Mutex::new(None)),
            Arc::new(WallClock),
            Duration::from_secs(2),
            Duration::from_secs(3),
            Duration::from_millis(500),
        );
        worker2.create_budget = Duration::from_secs(1);
        let (tx2, task2) = spawn_worker(worker2);
        wait_until("worker 2 waits for lease", Duration::from_secs(2), || {
            slot2.health().error.as_deref() == Some("waiting for previous lease")
        })
        .await;
        // Must wait until after worker 1's 8s grant expires (never sub-live=2).
        wait_until("worker 2 creates after 8s", Duration::from_secs(20), || {
            count_creates(&cam.audit()) == 2
        })
        .await;
        assert!(created_at.elapsed() >= Duration::from_secs(7));
        let audit = cam.audit();
        assert!(
            !audit
                .lines()
                .any(|l| l.starts_with("sub-live=") && l != "sub-live=0" && l != "sub-live=1"),
            "must never have two live subscriptions:\n{audit}"
        );
        stop_worker(tx2, task2).await;

        // Case B: uncleared row with past wall-clock deadline (clock jump forward across restart)
        // must still wait the full cap from server start.
        let cam2 = LocalFakecam::start(&["--events-termination-s", "2"]);
        let camera2 = Id::try_from("00000000-0000-4000-8000-0000000000e2".to_owned()).unwrap();
        let lease2 = Arc::new(MemLeaseStore::default());
        let ep2 = events_endpoint_key(&cam2.url()).unwrap();
        lease2.reserve_lease(&ep2, 1).unwrap();
        let slot3 = Arc::new(CameraSlot::default());
        let restart_at = Instant::now();
        let (tx3, task3) = spawn_worker(Worker::new_with_lease(
            camera2,
            test_spec(
                &cam2.url(),
                CameraEventsMode::Incidents,
                "fp1",
                Some(test_auth()),
            ),
            slot3.clone(),
            Arc::new(NoopSink),
            lease2,
            Arc::new(Mutex::new(None)),
            Arc::new(WallClock),
            Duration::from_secs(2),
            Duration::from_secs(2),
            Duration::from_millis(500),
        ));
        wait_until("worker 3 waits full cap", Duration::from_secs(1), || {
            slot3.health().error.as_deref() == Some("waiting for previous lease")
        })
        .await;
        assert_eq!(count_creates(&cam2.audit()), 0);
        wait_until(
            "worker 3 creates after cap",
            Duration::from_secs(10),
            || count_creates(&cam2.audit()) == 1,
        )
        .await;
        assert!(
            restart_at.elapsed() >= Duration::from_millis(1900),
            "elapsed {:?} shorter than 2s cap",
            restart_at.elapsed()
        );
        stop_worker(tx3, task3).await;
    }

    #[tokio::test]
    async fn review241_finding5_fast_replies_pace_pulls_at_1s_and_renew_if_margin_short() {
        let cam = LocalFakecam::start(&[
            "--events-termination-s",
            "60",
            "--events-pull-blob",
            "many-malformed",
        ]);
        let camera = Id::try_from("00000000-0000-4000-8000-0000000000f5".to_owned()).unwrap();
        let slot = Arc::new(CameraSlot::default());
        let (tx, task) = spawn_worker(Worker::new(
            camera,
            test_spec(
                &cam.url(),
                CameraEventsMode::Incidents,
                "fp1",
                Some(test_auth()),
            ),
            slot.clone(),
            Arc::new(NoopSink),
            Arc::new(MemLeaseStore::default()),
            Arc::new(Mutex::new(None)),
            Arc::new(WallClock),
        ));
        wait_until(
            "active on fast malformed pulls",
            Duration::from_secs(10),
            || slot.health().state == CameraEventsHealthState::Ok,
        )
        .await;
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let pulls = cam
            .audit()
            .lines()
            .filter(|l| *l == "PullMessages-digest")
            .count();
        assert!(
            pulls <= 3,
            "fast pull replies must be paced to >= 1 s between starts, got {pulls} pulls"
        );
        stop_worker(tx, task).await;

        // When waiting 1s would consume the renewal margin (15s lease has ~11s margin), renew first.
        let (wait, plan) = paced_pull_plan(
            Duration::from_secs(15),
            Duration::from_millis(11_500),
            false,
            MIN_PULL_INTERVAL,
        );
        assert_eq!(wait, Duration::ZERO);
        assert!(matches!(plan, LeasePlan::Renew { .. }));
    }

    #[tokio::test]
    async fn review241_finding6_removed_and_readded_camera_waits_for_endpoint_lease() {
        let cam = LocalFakecam::start(&[
            "--events-termination-s",
            "60",
            "--events-unsub-mode",
            "hang",
        ]);
        let cam_a = Id::try_from("00000000-0000-4000-8000-0000000000f6".to_owned()).unwrap();
        let cam_b = Id::try_from("00000000-0000-4000-8000-0000000000f7".to_owned()).unwrap();
        let data = tempfile::tempdir().unwrap();
        let _control = Control::open(data.path()).unwrap();
        struct TestSecret;
        impl SecretStore for TestSecret {
            fn get(&self, _reference: &str) -> anyhow::Result<(String, String)> {
                Ok(("fixture".to_owned(), "fixture-secret".to_owned()))
            }
        }
        let mut mgr =
            CameraEventsManager::new(data.path().to_path_buf(), sw_serve::Recorder::default());
        mgr.startup_recovered = true;
        let gate = test_auth();
        let mut gates = BTreeMap::new();
        gates.insert("cam-a".to_owned(), ("fp".to_owned(), gate.clone()));
        gates.insert("cam-b".to_owned(), ("fp".to_owned(), gate.clone()));
        let make_target = |id: &Id, name: &str| sw_control::CameraEventsTarget {
            camera: id.clone(),
            archive_name: name.to_owned(),
            enabled: true,
            mode: CameraEventsMode::Incidents,
            management_url: Some(cam.url()),
            management_driver: Some("onvif".to_owned()),
            credential: Some("vault-ref".to_owned()),
            auth_config: "fp".to_owned(),
            missing_login: false,
        };
        mgr.apply_plan(
            CameraEventsPlan {
                version: 1,
                running: true,
                topics: BTreeMap::new(),
                cameras: vec![make_target(&cam_a, "cam-a")],
            },
            &TestSecret,
            &gates,
        );
        wait_until("cam_a active", Duration::from_secs(10), || {
            mgr.health(&cam_a).state == CameraEventsHealthState::Ok
        })
        .await;
        // Remove cam_a (Unsubscribe hangs so lease stays persisted by endpoint) and add cam_b.
        mgr.apply_plan(
            CameraEventsPlan {
                version: 2,
                running: true,
                topics: BTreeMap::new(),
                cameras: vec![make_target(&cam_b, "cam-b")],
            },
            &TestSecret,
            &gates,
        );
        wait_until(
            "re-added cam_b waits for endpoint lease",
            Duration::from_secs(5),
            || mgr.health(&cam_b).error.as_deref() == Some("waiting for previous lease"),
        )
        .await;
        assert_eq!(count_creates(&cam.audit()), 1);
        let audit = cam.audit();
        assert!(
            !audit
                .lines()
                .any(|l| l.starts_with("sub-live=") && l != "sub-live=0" && l != "sub-live=1"),
            "must never have two live subscriptions:\n{audit}"
        );
        mgr.finish().await;
    }

    #[tokio::test]
    async fn review241_finding7_pull_only_challenge_stops_with_clear_message() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let pull_with_auth = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let pull_auth_s = Arc::clone(&pull_with_auth);
        let server = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = vec![0u8; 8192];
                let got = sock.read(&mut buf).await.unwrap_or(0);
                if got == 0 {
                    continue;
                }
                let req = String::from_utf8_lossy(&buf[..got]).to_string();
                let has_auth = req.to_ascii_lowercase().contains("authorization:");
                let (status, hdr, body) = if req.contains("GetSystemDateAndTime") {
                    ("200 OK", "", r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:d="http://www.onvif.org/ver10/device/wsdl"><s:Body><d:GetSystemDateAndTimeResponse><d:SystemDateAndTime><UTCDateTime><Time><Hour>12</Hour><Minute>0</Minute><Second>0</Second></Time><Date><Year>2026</Year><Month>12</Month><Day>19</Day></Date></UTCDateTime></d:SystemDateAndTime></d:GetSystemDateAndTimeResponse></s:Body></s:Envelope>"#.to_owned())
                } else if req.contains("GetDeviceInformation") {
                    ("200 OK", "", r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:d="http://www.onvif.org/ver10/device/wsdl"><s:Body><d:GetDeviceInformationResponse/></s:Body></s:Envelope>"#.to_owned())
                } else if req.contains("GetCapabilities") {
                    (
                        "200 OK",
                        "",
                        format!(
                            r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:d="http://www.onvif.org/ver10/device/wsdl"><s:Body><d:GetCapabilitiesResponse><Capabilities><Events><XAddr>http://{addr}/onvif/event_service</XAddr></Events></Capabilities></d:GetCapabilitiesResponse></s:Body></s:Envelope>"#
                        ),
                    )
                } else if req.contains("GetServiceCapabilities") {
                    ("200 OK", "", r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:m="http://www.onvif.org/ver10/events/wsdl"><s:Body><m:GetServiceCapabilitiesResponse><m:Capabilities WSPullPointSupport="true"/></m:GetServiceCapabilitiesResponse></s:Body></s:Envelope>"#.to_owned())
                } else if req.contains("GetEventProperties") {
                    ("200 OK", "", r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:m="http://www.onvif.org/ver10/events/wsdl"><s:Body><m:GetEventPropertiesResponse><TopicSet/></m:GetEventPropertiesResponse></s:Body></s:Envelope>"#.to_owned())
                } else if req.contains("CreatePullPointSubscription") {
                    (
                        "200 OK",
                        "",
                        format!(
                            r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:m="http://www.onvif.org/ver10/events/wsdl" xmlns:wsnt="http://docs.oasis-open.org/wsn/b-2" xmlns:wsa="http://www.w3.org/2005/08/addressing"><s:Body><m:CreatePullPointSubscriptionResponse><m:SubscriptionReference><wsa:Address>http://{addr}/onvif/pullpoint/1</wsa:Address></m:SubscriptionReference><wsnt:CurrentTime>2026-12-19T12:00:00Z</wsnt:CurrentTime><wsnt:TerminationTime>2026-12-19T12:01:00Z</wsnt:TerminationTime></m:CreatePullPointSubscriptionResponse></s:Body></s:Envelope>"#
                        ),
                    )
                } else if req.contains("PullMessages") {
                    if has_auth {
                        pull_auth_s.fetch_add(1, Ordering::SeqCst);
                    }
                    (
                        "401 Unauthorized",
                        "WWW-Authenticate: Digest realm=\"fixture\", qop=\"auth\", nonce=\"n1\", algorithm=MD5\r\n",
                        String::new(),
                    )
                } else {
                    ("200 OK", "", r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:wsnt="http://docs.oasis-open.org/wsn/b-2"><s:Body><wsnt:UnsubscribeResponse/></s:Body></s:Envelope>"#.to_owned())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\n{hdr}Content-Type: application/soap+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
        let camera = Id::try_from("00000000-0000-4000-8000-0000000000f8".to_owned()).unwrap();
        let gate = test_auth();
        let slot = Arc::new(CameraSlot::default());
        let (tx, task) = spawn_worker(Worker::new(
            camera,
            test_spec(
                &format!("http://{addr}/onvif/device_service"),
                CameraEventsMode::Incidents,
                "fp1",
                Some(gate.clone()),
            ),
            slot.clone(),
            Arc::new(NoopSink),
            Arc::new(MemLeaseStore::default()),
            Arc::new(Mutex::new(None)),
            Arc::new(WallClock),
        ));
        wait_until("stopped on pull-only auth", Duration::from_secs(10), || {
            slot.health().error.as_deref()
                == Some("Camera events stopped: the camera can't confirm the login first")
        })
        .await;
        assert_eq!(slot.health().state, CameraEventsHealthState::AuthFailed);
        assert_eq!(pull_with_auth.load(Ordering::SeqCst), 0);
        assert!(!gate.has_refusal());
        stop_worker(tx, task).await;
        server.abort();
    }
}
