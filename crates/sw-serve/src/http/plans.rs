//! Video settings plans: preview, read and apply.
//!
//! A preview logs in to each selected camera, reads its settings and changes nothing. An apply writes only what its
//! preview showed, through sw-camera's plan executor, one apply per camera at a time (see the lanes below): it
//! rechecks the reviewed inputs and the camera's read-back before writing, verifies by
//! reading back and sampling a fresh stream, and restores the previous settings when it cannot verify.
//!
//! Every request a plan sends to a camera passes two checks, in this order. The recorder's login gate for that camera
//! decides whether anything may be sent at all (nothing while the account has a counted refusal) and counts each
//! outcome against the camera's own budget, kept in its stored row. Every configured camera has that gate, whether
//! the recorder is running it or not, and every request of an apply (read, write, stream sample, keyframe) goes
//! through it, so a refusal at any step is seen by the next sender. The camera vault then decides which pair: only the camera's configured
//! credential, and never a pair it has seen refused for that device. A write whose outcome is unknown is never
//! followed by another write to that camera, the restoring one included.
//!
//! When a target verifies, the server saves the values it applied as that camera's own values (its policy) itself,
//! before the target's outcome says `verified`, and the outcome carries what the save did (`own_save`, capability
//! video.save_own): so the save happens whether or not anyone is still watching the plan. Each target is saved and
//! published as soon as it ends, never after the rest of its plan. Each camera has an apply lane, held from reading
//! its configuration before writing until its outcome is published, so a later apply to it always sees an earlier
//! one's save. The lanes are the only serialization: a plan takes the lanes of all its cameras, in camera ID order
//! after the camera vault is let go, before any of its hardware work, and holds each until that camera's outcome is
//! published (its last work in the plan), so plans on cameras they don't share run at the same time
//!  and a plan's targets run in its order. The configuration writer never takes a lane.
//!
//! An apply never stops or restarts recording. A preview warns `camera_restarts_stream` when a requested change of
//! codec or resolution makes the camera restart its own streams. Plans live in memory: for their five-minute review
//! period, and for an hour after they finish. Camera work runs on a thread of its own, never inside a database
//! transaction or with a control permit.
use super::*;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    net::{IpAddr, SocketAddr},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use sw_api::{
    FieldPreview, Item, JobState, PlanState, PlanVideo, Profile, PutPlanVideo, ReadSetting,
    Setting, VideoOutcome, VideoPlan, VideoPlanScope,
};
use sw_camera::{
    device::{Camera, Driver},
    measure::Measurement,
    plan as cam,
    settings::{Field, Settings, Snapshot, Value},
    vault::{FileSecrets as PairFiles, Vault},
};
use sw_control::{
    Settled,
    plans::{OwnBaseline, OwnSaved},
};

pub(super) mod sound;
mod text;

/// How long a plan may wait between its preview and its apply.
const REVIEW_US: i64 = 300_000_000;
/// How long a finished plan stays readable.
const KEEP_US: i64 = 3_600_000_000;
/// Plans kept at once; beyond this a preview is rate limited.
const MAX_PLANS: usize = 64;
/// Cameras one plan may select.
const MAX_TARGETS: usize = 64;
/// Longest one camera's login and reads may take, in a preview or before an apply.
const CAMERA_WORK: Duration = Duration::from_secs(30);
/// Longest a read waits for the camera's login gate: for a stream handshake to finish and for its login
/// reservation to be saved. The camera vault is held meanwhile, so an account whose reservation cannot be saved
/// must not hold it, and every other camera's read, for longer.
const RESERVATION_WAIT: Duration = Duration::from_secs(20);
/// The stream sample that verifies a change.
const WINDOW: Duration = Duration::from_secs(3);

/// Plans by ID, the executor, and each camera's apply lane.
#[derive(Default)]
pub(crate) struct Plans {
    entries: Mutex<HashMap<Id, Arc<Entry>>>,
    executor: Arc<cam::Executor>,
    /// Previews still reading their cameras, by principal and idempotency key.
    previews: super::setup::Running,
    /// Each camera's apply lane, held by an apply from reading that camera's configuration before writing until its
    /// outcome, with its save, is published: a later apply reads the configuration an earlier one's save wrote, so it
    /// never writes the camera on top of a save still to come. One per camera, so a slow camera or a busy writer
    /// never holds an apply to another.
    lanes: Mutex<HashMap<uuid::Uuid, Arc<tokio::sync::Mutex<()>>>>,
    /// The plan whose target last verified on each camera: a reviewed save of an older plan is refused.
    /// In memory, as the plans are.
    last_verified: Mutex<HashMap<uuid::Uuid, Id>>,
    /// Verified text writes awaiting the overlay scheduler's next sample.
    pub(crate) overlay_refresh: Mutex<crate::OverlayRefreshes>,
    /// Cameras whose sound settings were asked for a moment ago, still signed in to.
    sound: sound::Kept,
}

impl Plans {
    /// `camera`'s apply lane.
    fn lane(&self, camera: uuid::Uuid) -> Arc<tokio::sync::Mutex<()>> {
        let mut lanes = self.lanes.lock().unwrap_or_else(|e| e.into_inner());
        lanes.entry(camera).or_default().clone()
    }

    /// `plan` verified on `camera`, after every plan before it.
    fn verified(&self, camera: uuid::Uuid, plan: &Id) {
        let mut last = self.last_verified.lock().unwrap_or_else(|e| e.into_inner());
        last.insert(camera, plan.clone());
    }

    /// Whether `plan` is the latest plan verified on `camera`.
    fn latest(&self, camera: uuid::Uuid, plan: &Id) -> bool {
        let last = self.last_verified.lock().unwrap_or_else(|e| e.into_inner());
        last.get(&camera) == Some(plan)
    }

    fn get(&self, id: &Id) -> Result<Arc<Entry>> {
        lock(&self.entries)?
            .get(id)
            .cloned()
            .ok_or(Error::Rule("not_found"))
    }
}

/// What a plan needs to reach one camera, read from its configuration at the preview.
#[derive(Clone)]
struct Reach {
    camera: Id,
    uuid: uuid::Uuid,
    context: cam::Context,
    /// The configured credential-free stream URI of the plan's profile.
    endpoint: Option<url::Url>,
    management: Option<(SocketAddr, url::Url)>,
    /// RTSP ports the owner configured at the management address, for the verifying stream sample.
    approved: Vec<u16>,
    credential: Option<uuid::Uuid>,
    vault_key: String,
    archive_name: String,
    /// The camera's login fingerprint when the plan was made; only the gate for that login is used.
    login: String,
    /// The camera's own values and addresses when the plan was made: its verified values are saved as the camera's
    /// own only while those addresses hold and the leaves the save writes are as they were.
    baseline: OwnBaseline,
}

struct Entry {
    id: Id,
    expires_us: i64,
    request: PlanVideo,
    targets: Vec<Reach>,
    status: Mutex<Status>,
}

struct Status {
    job: JobState,
    version: u64,
    /// In request order.
    outcomes: Vec<VideoOutcome>,
    /// The reviewed targets that can be applied, and the executor's own expiry for them.
    reviews: Vec<cam::Review>,
    text: Vec<text::Channel>,
    review_expires_us: i64,
    /// The principal and idempotency key that consumed the plan.
    applied: Option<(Id, Id)>,
    finished_us: Option<i64>,
}

fn lock<T>(m: &Mutex<T>) -> Result<std::sync::MutexGuard<'_, T>> {
    m.lock().map_err(|_| Error::Unavailable)
}

fn new_id() -> Result<Id> {
    Ok(uuid::Uuid::new_v4().to_string().try_into()?)
}

/// The requested policy leaves as the camera library's fields. Width and height go together.
fn fields_of(list: &[Setting], strict: bool) -> Result<Settings> {
    let invalid = Error::Rule("invalid_value");
    let mut out = Settings::new();
    let mut seen = BTreeSet::new();
    let (mut width, mut height) = (None, None);
    for s in list {
        let json = serde_json::to_value(s).map_err(|_| Error::Unavailable)?;
        let key = json["key"].as_str().unwrap_or_default().to_owned();
        if strict && !seen.insert(key.clone()) {
            return Err(invalid);
        }
        let set = |f: Field, v: Option<Value>| (f, v);
        let (field, value) = match s {
            Setting::Codec(c) => set(
                Field::Codec,
                c.as_ref().map(|c| {
                    Value::Text(
                        match c {
                            sw_api::Codec::Avc => "H264",
                            sw_api::Codec::Hevc => "H265",
                        }
                        .into(),
                    )
                }),
            ),
            Setting::Width(w) => {
                width = *w;
                if strict && w.is_none() {
                    return Err(invalid);
                }
                continue;
            }
            Setting::Height(h) => {
                height = *h;
                if strict && h.is_none() {
                    return Err(invalid);
                }
                continue;
            }
            Setting::Fps(v) => set(Field::Fps, v.map(Value::Number)),
            Setting::BitrateBps(v) => set(
                Field::CapKbps,
                v.map(|b| Value::Number(u64::from(b) as f64 / 1000.)),
            ),
            Setting::BitrateMode(m) => set(
                Field::Mode,
                m.as_ref().map(|m| {
                    Value::Text(
                        match m {
                            sw_api::BitrateMode::Cbr => "CBR",
                            sw_api::BitrateMode::Vbr => "VBR",
                        }
                        .into(),
                    )
                }),
            ),
            Setting::Quality(v) => set(Field::Quality, v.map(|q| Value::Number(q.into()))),
            Setting::KeyIntervalFrames(v) => {
                set(Field::GopFrames, v.map(|g| Value::Number(g.into())))
            }
            Setting::SmartCodec(v) => set(Field::SmartCodec, v.map(Value::Bool)),
            Setting::OsdClock(v) => set(Field::ClockOverlay, v.map(Value::Bool)),
            Setting::OsdTitle(v) => set(Field::TitleOverlay, v.map(Value::Bool)),
            Setting::TimeServer(v) => set(Field::NtpServer, v.clone().map(Value::Text)),
            // Recording and retention leaves are not camera settings.
            _ if strict => return Err(invalid),
            _ => continue,
        };
        match value {
            Some(v) => {
                out.insert(field, v);
            }
            // A plan names a value for every leaf it lists.
            None if strict => return Err(invalid),
            None => {}
        }
    }
    match (width, height) {
        (Some(w), Some(h)) => {
            out.insert(Field::Resolution, Value::Size([w.into(), h.into()]));
        }
        (None, None) => {}
        _ if strict => return Err(invalid),
        _ => {}
    }
    if strict && out.is_empty() {
        return Err(invalid);
    }
    Ok(out)
}

