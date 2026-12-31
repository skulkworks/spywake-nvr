//! LAN discovery jobs and adding discovered cameras.
//!
//! Discovery sends no login. A job lives in memory for five minutes. Adding a candidate is the only place a login is
//! sent, and only through sw-camera's vault, which tries saved pairs in last-success order (or only the pinned one, or
//! only a login entered with the add, saved as a credential with its camera once the camera accepts it),
//! reserves each attempt durably before it is sent, records a refusal against that device and never retries an
//! unknown outcome or a lockout. The login goes only to the management address the candidate itself was found at,
//! never with Basic, since the contract has no opt-in for it. Camera work runs on its own thread, never inside a
//! database transaction or with a control permit, and one add runs at a time.
use super::receipts::{keep, release};
use super::*;
use std::{
    collections::{BTreeSet, HashMap},
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::Mutex,
    time::Instant,
};
use sw_api::{AddCandidates, AddedCamera, Discover, DiscoveryMethod, EnteredLogin, Item, JobState};
use sw_camera::{
    device::{Camera, Driver, choose},
    discover,
    vault::{Credential as Pair, FileSecrets as PairFiles, Vault},
};
use sw_control::Reservation;

/// How long an add watches the stream when only the stream can prove the pair.
const PROVE_WINDOW: Duration = Duration::from_secs(2);
/// How long a job's results stay available.
const EXPIRY_US: i64 = 300_000_000;
/// Jobs kept at once, running or finished; beyond this a start is rate limited.
const MAX_JOBS: usize = 16;
/// Longest wait for the add that is already running.
const ADD_WAIT: Duration = Duration::from_secs(120);
/// A principal may start one subnet scan a minute.
const SUBNET_PAUSE: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Pending,
    Running,
    Complete,
    Failed,
}

struct Progress {
    phase: Phase,
    version: u64,
    found: Vec<discover::Candidate>,
}

struct Job {
    expires_us: i64,
    subnet: bool,
    progress: Mutex<Progress>,
    /// Adds to one job run one at a time, so a repeated selection finds the camera the first one created.
    adds: tokio::sync::Mutex<()>,
}

/// Discovery jobs and the vault of login attempts.
pub(crate) struct Discoveries {
    jobs: Mutex<HashMap<Id, Arc<Job>>>,
    subnet_starts: Mutex<HashMap<Id, Instant>>,
    pub(super) vault: tokio::sync::Mutex<Option<Vault<PairFiles>>>,
    /// The vault's digest key, kept from the moment the vault opens, so a request's keyed digest, and its receipt
    /// lookup, never wait for the camera work that holds the vault.
    digest_key: std::sync::OnceLock<sw_camera::vault::DigestKey>,
    pub(super) root: PathBuf,
    /// Adds that are running, by principal and idempotency key, signalled when each finishes.
    adds: Running,
}

impl Discoveries {
    pub(crate) fn new(data: &std::path::Path) -> Self {
        Self {
            jobs: Default::default(),
            subnet_starts: Default::default(),
            vault: Default::default(),
            digest_key: Default::default(),
            root: data.join("camera-vault"),
            adds: Default::default(),
        }
    }
    /// Install the camera vault opened at start.
    pub(crate) fn set_vault(&self, vault: Option<Vault<PairFiles>>) {
        if let Some(v) = &vault {
            let _ = self.digest_key.set(v.digest_key());
        }
        if let Ok(mut v) = self.vault.try_lock() {
            *v = vault;
        }
    }
    /// The camera vault behind `guard`, opened now when it isn't yet; its digest key is kept from then on.
    pub(super) fn opened<'a>(
        &self,
        guard: &'a mut Option<Vault<PairFiles>>,
    ) -> Result<&'a mut Vault<PairFiles>> {
        if guard.is_none() {
            *guard = Some(Vault::open_file(&self.root).map_err(|_| Error::Unavailable)?);
        }
        let vault = guard.as_mut().ok_or(Error::Unavailable)?;
        let _ = self.digest_key.set(vault.digest_key());
        Ok(vault)
    }
    fn job(&self, id: &Id) -> Result<Arc<Job>> {
        let job = self
            .jobs
            .lock()
            .map_err(|_| Error::Unavailable)?
            .get(id)
            .cloned()
            .ok_or(Error::Rule("not_found"))?;
        if job.expires_us <= sw_control::now_us()? {
            return Err(Error::Rule("expired"));
        }
        Ok(job)
    }
}

fn lock<T>(m: &Mutex<T>) -> Result<std::sync::MutexGuard<'_, T>> {
    m.lock().map_err(|_| Error::Unavailable)
}

fn new_id() -> Result<Id> {
    Ok(uuid::Uuid::new_v4().to_string().try_into()?)
}

fn method(m: &discover::Method) -> DiscoveryMethod {
    match m {
        discover::Method::Onvif => DiscoveryMethod::Onvif,
        discover::Method::Bonjour => DiscoveryMethod::Bonjour,
        discover::Method::Subnet => DiscoveryMethod::Subnet,
    }
}

/// A URL's host as an address. An rtsp:// URL is not a special scheme, so its IPv4 host arrives as a name, while an
/// IPv6 host arrives in brackets and parsed.
fn host_ip(u: &url::Url) -> Option<IpAddr> {
    match u.host()? {
        url::Host::Ipv4(ip) => Some(ip.into()),
        url::Host::Ipv6(ip) => Some(ip.into()),
        url::Host::Domain(name) => name.parse().ok(),
    }
}

/// The management URL to send a login to: one the candidate advertised at the address it shows, so the login goes
/// where the person saw it would. A device merged from several responders has other addresses too.
fn management(c: &discover::Candidate) -> Option<(SocketAddr, url::Url)> {
    c.device_services.iter().find_map(|u| {
        if !matches!(u.host()?, url::Host::Ipv4(_) | url::Host::Ipv6(_)) {
            return None;
        }
        let ip = host_ip(u).filter(|ip| *ip == c.address)?;
        Some((SocketAddr::new(ip, u.port_or_known_default()?), u.clone()))
    })
}

/// The RTSP port the candidate's own discovery proposal carried for one of its addresses, IPv4 or IPv6.
fn proposed_port(c: &discover::Candidate) -> Option<u16> {
    host_ip(&c.rtsp)
        .filter(|ip| c.addresses.contains(ip))
        .and_then(|_| c.rtsp.port())
}

/// The name a discovered camera is created with: make and model as advertised, cut to the 256-byte limit on a
/// character boundary, or the address when that leaves nothing.
fn camera_name(c: &discover::Candidate) -> String {
    let name = match (&c.make, &c.model) {
        (Some(make), Some(model)) => format!("{} {}", make.trim(), model.trim()),
        (_, Some(model)) => model.clone(),
        _ => String::new(),
    };
    let mut name = name.trim();
    while name.len() > 256 {
        let mut cut = 256;
        while !name.is_char_boundary(cut) {
            cut -= 1;
        }
        name = name[..cut].trim_end();
    }
    if name.is_empty() {
        c.address.to_string()
    } else {
        name.to_owned()
    }
}

/// The name of a login entered for a candidate and saved once the camera accepted it: "<device> at <address>", or
/// "Camera at <address>" when the device gave neither make nor model, as the client names the row (the make is left
/// out when the model already starts with it). Bounded in UTF-8 bytes to a credential name's limit: the address stays
/// whole and the device's words are cut on a character boundary.
fn login_name(c: &discover::Candidate) -> String {
    const LIMIT: usize = 256;
    let make = c.make.as_deref().unwrap_or("").trim();
    let model = c.model.as_deref().unwrap_or("").trim();
    let device = match (make.is_empty(), model.is_empty()) {
        (false, false) if model.to_lowercase().starts_with(&make.to_lowercase()) => {
            model.to_owned()
        }
        (false, false) => format!("{make} {model}"),
        (false, true) => make.to_owned(),
        _ => model.to_owned(),
    };
    let at = format!(" at {}", c.address);
    let mut cut = LIMIT.saturating_sub(at.len()).min(device.len());
    while !device.is_char_boundary(cut) {
        cut -= 1;
    }
    let device = device[..cut].trim_end();
    format!("{}{at}", if device.is_empty() { "Camera" } else { device })
}

/// A job as one read sees it: its phase, version and candidates, taken together.
struct Seen {
    phase: Phase,
    version: u64,
    found: Vec<discover::Candidate>,
}

fn seen(job: &Job) -> Result<Seen> {
    let p = lock(&job.progress)?;
    Ok(Seen {
        phase: p.phase,
        version: p.version,
        found: p.found.clone(),
    })
}

/// Each candidate's duplicate key and addresses, the device as the configured cameras are matched against it.
fn devices(found: &[discover::Candidate]) -> Vec<(String, Vec<IpAddr>)> {
    found
        .iter()
        .map(|c| {
            (
                c.duplicate_key.clone(),
                c.addresses.iter().copied().collect(),
            )
        })
        .collect()
}

/// The configured camera each candidate already is, by the add's duplicate key or by address, in candidate order.
async fn known(
    s: &Arc<Shared>,
    proof: &Proof,
    found: &[discover::Candidate],
) -> Result<Vec<Option<(Id, String, sw_api::CameraMatch)>>> {
    if found.is_empty() {
        return Ok(vec![]);
    }
    let devices = devices(found);
    let p = proof.clone();
    s.read(move |db| p.read_only(db, |a| a.known_cameras(&devices)))
        .await
}