/// One camera field as the policy leaves a client knows, by contract key.
fn leaves(field: Field, value: Option<&Value>) -> Vec<ReadSetting> {
    let leaf = |key: &str, value: Option<serde_json::Value>| ReadSetting {
        key: key.into(),
        value,
    };
    let number = |v: Option<&Value>| v.and_then(Value::number).map(serde_json::Value::from);
    let text = |v: Option<&Value>| v.and_then(Value::text).map(serde_json::Value::from);
    let flag = |v: Option<&Value>| match v {
        Some(Value::Bool(b)) => Some(serde_json::Value::Bool(*b)),
        _ => None,
    };
    match field {
        Field::Codec => vec![leaf(
            "codec",
            value.and_then(Value::text).map(|t| {
                match t {
                    "H264" => "avc",
                    "H265" => "hevc",
                    other => other,
                }
                .into()
            }),
        )],
        Field::Resolution => {
            let size = value.and_then(Value::size);
            vec![
                leaf("width", size.map(|s| s[0].into())),
                leaf("height", size.map(|s| s[1].into())),
            ]
        }
        Field::Fps => vec![leaf("fps", number(value))],
        Field::CapKbps => vec![leaf(
            "bitrate_bps",
            value
                .and_then(Value::number)
                .map(|k| ((k * 1000.).round() as u64).into()),
        )],
        Field::Mode => vec![leaf(
            "bitrate_mode",
            value
                .and_then(Value::text)
                .map(|t| t.to_ascii_lowercase().into()),
        )],
        Field::Quality => vec![leaf("quality", number(value))],
        Field::GopFrames => vec![leaf("key_interval_frames", number(value))],
        Field::SmartCodec => vec![leaf("smart_codec", flag(value))],
        Field::ClockOverlay => vec![leaf("osd_clock", flag(value))],
        Field::TitleOverlay => vec![leaf("osd_title", flag(value))],
        Field::NtpServer => vec![leaf("time_server", text(value))],
        // Not a policy leaf: a preview adds it when a time server is set on a camera whose NTP is off.
        Field::NtpEnabled => vec![leaf("time_server_enabled", flag(value))],
    }
}

/// The contract keys of a camera field.
fn keys(field: Field) -> Vec<String> {
    leaves(field, None).into_iter().map(|l| l.key).collect()
}

fn read_setting(s: &Setting) -> Result<ReadSetting> {
    Ok(serde_json::from_value(
        serde_json::to_value(s).map_err(|_| Error::Unavailable)?,
    )?)
}

fn host_ip(u: &url::Url) -> Option<IpAddr> {
    match u.host()? {
        url::Host::Ipv4(ip) => Some(ip.into()),
        url::Host::Ipv6(ip) => Some(ip.into()),
        url::Host::Domain(d) => d.parse().ok(),
    }
}

fn reach(id: &Id, c: sw_control::plans::PlanCamera, stream: &Profile) -> Result<Reach> {
    let management = c.management.and_then(|(u, _)| {
        let url = url::Url::parse(&u).ok()?;
        let addr = SocketAddr::new(host_ip(&url)?, url.port_or_known_default()?);
        Some((addr, url))
    });
    let endpoints: Vec<url::Url> = c
        .endpoints
        .iter()
        .flatten()
        .filter_map(|e| url::Url::parse(e).ok())
        .collect();
    let approved = endpoints
        .iter()
        .filter(|e| {
            management
                .as_ref()
                .is_some_and(|(a, _)| host_ip(e) == Some(a.ip()))
        })
        .filter_map(|e| e.port())
        .collect();
    let index = usize::from(matches!(stream, Profile::Sub));
    let inherited: Vec<Setting> = c
        .inherited
        .iter()
        .filter_map(|r| serde_json::to_value(r).ok())
        .filter_map(|v| serde_json::from_value(v).ok())
        .collect();
    Ok(Reach {
        camera: id.clone(),
        uuid: uuid::Uuid::parse_str(id.as_str()).map_err(|_| Error::Unavailable)?,
        context: cam::Context {
            version: c.version,
            inherited: fields_of(&inherited, false)?,
        },
        endpoint: c.endpoints[index]
            .as_deref()
            .and_then(|e| url::Url::parse(e).ok()),
        management,
        approved,
        credential: c
            .credential
            .and_then(|(id, _)| uuid::Uuid::parse_str(id.as_str()).ok()),
        vault_key: c.vault_key,
        archive_name: c.archive_name,
        login: c.login,
        baseline: c.baseline,
    })
}

fn item(id: &Id, entry: &Entry, status: StatusCode) -> Result<Response> {
    let s = lock(&entry.status)?;
    let value = VideoPlan {
        state: s.job.clone(),
        expires_us: entry.expires_us.try_into()?,
        request: entry.request.clone(),
        outcomes: s.outcomes.clone(),
    };
    let item = Item {
        id: id.clone(),
        version: s.version.try_into()?,
        value,
    };
    Ok((
        status,
        [(header::ETAG, format!("\"{}\"", s.version))],
        Json(item),
    )
        .into_response())
}

/// A camera's outcome before or without a review.
fn failed_outcome(r: &Reach, desired: &Settings, warning: &str) -> VideoOutcome {
    VideoOutcome {
        channels: vec![],
        fields: desired
            .iter()
            .flat_map(|(f, v)| {
                leaves(*f, Some(v))
                    .into_iter()
                    .map(|requested| FieldPreview {
                        requested,
                        current: None,
                        supported: false,
                    })
            })
            .collect(),
        camera_id: r.camera.clone(),
        state: PlanState::Failed,
        before_daily_bytes: None,
        after_daily_bytes: None,
        warnings: vec![warning.into()],
        probe: None,
        own_save: None,
    }
}

fn reviewed_outcome(r: &Reach, review: &cam::Review) -> VideoOutcome {
    let mut fields = vec![];
    for c in &review.fields {
        let current = leaves(c.field, c.before.as_ref());
        for (requested, current) in leaves(c.field, Some(&c.requested)).into_iter().zip(current) {
            fields.push(FieldPreview {
                requested,
                current: current.value.is_some().then_some(current),
                supported: c.supported,
            });
        }
    }
    let mut warnings = review.warnings.clone();
    // A new codec or picture size makes the camera restart its own streams; the recorder reconnects.
    if review.fields.iter().any(|c| {
        matches!(c.field, Field::Codec | Field::Resolution)
            && c.before.as_ref() != Some(&c.requested)
    }) {
        warnings.push("camera_restarts_stream".into());
    }
    let daily = |b: Option<u64>| b.and_then(|b| b.try_into().ok());
    VideoOutcome {
        channels: vec![],
        fields,
        camera_id: r.camera.clone(),
        state: if review.fields.iter().all(|c| c.supported) {
            PlanState::Ready
        } else {
            PlanState::Unsupported
        },
        before_daily_bytes: daily(review.before_daily_bytes),
        after_daily_bytes: daily(review.after_daily_bytes),
        warnings,
        probe: None,
        own_save: None,
    }
}

/// Why a camera could not be reached or read, as a warning code.
fn reason(e: sw_camera::Error) -> &'static str {
    use sw_camera::Error as E;
    match e {
        E::Refused | E::Locked => "login_refused",
        E::NoCredential => "no_usable_credential",
        E::Offline | E::SessionRefused => "camera_unavailable",
        E::Stale => "stream_not_found",
        E::BasicOnly | E::UnsupportedEndpoint(_) | E::Unsupported | E::AuthenticationRequired => {
            "unsupported_camera"
        }
        E::LoginUnknown => "login_outcome_unknown",
        _ => "camera_error",
    }
}

/// Log in through the camera's gate and the vault, optionally resolve the selected profile, and run `work` inside
/// the same attempt. Camera-text plans classify the backend before resolving all the configured profiles.
async fn connected<T, F, Fut>(
    s: &Arc<Shared>,
    vault: &mut Vault<PairFiles>,
    scan: uuid::Uuid,
    r: &Reach,
    resolve_profile: bool,
    work: F,
) -> std::result::Result<T, &'static str>
where
    F: Fn(Arc<Camera>, String) -> Fut + Clone,
    Fut: std::future::Future<Output = sw_camera::Result<T>>,
{
    let Some((addr, url)) = r.management.clone() else {
        return Err("no_management_address");
    };
    let Some(credential) = r.credential else {
        return Err("no_credential");
    };
    let Some(endpoint) = r.endpoint.clone() else {
        return Err("stream_not_configured");
    };
    let Some(gate) = s.recorder.configured_gate(&r.archive_name, &r.login).await else {
        return Err("camera_unavailable");
    };
    let suspended = Arc::new(AtomicBool::new(false));
    // Set when the gate did not grant the login within RESERVATION_WAIT.
    let unreserved = Arc::new(AtomicBool::new(false));
    // Set when the work succeeded but no request carried the pair to an answer: the pair proved nothing.
    let anonymous = Arc::new(AtomicBool::new(false));
    let slot: Arc<Mutex<Option<T>>> = Arc::new(Mutex::new(None));
    let (out, stopped, approved) = (slot.clone(), suspended.clone(), r.approved.clone());
    let (open, late) = (anonymous.clone(), unreserved.clone());
    let result = vault
        .authenticate(&r.vault_key, scan, Some(credential), move |login| {
            let (out, stopped, gate, work, open, late) = (
                out.clone(),
                stopped.clone(),
                gate.clone(),
                work.clone(),
                open.clone(),
                late.clone(),
            );
            let (url, endpoint, approved) = (url.clone(), endpoint.clone(), approved.clone());
            async move {
                let attempt = match tokio::time::timeout(RESERVATION_WAIT, gate.attempt()).await {
                    Ok(Ok(a)) => a,
                    Ok(Err(sw_ingest::Suspended)) => {
                        // Nothing was sent, so the vault records nothing against the pair.
                        stopped.store(true, Ordering::Relaxed);
                        return Err(sw_camera::Error::NoCredential);
                    }
                    Err(_) => {
                        // Nothing was sent either: the attempt was never handed out, so a reservation already
                        // queued is refunded rather than counted as a refusal.
                        late.store(true, Ordering::Relaxed);
                        return Err(sw_camera::Error::NoCredential);
                    }
                };
                let result = tokio::time::timeout(CAMERA_WORK, async {
                    let camera = Arc::new(
                        Camera::connect_url(addr, url, login)
                            .await?
                            .with_approved_rtsp_ports(&approved),
                    );
                    let token = if resolve_profile {
                        camera
                            .profiles()
                            .await?
                            .into_iter()
                            .find(|p| p.serves(&endpoint))
                            .map(|p| p.token)
                            .ok_or(sw_camera::Error::Stale)?
                    } else {
                        String::new()
                    };
                    let value = work(camera.clone(), token).await?;
                    *out.lock().map_err(|_| sw_camera::Error::Storage)? = Some(value);
                    Ok(camera.login_proven())
                })
                .await
                .unwrap_or(Err(sw_camera::Error::Offline));
                if let Ok(false) = result {
                    // The work's result stands, but nothing carried the pair to an answer: the attempt is handed
                    // back and the vault records no success for the pair.
                    open.store(true, Ordering::Relaxed);
                    attempt.not_refused();
                    return Err(sw_camera::Error::NoCredential);
                }
                super::setup::settle(attempt, &result);
                result.map(|_| ())
            }
        })
        .await;
    if suspended.load(Ordering::Relaxed) {
        return Err("login_suspended");
    }
    if unreserved.load(Ordering::Relaxed) {
        return Err("login_wait_timed_out");
    }
    if !anonymous.load(Ordering::Relaxed) {
        result.map_err(reason)?;
    }
    slot.lock()
        .ok()
        .and_then(|mut v| v.take())
        .ok_or("camera_error")
}

/// The burned-in overlay rectangles of a configured camera's `stream`, read from the camera itself through its
/// login gate and the vault as a plan's reads are; the camera needs a management address, a credential and the
/// stream's endpoint. Overlays not burned in, or reported without a rectangle (ONVIF Media1 gives only an anchor),
/// are left out. `Err` is the warning code a plan would give for the same failure.
pub(crate) async fn overlays(
    s: &Arc<Shared>,
    camera: &Id,
    stream: Profile,
) -> std::result::Result<crate::CameraOverlayRead, &'static str> {
    let (id, wanted) = (camera.clone(), stream.clone());
    let r = s
        .read(move |c| {
            c.read(Credential::Owner, "server", |a| {
                let now = a.plan_camera(&id, None, &wanted)?;
                reach(&id, now, &wanted)
            })
        })
        .await
        .map_err(|_| "camera_unavailable")?;
    let read = with_vault(s, async move |s, vault, scan| {
        connected(s, vault, scan, &r, true, |camera, token| async move {
            camera.overlays(&token).await
        })
        .await
    })
    .await
    .map_err(|_| "camera_unavailable")??;
    let mut result = crate::CameraOverlayRead {
        rects: vec![],
        off: vec![],
    };
    for overlay in read {
        let Some(kind) = overlay_kind(overlay.field) else {
            continue;
        };
        if !overlay.enabled {
            result.off.push(kind);
        } else if let Some([left, top, right, bottom]) = overlay.rect {
            result.rects.push(sw_api::OsdRect {
                kind: kind.into(),
                x: left,
                y: top,
                width: right - left,
                height: bottom - top,
            });
        }
    }
    Ok(result)
}

fn overlay_kind(field: Field) -> Option<&'static str> {
    match field {
        Field::ClockOverlay => Some("clock"),
        Field::TitleOverlay => Some("title"),
        _ => None,
    }
}

/// Run camera work on a thread of its own with the camera vault held, its saved pairs brought in line first. The
/// caller was authorized when the work was accepted; the server reads what the work needs as itself, so a key that
/// expires or signs out meanwhile does not stop it.
async fn with_vault<T: Send + 'static>(
    s: &Arc<Shared>,
    work: impl AsyncFnOnce(&Arc<Shared>, &mut Vault<PairFiles>, uuid::Uuid) -> T + Send + 'static,
) -> Result<T> {
    let s = s.clone();
    let handle = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        handle.block_on(async move {
            let mut guard =
                tokio::time::timeout(super::setup::add_wait(), s.discoveries.vault.lock())
                    .await
                    .map_err(|_| Error::Rule("rate_limited"))?;
            let saved = s
                .read(|c| c.read(Credential::Owner, "server", |a| a.saved_credentials()))
                .await?;
            let vault = s.discoveries.opened(&mut guard)?;
            super::setup::sync_vault(vault, &saved, &s.secrets)?;
            let scan = uuid::Uuid::new_v4();
            let out = work(&s, vault, scan).await;
            if vault.finish_scan(scan).is_err() {
                eprintln!("the camera vault could not end a plan's scan budget");
            }
            Ok(out)
        })
    })
    .await
    .map_err(|_| Error::Unavailable)?
}

/// How one look at a preview's key ended.
enum Look {
    Done(Id),
    Running(tokio::sync::watch::Receiver<bool>),
    Started(tokio::sync::oneshot::Receiver<Result<Id>>),
}

/// POST /v0/video-plans: read the selected cameras and keep the reviewed plan.
///
/// As with a camera add, the key is reserved first and the camera reads run in a task a client going away cannot
/// stop. The plan becomes visible, and its key gets its outcome, only once those reads have finished; a failure
/// before then releases the key. A request with the same key meanwhile waits for it, at most until its deadline.
pub(super) async fn preview(s: Arc<Shared>, proof: Proof, input: Input) -> Result<Response> {
    let request: PutPlanVideo = input.json()?;
    let mut chosen = BTreeSet::new();
    if request.targets.is_empty()
        || request.targets.len() > MAX_TARGETS
        || !request
            .targets
            .iter()
            .all(|t| chosen.insert(t.camera_id.clone()))
    {
        return Err(Error::Rule("invalid_value"));
    }
    let desired = fields_of(&request.settings, true)?;
    if request.scope == Some(VideoPlanScope::CameraText)
        && (request.targets.len() != 1
            || !matches!(request.stream, Profile::Main)
            || desired != text::off())
    {
        return Err(Error::Rule("invalid_value"));
    }
    let reviewed = PlanVideo {
        targets: request
            .targets
            .iter()
            .map(|t| sw_api::Target {
                camera_id: t.camera_id.clone(),
                version: t.version,
            })
            .collect(),
        stream: request.stream.clone(),
        scope: request.scope,
        settings: request
            .settings
            .iter()
            .map(read_setting)
            .collect::<Result<_>>()?,
    };
    let (input, request) = (Arc::new(input), Arc::new(request));
    let deadline = std::time::Instant::now() + super::setup::add_wait();
    let mut ended = false;
    loop {
        if std::time::Instant::now() >= deadline {
            return Err(Error::Rule("rate_limited"));
        }
        let (s2, p2, i2, r2) = (s.clone(), proof.clone(), input.clone(), request.clone());
        let (desired, reviewed) = (desired.clone(), reviewed.clone());
        let look =
            tokio::spawn(async move { start_preview(s2, p2, i2, r2, desired, reviewed).await })
                .await
                .map_err(|_| Error::Unavailable)??;
        let id = match look {
            Look::Done(id) => id,
            Look::Running(running) => {
                super::setup::wait_running(running, deadline, &mut ended).await?;
                continue;
            }
            Look::Started(answer) => answer.await.map_err(|_| Error::Unavailable)??,
        };
        let entry = s.plans.get(&id).map_err(|e| match e {
            Error::Rule("not_found") => Error::Rule("expired"),
            e => e,
        })?;
        return item(&id, &entry, StatusCode::CREATED);
    }
}