fn candidate(
    c: &discover::Candidate,
    camera: Option<(Id, String, sw_api::CameraMatch)>,
) -> Result<sw_api::Candidate> {
    let (camera_id, camera_name, camera_match) = match camera {
        Some((id, name, by)) => (Some(id), Some(name), Some(by)),
        None => (None, None, None),
    };
    Ok(sw_api::Candidate {
        id: c.id.to_string().try_into()?,
        address: c.address.to_string(),
        management: management(c).map(|(_, url)| sw_api::Management {
            url: url.to_string(),
            driver: "onvif".into(),
        }),
        methods: c.methods.iter().map(method).collect(),
        make: c.make.clone(),
        model: c.model.clone(),
        endpoints: sw_api::Profiles {
            main: Some(c.rtsp.to_string()),
            sub: None,
        },
        warnings: vec![],
        camera_id,
        camera_name,
        camera_match,
    })
}

fn item(
    id: &Id,
    job: &Job,
    seen: Seen,
    known: Vec<Option<(Id, String, sw_api::CameraMatch)>>,
) -> Result<Response> {
    let mut known = known.into_iter();
    let value = sw_api::Discovery {
        state: match seen.phase {
            Phase::Pending => JobState::Pending,
            Phase::Running => JobState::Running,
            Phase::Complete => JobState::Complete,
            Phase::Failed => JobState::Failed,
        },
        expires_us: job.expires_us.try_into()?,
        candidates: seen
            .found
            .iter()
            .map(|c| candidate(c, known.next().flatten()))
            .collect::<Result<_>>()?,
    };
    let item = Item {
        id: id.clone(),
        version: seen.version.try_into()?,
        value,
    };
    // The answer depends on the configured cameras as well as on the scan, so its ETag is the scan's progress version
    // with a hash of the whole answer: it changes whenever any part of the answer does.
    let body = serde_json::to_vec(&item).map_err(|_| Error::Unavailable)?;
    let mut hash = std::hash::DefaultHasher::new();
    std::hash::Hash::hash(&body, &mut hash);
    let etag = format!(
        "\"{}-{:016x}\"",
        seen.version,
        std::hash::Hasher::finish(&hash)
    );
    Ok((
        StatusCode::ACCEPTED,
        [
            (header::ETAG, etag),
            (header::CONTENT_TYPE, "application/json".to_owned()),
        ],
        body,
    )
        .into_response())
}

/// A job's item as of now, each candidate with the camera it already is.
async fn read_item(s: &Arc<Shared>, proof: &Proof, id: &Id, job: &Job) -> Result<Response> {
    let seen = seen(job)?;
    let known = known(s, proof, &seen.found).await?;
    item(id, job, seen, known)
}

/// What a scan may touch. Test builds talk only to the loopback camera simulator named by `SW_TEST_DISCOVERY_WS`:
/// no multicast, no Bonjour browse and no subnet connection ever leaves the machine.
fn scan_options(methods: &BTreeSet<&'static str>) -> Result<discover::Scan> {
    let scan = discover::Scan {
        ws: None,
        bonjour: false,
        subnets: vec![],
        ..Default::default()
    };
    #[cfg(feature = "test-fixtures")]
    {
        let mut scan = scan;
        if methods.contains("onvif") {
            scan.ws = std::env::var("SW_TEST_DISCOVERY_WS")
                .ok()
                .and_then(|v| v.parse::<SocketAddr>().ok())
                .filter(|a| a.ip().is_loopback());
        }
        scan.allowed = Some([IpAddr::from([127, 0, 0, 1])].into());
        if let Some(limit) = crate::test_duration("SW_TEST_DISCOVERY_MS") {
            scan.limit = limit;
        }
        Ok(scan)
    }
    #[cfg(not(feature = "test-fixtures"))]
    {
        let mut scan = scan;
        if methods.contains("onvif") {
            scan.ws = discover::Scan::default().ws;
        }
        scan.bonjour = methods.contains("bonjour");
        if methods.contains("subnet") {
            scan.subnets = discover::local_subnets().map_err(|_| Error::Unavailable)?;
            // Long enough to try every address before the scan reports complete.
            scan.limit = scan.limit.max(discover::subnet_duration(&scan.subnets));
        }
        Ok(scan)
    }
}

async fn run_scan(job: Arc<Job>, scan: discover::Scan, selected: usize) {
    if let Ok(mut p) = job.progress.lock() {
        p.phase = Phase::Running;
        p.version += 1;
    }
    // Nothing cancels a scan early: it ends at its own time limit.
    let (_keep, mut cancel) = tokio::sync::watch::channel(false);
    let seen = job.clone();
    let report = discover::discover_report(&scan, &mut cancel, |found| {
        if let Ok(mut p) = seen.progress.lock() {
            p.found = found.to_vec();
            p.version += 1;
        }
    })
    .await;
    if let Ok(mut p) = job.progress.lock() {
        p.version += 1;
        match report {
            Ok(r) => {
                let failed =
                    selected > 0 && r.failures.len() == selected && r.candidates.is_empty();
                p.found = r.candidates;
                p.phase = if failed {
                    Phase::Failed
                } else {
                    Phase::Complete
                };
            }
            Err(_) => p.phase = Phase::Failed,
        }
    }
}

/// POST /v0/discoveries.
pub(super) async fn start(s: Arc<Shared>, proof: Proof, input: Input) -> Result<Response> {
    let request: Discover = input.json()?;
    let mut methods = BTreeSet::new();
    for m in &request.methods {
        let name = match m {
            DiscoveryMethod::Onvif => "onvif",
            DiscoveryMethod::Bonjour => "bonjour",
            DiscoveryMethod::Subnet => "subnet",
        };
        if !methods.insert(name) {
            return Err(Error::Rule("invalid_value"));
        }
    }
    if methods.is_empty() {
        return Err(Error::Rule("invalid_value"));
    }
    let subnet = methods.contains("subnet");
    let scan = scan_options(&methods)?;
    let id = new_id()?;
    let job = Arc::new(Job {
        expires_us: sw_control::now_us()? + EXPIRY_US,
        subnet,
        progress: Mutex::new(Progress {
            phase: Phase::Pending,
            version: 1,
            found: vec![],
        }),
        adds: Default::default(),
    });
    let shared = s.clone();
    let created = id.clone();
    let new_job = job.clone();
    let reader = proof.clone();
    let outcome = s
        .database(move |c| {
            proof.authorize(c, |a| {
                a.admin()?;
                let key = input.key()?;
                let receipt = input.receipt(&key)?;
                // A replay returns its job whatever the caps say now.
                if let Some(earlier) = a.replayed::<Id>(&receipt)? {
                    return Ok(Some(earlier));
                }
                // The job exists before its key is stored, so a replay right after this commit finds it.
                {
                    let now = sw_control::now_us()?;
                    let mut jobs = lock(&shared.discoveries.jobs)?;
                    jobs.retain(|_, j| j.expires_us + EXPIRY_US > now);
                    let live = || jobs.values().filter(|j| j.expires_us > now);
                    if live().count() >= MAX_JOBS
                        || (subnet
                            && live().any(|j| {
                                j.subnet
                                    && j.progress.lock().is_ok_and(|p| {
                                        matches!(p.phase, Phase::Pending | Phase::Running)
                                    })
                            }))
                    {
                        return Err(Error::Rule("rate_limited"));
                    }
                    jobs.insert(created.clone(), new_job.clone());
                }
                if subnet {
                    let principal = a.session().principal_id.clone();
                    let mut starts = lock(&shared.discoveries.subnet_starts)?;
                    if starts
                        .get(&principal)
                        .is_some_and(|t| t.elapsed() < SUBNET_PAUSE)
                    {
                        return Err(Error::Rule("rate_limited"));
                    }
                    starts.insert(principal, Instant::now());
                }
                a.remember(&receipt, &created)?;
                Ok(None)
            })
        })
        .await;
    match outcome {
        Ok(None) => {
            let selected = usize::from(scan.ws.is_some())
                + usize::from(scan.bonjour)
                + usize::from(!scan.subnets.is_empty());
            tokio::spawn(run_scan(job.clone(), scan, selected));
            read_item(&s, &reader, &id, &job).await
        }
        other => {
            lock(&s.discoveries.jobs)?.remove(&id);
            let earlier = other?.ok_or(Error::Unavailable)?;
            // A replay of a start whose job has since been forgotten: the job expired, it was not never made.
            let job = s.discoveries.job(&earlier).map_err(|e| match e {
                Error::Rule("not_found") => Error::Rule("expired"),
                e => e,
            })?;
            read_item(&s, &reader, &earlier, &job).await
        }
    }
}

/// GET /v0/discoveries/{id}.
pub(super) async fn poll(s: Arc<Shared>, proof: Proof, raw: &str) -> Result<Response> {
    // One read checks access and finds the candidates' cameras. The job is looked up before it, but whatever went
    // wrong there is answered only once access is checked, as before.
    let job = Id::try_from(raw.to_owned())
        .map_err(|_| Error::Rule("malformed"))
        .and_then(|id| Ok((s.discoveries.job(&id)?, id)));
    let seen = match &job {
        Ok((job, _)) => Some(seen(job)?),
        Err(_) => None,
    };
    let devices = seen.as_ref().map(|v| devices(&v.found)).unwrap_or_default();
    let known = s
        .read(move |c| {
            proof.read_only(c, |a| {
                a.admin()?;
                a.known_cameras(&devices)
            })
        })
        .await?;
    let (job, id) = job?;
    let seen = seen.ok_or(Error::Unavailable)?;
    let mut r = item(&id, &job, seen, known)?;
    *r.status_mut() = StatusCode::OK;
    Ok(r)
}

/// A camera library failure as a per-candidate error. Its text never carries a credential. `pinned` says the add tried
/// only the login it was given. When no saved login fits, the reason says which way (`no_credential`: none could be
/// tried; `credential_refused`: the camera refused every one tried), so a client can offer to enter one.
fn refusal(e: sw_camera::Error, pinned: bool) -> ApiError {
    use sw_camera::Error as E;
    let code = match e {
        E::Refused | E::Locked => "forbidden",
        E::NoCredential | E::Invalid => "invalid_value",
        E::BasicOnly | E::UnsupportedEndpoint(_) | E::Unsupported => "unsupported_feature",
        _ => "unavailable",
    };
    let (reason, message) = match e {
        E::NoCredential if pinned => (
            Some("no_credential"),
            "The server couldn't try this login at this camera.".to_owned(),
        ),
        E::NoCredential => (
            Some("no_credential"),
            "None of the server's saved logins could be tried at this camera.".to_owned(),
        ),
        E::Refused if pinned => (
            Some("credential_refused"),
            "The camera refused this login.".to_owned(),
        ),
        E::Refused => (
            Some("credential_refused"),
            "The camera refused the saved logins the server tried.".to_owned(),
        ),
        // The login was sent and the answer was lost: neither accepted nor refused, so nothing is counted against the
        // pair, and the owner's next press sends it once more.
        E::LoginUnknown => (
            Some("login_unknown"),
            "The camera didn't answer after the server sent the login, so it isn't known whether the camera accepted \
             it. Adding again tries it once more."
                .to_owned(),
        ),
        E::BasicOnly => (
            Some("basic_only"),
            "This camera only accepts a password sent in a form anyone on the network can read, so the server \
             didn't send it."
                .to_owned(),
        ),
        e => (None, e.to_string()),
    };
    ApiError {
        reason: reason.map(str::to_owned),
        ..failed(code, &message)
    }
}

fn failed(code: &str, message: &str) -> ApiError {
    ApiError {
        code: code.into(),
        message: message.into(),
        field: None,
        current_version: None,
        reason: None,
    }
}

/// A server failure as a per-candidate error, with the check's reason, words and field when it has them.
fn checked(e: Error) -> ApiError {
    let reason = e.reason().map(str::to_owned);
    match e {
        Error::Detail {
            code,
            message,
            field,
        } => ApiError {
            reason,
            field,
            ..failed(code, &message)
        },
        Error::Invalid { message, field, .. } => ApiError {
            reason,
            field,
            ..failed("invalid_value", &message)
        },
        Error::Rule(code) => failed(code, &code.replace('_', " ")),
        _ => failed("unavailable", "unavailable"),
    }
}

/// A refusal of the camera an add was about to create, as a sentence that says what was being saved: the check's own
/// words when it has them, and otherwise what kind of refusal it was.
fn not_saved(e: Error) -> ApiError {
    // A Detail or an Invalid carries words written for a person, with or without a field.
    let own_words = matches!(e, Error::Detail { .. } | Error::Invalid { .. });
    let mut error = checked(e);
    if error.code == "unavailable" {
        return error;
    }
    let why = if own_words {
        let words = error.message.trim_end_matches('.');
        // A camera check speaks of the camera ("The main stream address …", "Its login …"), which goes on as "the main
        // stream address …"; one naming another camera ("Camera 1f0…: …") stays as it is.
        match words.split_once(' ') {
            Some((first @ ("The" | "Its" | "One"), rest)) => {
                format!("{} {rest}", first.to_lowercase())
            }
            _ => words.to_owned(),
        }
    } else if error.code == "invalid_value" {
        "another part of the server's configuration fails one of its checks".to_owned()
    } else {
        format!("the save was refused ({})", error.message)
    };
    error.message = format!("The server couldn't save this camera: {why}.");
    error
}

/// One line in the server's log for an add refused for one candidate: the refusal's code, its check's reason and
/// field, and its words, which never hold an address, URL, name or login.
fn log_refusal(e: &ApiError) {
    eprintln!(
        "an add was refused: {} (reason {}, field {}): {}",
        e.code,
        e.reason.as_deref().unwrap_or("none"),
        e.field.as_deref().unwrap_or("none"),
        e.message,
    );
}

/// Bring the camera vault's saved pairs in line with the server's credentials. The vault keeps its own copy of each
/// password, in the same owner-only data directory, beside the attempt history it keeps per device.
pub(super) fn sync_vault(
    vault: &mut Vault<PairFiles>,
    saved: &[sw_control::credentials::Saved],
    secrets: &sw_control::secrets::FileSecrets,
) -> Result<()> {
    let mut known = BTreeSet::new();
    for c in saved {
        let Some(reference) = &c.reference else {
            continue;
        };
        let id = uuid::Uuid::parse_str(c.id.as_str()).map_err(|_| Error::Unavailable)?;
        let (_, password) = secrets.get(reference)?;
        vault
            .put(
                Pair {
                    id,
                    name: c.name.clone(),
                    username: c.username.clone(),
                },
                Some(&password),
            )
            .map_err(|_| Error::Unavailable)?;
        known.insert(id);
    }
    for stale in vault.list().into_iter().filter(|p| !known.contains(&p.id)) {
        vault.delete(stale.id).map_err(|_| Error::Unavailable)?;
    }
    Ok(())
}

/// Bring every copy of a camera password in line with the credential rows: a secret file whose username no longer
/// matches its row is rewritten, and the camera vault's own copies are updated or removed. Call it with the camera
/// vault held, after every change to a credential by any route, and at start.
pub(crate) fn follow_credentials(
    control: &mut sw_control::Control,
    secrets: &sw_control::secrets::FileSecrets,
    root: &std::path::Path,
    vault: &mut Option<Vault<PairFiles>>,
) -> Result<()> {
    for c in control.credential_files()? {
        let Some(old) = &c.reference else {
            continue;
        };
        let Ok((user, password)) = secrets.get(old) else {
            continue;
        };
        if user != c.username {
            let new = secrets.put(&c.username, &password)?;
            let replaced = control.repoint_credential(&c.id, old, &new)?;
            secrets.remove(if replaced { old } else { &new })?;
        }
    }
    if vault.is_none() {
        // A vault that was never made holds no copy.
        if !root.exists() {
            return Ok(());
        }
        *vault = Some(Vault::open_file(root).map_err(|_| Error::Unavailable)?);
    }
    let vault = vault.as_mut().ok_or(Error::Unavailable)?;
    sync_vault(vault, &control.credential_files()?, secrets)
}

/// Remove every secret file no row refers to, including temporary files a crash left behind. Only at start, before
/// anything can be writing one.
pub(crate) fn sweep_secrets(
    control: &sw_control::Control,
    secrets: &sw_control::secrets::FileSecrets,
) -> Result<()> {
    let referenced = control.secret_references()?;
    for name in secrets.names()? {
        if !referenced.contains(&name) {
            secrets.remove(&name)?;
        }
    }
    Ok(())
}

/// [`follow_credentials`] in a task of its own, so a request that goes away cannot stop it halfway.
pub(crate) async fn follow(s: &Arc<Shared>) {
    let shared = s.clone();
    let done = tokio::spawn(async move {
        let s = shared;
        // Tests hold the file work back, so the recorder surely reads the committed change before it.
        if let Some(pause) = crate::test_duration("SW_TEST_FOLLOW_DELAY_MS") {
            tokio::time::sleep(pause).await;
        }
        let mut guard = tokio::time::timeout(add_wait(), s.discoveries.vault.lock())
            .await
            .map_err(|_| Error::Rule("rate_limited"))?;
        let mut vault = guard.take();
        let (secrets, root) = (s.secrets.clone(), s.discoveries.root.clone());
        let (result, vault) = s
            .database(move |c| {
                let result = follow_credentials(c, &secrets, &root, &mut vault);
                Ok((result, vault))
            })
            .await?;
        if let Some(v) = &vault {
            let _ = s.discoveries.digest_key.set(v.digest_key());
        }
        *guard = vault;
        result
    })
    .await;
    if !matches!(done, Ok(Ok(()))) {
        eprintln!("copies of a changed camera password could not all be brought in line yet");
    }
}