/// Reserve the preview's key and read its targets' configuration in one transaction, then start the camera reads;
/// or find the stored outcome, or the preview already running with this key.
async fn start_preview(
    s: Arc<Shared>,
    proof: Proof,
    input: Arc<Input>,
    request: Arc<PutPlanVideo>,
    desired: Settings,
    reviewed: PlanVideo,
) -> Result<Look> {
    let (shared, p) = (s.clone(), proof.clone());
    let registered: super::setup::Registered = Default::default();
    let entry = registered.clone();
    let begun = s
        .database(move |c| {
            p.authorize(c, |a| {
                a.admin()?;
                let key = input.key()?;
                let principal = a.session().principal_id.clone();
                match a.replayed::<Id>(&input.receipt(&key)?) {
                    Ok(Some(earlier)) => return Ok(Err(Look::Done(earlier))),
                    Ok(None) => {}
                    Err(Error::Rule("conflict")) => {
                        // Reserved and not finished: a preview with this key is still reading its cameras.
                        return match shared.plans.previews.get(&(principal, key))? {
                            Some(running) => Ok(Err(Look::Running(running))),
                            None => Err(Error::Rule("conflict")),
                        };
                    }
                    Err(e) => return Err(e),
                }
                // Everything below refuses the whole request, so the key is released with the transaction.
                let mut targets = vec![];
                for t in &request.targets {
                    let camera =
                        a.plan_camera(&t.camera_id, Some(u64::from(t.version)), &request.stream)?;
                    let mut reach = reach(&t.camera_id, camera, &request.stream)?;
                    if request.scope == Some(VideoPlanScope::CameraText) {
                        text::use_first_endpoint(&mut reach);
                    }
                    targets.push(reach);
                }
                let now = sw_control::now_us()?;
                {
                    let mut entries = lock(&shared.plans.entries)?;
                    entries.retain(|_, e| {
                        e.status.lock().map_or(true, |s| {
                            matches!(s.job, JobState::Running)
                                || s.finished_us.unwrap_or(e.expires_us) + KEEP_US > now
                        })
                    });
                    if entries.len() + shared.plans.previews.len()? >= MAX_PLANS {
                        return Err(Error::Rule("rate_limited"));
                    }
                }
                let reservation = a.reservation(&key)?;
                let ticket = shared
                    .plans
                    .previews
                    .register((principal.clone(), key.clone()))?;
                *lock(&entry)? = Some(((principal, key), ticket.token));
                Ok(Ok((reservation, targets, ticket)))
            })
        })
        .await;
    if begun.is_err()
        && let Some(entry) = registered.lock().ok().and_then(|mut e| e.take())
    {
        // Registered, but the reservation did not commit.
        s.plans.previews.remove(&entry.0, entry.1);
    }
    let (reservation, targets, ticket) = match begun? {
        Ok(started) => started,
        Err(look) => return Ok(look),
    };
    let registration = super::setup::Registration::new(
        s.clone(),
        |s| &s.plans.previews,
        reservation.clone(),
        ticket,
    );
    let (reply, answer) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let outcome = read_preview(&s, &reservation, targets, desired, reviewed).await;
        registration.settle();
        let _ = reply.send(outcome);
    });
    Ok(Look::Started(answer))
}

/// A preview's camera reads. Afterwards the plan is kept and its key's outcome stored, or, when either fails, nothing
/// is kept and the key is released, in one writer operation retried until it runs. The caller settles the
/// running entry only after that, so a request with the key meanwhile waits rather than finding it still reserved.
async fn read_preview(
    s: &Arc<Shared>,
    reservation: &sw_control::Reservation,
    targets: Vec<Reach>,
    desired: Settings,
    reviewed: PlanVideo,
) -> Result<Id> {
    let targets = Arc::new(targets);
    let work_targets = targets.clone();
    let wanted_all = desired.clone();
    let camera_text = reviewed.scope == Some(VideoPlanScope::CameraText);
    let read = with_vault(s, async move |s, vault, scan| {
        if let Some(pause) = crate::test_duration("SW_TEST_PLAN_PREVIEW_MS") {
            tokio::time::sleep(pause).await;
        }
        let mut outcomes = vec![];
        let mut reviews = vec![];
        let mut channels = vec![];
        let mut expires = i64::MAX;
        for r in work_targets.iter() {
            if camera_text {
                let (outcome, groups, until) = text::preview(s, vault, scan, r).await;
                outcomes.push(outcome);
                channels = groups;
                expires = expires.min(until);
                continue;
            }
            let (uuid, context, wanted) = (r.uuid, r.context.clone(), wanted_all.clone());
            let read = connected(s, vault, scan, r, true, move |camera, token| {
                let (context, wanted) = (context.clone(), wanted.clone());
                async move {
                    let fleet = cam::Fleet::from([(
                        uuid,
                        cam::Target {
                            context,
                            driver: camera.as_ref(),
                        },
                    )]);
                    let plan = cam::preview(&fleet, &[(uuid, token)], &wanted).await?;
                    Ok((plan.expires_us, plan.targets))
                }
            })
            .await;
            match read {
                Ok((until, mut targets)) if targets.len() == 1 => {
                    let review = targets.remove(0);
                    outcomes.push(reviewed_outcome(r, &review));
                    reviews.push(review);
                    expires = expires.min(until);
                }
                Ok(_) => outcomes.push(failed_outcome(r, &wanted_all, "camera_error")),
                Err(warning) => outcomes.push(failed_outcome(r, &wanted_all, warning)),
            }
        }
        (outcomes, reviews, channels, expires)
    })
    .await;
    let kept = match read {
        Ok((outcomes, reviews, channels, expires)) => (|| {
            let id = new_id()?;
            let expires_us = sw_control::now_us()? + REVIEW_US;
            let entry = Arc::new(Entry {
                id: id.clone(),
                expires_us,
                request: reviewed,
                targets: Arc::into_inner(targets).ok_or(Error::Unavailable)?,
                status: Mutex::new(Status {
                    job: JobState::Pending,
                    version: 1,
                    outcomes,
                    reviews,
                    text: channels,
                    review_expires_us: expires,
                    applied: None,
                    finished_us: None,
                }),
            });
            // The plan exists before its key's outcome is stored, so a replay that finds the outcome finds the plan.
            lock(&s.plans.entries)?.insert(id.clone(), entry);
            crate::test_hooks! {
                // Test builds only: the newest plan's ID in `fixture-plan-created`, so a test can look for a plan
                // whose preview was refused.
                let _ = std::fs::write(s.fixtures.join("fixture-plan-created"), id.as_str());
            }
            Ok((id, expires_us))
        })(),
        Err(e) => Err(e),
    };
    // The work only read: on a failure, an answer the storage limits refuse, or a plan that expired while the writer
    // was busy, nothing stays and the key is free, so the client previews again.
    let (answer, expires_us) = match &kept {
        Ok((id, expires_us)) => (Some(id.clone()), *expires_us),
        Err(_) => (None, i64::MAX),
    };
    let unexpired = move || sw_control::now_us().is_ok_and(|now| now <= expires_us);
    const WHAT: &str = "a video plan preview";
    let mut settled =
        super::receipts::settle_while(s, WHAT, reservation, answer.clone(), unexpired).await;
    if matches!(settled, Settled::Kept) {
        // Test builds: the kept answer waits here while `fixture-answer-hold-a-video-plan-preview` exists.
        #[cfg(any(test, feature = "test-fixtures"))]
        super::receipts::hold(&super::receipts::hold_file(
            &s.data,
            "fixture-answer-hold",
            WHAT,
        ))
        .await;
        // Again just before the response: a plan kept in time can still expire before it is sent.
        // Its stored answer then goes with the key, in the writer's transaction.
        if !unexpired() {
            settled = super::receipts::settle_while(s, WHAT, reservation, answer, unexpired).await;
        }
    }
    match (kept, settled) {
        (Ok((id, _)), Settled::Kept) => Ok(id),
        (Ok((id, _)), settled) => {
            // A plan its key couldn't replay, or one that expired, is no answer: it goes, and the key is already
            // released.
            if let Ok(mut entries) = lock(&s.plans.entries) {
                entries.remove(&id);
            }
            Err(match settled {
                Settled::Refused(e) => e,
                Settled::Kept | Settled::Released | Settled::Lost => Error::Unavailable,
            })
        }
        (Err(e), _) => Err(e),
    }
}

/// GET /v0/video-plans/{id}.
pub(super) async fn read(s: Arc<Shared>, proof: Proof, raw: &str) -> Result<Response> {
    s.read(move |c| proof.read_only(c, |a| a.admin())).await?;
    let id = Id::try_from(raw.to_owned()).map_err(|_| Error::Rule("malformed"))?;
    let entry = s.plans.get(&id)?;
    item(&id, &entry, StatusCode::OK)
}

/// What one write did, as far as the server can know.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sent {
    Acknowledged,
    /// The camera refused it, or it was never sent.
    NotWritten,
    /// Sent, with no answer that says what happened.
    Unknown,
    /// The settings other than the time server were acknowledged, then the time server was refused. The camera is
    /// not as the preview found it.
    Partial,
}

/// A connected camera whose every request goes through its login gate, and which never sends a write after one
/// whose outcome is unknown.
struct Gated {
    camera: Arc<dyn Driver>,
    gate: Arc<sw_ingest::CameraAuth>,
    /// The server's ID of the camera, for test builds' hold on its stream sample.
    #[cfg_attr(not(feature = "test-fixtures"), allow(dead_code))]
    id: uuid::Uuid,
    /// Whether any call of this apply was not sent because the account was suspended, for the outcome's warning only.
    /// Each call's own outcome is decided from that call alone.
    suspended: AtomicBool,
    writes: Mutex<Vec<(String, Sent)>>,
}

impl Gated {
    fn new(camera: Arc<dyn Driver>, gate: Arc<sw_ingest::CameraAuth>, id: uuid::Uuid) -> Self {
        Self {
            camera,
            gate,
            id,
            suspended: AtomicBool::new(false),
            writes: Mutex::new(vec![]),
        }
    }
    /// One call through the camera's gate, and whether it was not sent because the account is suspended. A
    /// suspended call answers `NoCredential`, which the executor never answers with a rollback: nothing was sent, and
    /// a suspension never starts further requests by itself.
    async fn call<T>(
        &self,
        call: impl std::future::Future<Output = sw_camera::Result<T>>,
    ) -> (sw_camera::Result<T>, bool) {
        let attempt = match self.gate.attempt().await {
            Ok(a) => a,
            Err(sw_ingest::Suspended) => {
                self.suspended.store(true, Ordering::Relaxed);
                return (Err(sw_camera::Error::NoCredential), true);
            }
        };
        let result = call.await;
        super::setup::settle(attempt, &result);
        (result, false)
    }
    async fn gated<T>(
        &self,
        call: impl std::future::Future<Output = sw_camera::Result<T>>,
    ) -> sw_camera::Result<T> {
        self.call(call).await.0
    }
    /// What one write of a single request did, from that call's own result and suspension.
    fn outcome(result: &sw_camera::Result<()>, suspended: bool) -> Sent {
        use sw_camera::Error as E;
        if suspended {
            return Sent::NotWritten;
        }
        match result {
            Ok(()) => Sent::Acknowledged,
            Err(
                E::Unsupported
                | E::Invalid
                | E::Stale
                | E::Refused
                | E::Locked
                | E::BasicOnly
                | E::UnsupportedEndpoint(_)
                | E::NoCredential,
            ) => Sent::NotWritten,
            Err(_) => Sent::Unknown,
        }
    }
    fn sent(&self) -> Vec<Sent> {
        self.writes
            .lock()
            .map(|w| w.iter().map(|(_, sent)| *sent).collect())
            .unwrap_or_default()
    }
    fn sent_for(&self, profile: &str) -> Vec<Sent> {
        self.writes
            .lock()
            .map(|w| {
                w.iter()
                    .filter(|(token, _)| token == profile)
                    .map(|(_, sent)| *sent)
                    .collect()
            })
            .unwrap_or_default()
    }
}

#[async_trait::async_trait]
impl Driver for Gated {
    async fn read(&self, profile: &str) -> sw_camera::Result<Snapshot> {
        self.gated(self.camera.read(profile)).await
    }
    async fn write(&self, profile: &str, desired: &Settings) -> sw_camera::Result<()> {
        self.write_reviewed(profile, desired, None).await
    }
    async fn write_reviewed(
        &self,
        profile: &str,
        desired: &Settings,
        review: Option<(&Snapshot, bool)>,
    ) -> sw_camera::Result<()> {
        // Recorded as unknown before it is sent, so a write the executor's time limit cuts off stays unknown.
        let index = {
            let mut writes = self.writes.lock().map_err(|_| sw_camera::Error::Storage)?;
            if writes.iter().any(|(_, sent)| *sent == Sent::Unknown) {
                return Err(sw_camera::Error::LoginUnknown);
            }
            writes.push((profile.to_owned(), Sent::Unknown));
            writes.len() - 1
        };
        // An ONVIF camera takes the time server in a request of its own, after the encoder settings. Sent as two
        // writes, each of one request, so a refusal of the second is known to follow an acknowledged first.
        let (time, rest): (Settings, Settings) = desired
            .clone()
            .into_iter()
            .partition(|(f, _)| *f == Field::NtpServer);
        let (first, second) = if time.is_empty() || rest.is_empty() {
            (desired.clone(), None)
        } else {
            (rest, Some(time))
        };
        let (mut result, suspended) = self
            .call(self.camera.write_reviewed(profile, &first, review))
            .await;
        let mut sent = Self::outcome(&result, suspended);
        if let (Ok(()), Some(second)) = (&result, second) {
            let suspended;
            (result, suspended) = self
                .call(self.camera.write_reviewed(profile, &second, review))
                .await;
            sent = match Self::outcome(&result, suspended) {
                // A refusal after the first part was acknowledged leaves the camera changed.
                Sent::NotWritten => Sent::Partial,
                other => other,
            };
        }
        if let Ok(mut writes) = self.writes.lock() {
            writes[index].1 = sent;
        }
        result
    }
    async fn measure(&self, profile: &str, window: Duration) -> sw_camera::Result<Measurement> {
        crate::test_hooks! {
            // Test builds only: this camera's stream samples wait while the file `<SW_TEST_PLAN_MEASURE_HOLD>-<ID>`
            // exists, so a test can hold one target of a plan in its verification.
            if let Some(prefix) = std::env::var_os("SW_TEST_PLAN_MEASURE_HOLD") {
                let mut file = prefix;
                file.push(format!("-{}", self.id));
                super::receipts::hold(std::path::Path::new(&file)).await;
            }
        }
        self.gated(self.camera.measure(profile, window)).await
    }
    async fn keyframe(&self, profile: &str) -> sw_camera::Result<()> {
        self.gated(self.camera.keyframe(profile)).await
    }
}

/// A context no review can match (configuration versions start at 1): the camera is gone or could not be read.
fn gone() -> cam::Context {
    cam::Context {
        version: 0,
        inherited: Settings::new(),
    }
}

/// One target's server-side context as it is now, read by the server itself once the plan holds the camera's lane, the
/// last wait before its hardware work. The camera's driver was made earlier, at the login, from the
/// preview's addresses, credential and login: if any of those differ now, the target is stale too, whatever the
/// version says.
async fn current_context(s: &Arc<Shared>, entry: &Entry, camera: uuid::Uuid) -> cam::Context {
    let Some(target) = entry.targets.iter().find(|t| t.uuid == camera) else {
        return gone();
    };
    let (id, stream) = (target.camera.clone(), entry.request.stream.clone());
    let camera_text = entry.request.scope == Some(VideoPlanScope::CameraText);
    let read = s
        .read(move |c| {
            c.read(Credential::Owner, "server", |a| {
                let now = a.plan_camera(&id, None, &stream)?;
                let mut now = reach(&id, now, &stream)?;
                if camera_text {
                    text::use_first_endpoint(&mut now);
                }
                Ok(now)
            })
        })
        .await;
    match read {
        Ok(now)
            if same_device(&now, target)
                && (!camera_text || now.baseline.endpoints == target.baseline.endpoints) =>
        {
            now.context
        }
        _ => gone(),
    }
}

/// Whether `now` reaches the camera as `then` did: the same addresses, approved stream ports, credential and login.
fn same_device(now: &Reach, then: &Reach) -> bool {
    now.endpoint == then.endpoint
        && now.management == then.management
        && now.approved == then.approved
        && now.credential == then.credential
        && now.login == then.login
}

fn plan_state(s: cam::State) -> PlanState {
    match s {
        cam::State::Applying => PlanState::Applying,
        cam::State::Unsupported => PlanState::Unsupported,
        cam::State::Stale => PlanState::Stale,
        cam::State::Failed => PlanState::Failed,
        cam::State::Verified => PlanState::Verified,
        cam::State::Restored => PlanState::Restored,
        cam::State::RollbackFailed => PlanState::RollbackFailed,
    }
}

fn probe(m: &Measurement) -> sw_api::Probe {
    let uint = |v: Option<u64>| v.and_then(|v| v.try_into().ok());
    sw_api::Probe {
        codec: Some(m.codec.clone()),
        width: m.size.and_then(|s| s[0].try_into().ok()),
        height: m.size.and_then(|s| s[1].try_into().ok()),
        fps: m.fps,
        bitrate_bps: uint(m.bitrate_bps),
        median_key_interval_us: uint(m.median_key_interval_us),
        longest_key_interval_us: uint(m.longest_key_interval_us),
        largest_key_bytes: uint(m.largest_key_bytes.map(|b| b as u64)),
    }
}