/// Log in to one selected candidate and create its camera, or return the camera an earlier add created.
/// `approvals` are the RTSP ports the owner approved for this candidate. A failure because the camera streams on a port
/// that is neither 554 nor approved leaves that port in `unapproved`.
#[allow(clippy::too_many_arguments)]
async fn add_one(
    s: &Arc<Shared>,
    proof: &Proof,
    vault: &mut Vault<PairFiles>,
    scan: uuid::Uuid,
    using: Using<'_>,
    c: &discover::Candidate,
    approvals: &[u16],
    unapproved: &mut Option<u16>,
    acted: &Arc<std::sync::atomic::AtomicBool>,
) -> std::result::Result<(Id, Option<String>), ApiError> {
    let key = c.duplicate_key.clone();
    let p = proof.clone();
    let existing = s
        .read(move |db| p.read_only(db, |a| a.discovered_camera(&key)))
        .await
        .map_err(checked)?;
    if let Some(found) = existing {
        return Ok(found);
    }
    // A device that is already a configured camera shares the login gate of every camera configured at its addresses,
    // recorded or not: while any of them has a counted refusal nothing is sent, and every login is reserved against
    // each one's stored budget.
    let (p, addresses): (_, Vec<IpAddr>) = (proof.clone(), c.addresses.iter().copied().collect());
    let names = s
        .read(move |db| p.read_only(db, |a| a.cameras_at(&addresses)))
        .await
        .map_err(checked)?;
    let mut gates = vec![];
    for (name, login) in names {
        gates.push(
            s.recorder
                .configured_gate(&name, &login)
                .await
                .ok_or_else(|| failed("unavailable", "unavailable"))?,
        );
    }
    let gates = Arc::new(gates);
    let suspended = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let Some((addr, url)) = management(c) else {
        return Err(failed(
            "unsupported_feature",
            "the candidate has no ONVIF management address of its own",
        ));
    };
    // Port 554 is always allowed. Other RTSP ports are allowed only at the candidate's own address: the one its
    // discovery proposal carried, and those the owner approved for this candidate in the request.
    let approved: Vec<u16> = proposed_port(c)
        .into_iter()
        .chain(approvals.iter().copied())
        .collect();
    // Everything that may send the login runs inside the vault's attempt, so a refusal, lockout or unknown outcome
    // from any service (the media service included) is recorded against the pair.
    type Prepared = (Vec<sw_camera::Profile>, sw_camera::device::Management);
    let prepared: Arc<Mutex<Option<Prepared>>> = Default::default();
    let slot = prepared.clone();
    let stopped = suspended.clone();
    // Set when neither the device nor the stream asked for a login: the pair proved nothing, so none is stored.
    let anonymous = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let open = anonymous.clone();
    // The vault's attempt is the first thing that may reach the camera: it runs the login-gate admission and every
    // request, and it counts an attempt that never reports back as one that may have sent the login.
    contact(s, acted);
    let check = move |login| {
        let (slot, url, approved) = (slot.clone(), url.clone(), approved.clone());
        let (gates, stopped, open) = (gates.clone(), stopped.clone(), open.clone());
        async move {
            // Reserved in name order, one gate after another; a suspended one hands back the others unspent.
            let mut attempts = vec![];
            for g in gates.iter() {
                match g.attempt().await {
                    Ok(a) => attempts.push(a),
                    Err(sw_ingest::Suspended) => {
                        attempts
                            .into_iter()
                            .for_each(sw_ingest::Attempt::not_refused);
                        // Nothing was sent, so the vault records nothing against the pair.
                        stopped.store(true, std::sync::atomic::Ordering::Relaxed);
                        return Err(sw_camera::Error::NoCredential);
                    }
                }
            }
            let result = async {
                let camera = Camera::connect_url(addr, url, login)
                    .await?
                    .with_approved_rtsp_ports(&approved);
                let profiles = camera.profiles().await?;
                let management = camera.management()?;
                // A device that answered everything without asking proved nothing about the pair. The stream it
                // is about to record decides, inside this same attempt: its URI passed the approved-port check
                // when the profiles were read.
                if !camera.login_proven()
                    && let Some(main) = choose(&profiles).main
                {
                    match Driver::measure(&camera, &main, PROVE_WINDOW).await {
                        Ok(_) => {}
                        // A verdict on the login is never swallowed, whatever an earlier request proved.
                        Err(
                            e @ (sw_camera::Error::Refused
                            | sw_camera::Error::Locked
                            | sw_camera::Error::LoginUnknown),
                        ) => return Err(e),
                        // The stream accepted the pair and then stalled or sent nothing usable: still proven.
                        Err(_) if camera.login_proven() => {}
                        Err(e) => return Err(e),
                    }
                }
                if !camera.login_proven() {
                    open.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                *slot.lock().map_err(|_| sw_camera::Error::Storage)? = Some((profiles, management));
                Ok(())
            }
            .await;
            if open.load(std::sync::atomic::Ordering::Relaxed) {
                // Nothing carried the pair to an answer, so it is neither accepted nor refused, and the vault
                // records no success for it.
                attempts
                    .into_iter()
                    .for_each(sw_ingest::Attempt::not_refused);
                return Err(sw_camera::Error::NoCredential);
            }
            for a in attempts {
                settle(a, &result);
            }
            result
        }
    };
    // An entered login is tried alone, with no saved login tried instead.
    let attempt = match using.entered {
        Some(e) => vault
            .authenticate_entered(
                &c.duplicate_key,
                scan,
                sw_camera::Login::new(e.username.clone(), e.password.expose().to_owned()),
                check,
            )
            .await
            .map(|()| Fits::Entered(e)),
        None => vault
            .authenticate(&c.duplicate_key, scan, using.pinned, check)
            .await
            .map(Fits::Saved),
    };
    let fits = attempt
        .or_else(|e| {
            if anonymous.load(std::sync::atomic::Ordering::Relaxed) {
                Ok(Fits::Anonymous)
            } else {
                Err(e)
            }
        })
        .map_err(|e| {
            if suspended.load(std::sync::atomic::Ordering::Relaxed) {
                return failed("forbidden", "the camera's account is suspended");
            }
            // A stream on a port nobody approved: the port goes back as data, for the owner to approve and add again.
            if let sw_camera::Error::UnsupportedEndpoint(Some(port)) = e {
                *unapproved = Some(port);
            }
            refusal(e, using.pinned.is_some() || using.entered.is_some())
        })?;
    let (profiles, management) = prepared
        .lock()
        .ok()
        .and_then(|mut c| c.take())
        .ok_or_else(|| failed("unavailable", "unavailable"))?;
    let choice = choose(&profiles);
    let uri = |token: &Option<String>| {
        token.as_ref().and_then(|t| {
            profiles
                .iter()
                .find(|p| &p.token == t)
                .and_then(|p| p.uri.as_ref())
                .map(|u| u.to_string())
        })
    };
    let (main, sub) = (uri(&choice.main), uri(&choice.sub));
    if main.is_none() {
        return Err(failed(
            "unsupported_feature",
            "the camera offers no usable video profile",
        ));
    }
    let name = camera_name(c);
    let value = serde_json::json!({
        "name": name,
        "enabled": true,
        "template_id": null,
        "credential_id": match fits {
            Fits::Saved(id) => Some(id.to_string()),
            Fits::Entered(_) | Fits::Anonymous => None,
        },
        "management": {"url": management.url.to_string(), "driver": management.driver},
        "endpoints": {"main": main, "sub": sub},
        "settings": {"main": [], "sub": []},
    });
    let (p, key, id) = (
        proof.clone(),
        c.duplicate_key.clone(),
        new_id().map_err(checked)?,
    );
    let Fits::Entered(login) = fits else {
        return s
            .database(move |db| p.authorize(db, |a| a.add_discovered(&key, &id, value)))
            .await
            .map_err(not_saved);
    };
    // The camera accepted the entered login: it is saved as a new credential with the camera that uses it, in one
    // transaction. Its secret file is written first and removed again when the camera isn't saved with it.
    let reference = s
        .secrets
        .put(&login.username, login.password.expose())
        .map_err(checked)?;
    // Test builds: a worker that stops after the file is written and before the transaction, while
    // `fixture-add-panic-after-secret` exists in the data directory. The next start's sweep removes the file.
    crate::test_hooks! {
        fixture_panic(s, "fixture-add-panic-after-secret");
    }
    let (credential, name, username, written) = (
        new_id().map_err(checked)?,
        login_name(c),
        login.username.clone(),
        reference.clone(),
    );
    let saved = s
        .database(move |db| {
            p.authorize(db, |a| {
                a.add_discovered_with(
                    &key,
                    &id,
                    value,
                    sw_control::credentials::NewLogin {
                        id: &credential,
                        name: &name,
                        username: &username,
                        reference: &written,
                    },
                )
            })
        })
        .await;
    // A file that can't be removed now is left to the sweep at the next start, which removes every file no row refers
    // to; it is never retried here.
    if !matches!(saved, Ok((_, true))) && s.secrets.remove(&reference).is_err() {
        eprintln!("an unused credential file could not be removed; the next start removes it");
    }
    saved.map(|(camera, _)| camera).map_err(not_saved)
}

/// The login an add uses at a candidate: a saved credential it is pinned to, or a login entered with it.
#[derive(Clone, Copy)]
struct Using<'a> {
    pinned: Option<uuid::Uuid>,
    entered: Option<&'a EnteredLogin>,
}

/// The login a candidate's camera accepted.
enum Fits<'a> {
    /// A saved credential.
    Saved(uuid::Uuid),
    /// The login entered with the add, to be saved with the camera.
    Entered(&'a EnteredLogin),
    /// None: the device asked for no login, so the pair proved nothing and none is stored or saved.
    Anonymous,
}

/// The add's boundary, called immediately before the first thing that may reach a camera or create
/// one: a candidate's attempt in the camera vault, which runs its login-gate admission and its requests (the camera is
/// only ever created after it). The duplicate lookup and the management-address check before it touch nothing outside
/// the server. From here the add has acted: no failure is early, and its key is never released, even if the worker
/// panics.
fn contact(_s: &Shared, acted: &std::sync::atomic::AtomicBool) {
    // Test builds: a worker that panics just before or just after the boundary, while
    // `fixture-add-panic-before-contact` or `fixture-add-panic-after-contact` exists in the data directory.
    crate::test_hooks! {
        fixture_panic(_s, "fixture-add-panic-before-contact");
    }
    acted.store(true, std::sync::atomic::Ordering::SeqCst);
    crate::test_hooks! {
        fixture_panic(_s, "fixture-add-panic-after-contact");
    }
}

crate::test_hooks! {
    /// Set by an add that created its camera while `fixture-add-then-reads-unavailable` exists; see [`Shared::read`].
    pub(crate) static READS_DOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
}

crate::test_hooks! {
    fn fixture_panic(s: &Shared, name: &str) {
        if s.discoveries.root.with_file_name(name).exists() {
            panic!("{name}");
        }
    }
}

/// Finish a login gate attempt from the outcome of the camera work it covered.
pub(crate) fn settle<T>(a: sw_ingest::Attempt<'_>, result: &sw_camera::Result<T>) {
    use sw_camera::Error as E;
    match result {
        Ok(_) => a.accepted(),
        Err(E::Refused | E::Locked) => a.refused(),
        // Answers that are not a verdict on the login.
        Err(
            E::BasicOnly
            | E::UnsupportedEndpoint(_)
            | E::Unsupported
            | E::Invalid
            | E::Protocol
            | E::Stale
            | E::SessionRefused,
        ) => a.not_refused(),
        // Anything that might have been a refusal stays counted as one.
        Err(_) => drop(a),
    }
}