/// Set one camera's outcome and count the change.
fn update(entry: &Entry, camera: &Id, change: impl FnOnce(&mut VideoOutcome)) {
    if let Ok(mut s) = entry.status.lock() {
        if let Some(o) = s.outcomes.iter_mut().find(|o| &o.camera_id == camera) {
            change(o);
        }
        s.version += 1;
    }
}

/// POST /v0/video-plans/{id}/apply.
pub(super) async fn apply(
    s: Arc<Shared>,
    proof: Proof,
    input: Input,
    raw: &str,
) -> Result<Response> {
    let id = Id::try_from(raw.to_owned()).map_err(|_| Error::Rule("malformed"))?;
    let key = input.key()?;
    let entry = {
        let p = proof.clone();
        s.read(move |c| p.read_only(c, |a| a.admin())).await?;
        s.plans.get(&id)?
    };
    let (p, targets, stream) = (
        proof.clone(),
        entry
            .targets
            .iter()
            .map(|t| t.camera.clone())
            .collect::<Vec<_>>(),
        entry.request.stream.clone(),
    );
    let (principal, current) = s
        .read(move |c| {
            p.read_only(c, |a| {
                let principal = a.session().principal_id.clone();
                let current = targets
                    .iter()
                    .map(|t| a.plan_camera(t, None, &stream))
                    .collect::<Vec<_>>();
                Ok((principal, current))
            })
        })
        .await?;
    {
        let mut status = lock(&entry.status)?;
        // A replay returns the plan as it is now, without touching a camera.
        if let Some((by, with)) = &status.applied {
            if by == &principal && with == &key {
                drop(status);
                return item(&id, &entry, StatusCode::ACCEPTED);
            }
            return Err(Error::Rule("plan_consumed"));
        }
        if sw_control::now_us()? > entry.expires_us {
            return Err(Error::Rule("expired"));
        }
        if status
            .outcomes
            .iter()
            .any(|o| matches!(o.state, PlanState::Unsupported))
        {
            return Err(Error::Rule("unsupported_feature"));
        }
        // Every target failed its preview: there is nothing to apply.
        if status.reviews.is_empty() && !status.text.iter().any(text::Channel::changes) {
            return Err(Error::Rule("conflict"));
        }
        // The camera's configuration version and its inherited video settings must be what the preview read.
        for (r, now) in entry.targets.iter().zip(current) {
            let fresh = match now {
                Ok(c) => reach(&r.camera, c, &entry.request.stream)?.context == r.context,
                Err(Error::Rule("not_found")) => false,
                Err(e) => return Err(e),
            };
            if !fresh {
                return Err(Error::Rule("stale_plan"));
            }
        }
        status.applied = Some((principal, key));
        status.job = JobState::Running;
        status.version += 1;
    }
    let (shared, plan) = (s.clone(), entry.clone());
    // The apply runs on in a task of its own, so a client that goes away cannot stop it halfway.
    tokio::spawn(async move {
        if run_apply(&shared, &plan).await.is_err()
            && let Ok(mut status) = plan.status.lock()
        {
            for o in status.outcomes.iter_mut() {
                if matches!(o.state, PlanState::Ready) {
                    o.state = PlanState::Failed;
                    o.warnings.push("unavailable".into());
                }
            }
            status.job = JobState::Failed;
            status.version += 1;
            status.finished_us = sw_control::now_us().ok();
        }
    });
    item(&id, &entry, StatusCode::ACCEPTED)
}

async fn run_apply(s: &Arc<Shared>, entry: &Arc<Entry>) -> Result<()> {
    if entry.request.scope == Some(VideoPlanScope::CameraText) {
        return text::apply(s, entry).await;
    }
    let (reviews, review_expires_us) = {
        let status = lock(&entry.status)?;
        (status.reviews.clone(), status.review_expires_us)
    };
    let work_entry = entry.clone();
    let executor = s.plans.executor.clone();
    let window = crate::test_duration("SW_TEST_PLAN_WINDOW_MS").unwrap_or(WINDOW);
    // The vault is held only while logging in; the changes and their verification run without it.
    let (drivers, applied) = with_vault(s, async move |s, vault, scan| {
        let entry = work_entry;
        // Log in to each reviewed camera first; one that cannot be reached is not applied.
        let mut drivers: Vec<(uuid::Uuid, Gated)> = vec![];
        let mut applied = vec![];
        for review in reviews {
            let Some(r) = entry.targets.iter().find(|t| t.uuid == review.camera) else {
                continue;
            };
            let profile = review.profile.clone();
            let camera = connected(s, vault, scan, r, true, move |camera, token| {
                let profile = profile.clone();
                async move {
                    if token == profile {
                        Ok(camera)
                    } else {
                        Err(sw_camera::Error::Stale)
                    }
                }
            })
            .await;
            // The gate the login went through; a camera removed since has none, and gets nothing more.
            let camera = camera.and_then(|c| {
                s.recorder
                    .gate(&r.archive_name, &r.login)
                    .map(|g| (c, g))
                    .ok_or("camera_unavailable")
            });
            match camera {
                Ok((camera, gate)) => {
                    drivers.push((r.uuid, Gated::new(camera, gate, r.uuid)));
                    applied.push(review);
                }
                Err(warning) => update(&entry, &r.camera, |o| {
                    o.state = PlanState::Failed;
                    o.warnings.push(warning.into());
                }),
            }
        }
        (drivers, applied)
    })
    .await?;
    let entry = entry.clone();
    let shared = s.clone();
    let handle = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        handle.block_on(async move {
            // The lane of each camera the plan writes, taken in one order (by ID) so two plans never each hold one
            // the other waits for. Each goes once its camera's outcome is published.
            let mut order: Vec<uuid::Uuid> = drivers.iter().map(|(id, _)| *id).collect();
            order.sort_unstable();
            order.dedup();
            let mut lanes = HashMap::new();
            for id in order {
                let lane = shared.plans.lane(id);
                crate::test_hooks! {
                    // Test builds only: a plan that finds a lane taken writes the file `SW_TEST_PLAN_LANE_WAIT` names
                    // before it waits, so a test knows it waits there.
                    if let Some(mark) = std::env::var_os("SW_TEST_PLAN_LANE_WAIT")
                        && lane.try_lock().is_err()
                    {
                        let _ = std::fs::write(&mark, []);
                    }
                }
                lanes.insert(id, lane.lock_owned().await);
            }
            let plan = cam::Plan {
                expires_us: review_expires_us,
                targets: applied,
            };
            // The server-side context is read again now that the lanes are held, the last wait before any hardware
            // work, so an edit to a camera or its policy since the plan was accepted, the wait included, makes the
            // executor refuse it as stale before anything is written.
            let mut fresh = HashMap::new();
            for (id, _) in &drivers {
                fresh.insert(*id, current_context(&shared, &entry, *id).await);
            }
            let fleet: cam::Fleet<'_> = drivers
                .iter()
                .map(|(id, d)| {
                    (
                        *id,
                        cam::Target {
                            context: fresh.remove(id).unwrap_or_else(gone),
                            driver: d as &dyn Driver,
                        },
                    )
                })
                .collect();
            let camera_id = |uuid: uuid::Uuid| {
                entry
                    .targets
                    .iter()
                    .find(|t| t.uuid == uuid)
                    .map(|t| t.camera.clone())
            };
            let requested: BTreeMap<uuid::Uuid, Vec<String>> = plan
                .targets
                .iter()
                .map(|r| {
                    (
                        r.camera,
                        r.fields.iter().flat_map(|c| keys(c.field)).collect(),
                    )
                })
                .collect();
            let cameras: Vec<uuid::Uuid> = plan.targets.iter().map(|r| r.camera).collect();
            // Each target that ends is passed on at once, and saved and published while the executor goes on to the
            // next: a verified camera never waits for the rest of its plan.
            let (ended, mut ends) = tokio::sync::mpsc::unbounded_channel::<Ended>();
            let progress = {
                let (entry, camera_id) = (&entry, &camera_id);
                move |o: &cam::Outcome| {
                    if !matches!(o.state, cam::State::Applying) {
                        let _ = ended.send(Ended {
                            camera: o.camera,
                            state: o.state,
                            reason: o.reason,
                            differences: o.differences.keys().copied().collect(),
                            probe: o.probe.as_ref().map(probe),
                        });
                    } else if let Some(id) = camera_id(o.camera) {
                        update(entry, &id, |out| out.state = PlanState::Applying);
                    }
                }
            };
            // The executor's callback, and with it the sender, goes when the executor returns: the loop below ends.
            let applying = async move {
                if plan.targets.is_empty() {
                    drop(progress);
                    Ok(vec![])
                } else {
                    executor.apply(&plan, &fleet, window, progress).await
                }
            };
            let publishing = async {
                while let Some(o) = ends.recv().await {
                    let camera = o.camera;
                    let driver = drivers.iter().find(|(u, _)| *u == camera).map(|(_, d)| d);
                    let wanted = requested.get(&camera).cloned().unwrap_or_default();
                    finish(&shared, &entry, driver, &wanted, o).await;
                    // Its outcome is out: the next apply to this camera reads what its save wrote.
                    lanes.remove(&camera);
                }
            };
            let (result, ()) = tokio::join!(applying, publishing);
            // The executor refused the whole plan before any write.
            if let Err(e) = result {
                let (state, warning) = match e {
                    sw_camera::Error::Stale => (PlanState::Stale, "camera_settings_changed"),
                    sw_camera::Error::Expired => (PlanState::Failed, "expired"),
                    _ => (PlanState::Failed, "camera_error"),
                };
                for camera in cameras {
                    if let Some(id) = camera_id(camera) {
                        update(&entry, &id, |o| {
                            o.state = state.clone();
                            o.warnings.push(warning.into());
                        });
                    }
                }
            }
            drop(lanes);
            if let Ok(mut status) = entry.status.lock() {
                status.job = if status
                    .outcomes
                    .iter()
                    .all(|o| matches!(o.state, PlanState::Verified))
                {
                    JobState::Complete
                } else {
                    JobState::Failed
                };
                status.version += 1;
                status.finished_us = sw_control::now_us().ok();
            }
        })
    })
    .await
    .map_err(|_| Error::Unavailable)
}

/// What the executor said of one target that ended, passed on for its save and its outcome.
struct Ended {
    camera: uuid::Uuid,
    state: cam::State,
    reason: Option<&'static str>,
    differences: Vec<Field>,
    probe: Option<sw_api::Probe>,
}

/// One target ended, in its camera's lane: a verified one becomes its camera's latest verified plan and is saved as the
/// camera's own, then its outcome is published together with what the save did, so a verified target always says.
async fn finish(
    s: &Arc<Shared>,
    entry: &Entry,
    driver: Option<&Gated>,
    wanted: &[String],
    o: Ended,
) {
    let Some(target) = entry.targets.iter().find(|t| t.uuid == o.camera) else {
        return;
    };
    crate::test_hooks! {
        // Test builds only: a target that ended waits here, before its save, while the file `SW_TEST_PLAN_SAVE_HOLD`
        // names exists.
        if let Some(hold) = std::env::var_os("SW_TEST_PLAN_SAVE_HOLD") {
            super::receipts::hold(std::path::Path::new(&hold)).await;
        }
    }
    let verified = matches!(o.state, cam::State::Verified);
    if verified {
        s.plans.verified(o.camera, &entry.id);
    }
    let own_save = if verified && saves_own() {
        Some(own_save(write_own(s, entry, target, None).await))
    } else {
        None
    };
    let sent = driver.map(Gated::sent).unwrap_or_default();
    let suspended = driver.is_some_and(|d| d.suspended.load(Ordering::Relaxed));
    update(entry, &target.camera, |out| {
        out.state = plan_state(o.state);
        // Nothing was written, so nothing needed restoring: the camera is as the preview found it.
        if sent.iter().all(|w| *w == Sent::NotWritten)
            && matches!(out.state, PlanState::RollbackFailed)
        {
            out.state = PlanState::Failed;
        }
        let w = &mut out.warnings;
        let mut tag =
            |prefix: &str, keys: &[String]| w.extend(keys.iter().map(|k| format!("{prefix}:{k}")));
        match sent.first() {
            Some(Sent::Acknowledged) => tag("written", wanted),
            Some(Sent::NotWritten) => tag("refused", wanted),
            Some(Sent::Unknown) => tag("unverified", wanted),
            Some(Sent::Partial) => {
                let (time, rest): (Vec<String>, Vec<String>) =
                    wanted.iter().cloned().partition(|k| k == "time_server");
                tag("written", &rest);
                tag("refused", &time);
            }
            None => {}
        }
        if matches!(sent.first(), Some(Sent::Acknowledged)) && !verified {
            let differ: Vec<String> = o
                .differences
                .iter()
                .flat_map(|f| keys(*f))
                .filter(|k| wanted.contains(k))
                .collect();
            tag(
                "unverified",
                if differ.is_empty() { wanted } else { &differ },
            );
        }
        if sent.contains(&Sent::Unknown) {
            w.push("write_outcome_unknown".into());
        }
        if let Some(r) = o.reason {
            w.push(
                if r.starts_with("rollback not attempted") {
                    "rollback_not_attempted"
                } else {
                    "rollback_stopped"
                }
                .into(),
            );
        }
        if suspended {
            w.push("login_suspended".into());
        }
        out.probe = o.probe;
        out.own_save = own_save;
    });
}

/// Whether the server saves verified values as the camera's own itself, and advertises video.save_own. Always, except
/// in test builds with `SW_TEST_PLAN_NO_OWN_SAVE` set: then it acts as a server from before it saved them itself, for
/// the web's browser tests of a page that saves them itself.
pub(crate) fn saves_own() -> bool {
    #[cfg(feature = "test-fixtures")]
    {
        std::env::var_os("SW_TEST_PLAN_NO_OWN_SAVE").is_none()
    }
    #[cfg(not(feature = "test-fixtures"))]
    {
        true
    }
}

/// Save a verified target's values as its camera's own values, as the server: the plan's settings on its stream, the
/// time server on both, while the camera has the addresses it had at the preview and the leaves the save writes are as
/// they were then (`Authorized::save_video_own`); with `reviewed`, over what is there, at that camera version.
async fn write_own(
    s: &Arc<Shared>,
    entry: &Entry,
    target: &Reach,
    reviewed: Option<u64>,
) -> Result<OwnSaved> {
    let (id, baseline) = (target.camera.clone(), target.baseline.clone());
    let text = if entry.request.scope == Some(VideoPlanScope::CameraText) {
        Some(text::own_values(entry)?)
    } else {
        None
    };
    #[cfg_attr(not(feature = "test-fixtures"), allow(unused_mut))]
    let (stream, mut values) = (entry.request.stream.clone(), entry.request.settings.clone());
    crate::test_hooks! {
        // Test builds only: while the file `SW_TEST_PLAN_SAVE_INVALID` names exists, the save also writes a key
        // interval of 0 frames, which the configuration check refuses, so a test sees that check's refusal reach
        // `own_save`; no value the planner takes is refused by it.
        if std::env::var_os("SW_TEST_PLAN_SAVE_INVALID").is_some_and(|f| std::path::Path::new(&f).exists()) {
            values.push(ReadSetting {
                key: "key_interval_frames".into(),
                value: Some(0.into()),
            });
        }
    }
    let saved = s
        .database(move |c| {
            c.authorized(Credential::Owner, "server", |a| {
                if let Some(text) = text {
                    a.save_video_profiles(&id, &baseline, &text, reviewed)
                } else {
                    a.save_video_own(&id, &baseline, &stream, &values, reviewed)
                }
            })
        })
        .await;
    if let Ok(OwnSaved::Saved(_)) = saved {
        // As after any configuration write: the recorder takes the camera's new values.
        s.recorder.changed();
    }
    saved
}

/// What a save did, as a target's `own_save`.
fn own_save(saved: Result<OwnSaved>) -> sw_api::OwnSave {
    use sw_api::OwnSave;
    let refused = |e: Error| OwnSave::NotSaved {
        code: e.code().unwrap_or("unavailable").into(),
        reason: e.reason().map(str::to_owned),
        field: match &e {
            Error::Detail { field, .. } | Error::Invalid { field, .. } => field.clone(),
            _ => None,
        },
        message: match e {
            Error::Detail { message, .. } | Error::Invalid { message, .. } => Some(message),
            _ => None,
        },
    };
    match saved {
        Ok(OwnSaved::Saved(version)) => match version.try_into() {
            Ok(version) => OwnSave::Saved { version },
            Err(_) => refused(Error::Unavailable),
        },
        Ok(OwnSaved::AddressChanged) => OwnSave::AddressChanged,
        Ok(OwnSaved::ChangedSince(leaves)) => OwnSave::ChangedSince {
            leaves: leaves
                .into_iter()
                .map(|(stream, key)| sw_api::OwnLeaf { stream, key })
                .collect(),
        },
        Err(e) => refused(e),
    }
}

/// POST /v0/video-plans/{id}/save-own: a person reviewed a target whose save met a change made elsewhere
/// (`changed_since`) and saves the plan's applied values over it, on the camera version they reviewed (If-Match). Only
/// the plan's own values are written, never values the client sends, and only while the camera has the addresses of
/// the plan's preview (409 `stale_plan`) and no newer apply has verified on it since (409 `superseded`); either is
/// recorded on the target's `own_save`. Runs in the camera's apply lane.
///
/// It runs in a task of its own, which holds the camera's lane through the save's commit, the server's notice of it,
/// the target's `own_save` and the key's record, so a client that goes away once the save has started leaves none of
/// them undone; the request only waits for the task's answer.
pub(super) async fn save_own_reviewed(
    s: Arc<Shared>,
    proof: Proof,
    input: Input,
    raw: &str,
) -> Result<Response> {
    let raw = raw.to_owned();
    tokio::spawn(async move { save_own_task(s, proof, input, &raw).await })
        .await
        .map_err(|_| Error::Unavailable)?
}