/// The longest a repeated add waits for the one already running.
pub(super) fn add_wait() -> Duration {
    crate::test_duration("SW_TEST_ADD_WAIT_MS").unwrap_or(ADD_WAIT)
}

/// How an add request starts: with an outcome stored earlier, behind a running add with the same key, or as the add.
enum Begin {
    Done(Vec<AddedCamera>),
    Running(tokio::sync::watch::Receiver<bool>),
    Started(Reservation, Ticket),
}

/// A failure that stopped an add. Before the add may have contacted or created a camera ([`contact`]) it releases the
/// key; after (only a panic of the worker gets there), the key stays reserved.
struct Early(Error);
impl<E: Into<Error>> From<E> for Early {
    fn from(e: E) -> Self {
        Self(e.into())
    }
}

/// What one look at an add's key found, once any add it started is running.
enum Step {
    Done(Vec<AddedCamera>),
    Running(tokio::sync::watch::Receiver<bool>),
    Started(tokio::sync::oneshot::Receiver<Result<Vec<AddedCamera>>>),
}

/// Actions that are running, by principal and idempotency key, each signalled when it finishes. Each entry carries
/// the token of the action that registered it, and only that action removes it: an action finishing after its key
/// was released and taken by a retry leaves the retry's entry alone.
#[derive(Default)]
pub(super) struct Running(Mutex<HashMap<RunningKey, (u64, tokio::sync::watch::Receiver<bool>)>>);
/// A running action's principal and idempotency key.
pub(super) type RunningKey = (Id, Id);
/// The entry a request registered and its token, kept to undo the registration if its reservation does not commit.
pub(super) type Registered = Arc<Mutex<Option<(RunningKey, u64)>>>;
/// A registered action's token and the signal it sends when it finishes.
pub(super) struct Ticket {
    pub(super) token: u64,
    pub(super) done: tokio::sync::watch::Sender<bool>,
}
/// The next registration's token, unique across every `Running` map.
static NEXT_TOKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
impl Running {
    /// Register a new action under `entry`, in place of any entry left there.
    pub(super) fn register(&self, entry: (Id, Id)) -> Result<Ticket> {
        let token = NEXT_TOKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (done, running) = tokio::sync::watch::channel(false);
        lock(&self.0)?.insert(entry, (token, running));
        Ok(Ticket { token, done })
    }
    /// Register a new action under `entry` unless one runs there already: its ticket, or the running one's signal.
    pub(super) fn claim(
        &self,
        entry: (Id, Id),
    ) -> Result<std::result::Result<Ticket, tokio::sync::watch::Receiver<bool>>> {
        let mut running = lock(&self.0)?;
        if let Some((_, signal)) = running.get(&entry) {
            return Ok(Err(signal.clone()));
        }
        let token = NEXT_TOKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (done, signal) = tokio::sync::watch::channel(false);
        running.insert(entry, (token, signal));
        Ok(Ok(Ticket { token, done }))
    }
    /// The signal of the action running under `entry`, if any.
    pub(super) fn get(
        &self,
        entry: &(Id, Id),
    ) -> Result<Option<tokio::sync::watch::Receiver<bool>>> {
        Ok(lock(&self.0)?.get(entry).map(|(_, r)| r.clone()))
    }
    /// Remove `entry` only if it still belongs to the action with `token`.
    pub(super) fn remove(&self, entry: &(Id, Id), token: u64) {
        if let Ok(mut running) = self.0.lock()
            && running.get(entry).is_some_and(|(t, _)| *t == token)
        {
            running.remove(entry);
        }
    }
    pub(super) fn len(&self) -> Result<usize> {
        Ok(lock(&self.0)?.len())
    }
}

/// A running action's entry in one of the `Running` maps (adds, plan previews, retention previews). Its worker settles
/// it once the outcome is stored or the key released. If the worker never gets that far (it panicked, or never
/// started), dropping this releases a key that has no outcome, retried until the writer takes it, and only then wakes
/// every request waiting on it; unless the worker had marked the action as one that may have done something
/// ([`Self::acted`]), whose key stays reserved, answering conflict.
pub(super) struct Registration {
    pub(super) s: Arc<Shared>,
    pub(super) map: fn(&Shared) -> &Running,
    pub(super) reservation: Reservation,
    /// Set by the worker once its action may have done something outside the server (an add, immediately before its
    /// first contact with a camera or its first camera's creation: [`contact`]). From then on the key is never
    /// released: a panic leaves it reserved, answering conflict.
    pub(super) acted: Arc<std::sync::atomic::AtomicBool>,
    pub(super) token: u64,
    pub(super) done: Option<tokio::sync::watch::Sender<bool>>,
}
impl Registration {
    /// The registration for a ticket from [`Running::register`].
    pub(super) fn new(
        s: Arc<Shared>,
        map: fn(&Shared) -> &Running,
        reservation: Reservation,
        ticket: Ticket,
    ) -> Self {
        Self {
            s,
            map,
            reservation,
            acted: Default::default(),
            token: ticket.token,
            done: Some(ticket.done),
        }
    }
    /// The flag its worker sets once the action may have done something outside the server.
    pub(super) fn acted(&self) -> Arc<std::sync::atomic::AtomicBool> {
        self.acted.clone()
    }
    /// The entry this registration has in its map.
    fn entry(&self) -> RunningKey {
        (
            self.reservation.principal.clone(),
            self.reservation.key.clone(),
        )
    }
    pub(super) fn settle(mut self) {
        if let Some(done) = self.done.take() {
            (self.map)(&self.s).remove(&self.entry(), self.token);
            done.send_replace(true);
        }
    }
}
impl Drop for Registration {
    fn drop(&mut self) {
        let Some(done) = self.done.take() else {
            return;
        };
        let (s, map, entry, reservation, token) = (
            self.s.clone(),
            self.map,
            self.entry(),
            self.reservation.clone(),
            self.token,
        );
        let acted = self.acted.load(std::sync::atomic::Ordering::SeqCst);
        let cleanup = async move {
            if acted {
                eprintln!(
                    "an action stopped after it may have done something; its key stays reserved and answers conflict"
                );
            } else {
                // Released before the waiters wake, so none of them finds the key still reserved.
                release(
                    &s,
                    "an action that stopped without an outcome",
                    &reservation,
                )
                .await;
            }
            map(&s).remove(&entry, token);
            done.send_replace(true);
        };
        // Without a runtime the process is stopping, and the reservation expires with its receipt.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(cleanup);
        }
    }
}

/// Wait for a running action with the same key, at most until `deadline`. An action that ended without signalling
/// is looked at once more (`ended` remembers that), then answered `rate_limited`.
pub(super) async fn wait_running(
    mut running: tokio::sync::watch::Receiver<bool>,
    deadline: Instant,
    ended: &mut bool,
) -> Result<()> {
    let left = deadline.saturating_duration_since(Instant::now());
    match tokio::time::timeout(left, running.wait_for(|done| *done)).await {
        Err(_) => Err(Error::Rule("rate_limited")),
        Ok(Ok(_)) => Ok(()),
        Ok(Err(_)) if *ended => Err(Error::Rule("rate_limited")),
        Ok(Err(_)) => {
            *ended = true;
            Ok(())
        }
    }
}

/// POST /v0/discoveries/{id}/add.
///
/// Reserving the key, registering the running add and starting its worker happen in a task of their own, which a
/// client going away cannot split. The camera work, storing its outcome and waking the sockets then run in the
/// worker. A request with the same key while the worker runs waits for it, at most until its deadline, and returns
/// its outcome; an add that ended without one is looked at once more, then answered `rate_limited`.
pub(super) async fn add(s: Arc<Shared>, proof: Proof, input: Input, raw: &str) -> Result<Response> {
    let Ok(id) = Id::try_from(raw.to_owned()) else {
        s.read(move |c| proof.read_only(c, |a| a.admin())).await?;
        return Err(Error::Rule("malformed"));
    };
    let request: AddCandidates = input.json()?;
    // A login's own rules come first, so its refusal names the field whatever else is wrong with the selection.
    if let Some(login) = &request.login {
        login_fits(login, &request)?;
    }
    let mut chosen = BTreeSet::new();
    if request.candidates.is_empty()
        || !request
            .candidates
            .iter()
            .all(|c| chosen.insert(c.as_str().to_owned()))
        // An approval names a selected candidate and a real port.
        || !request
            .rtsp_ports
            .iter()
            .all(|a| a.port != 0 && chosen.contains(a.candidate_id.as_str()))
    {
        return Err(Error::Rule("invalid_value"));
    }
    // A request that holds a login is known by a digest of it keyed with the camera vault's own key, so the request
    // identity kept with the key's receipt in the database is neither the login nor an unkeyed hash of it.
    let identity = match &request.login {
        Some(_) => Some(keyed_identity(&s, &input.body).await?),
        None => None,
    };
    let input = Arc::new(input);
    let request = Arc::new(request);
    let chosen = Arc::new(chosen);
    let deadline = Instant::now() + add_wait();
    let mut ended_without_outcome = false;
    loop {
        if Instant::now() >= deadline {
            return Err(Error::Rule("rate_limited"));
        }
        let (s2, p2, i2, id2, r2, c2) = (
            s.clone(),
            proof.clone(),
            input.clone(),
            id.clone(),
            request.clone(),
            chosen.clone(),
        );
        let step = tokio::spawn(async move {
            Ok::<_, Error>(
                match begin(&s2, &p2, &i2, identity, &id2, &r2, &c2).await? {
                    Begin::Done(done) => Step::Done(done),
                    Begin::Running(running) => Step::Running(running),
                    Begin::Started(reservation, ticket) => {
                        let registration = Registration::new(
                            s2.clone(),
                            |s| &s.discoveries.adds,
                            reservation.clone(),
                            ticket,
                        );
                        if let Some(pause) = crate::test_duration("SW_TEST_ADD_RESERVED_MS") {
                            tokio::time::sleep(pause).await;
                        }
                        let (reply, answer) = tokio::sync::oneshot::channel();
                        let acted = registration.acted();
                        let work = run_add(s2.clone(), p2, id2, r2, acted.clone());
                        tokio::spawn(async move {
                            let result = work.await;
                            let outcome = finish_add(&s2, &reservation, result, &acted).await;
                            registration.settle();
                            let _ = reply.send(outcome);
                        });
                        Step::Started(answer)
                    }
                },
            )
        })
        .await
        .map_err(|_| Error::Unavailable)??;
        match step {
            Step::Done(done) => return Ok(Json(done).into_response()),
            Step::Running(running) => {
                wait_running(running, deadline, &mut ended_without_outcome).await?
            }
            Step::Started(answer) => {
                return answer
                    .await
                    .map_err(|_| Error::Unavailable)?
                    .map(|done| Json(done).into_response());
            }
        }
    }
}