async fn save_own_task(s: Arc<Shared>, proof: Proof, input: Input, raw: &str) -> Result<Response> {
    let id = Id::try_from(raw.to_owned()).map_err(|_| Error::Rule("malformed"))?;
    let key = input.key()?;
    let version = match precondition(&input.headers)? {
        Condition::Match(v) => v,
        Condition::Weak => return Err(Error::Stale(None)),
        Condition::Create => return Err(Error::Rule("malformed")),
    };
    let body: sw_api::SaveOwnVideo = input.json()?;
    // The plan's target, when the plan is still here; a key whose save has ended replays its answer either way.
    let found = s.plans.get(&id).ok().and_then(|entry| {
        let at = entry
            .targets
            .iter()
            .position(|t| t.camera == body.camera_id)?;
        Some((entry, at))
    });
    let _lane = match &found {
        Some((entry, at)) => Some(s.plans.lane(entry.targets[*at].uuid).lock_owned().await),
        None => None,
    };
    // The key is reserved for this exact request, as on every other POST action: its digest takes the method, the
    // path and the body (the camera), and the If-Match version too, as an import preview's does.
    let (request, reserved, known) = (Arc::new(input), key.clone(), found.is_some());
    let started = s
        .database(move |c| {
            proof.authorize(c, |a| {
                a.admin()?;
                let receipt = request.receipt(&reserved)?;
                let target = format!("{} If-Match: {version}", receipt.target);
                let receipt = sw_control::Receipt {
                    target: &target,
                    ..receipt
                };
                if let Some(earlier) = a.replayed::<Answer>(&receipt)? {
                    return Ok(Err(earlier));
                }
                // Refusing here also drops the reservation with the transaction.
                if !known {
                    return Err(Error::Rule("not_found"));
                }
                Ok(Ok(a.reservation(&reserved)?))
            })
        })
        .await?;
    let reservation = match started {
        Ok(reservation) => reservation,
        Err(earlier) => return earlier.response(),
    };
    let Some((entry, at)) = found else {
        return Err(Error::Unavailable);
    };
    let (answer, wrote) = review_save(&s, &id, &entry, &entry.targets[at], version).await;
    let transient = matches!(
        answer,
        Err(Error::Unavailable | Error::Rule("rate_limited"))
    );
    let answer = match Answer::of(answer.unwrap_or_else(error)).await {
        Ok(answer) => answer,
        Err(e) => {
            // An answer that can't be read back to keep: a save that wrote nothing frees its key, one that wrote
            // leaves it reserved, answering conflict, so the save never runs again for it.
            if !wrote {
                super::receipts::release(&s, "a reviewed save", &reservation).await;
            }
            return Err(e);
        }
    };
    let response = answer.response();
    if wrote {
        // The save is committed: its answer is kept, and the key never runs it again.
        super::receipts::keep(&s, "a reviewed save", &reservation, answer).await;
    } else if transient {
        // Nothing was written and nothing decided (the writer was busy): a retry with the key runs the save again.
        super::receipts::release(&s, "a reviewed save that could not run", &reservation).await;
    } else {
        super::receipts::settle(&s, "a reviewed save", &reservation, Some(answer)).await;
    }
    response
}

/// The reviewed save itself, in the camera's lane, and whether it wrote the camera's own values.
async fn review_save(
    s: &Arc<Shared>,
    id: &Id,
    entry: &Entry,
    target: &Reach,
    version: u64,
) -> (Result<Response>, bool) {
    let reviewable = lock(&entry.status).map(|status| {
        status.outcomes.iter().any(|o| {
            o.camera_id == target.camera
                && matches!(o.own_save, Some(sw_api::OwnSave::ChangedSince { .. }))
        })
    });
    match reviewable {
        Ok(true) => {}
        Ok(false) => return (Err(Error::Rule("conflict")), false),
        Err(e) => return (Err(e), false),
    }
    let settle = |save: sw_api::OwnSave| update(entry, &target.camera, |o| o.own_save = Some(save));
    if !s.plans.latest(target.uuid, id) {
        settle(sw_api::OwnSave::Superseded);
        return (Err(Error::Rule("superseded")), false);
    }
    match write_own(s, entry, target, Some(version)).await {
        Ok(OwnSaved::Saved(written)) => {
            let answer = written
                .try_into()
                .map_err(|_| Error::Unavailable)
                .and_then(|version| {
                    settle(sw_api::OwnSave::Saved { version });
                    item(id, entry, StatusCode::OK)
                });
            (answer, true)
        }
        Ok(OwnSaved::AddressChanged) => {
            settle(sw_api::OwnSave::AddressChanged);
            (Err(Error::Rule("stale_plan")), false)
        }
        // Not given for a reviewed save, which writes over what is there.
        Ok(OwnSaved::ChangedSince(_)) => (Err(Error::Unavailable), false),
        Err(e) => (Err(e), false),
    }
}

/// A reviewed save's answer exactly as it was sent, its status, headers and body, kept with its idempotency key so a
/// retry gets the same bytes, whatever the plan says by then.
#[derive(serde::Serialize, serde::Deserialize)]
struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Answer {
    async fn of(r: Response) -> Result<Self> {
        let (parts, body) = r.into_parts();
        let body = axum::body::to_bytes(body, 2 * 1024 * 1024)
            .await
            .map_err(|_| Error::Unavailable)?;
        Ok(Self {
            status: parts.status.as_u16(),
            headers: parts
                .headers
                .iter()
                .filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned())))
                .collect(),
            body: String::from_utf8(body.to_vec()).map_err(|_| Error::Unavailable)?,
        })
    }

    fn response(&self) -> Result<Response> {
        let mut r = Response::new(axum::body::Body::from(self.body.clone()));
        *r.status_mut() = StatusCode::from_u16(self.status).map_err(|_| Error::Unavailable)?;
        for (k, v) in &self.headers {
            r.headers_mut().append(
                header::HeaderName::from_bytes(k.as_bytes()).map_err(|_| Error::Unavailable)?,
                HeaderValue::from_str(v).map_err(|_| Error::Unavailable)?,
            );
        }
        Ok(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sw_camera::Error as E;

    fn gate() -> Arc<sw_ingest::CameraAuth> {
        Arc::new(sw_ingest::CameraAuth::new(
            sw_ingest::AuthState::default(),
            |_| true,
        ))
    }

    /// A camera that refuses every read and never answers a write (a time limit cut it off after it was sent).
    struct Unanswered;
    #[async_trait::async_trait]
    impl Driver for Unanswered {
        async fn read(&self, _: &str) -> sw_camera::Result<Snapshot> {
            Err(E::Refused)
        }
        async fn write(&self, _: &str, _: &Settings) -> sw_camera::Result<()> {
            Err(E::Offline)
        }
        async fn measure(&self, _: &str, _: Duration) -> sw_camera::Result<Measurement> {
            Err(E::Unsupported)
        }
        async fn keyframe(&self, _: &str) -> sw_camera::Result<()> {
            Err(E::Unsupported)
        }
    }

    #[tokio::test]
    async fn a_write_sent_and_cut_off_after_an_earlier_suspended_call_is_unknown() {
        let gate = gate();
        let g = Gated::new(Arc::new(Unanswered), gate.clone(), uuid::Uuid::nil());
        // A refused read is counted, which suspends the account for plans; the next call is not sent.
        assert_eq!(g.read("main").await.err(), Some(E::Refused));
        assert_eq!(g.keyframe("main").await.err(), Some(E::NoCredential));
        // A person clears the suspension; the write is sent and its answer never comes.
        assert!(gate.retry().await);
        let desired = Settings::from([(Field::CapKbps, Value::Number(2048.))]);
        assert_eq!(g.write("main", &desired).await.err(), Some(E::Offline));
        assert_eq!(g.sent(), [Sent::Unknown]);
    }

    /// A camera that acknowledges the first write and, while it is being sent, queues another login that is refused,
    /// so the account is suspended before the second part of the write.
    struct SuspendedBetweenParts(Arc<sw_ingest::CameraAuth>);
    #[async_trait::async_trait]
    impl Driver for SuspendedBetweenParts {
        async fn read(&self, _: &str) -> sw_camera::Result<Snapshot> {
            Err(E::Unsupported)
        }
        async fn write(&self, _: &str, desired: &Settings) -> sw_camera::Result<()> {
            assert!(
                !desired.contains_key(&Field::NtpServer),
                "the second part was sent"
            );
            let gate = self.0.clone();
            tokio::spawn(async move {
                if let Ok(a) = gate.attempt().await {
                    a.refused();
                }
            });
            // Let the other login queue for the gate this write holds; the gate's lock hands it over in order.
            tokio::task::yield_now().await;
            Ok(())
        }
        async fn measure(&self, _: &str, _: Duration) -> sw_camera::Result<Measurement> {
            Err(E::Unsupported)
        }
        async fn keyframe(&self, _: &str) -> sw_camera::Result<()> {
            Err(E::Unsupported)
        }
    }

    #[tokio::test]
    async fn a_write_whose_second_part_was_suspended_reports_its_first_part_written_and_starts_no_rollback()
     {
        let gate = gate();
        let g = Gated::new(
            Arc::new(SuspendedBetweenParts(gate.clone())),
            gate,
            uuid::Uuid::nil(),
        );
        let desired = Settings::from([
            (Field::CapKbps, Value::Number(2048.)),
            (Field::NtpServer, Value::Text("ntp.example".into())),
        ]);
        // The time server was not sent; the answer is one the executor never follows with a rollback.
        assert_eq!(g.write("main", &desired).await.err(), Some(E::NoCredential));
        assert_eq!(g.sent(), [Sent::Partial]);
        assert!(g.suspended.load(Ordering::Relaxed));
    }
}