/// A login entered with an add goes with exactly one selected candidate and no saved credential, within a saved
/// login's own limits. Its refusals name the field and never hold any of the login.
fn login_fits(login: &EnteredLogin, request: &AddCandidates) -> Result<()> {
    let refused = |message: &str| Error::Detail {
        code: "invalid_value",
        message: message.to_owned(),
        field: Some("login".to_owned()),
    };
    if request.candidates.len() != 1 {
        return Err(refused(
            "A login entered for an add goes with exactly one selected camera.",
        ));
    }
    if request.credential_id.is_some() {
        return Err(refused(
            "A login entered for an add can't go with a saved login's credential_id.",
        ));
    }
    let (user, password) = (&login.username, login.password.expose());
    if user.is_empty()
        || user.len() > 256
        || user.chars().any(char::is_control)
        || password.is_empty()
        || password.len() > super::credentials::MAX_PASSWORD
    {
        return Err(refused(
            "A login's username takes 1 to 256 bytes with no control characters, and its password 1 to 1024 bytes.",
        ));
    }
    Ok(())
}

/// A digest of a request body keyed with the camera vault's own key, which is kept in the vault's private directory and
/// never in the database. Once the vault has opened, its key is at hand without its lock; only a request before that
/// opens it.
async fn keyed_identity(s: &Arc<Shared>, body: &[u8]) -> Result<[u8; 32]> {
    if let Some(key) = s.discoveries.digest_key.get() {
        return Ok(key.digest(body));
    }
    let mut guard = tokio::time::timeout(add_wait(), s.discoveries.vault.lock())
        .await
        .map_err(|_| Error::Rule("rate_limited"))?;
    Ok(s.discoveries.opened(&mut guard)?.keyed_digest(body))
}

/// Reserve the key and check the request, all in one transaction, or find the earlier outcome or the running add.
/// `identity` stands for the body in the key's receipt when the body holds a login.
async fn begin(
    s: &Arc<Shared>,
    proof: &Proof,
    input: &Arc<Input>,
    identity: Option<[u8; 32]>,
    id: &Id,
    request: &Arc<AddCandidates>,
    chosen: &Arc<BTreeSet<String>>,
) -> Result<Begin> {
    let (check, form, shared) = (proof.clone(), input.clone(), s.clone());
    let (pinned, chosen) = (request.credential_id.clone(), chosen.clone());
    let job = s.discoveries.job(id);
    let registered: Registered = Default::default();
    let entry = registered.clone();
    let result = s
        .database(move |c| {
            check.authorize(c, |a| {
                a.admin()?;
                let key = form.key()?;
                let principal = a.session().principal_id.clone();
                let mut receipt = form.receipt(&key)?;
                if let Some(identity) = &identity {
                    receipt.body = identity;
                }
                match a.replayed::<Vec<AddedCamera>>(&receipt) {
                    Ok(Some(done)) => return Ok(Begin::Done(done)),
                    Ok(None) => {}
                    Err(Error::Rule("conflict")) => {
                        // Reserved and not finished: an add with this key is running, or one stopped without an outcome.
                        return match shared.discoveries.adds.get(&(principal, key))? {
                            Some(running) => Ok(Begin::Running(running)),
                            None => Err(Error::Rule("conflict")),
                        };
                    }
                    Err(e) => return Err(e),
                }
                // Everything below refuses the whole request, so the key is released with the transaction.
                let job = job?;
                let p = lock(&job.progress)?;
                if p.phase != Phase::Complete {
                    return Err(Error::Rule("conflict"));
                }
                let known: BTreeSet<String> = p.found.iter().map(|c| c.id.to_string()).collect();
                if !chosen.iter().all(|c| known.contains(c)) {
                    return Err(Error::Rule("invalid_value"));
                }
                if let Some(cid) = &pinned
                    && a.credential_secret(cid)?.is_none()
                {
                    return Err(Error::Rule("invalid_value"));
                }
                let reservation = a.reservation(&key)?;
                let ticket = shared
                    .discoveries
                    .adds
                    .register((principal.clone(), key.clone()))?;
                *lock(&entry)? = Some(((principal, key), ticket.token));
                Ok(Begin::Started(reservation, ticket))
            })
        })
        .await;
    if result.is_err()
        && let Some(entry) = registered.lock().ok().and_then(|mut e| e.take())
    {
        // Registered, but the reservation did not commit.
        s.discoveries.adds.remove(&entry.0, entry.1);
    }
    result
}

/// Wake the sockets and keep a finished add's outcome, or release the key of one that stopped before doing anything,
/// each retried until the writer takes it. Once the add may have contacted or created a camera (`acted`), an
/// outcome refused for good, or a failure (the worker panicked), leaves the key reserved: a retry with it answers
/// conflict and adds nothing. An add that finished without contacting or creating anything (every candidate was
/// already a camera, say) is settled like work that changed nothing outside the server: a refused outcome releases
/// its key.
async fn finish_add(
    s: &Arc<Shared>,
    reservation: &Reservation,
    result: std::result::Result<Vec<AddedCamera>, Early>,
    acted: &std::sync::atomic::AtomicBool,
) -> Result<Vec<AddedCamera>> {
    match result {
        Ok(done) => {
            // Cameras may have been created even if the outcome cannot be kept, so the sockets hear of them first.
            s.recorder.changed();
            if acted.load(std::sync::atomic::Ordering::SeqCst) {
                keep(s, "an add", reservation, done.clone()).await;
            } else {
                super::receipts::settle(
                    s,
                    "an add that contacted no camera",
                    reservation,
                    Some(done.clone()),
                )
                .await;
            }
            Ok(done)
        }
        // A failure after the add may have contacted a camera (the worker panicked) keeps the key, with no outcome.
        Err(Early(e)) if acted.load(std::sync::atomic::Ordering::SeqCst) => {
            eprintln!(
                "an add stopped after it may have contacted a camera; its key stays reserved and answers conflict"
            );
            Err(e)
        }
        Err(Early(e)) => {
            release(s, "an add that did nothing", reservation).await;
            Err(e)
        }
    }
}

/// The add's camera work. A failure is `Early`; whether it may have acted is `acted`, set by [`contact`].
async fn run_add(
    s: Arc<Shared>,
    proof: Proof,
    id: Id,
    request: Arc<AddCandidates>,
    acted: Arc<std::sync::atomic::AtomicBool>,
) -> std::result::Result<Vec<AddedCamera>, Early> {
    // Test builds: a worker that panics, while `fixture-add-panic` exists in the data directory.
    #[cfg(feature = "test-fixtures")]
    if s.discoveries
        .root
        .with_file_name("fixture-add-panic")
        .exists()
    {
        panic!("fixture add panic");
    }
    let job = s.discoveries.job(&id)?;
    let selected: Vec<discover::Candidate> = {
        let p = lock(&job.progress)?;
        request
            .candidates
            .iter()
            .filter_map(|want| p.found.iter().find(|c| c.id.to_string() == want.as_str()))
            .cloned()
            .collect()
    };
    let scan = uuid::Uuid::parse_str(id.as_str()).map_err(|_| Error::Unavailable)?;
    let pinned = request
        .credential_id
        .as_ref()
        .map(|c| uuid::Uuid::parse_str(c.as_str()))
        .transpose()
        .map_err(|_| Error::Rule("invalid_value"))?;
    let handle = tokio::runtime::Handle::current();
    // Camera work, and the vault's small durable writes, run on a thread of their own.
    tokio::task::spawn_blocking(move || {
        handle.block_on(async move {
            let wait = add_wait();
            let _serial = tokio::time::timeout(wait, job.adds.lock())
                .await
                .map_err(|_| Error::Rule("rate_limited"))?;
            let mut guard = tokio::time::timeout(wait, s.discoveries.vault.lock())
                .await
                .map_err(|_| Error::Rule("rate_limited"))?;
            let p = proof.clone();
            let saved = s
                .read(move |c| p.read_only(c, |a| a.saved_credentials()))
                .await?;
            let vault = s.discoveries.opened(&mut guard)?;
            sync_vault(vault, &saved, &s.secrets)?;
            // Each candidate sets `acted` immediately before it first may reach a camera or create one (`contact`).
            let mut results = vec![];
            for c in &selected {
                let candidate_id: Id = c.id.to_string().try_into().map_err(Error::from)?;
                let approvals: Vec<u16> = request
                    .rtsp_ports
                    .iter()
                    .filter(|a| a.candidate_id == candidate_id)
                    .map(|a| a.port)
                    .collect();
                let mut unapproved = None;
                let outcome = add_one(
                    &s,
                    &proof,
                    vault,
                    scan,
                    Using {
                        pinned,
                        entered: request.login.as_ref(),
                    },
                    c,
                    &approvals,
                    &mut unapproved,
                    &acted,
                )
                .await;
                // Test builds: reads stop here while `fixture-add-then-reads-unavailable` exists.
                crate::test_hooks! {
                    if outcome.is_ok() && s.fixtures.join("fixture-add-then-reads-unavailable").exists() {
                        READS_DOWN.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                }
                // The camera's name comes from the step that created or found it.
                let (camera_id, camera_name) = match &outcome {
                    Ok((id, name)) => (Some(id.clone()), name.clone()),
                    Err(e) => {
                        log_refusal(e);
                        (None, None)
                    }
                };
                results.push(AddedCamera {
                    candidate_id,
                    camera_id,
                    camera_name,
                    rtsp_port: unapproved.filter(|_| outcome.is_err()),
                    error: outcome.err(),
                });
                // Test builds: a worker that panics after its first candidate was tried, while
                // `fixture-add-panic-after-login` exists in the data directory.
                #[cfg(feature = "test-fixtures")]
                if s.discoveries
                    .root
                    .with_file_name("fixture-add-panic-after-login")
                    .exists()
                {
                    panic!("fixture add panic after a login");
                }
            }
            // Keep each pair's success order; the per-scan refusal count ends with the add.
            if vault.finish_scan(scan).is_err() {
                eprintln!("the camera vault could not end an add's scan budget");
            }
            Ok(results)
        })
    })
    .await
    .map_err(|_| Early(Error::Unavailable))?
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A refusal of the camera an add was saving says so, with the check's words and field when it has them.
    #[test]
    fn a_refused_save_says_what_was_being_saved() {
        let e = not_saved(Error::Invalid {
            reason: "stream_query",
            message: "The main stream address has a query parameter the server doesn't take."
                .into(),
            field: Some("endpoints.main".into()),
        });
        assert_eq!(
            (e.code.as_str(), e.reason.as_deref(), e.field.as_deref()),
            (
                "invalid_value",
                Some("stream_query"),
                Some("endpoints.main")
            )
        );
        assert_eq!(
            e.message,
            "The server couldn't save this camera: the main stream address has a query parameter the server doesn't take."
        );
        // Another camera is named by its ID, as the check said it.
        let e = not_saved(Error::Invalid {
            reason: "login_missing",
            message: "Camera 00000000-0000-4000-8000-000000000001: its login is not one of the server's saved logins."
                .into(),
            field: Some("credential_id".into()),
        });
        assert_eq!(
            e.message,
            "The server couldn't save this camera: Camera 00000000-0000-4000-8000-000000000001: its login is not one \
             of the server's saved logins."
        );
        // A check without words of its own: what kind of refusal, never the bare code alone.
        let e = not_saved(Error::Rule("invalid_value"));
        assert_eq!(e.code, "invalid_value");
        assert_eq!(
            e.message,
            "The server couldn't save this camera: another part of the server's configuration fails one of its checks."
        );
        // A Detail without a field keeps its words.
        let e = not_saved(Error::Detail {
            code: "malformed",
            message: "The camera's state must be active, hidden or disabled.".into(),
            field: None,
        });
        assert_eq!((e.code.as_str(), e.field.as_deref()), ("malformed", None));
        assert_eq!(
            e.message,
            "The server couldn't save this camera: the camera's state must be active, hidden or disabled."
        );
        let e = not_saved(Error::Rule("conflict"));
        assert_eq!(
            e.message,
            "The server couldn't save this camera: the save was refused (conflict)."
        );
        assert_eq!(not_saved(Error::Unavailable).message, "unavailable");
    }

    /// The adds map and the previews map are both a `Running`; `Registration::settle`, its `Drop` and the two
    /// rollbacks after a reservation that did not commit all remove through `Running::remove` with their token.
    #[tokio::test]
    async fn a_finishing_action_removes_only_its_own_entry_and_a_third_request_waits_on_the_retry()
    {
        let id =
            |n: u8| Id::try_from(format!("c0000000-0000-4000-8000-0000000000{n:02x}")).unwrap();
        for settled in [true, false] {
            let map = if settled { "settled" } else { "dropped" };
            let running = Running::default();
            let entry = (id(1), id(2));
            // A registers; its receipt is released (an early failure or a panic); B, a retry, registers the key.
            let a = running.register(entry.clone()).unwrap();
            let b = running.register(entry.clone()).unwrap();
            // A finishes after that: settled by its worker, or dropped. Either removes with A's token.
            running.remove(&entry, a.token);
            if settled {
                a.done.send_replace(true);
            } else {
                drop(a.done);
            }
            // B's entry is still there, so a third request finds it and waits on B instead of answering conflict.
            let third = running
                .get(&entry)
                .unwrap()
                .unwrap_or_else(|| panic!("{map}: the retry's entry was removed"));
            assert!(!*third.borrow(), "{map}");
            b.done.send_replace(true);
            let mut ended = false;
            let deadline = Instant::now() + Duration::from_secs(5);
            assert!(
                wait_running(third, deadline, &mut ended).await.is_ok(),
                "{map}"
            );
            assert!(!ended, "{map}: the wait ended on B's signal");
            // B removes its own entry.
            running.remove(&entry, b.token);
            assert!(running.get(&entry).unwrap().is_none(), "{map}");
        }
    }

    /// A server in a fresh data directory, kept with it.
    async fn bound() -> (tempfile::TempDir, crate::Server) {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let socket = dir.path().join("spywake.sock");
        let server = crate::Server::bind(dir.path(), &socket, "127.0.0.1:0".parse().unwrap(), None)
            .await
            .unwrap();
        (dir, server)
    }

    /// What an owner's add request with `key` finds: the outcome a replay answers, or `None` when the key was free
    /// (the look then reserves it, and gives that reservation), or the refusal of a key still reserved (conflict).
    async fn look(
        s: &Arc<Shared>,
        key: &Id,
    ) -> Result<(Option<Reservation>, Option<Vec<AddedCamera>>)> {
        let key = key.clone();
        s.database(move |c| {
            c.authorized(Credential::Owner, "unix", |a| {
                let receipt = sw_control::Receipt {
                    key: &key,
                    method: "POST",
                    target: "/v0/discoveries/d/add",
                    content_type: "application/json",
                    body: b"{}",
                };
                let found = a.replayed::<Vec<AddedCamera>>(&receipt)?;
                Ok((a.reservation(&key).ok(), found))
            })
        })
        .await
    }

    /// A fresh key reserved by the owner, and its reservation.
    async fn reserved(s: &Arc<Shared>) -> (Id, Reservation) {
        let key = Id::try_from(uuid::Uuid::new_v4().to_string()).unwrap();
        let (reservation, found) = look(s, &key).await.unwrap();
        assert!(found.is_none());
        (key, reservation.unwrap())
    }

    /// A request waiting on an action whose registration was dropped (its worker never settled it) wakes only once
    /// the key is released, even when the writer fails the release twice. At the wake the release has gone through,
    /// so the waiter's next look finds the key free, never reserved without an outcome (which answers conflict).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_waiter_on_a_dropped_registration_wakes_only_after_its_key_is_released() {
        let (_dir, server) = bound().await;
        let s = server.shared();
        let (key, reservation) = reserved(&s).await;
        let entry = (reservation.principal.clone(), key.clone());
        let ticket = s.discoveries.adds.register(entry.clone()).unwrap();
        let waiter = s.discoveries.adds.get(&entry).unwrap().unwrap();
        let failing = s.data.join("fixture-settle-fail");
        std::fs::write(&failing, "2").unwrap();
        drop(Registration::new(
            s.clone(),
            |s| &s.discoveries.adds,
            reservation,
            ticket,
        ));
        let mut ended = false;
        let deadline = Instant::now() + Duration::from_secs(20);
        wait_running(waiter, deadline, &mut ended).await.unwrap();
        assert!(!ended, "the waiter was never signalled");
        assert!(
            !failing.exists(),
            "the waiter woke before the release had gone through"
        );
        let (_, found) = look(&s, &key).await.unwrap();
        assert!(found.is_none(), "the key was still reserved");
        assert!(s.discoveries.adds.get(&entry).unwrap().is_none());
    }

    /// An action whose worker may have contacted a camera before its registration was dropped (a
    /// panic) keeps its key: the waiter wakes, and the key is still reserved with no outcome, so it answers conflict.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_dropped_registration_whose_action_may_have_run_keeps_its_key() {
        let (_dir, server) = bound().await;
        let s = server.shared();
        let (key, reservation) = reserved(&s).await;
        let entry = (reservation.principal.clone(), key.clone());
        let ticket = s.discoveries.adds.register(entry.clone()).unwrap();
        let waiter = s.discoveries.adds.get(&entry).unwrap().unwrap();
        let registration =
            Registration::new(s.clone(), |s| &s.discoveries.adds, reservation, ticket);
        registration
            .acted()
            .store(true, std::sync::atomic::Ordering::SeqCst);
        drop(registration);
        let mut ended = false;
        let deadline = Instant::now() + Duration::from_secs(20);
        wait_running(waiter, deadline, &mut ended).await.unwrap();
        assert!(!ended, "the waiter was never signalled");
        assert!(
            matches!(look(&s, &key).await, Err(Error::Rule("conflict"))),
            "the key was released"
        );
        assert!(s.discoveries.adds.get(&entry).unwrap().is_none());
    }

    /// A release and a keep are each held at a barrier of its own
    /// before its first try (`fixture-settle-hold-a-test-release` and `fixture-settle-hold-a-test-action`). Once both
    /// say they are held, their receipts expire and new requests reserve the same keys again; then both are let go.
    /// Each finds its own reservation gone and leaves the new one alone: both keys are still reserved, with no outcome.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_held_settle_leaves_a_newer_reservation_of_its_key_alone() {
        let (dir, server) = bound().await;
        let s = server.shared();
        let (released, old_release) = reserved(&s).await;
        let (kept, old_keep) = reserved(&s).await;
        let barriers = ["a test release", "a test action"]
            .map(|what| super::super::receipts::hold_file(&s.data, "fixture-settle-hold", what));
        for barrier in &barriers {
            std::fs::write(barrier, []).unwrap();
        }
        let tasks = [
            tokio::spawn({
                let s = s.clone();
                async move { super::super::receipts::release(&s, "a test release", &old_release).await }
            }),
            tokio::spawn({
                let s = s.clone();
                async move {
                    super::super::receipts::keep(
                        &s,
                        "a test action",
                        &old_keep,
                        vec![] as Vec<AddedCamera>,
                    )
                    .await
                }
            }),
        ];
        let deadline = Instant::now() + Duration::from_secs(20);
        for barrier in &barriers {
            while !barrier.with_extension("held").exists() {
                assert!(
                    Instant::now() < deadline,
                    "never held at {}",
                    barrier.display()
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        // A day passes for both receipts; the next request with each key prunes it and reserves the key anew.
        let db = rusqlite::Connection::open(dir.path().join("config.db")).unwrap();
        db.busy_timeout(Duration::from_secs(5)).unwrap();
        db.execute(
            "UPDATE control_receipts SET created=created-86400000001 WHERE key IN (?1,?2)",
            [released.as_str(), kept.as_str()],
        )
        .unwrap();
        drop(db);
        for key in [&released, &kept] {
            let (again, found) = look(&s, key).await.unwrap();
            assert!(found.is_none() && again.is_some());
        }
        for barrier in &barriers {
            std::fs::remove_file(barrier).unwrap();
        }
        for task in tasks {
            tokio::time::timeout(Duration::from_secs(20), task)
                .await
                .unwrap()
                .unwrap();
        }
        // Both new reservations stand, with no outcome: their requests are still running.
        for key in [&released, &kept] {
            assert!(
                matches!(look(&s, key).await, Err(Error::Rule("conflict"))),
                "the held settle acted on the new reservation"
            );
        }
    }

    fn candidate(address: &str, services: &[&str], rtsp: &str) -> discover::Candidate {
        let addresses: BTreeSet<IpAddr> = services
            .iter()
            .filter_map(|u| host_ip(&u.parse().ok()?))
            .chain([address.parse().unwrap()])
            .collect();
        discover::Candidate {
            id: uuid::Uuid::nil(),
            duplicate_key: "urn:fixture".into(),
            methods: BTreeSet::new(),
            address: address.parse().unwrap(),
            addresses,
            device_services: services.iter().map(|u| u.parse().unwrap()).collect(),
            rtsp: rtsp.parse().unwrap(),
            make: None,
            model: None,
        }
    }

    /// A login saved with an add is named "<device> at <address>", as the row names
    /// it, within a credential name's 256 bytes: the address whole, the device's words cut on a character boundary.
    #[test]
    fn a_login_saved_with_an_add_is_named_for_its_camera_within_the_limit() {
        let named = |address: &str, make: Option<&str>, model: Option<&str>| {
            let mut c = candidate(address, &[], "rtsp://192.0.2.1/");
            c.make = make.map(str::to_owned);
            c.model = model.map(str::to_owned);
            login_name(&c)
        };
        assert_eq!(named("192.0.2.40", None, None), "Camera at 192.0.2.40");
        assert_eq!(
            named("192.0.2.40", Some("  "), Some(" ")),
            "Camera at 192.0.2.40"
        );
        assert_eq!(
            named("192.0.2.40", Some("Lorex"), Some("E893AB")),
            "Lorex E893AB at 192.0.2.40"
        );
        assert_eq!(
            named("192.0.2.40", Some("Lorex"), Some("LOREX E893AB")),
            "LOREX E893AB at 192.0.2.40"
        );
        assert_eq!(
            named("2001:db8::7", Some("Lorex"), None),
            "Lorex at 2001:db8::7"
        );
        // 4-byte characters against an IPv6 address: the cut never splits one, and the address stays whole.
        let long = named("2001:db8::7", None, Some(&"🦉".repeat(80)));
        assert!(long.len() <= 256, "{}", long.len());
        assert!(long.ends_with(" at 2001:db8::7"), "{long}");
        let words = long.trim_end_matches(" at 2001:db8::7");
        assert_eq!(words, "🦉".repeat((256 - " at 2001:db8::7".len()) / 4));
    }

    #[test]
    fn the_login_goes_to_the_address_the_candidate_shows() {
        // Two responders merged into one candidate: the one shown sorts second.
        let c = candidate(
            "192.0.2.20",
            &[
                "http://192.0.2.10/onvif/device_service",
                "http://192.0.2.20/onvif/device_service",
            ],
            "rtsp://192.0.2.20/",
        );
        let (addr, url) = management(&c).unwrap();
        assert_eq!(addr, "192.0.2.20:80".parse().unwrap());
        assert_eq!(url.host_str(), Some("192.0.2.20"));
        let only_other = candidate(
            "192.0.2.20",
            &["http://192.0.2.10/onvif/device_service"],
            "rtsp://192.0.2.20/",
        );
        assert!(management(&only_other).is_none());
    }

    #[test]
    fn an_ipv6_proposal_carries_its_port() {
        let c = candidate(
            "2001:db8::1",
            &["http://[2001:db8::1]/onvif/device_service"],
            "rtsp://[2001:db8::1]:8554/stream",
        );
        assert_eq!(proposed_port(&c), Some(8554));
        let v4 = candidate(
            "192.0.2.20",
            &["http://192.0.2.20/onvif/device_service"],
            "rtsp://192.0.2.20:8554/stream",
        );
        assert_eq!(proposed_port(&v4), Some(8554));
        // A proposal at an address the candidate does not have approves nothing.
        let elsewhere = candidate(
            "2001:db8::1",
            &["http://[2001:db8::1]/onvif/device_service"],
            "rtsp://[2001:db8::2]:8554/stream",
        );
        assert_eq!(proposed_port(&elsewhere), None);
    }

    #[test]
    fn a_made_up_name_fits_the_limit_and_falls_back_to_the_address() {
        let mut c = candidate(
            "192.0.2.20",
            &["http://192.0.2.20/onvif/device_service"],
            "rtsp://192.0.2.20/",
        );
        c.make = Some("é".repeat(128));
        c.model = Some("m".repeat(256));
        let name = camera_name(&c);
        assert!(name.len() <= 256 && !name.is_empty(), "{}", name.len());
        assert!(name.chars().all(|ch| ch == 'é'));
        c.make = Some("  ".into());
        c.model = Some(" \t ".into());
        assert_eq!(camera_name(&c), "192.0.2.20");
        c.make = None;
        c.model = Some(" Fixture model ".into());
        assert_eq!(camera_name(&c), "Fixture model");
    }

    /// The start's sweep removes only a secret file nothing names: each camera's credential still names its own, which
    /// holds the username and password it was given.
    #[test]
    fn the_start_keeps_every_camera_login_and_sweeps_a_leftover_one() {
        use sw_control::{Condition, Credential, ResourceKind};
        let dir = tempfile::tempdir().unwrap();
        let secrets = sw_control::secrets::FileSecrets::open(dir.path()).unwrap();
        let id =
            |n: u8| Id::try_from(format!("00000000-0000-4000-8000-0000000000{n:02x}")).unwrap();
        let logins = [
            (id(1), id(11), "gate-user", "gate-pass"),
            (id(2), id(12), "yard-user", "yard-pass"),
        ];
        {
            let mut c = sw_control::Control::open(dir.path()).unwrap();
            c.authorized(Credential::Owner, "unix", |a| {
                for (credential, camera, user, pass) in &logins {
                    let reference = secrets.put(user, pass)?;
                    a.put_credential(credential, Condition::Create, user, user, Some(&reference), None)?;
                    a.put_resource(
                        ResourceKind::Camera,
                        camera,
                        Condition::Create,
                        serde_json::json!({"name":user,"enabled":false,"credential_id":credential,
                            "endpoints":{"main":"rtsp://127.0.0.1:9/main","sub":null},"settings":{"main":[],"sub":[]}}),
                    )?;
                }
                Ok(())
            })
            .unwrap();
        }
        // A file no row refers to, which the start's sweep removes.
        let orphan = secrets.put("nobody", "nothing").unwrap();

        // The start: open and sweep.
        let mut c = sw_control::Control::open(dir.path()).unwrap();
        sweep_secrets(&c, &secrets).unwrap();
        assert!(secrets.get(&orphan).is_err(), "the orphan is swept");
        c.authorized(Credential::Owner, "unix", |a| {
            for (credential, camera, user, pass) in &logins {
                let value = a.resource(ResourceKind::Camera, camera)?.value;
                assert_eq!(value["credential_id"], credential.as_str());
                let stored = a.credential_secret(credential)?.unwrap();
                let reference = stored.reference.expect("the login's file is still named");
                assert_eq!(
                    secrets.get(&reference)?,
                    ((*user).to_owned(), (*pass).to_owned())
                );
            }
            Ok(())
        })
        .unwrap();
    }
}
