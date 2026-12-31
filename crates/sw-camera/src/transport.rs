use crate::{
    Error, Result,
    trace::{Step, scheme},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use http_auth::{PasswordClient, PasswordParams};
use reqwest::{Client, Method, Response, header};
use sha1::{Digest, Sha1};
use std::{
    fmt,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use url::Url;
use uuid::Uuid;

/// A login is never serializable and its debug representation is redacted.
#[derive(Clone)]
pub struct Login {
    pub(crate) username: String,
    pub(crate) password: String,
    pub(crate) allow_basic: bool,
    pub(crate) trace: bool,
}
impl Login {
    /// Construct from vault data in memory.
    pub fn new(username: String, password: String) -> Self {
        Self {
            username,
            password,
            allow_basic: false,
            trace: false,
        }
    }
    /// Write redacted HTTP and RTSP exchange diagnostics to stderr for this camera.
    #[must_use]
    pub fn trace_to_stderr(mut self) -> Self {
        self.trace = true;
        self
    }
    /// Explicitly allow Basic authentication for this selected camera.
    pub fn allow_basic(mut self) -> Self {
        self.allow_basic = true;
        self
    }
}
impl fmt::Debug for Login {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Login([redacted])")
    }
}

pub(crate) fn challenge<'a>(
    headers: impl Iterator<Item = &'a str>,
    basic: bool,
) -> Result<PasswordClient> {
    let mut digest = None;
    let mut plain = None;
    for header in headers {
        for c in http_auth::parse_challenges(header).map_err(|_| Error::LoginUnknown)? {
            if c.scheme.eq_ignore_ascii_case("digest") {
                digest = Some(PasswordClient::try_from(&c).map_err(|_| Error::LoginUnknown)?);
            } else if c.scheme.eq_ignore_ascii_case("basic") {
                plain = Some(PasswordClient::try_from(&c).map_err(|_| Error::LoginUnknown)?);
            }
        }
    }
    if let Some(d) = digest {
        return Ok(d);
    }
    match plain {
        Some(p) if basic => Ok(p),
        Some(_) => Err(Error::BasicOnly),
        None => Err(Error::LoginUnknown),
    }
}

pub(crate) fn is_stale_digest(previous: &PasswordClient, offered: &PasswordClient) -> bool {
    matches!(
        (previous, offered),
        (PasswordClient::Digest(a), PasswordClient::Digest(b))
            if a.realm() == b.realm() && a.algorithm() == b.algorithm() && b.stale()
    )
}

pub(crate) fn refusal(previous: &PasswordClient, offered: &PasswordClient) -> Error {
    let same = match (previous, offered) {
        (PasswordClient::Basic(a), PasswordClient::Basic(b)) => a.realm() == b.realm(),
        (PasswordClient::Digest(a), PasswordClient::Digest(b)) => {
            a.realm() == b.realm() && a.algorithm() == b.algorithm() && !b.stale()
        }
        _ => false,
    };
    if same {
        Error::Refused
    } else {
        Error::LoginUnknown
    }
}

pub(crate) const DEVICE: &str = "http://www.onvif.org/ver10/device/wsdl";
pub(crate) const MEDIA: &str = "http://www.onvif.org/ver10/media/wsdl";
pub(crate) const EVENTS: &str = "http://www.onvif.org/ver10/events/wsdl";
pub(crate) const WSNT: &str = "http://docs.oasis-open.org/wsn/b-2";
pub(crate) const WSA: &str = "http://www.w3.org/2005/08/addressing";
pub(crate) const SOAP_ENV: &str = "http://www.w3.org/2003/05/soap-envelope";
pub(crate) const TT: &str = "http://www.onvif.org/ver10/schema";

/// Outcome of single-pass blocking SOAP decoding (used by `PullMessages` so no XML parsing runs
/// on the shared async runtime).
pub(crate) enum BlockingSoap<T> {
    Ok(T),
    Locked,
    UnauthorizedFault,
    ExpiredFault,
    OtherFault,
    InvalidEnvelope,
}

/// Returns whether a SOAP 1.2 `<Fault>` element carries any of `wanted` as a `<Code>` or nested
/// `<Subcode>` `<Value>` QName local name (never scanning free-form `<Reason>` text).
pub(crate) fn soap_fault_has_code(fault: roxmltree::Node<'_, '_>, wanted: &[&str]) -> bool {
    let mut stack: Vec<roxmltree::Node<'_, '_>> = fault
        .children()
        .filter(|n| n.is_element() && n.has_tag_name((SOAP_ENV, "Code")))
        .collect();
    while let Some(code) = stack.pop() {
        for child in code.children().filter(|n| n.is_element()) {
            if child.has_tag_name((SOAP_ENV, "Value")) {
                if let Some(raw) = child.text() {
                    let qname = raw.trim();
                    if !qname.is_empty() && !qname.chars().any(char::is_whitespace) {
                        let local = qname.split(':').next_back().unwrap_or(qname);
                        if wanted.contains(&local) {
                            return true;
                        }
                    }
                }
            } else if child.has_tag_name((SOAP_ENV, "Subcode")) {
                stack.push(child);
            }
        }
    }
    false
}

/// Returns whether a SOAP method name is a PullPoint lease operation whose fault may indicate an
/// expired subscription (`PullMessages`, `Renew`, `Unsubscribe`).
fn is_lease_method(method: &str) -> bool {
    matches!(method, "PullMessages" | "Renew" | "Unsubscribe")
}

pub(crate) fn is_locked_body(lower: &str) -> bool {
    locked(lower)
}
pub(crate) fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}
/// Reject camera URLs with credentials embedded in query parameters or path-style options.
pub(crate) fn clean_endpoint(u: &Url, login: Option<&Login>) -> bool {
    fn sensitive(key: &str) -> bool {
        matches!(
            key.to_ascii_lowercase().as_str(),
            "password"
                | "passwd"
                | "pwd"
                | "pass"
                | "user"
                | "username"
                | "auth"
                | "authorization"
                | "token"
                | "access_token"
                | "session"
                | "sessionid"
        )
    }
    let exposed =
        |value: &str| login.is_some_and(|l| !l.password.is_empty() && value == l.password);
    let fields = u
        .query_pairs()
        .any(|(key, value)| sensitive(&key) || exposed(&value));
    let paths = u.path().split(['/', ';']).any(|segment| {
        url::form_urlencoded::parse(segment.as_bytes())
            .any(|(key, value)| sensitive(&key) || exposed(&key) || exposed(&value))
    });
    !fields && !paths
}
#[derive(Clone, Copy, PartialEq)]
enum Auth {
    Anonymous,
    AnonymousOnly,
    Discover,
    Challenge,
    /// As `Challenge`, for a request that is not about the login. Once the camera has accepted this login on this
    /// connection, a 400, a 403 or silence is its answer to the request, never a refusal of the login.
    Proven,
    Token,
}

type ReplyValidator = Box<dyn Fn(&Http, &roxmltree::Document<'_>) -> Result<()> + Send + Sync>;

/// Guard holding a shared account-gate first-login attempt across one credentialed exchange.
/// Dropping it without calling [`accepted`](Self::accepted), [`refused`](Self::refused) or
/// [`not_refused`](Self::not_refused) leaves the attempt counted in the gate (covering timeouts,
/// dropped replies, cancelled futures and process loss).
pub trait LoginAttemptGuard: Send {
    /// The camera accepted the login.
    fn accepted(self: Box<Self>);
    /// The camera definitely refused the login.
    fn refused(self: Box<Self>);
    /// The camera answered without accepting or refusing (5xx, non-auth SOAP fault, repeated
    /// `stale=true`, unsupported operation, etc.).
    fn not_refused(self: Box<Self>);
}

fn settle_attempt_err(attempt: Box<dyn LoginAttemptGuard>, err: Error) {
    match err {
        Error::Refused | Error::Locked => attempt.refused(),
        Error::Temporary
        | Error::Unsupported
        | Error::UnsupportedEndpoint(_)
        | Error::BasicOnly
        | Error::TopicsTooLarge
        | Error::Invalid
        | Error::Stale => attempt.not_refused(),
        _ => drop(attempt),
    }
}

/// Boxed future returned by async [`EventSendHooks`] methods.
pub type HookFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// Pre-send, account-gate and write-ahead lease hooks for camera-events operations.
pub trait EventSendHooks: Send + Sync {
    /// Called immediately before every HTTP send (anonymous or credentialed).
    /// `is_cleanup` is `true` for `Unsubscribe`, which must still run to release a live lease.
    /// Returning `Err(Error::Stale)` aborts before sending anything.
    fn before_http_send(&self, method: &str, is_cleanup: bool) -> Result<()>;

    /// Called immediately before the first credentialed HTTP send of a session (before any
    /// credentialed exchange has been accepted in this session). Takes the shared account gate's
    /// durable `Attempt`, returning `Err(Error::Refused)` without sending if the gate is suspended.
    fn begin_first_login<'a>(
        &'a self,
        method: &'a str,
        is_cleanup: bool,
    ) -> HookFuture<'a, Result<Box<dyn LoginAttemptGuard>>>;

    /// Called immediately before a credentialed HTTP send in an already-accepted session. Performs
    /// a read-only check that the shared account gate has no counted refusal, returning
    /// `Err(Error::Refused)` without sending if one is present.
    fn check_gate_clear(&self, method: &str, is_cleanup: bool) -> Result<()>;

    /// Called synchronously when a credentialed exchange in an already-accepted session receives a
    /// definite refusal, registering it immediately before any cancellable wait.
    fn record_later_refusal_now(&self);

    /// Called before sending `CreatePullPointSubscription` or `Renew` to persist write-ahead
    /// `lease_until = max(existing, t0 + lease_span + 2 * exchange_deadline + safety_margin)`,
    /// and again after a validated reply establishes a granted lifetime.
    fn reserve_lease(
        &self,
        t0_epoch_ms: i64,
        lease_span: Duration,
        exchange_deadline: Duration,
    ) -> Result<()>;

    /// Maximum subscription lease duration accepted from the camera (default 10 minutes).
    fn max_lease(&self) -> Duration {
        Duration::from_secs(600)
    }

    /// Called ONLY after a confirmed `UnsubscribeResponse` to clear `lease_until`.
    fn clear_lease(&self) -> Result<()>;
}

struct SoapRequest<'a> {
    content_type: String,
    plain: String,
    token: Option<String>,
    namespace: &'a str,
    alt_namespace: Option<&'a str>,
    method: &'static str,
    deadline: Option<std::time::Instant>,
    validate: Option<ReplyValidator>,
}

pub(crate) struct Http {
    pub addr: SocketAddr,
    pub login: Login,
    pub(crate) anonymous_only: bool,
    pub(crate) strict_events_gate: bool,
    login_stop: tokio::sync::Mutex<Option<Error>>,
    latched: AtomicBool,
    client: Client,
    origin: Url,
    soap_digest: AtomicBool,
    wsse_selected: AtomicBool,
    soap_after_timeout: std::sync::OnceLock<Client>,
    pub(crate) valid_clock: AtomicBool,
    wsse_offered: AtomicBool,
    /// Set once a request that carried this login was answered with success, over HTTP or RTSP.
    pub(crate) proven: Arc<AtomicBool>,
    hooks: Option<Arc<dyn EventSendHooks>>,
}
fn pinned_client(addr: SocketAddr, origin: &Url) -> Result<Client> {
    let host = origin.host_str().ok_or(Error::Invalid)?;
    Client::builder()
        .no_proxy()
        .resolve(host, addr)
        .retry(reqwest::retry::never())
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .user_agent("camera-client")
        // Reading the system's certificates takes longer than the request, and plain HTTP has no use for them.
        .tls_built_in_root_certs(origin.scheme() == "https")
        .build()
        .map_err(|_| Error::Offline)
}

impl Http {
    pub fn new(addr: SocketAddr, login: Login, origin: Url) -> Result<Self> {
        Self::build(addr, login, false, origin)
    }

    pub fn new_anonymous(addr: SocketAddr, origin: Url) -> Result<Self> {
        Self::build(addr, Login::new(String::new(), String::new()), true, origin)
    }

    pub(crate) fn with_strict_events_gate(mut self) -> Self {
        self.strict_events_gate = true;
        self
    }

    pub(crate) fn with_events_hooks(mut self, hooks: Arc<dyn EventSendHooks>) -> Self {
        self.hooks = Some(hooks);
        self
    }

    pub(crate) fn hooks(&self) -> Option<&Arc<dyn EventSendHooks>> {
        self.hooks.as_ref()
    }

    pub(crate) fn is_proven(&self) -> bool {
        self.proven.load(Ordering::Acquire)
    }

    pub(crate) fn reset_proven(&self) {
        self.proven.store(false, Ordering::Release);
    }

    async fn prepare_events_send(
        &self,
        hooks: &Arc<dyn EventSendHooks>,
        step: &'static str,
        credential_sent: bool,
        exchange_deadline: Option<std::time::Instant>,
        stale_retried: bool,
        active_attempt: &mut Option<Box<dyn LoginAttemptGuard>>,
    ) -> Result<Option<Duration>> {
        let is_cleanup = step == "Unsubscribe";
        if let Err(e) = hooks.before_http_send(step, is_cleanup) {
            if let Some(a) = active_attempt.take() {
                a.not_refused();
            }
            return Err(e);
        }
        if credential_sent {
            if !self.proven.load(Ordering::Acquire) {
                if active_attempt.is_none() {
                    let acquired = match exchange_deadline {
                        Some(dl) => {
                            match tokio::time::timeout_at(
                                tokio::time::Instant::from_std(dl),
                                hooks.begin_first_login(step, is_cleanup),
                            )
                            .await
                            {
                                Ok(res) => res?,
                                Err(_) => {
                                    return Err(if stale_retried {
                                        Error::Temporary
                                    } else {
                                        Error::Offline
                                    });
                                }
                            }
                        }
                        None => hooks.begin_first_login(step, is_cleanup).await?,
                    };
                    // Recheck settings and recompute remaining timeout after waiting on the gate.
                    if let Err(e) = hooks.before_http_send(step, is_cleanup) {
                        acquired.not_refused();
                        return Err(e);
                    }
                    *active_attempt = Some(acquired);
                }
            } else {
                hooks.check_gate_clear(step, is_cleanup)?;
            }
        }
        if let Some(dl) = exchange_deadline {
            let rem = dl.saturating_duration_since(std::time::Instant::now());
            if rem.is_zero() {
                if let Some(a) = active_attempt.take() {
                    a.not_refused();
                }
                return Err(if stale_retried {
                    Error::Temporary
                } else {
                    Error::Offline
                });
            }
            Ok(Some(rem))
        } else {
            Ok(None)
        }
    }

    fn classify_auth_status(
        &self,
        status: u16,
        headers: &[header::HeaderValue],
        policy: Auth,
        token_sent: bool,
        scheme_sent: Option<&PasswordClient>,
        stale_retried: &mut bool,
    ) -> Option<Result<PasswordClient>> {
        let credential_sent = token_sent || scheme_sent.is_some();
        let offered_scheme = || {
            let headers = headers
                .iter()
                .map(|h| h.to_str().map_err(|_| Error::LoginUnknown))
                .collect::<Result<Vec<_>>>()?;
            challenge(
                headers.into_iter(),
                self.login.allow_basic || credential_sent,
            )
        };
        match status {
            403 if scheme_sent.is_some() && self.answers_request(policy) => {
                Some(Err(Error::Unsupported))
            }
            403 => {
                if policy == Auth::AnonymousOnly {
                    return Some(Err(Error::NoCredential));
                }
                if policy == Auth::Anonymous && self.anonymous_only {
                    return Some(Err(Error::AuthenticationRequired));
                }
                if token_sent && self.wsse_offered.load(Ordering::Relaxed) {
                    return Some(Err(Error::Refused));
                }
                if !headers.is_empty() {
                    return Some(offered_scheme().and_then(|offered| {
                        Err(scheme_sent.map_or(Error::LoginUnknown, |prev| refusal(prev, &offered)))
                    }));
                }
                Some(Err(if scheme_sent.is_some() {
                    Error::Refused
                } else {
                    Error::LoginUnknown
                }))
            }
            401 => {
                if policy == Auth::AnonymousOnly {
                    return Some(Err(Error::NoCredential));
                }
                if token_sent && self.wsse_offered.load(Ordering::Relaxed) {
                    return Some(Err(Error::Refused));
                }
                let offered = match offered_scheme() {
                    Ok(o) => o,
                    Err(e) => return Some(Err(e)),
                };
                if policy == Auth::Anonymous {
                    return Some(Err(Error::AuthenticationRequired));
                }
                if let Some(previous) = scheme_sent {
                    if self.strict_events_gate && is_stale_digest(previous, &offered) {
                        if *stale_retried {
                            return Some(Err(Error::Temporary));
                        }
                        *stale_retried = true;
                    } else {
                        return Some(Err(refusal(previous, &offered)));
                    }
                }
                if token_sent
                    && (self.strict_events_gate || !matches!(offered, PasswordClient::Digest(_)))
                {
                    return Some(Err(Error::LoginUnknown));
                }
                Some(Ok(offered))
            }
            _ => None,
        }
    }

    pub(crate) fn is_login_latched(&self) -> bool {
        self.latched.load(Ordering::Acquire)
    }

    fn build(addr: SocketAddr, login: Login, anonymous_only: bool, origin: Url) -> Result<Self> {
        let host = origin.host_str().ok_or(Error::Invalid)?;
        if !matches!(origin.scheme(), "http" | "https")
            || !origin.username().is_empty()
            || origin.password().is_some()
            || origin.query().is_some()
            || origin.fragment().is_some()
            || origin.port_or_known_default() != Some(addr.port())
        {
            return Err(Error::Invalid);
        }
        if let Ok(ip) = host.trim_matches(['[', ']']).parse::<std::net::IpAddr>()
            && ip != addr.ip()
        {
            return Err(Error::Invalid);
        }
        let client = pinned_client(addr, &origin)?;
        Ok(Self {
            addr,
            login,
            anonymous_only,
            strict_events_gate: false,
            login_stop: Default::default(),
            latched: AtomicBool::new(false),
            client,
            origin,
            soap_digest: AtomicBool::new(false),
            wsse_selected: AtomicBool::new(false),
            soap_after_timeout: Default::default(),
            valid_clock: AtomicBool::new(false),
            wsse_offered: AtomicBool::new(false),
            proven: Arc::default(),
            hooks: None,
        })
    }
    fn events_proven(&self) -> bool {
        self.strict_events_gate && self.proven.load(Ordering::Relaxed)
    }

    /// Whether an answer other than 401 is about the request rather than the login ([`Auth::Proven`]).
    fn answers_request(&self, policy: Auth) -> bool {
        policy == Auth::Proven && self.proven.load(Ordering::Relaxed)
    }

    pub(crate) fn clear_login_stop(&mut self) {
        *self.login_stop.get_mut() = None;
        self.latched.store(false, Ordering::Release);
    }
    /// HTTP and RTSP on one camera share this gate. Cancellation leaves an unproven login
    /// unresolved; once an events login revision is proven, cancellation does not latch.
    pub(crate) async fn guarded<T>(
        &self,
        work: impl std::future::Future<Output = Result<T>>,
    ) -> Result<T> {
        let mut stop = self.login_stop.lock().await;
        if let Some(e) = *stop {
            return Err(e);
        }
        if !self.events_proven() {
            *stop = Some(Error::LoginUnknown);
            self.latched.store(true, Ordering::Release);
        }
        let result = work.await;
        *stop = match &result {
            Err(
                e @ (Error::Refused
                | Error::Locked
                | Error::LoginUnknown
                | Error::NoCredential
                | Error::Storage),
            ) => {
                if matches!(e, Error::Refused | Error::Locked) {
                    self.proven.store(false, Ordering::Relaxed);
                }
                Some(*e)
            }
            _ => None,
        };
        self.latched.store(stop.is_some(), Ordering::Release);
        result
    }
    pub fn url(&self, path: &str) -> Result<Url> {
        if !path.starts_with('/')
            || path.starts_with("//")
            || path.contains(['?', '#', char::from(92)])
        {
            return Err(Error::Invalid);
        }
        let mut u = self.origin.clone();
        u.set_path(path);
        Ok(u)
    }
    pub fn matches_host(&self, u: &Url) -> bool {
        self.origin.host() == u.host()
            || u.host_str()
                .and_then(|s| s.trim_matches(['[', ']']).parse::<std::net::IpAddr>().ok())
                == Some(self.addr.ip())
    }
    pub fn scheme(&self) -> &str {
        self.origin.scheme()
    }
    pub async fn get(
        &self,
        step: &'static str,
        path: &str,
        params: &[(&str, &str)],
    ) -> Result<String> {
        Ok(self.get_observed(step, path, params).await?.0)
    }

    /// [`Self::get`] for something the camera may not have or not allow: `Unsupported` when it says so, `Offline` when
    /// it says nothing, neither held against a login it has already accepted here.
    pub(crate) async fn get_optional(
        &self,
        step: &'static str,
        path: &str,
        params: &[(&str, &str)],
    ) -> Result<String> {
        let mut url = self.url(path)?;
        url.set_query(Some(&cgi_query(params)?));
        self.guarded(self.request(step, Method::GET, url, None, Auth::Proven))
            .await
            .map(|(text, _)| text)
    }

    pub(crate) async fn get_observed(
        &self,
        step: &'static str,
        path: &str,
        params: &[(&str, &str)],
    ) -> Result<(String, bool)> {
        let mut url = self.url(path)?;
        url.set_query(Some(&cgi_query(params)?));
        self.guarded(self.request(step, Method::GET, url, None, Auth::Challenge))
            .await
    }
    async fn request(
        &self,
        step: &'static str,
        method: Method,
        url: Url,
        body: Option<SoapRequest<'_>>,
        policy: Auth,
    ) -> Result<(String, bool)> {
        let client = if body.is_some() {
            self.soap_after_timeout.get().unwrap_or(&self.client)
        } else {
            &self.client
        };
        let send = |client: &Client, auth: Option<String>, timeout_override: Option<Duration>| {
            let mut r = client.request(method.clone(), url.clone());
            // A clock read is always anonymous and needs no challenge on this socket.
            if step == "GetSystemDateAndTime" {
                r = r.header(header::CONNECTION, "close");
            }
            if let Some(soap) = &body {
                if let Some(timeout) = timeout_override {
                    r = r.timeout(timeout);
                }
                r = r.header(header::CONTENT_TYPE, &soap.content_type).body(
                    if auth.is_none() {
                        soap.token.as_ref().unwrap_or(&soap.plain)
                    } else {
                        &soap.plain
                    }
                    .clone(),
                );
            }
            if let Some(a) = auth {
                r = r.header(header::AUTHORIZATION, a);
            }
            r.send()
        };
        let mut retry_client = None;
        let mut scheme_sent = None;
        let mut authorization = None;
        let mut stale_retried = false;
        let mut active_attempt: Option<Box<dyn LoginAttemptGuard>> = None;
        let exchange_deadline = body.as_ref().and_then(|soap| soap.deadline);
        loop {
            let token_sent = policy == Auth::Token && scheme_sent.is_none();
            let credential_sent = token_sent || scheme_sent.is_some();
            let unproven_cred =
                credential_sent && !self.events_proven() && !self.answers_request(policy);
            let remaining_budget = if let Some(dl) = exchange_deadline {
                let rem = dl.saturating_duration_since(std::time::Instant::now());
                if rem.is_zero() {
                    if let Some(a) = active_attempt.take() {
                        if stale_retried {
                            a.not_refused();
                        } else {
                            drop(a);
                        }
                    }
                    return Err(if unproven_cred && !stale_retried {
                        Error::LoginUnknown
                    } else if stale_retried {
                        Error::Temporary
                    } else {
                        Error::Offline
                    });
                }
                Some(rem)
            } else {
                None
            };
            let auth = scheme_sent
                .as_ref()
                .map_or(if token_sent { "token" } else { "anonymous" }, scheme);
            let mut trace = Step::new(self.login.trace, "http", step, auth);
            let remaining_budget = if let Some(hooks) = &self.hooks {
                self.prepare_events_send(
                    hooks,
                    step,
                    credential_sent,
                    exchange_deadline,
                    stale_retried,
                    &mut active_attempt,
                )
                .await?
            } else {
                remaining_budget
            };
            let unproven_cred =
                credential_sent && !self.events_proven() && !self.answers_request(policy);
            let result = async {
                let response = match send(
                    retry_client.as_ref().unwrap_or(client),
                    authorization.take(),
                    remaining_budget,
                )
                .await
                {
                    Ok(response) => response,
                    Err(e) => {
                        trace.http_error(&e);
                        if !credential_sent
                            && policy == Auth::Discover
                            && e.is_timeout()
                            && !e.is_connect()
                        {
                            // Start SOAP authentication on a new pinned pool. The original
                            // pool can serve CGI without inheriting SOAP keep-alive sockets.
                            // A Digest challenge and its answer still use the same client.
                            let _ = self
                                .soap_after_timeout
                                .set(pinned_client(self.addr, &self.origin)?);
                            self.wsse_selected.store(true, Ordering::Relaxed);
                            return Err(Error::AuthenticationRequired);
                        }
                        return Err(if unproven_cred {
                            Error::LoginUnknown
                        } else {
                            Error::Offline
                        });
                    }
                };
                let status = response.status();
                trace.status = Some(status.as_u16());
                if matches!(policy, Auth::Anonymous | Auth::AnonymousOnly)
                    && status.is_redirection()
                {
                    return Err(Error::UnsupportedEndpoint(None));
                }
                if matches!(status.as_u16(), 423 | 429) {
                    return Err(Error::Locked);
                }
                let headers = response
                    .headers()
                    .get_all(header::WWW_AUTHENTICATE)
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>();
                if matches!(status.as_u16(), 401 | 403) {
                    trace.offers(headers.iter().map(|h| h.to_str().unwrap_or("")));
                }
                if self.strict_events_gate
                    && let Some(auth_res) = self.classify_auth_status(
                        status.as_u16(),
                        &headers,
                        policy,
                        token_sent,
                        scheme_sent.as_ref(),
                        &mut stale_retried,
                    )
                {
                    let mut offered = auth_res?;
                    if response.content_length() != Some(0) {
                        retry_client = Some(pinned_client(self.addr, &self.origin)?);
                    }
                    let value = offered
                        .respond(&PasswordParams {
                            username: &self.login.username,
                            password: &self.login.password,
                            uri: &url[url::Position::BeforePath..],
                            method: method.as_str(),
                            body: Some(body.as_ref().map_or(&[][..], |soap| soap.plain.as_bytes())),
                        })
                        .map_err(|_| Error::Protocol)?;
                    trace.outcome = if matches!(offered, PasswordClient::Digest(_)) {
                        "try_digest"
                    } else {
                        "try_basic"
                    };
                    scheme_sent = Some(offered);
                    authorization = Some(value);
                    return Ok(None);
                }
                let body_res = if let Some(dl) = exchange_deadline {
                    let rem = dl.saturating_duration_since(std::time::Instant::now());
                    if rem.is_zero() {
                        Err(Error::Offline)
                    } else {
                        tokio::time::timeout(rem, bounded(response, &mut trace))
                            .await
                            .unwrap_or(Err(Error::Offline))
                    }
                } else {
                    bounded(response, &mut trace).await
                };
                let (data, incomplete) = body_res.map_err(|e| {
                    // A successful CGI setter status acknowledges the login even if its
                    // write receipt is lost. Reads and SOAP faults require the complete body.
                    let lost_write_receipt = e == Error::Offline
                        && status.is_success()
                        && url.path() == "/cgi-bin/configManager.cgi"
                        && url
                            .query_pairs()
                            .any(|(k, v)| k == "action" && v == "setConfig");
                    if unproven_cred && !lost_write_receipt {
                        Error::LoginUnknown
                    } else {
                        e
                    }
                })?;
                if locked(&data.to_ascii_lowercase()) {
                    return Err(Error::Locked);
                }
                let document = roxmltree::Document::parse(&data).ok();
                let fault = document.as_ref().and_then(|d| {
                    d.descendants().find(|n| {
                        n.has_tag_name(("http://www.w3.org/2003/05/soap-envelope", "Fault"))
                    })
                });
                let unauthorized = fault.is_some_and(|f| {
                    f.descendants()
                        .filter(|n| n.is_text())
                        .filter_map(|n| n.text())
                        .any(|s| {
                            matches!(
                                s.trim().split(':').next_back(),
                                Some("NotAuthorized" | "FailedAuthentication")
                            )
                        })
                });
                if token_sent && unauthorized {
                    return Err(Error::Refused);
                }
                if token_sent && fault.is_some() && matches!(status.as_u16(), 401 | 403) {
                    return Err(Error::LoginUnknown);
                }
                if policy == Auth::AnonymousOnly && unauthorized {
                    return Err(Error::NoCredential);
                }
                if policy == Auth::Anonymous && self.anonymous_only && unauthorized {
                    return Err(Error::AuthenticationRequired);
                }
                if unauthorized {
                    return Err(
                        if scheme_sent.is_some()
                            || (policy == Auth::Token && self.wsse_offered.load(Ordering::Relaxed))
                        {
                            Error::Refused
                        } else if policy == Auth::Discover {
                            self.wsse_selected.store(true, Ordering::Relaxed);
                            self.wsse_offered.store(true, Ordering::Relaxed);
                            Error::AuthenticationRequired
                        } else {
                            Error::LoginUnknown
                        },
                    );
                }
                if !self.strict_events_gate
                    && let Some(auth_res) = self.classify_auth_status(
                        status.as_u16(),
                        &headers,
                        policy,
                        token_sent,
                        scheme_sent.as_ref(),
                        &mut stale_retried,
                    )
                {
                    let mut offered = auth_res?;
                    if incomplete {
                        retry_client = Some(pinned_client(self.addr, &self.origin)?);
                    }
                    let value = offered
                        .respond(&PasswordParams {
                            username: &self.login.username,
                            password: &self.login.password,
                            uri: &url[url::Position::BeforePath..],
                            method: method.as_str(),
                            body: Some(body.as_ref().map_or(&[][..], |soap| soap.plain.as_bytes())),
                        })
                        .map_err(|_| Error::Protocol)?;
                    trace.outcome = if matches!(offered, PasswordClient::Digest(_)) {
                        "try_digest"
                    } else {
                        "try_basic"
                    };
                    scheme_sent = Some(offered);
                    authorization = Some(value);
                    return Ok(None);
                }
                if !status.is_success() || fault.is_some() {
                    let lease_op = body.as_ref().is_some_and(|s| is_lease_method(s.method));
                    let expired = lease_op
                        && fault.is_some_and(|f| {
                            soap_fault_has_code(
                                f,
                                &["ResourceUnknownFault", "UnableToGetMessagesFault"],
                            )
                        });
                    if expired && (!self.strict_events_gate || self.proven.load(Ordering::Relaxed))
                    {
                        return Err(Error::Expired);
                    }
                    if self.strict_events_gate {
                        let unsupported = matches!(status.as_u16(), 404 | 405)
                            || fault.is_some_and(|f| {
                                soap_fault_has_code(f, &["ActionNotSupported", "NotSupported"])
                            });
                        return Err(if unsupported {
                            Error::Unsupported
                        } else {
                            Error::Temporary
                        });
                    }
                    return Err(
                        if (scheme_sent.is_some() || token_sent)
                            && !matches!(status.as_u16(), 404 | 405 | 501)
                            && !(status.as_u16() == 400 && self.answers_request(policy))
                            && fault.is_none()
                        {
                            Error::LoginUnknown
                        } else {
                            Error::Unsupported
                        },
                    );
                }
                if let Some(soap) = &body {
                    let response_tag = format!("{}Response", soap.method);
                    let envelope = "http://www.w3.org/2003/05/soap-envelope";
                    let valid = document.as_ref().is_some_and(|d| {
                        let root = d.root_element();
                        root.has_tag_name((envelope, "Envelope"))
                            && root
                                .children()
                                .filter(|n| n.has_tag_name((envelope, "Body")))
                                .flat_map(|n| n.children())
                                .any(|n| {
                                    n.has_tag_name((soap.namespace, response_tag.as_str()))
                                        || soap.alt_namespace.is_some_and(|alt| {
                                            n.has_tag_name((alt, response_tag.as_str()))
                                        })
                                })
                    });
                    if !valid {
                        return Err(if unproven_cred {
                            Error::LoginUnknown
                        } else {
                            Error::Protocol
                        });
                    }
                    if let Some(validate) = &soap.validate {
                        let d = document.as_ref().ok_or(if unproven_cred {
                            Error::LoginUnknown
                        } else {
                            Error::Protocol
                        })?;
                        if let Err(err) = validate(self, d) {
                            return Err(if self.strict_events_gate && unproven_cred {
                                Error::LoginUnknown
                            } else {
                                err
                            });
                        }
                    }
                    if scheme_sent.is_some() {
                        self.soap_digest.store(true, Ordering::Relaxed);
                    } else if token_sent {
                        self.wsse_offered.store(true, Ordering::Relaxed);
                    }
                }
                Ok(Some(data))
            }
            .await;
            match result {
                Ok(None) => continue,
                Ok(Some(body)) => {
                    if credential_sent {
                        self.proven.store(true, Ordering::Relaxed);
                    }
                    if let Some(a) = active_attempt.take() {
                        a.accepted();
                    }
                    trace.outcome = "ok";
                    return Ok((body, credential_sent));
                }
                Err(e) => {
                    if let Some(a) = active_attempt.take() {
                        settle_attempt_err(a, e);
                    } else if credential_sent
                        && self.proven.load(Ordering::Acquire)
                        && matches!(e, Error::Refused | Error::Locked)
                    {
                        self.proven.store(false, Ordering::Release);
                        if let Some(hooks) = &self.hooks {
                            hooks.record_later_refusal_now();
                        }
                    }
                    trace.error(e);
                    return Err(e);
                }
            }
        }
    }
    pub async fn soap(
        &self,
        url: &Url,
        ns: &str,
        method: &'static str,
        payload: &str,
        clock: Option<OffsetDateTime>,
    ) -> Result<String> {
        self.soap_ex(url, ns, None, method, None, false, payload, clock, None)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn soap_ex(
        &self,
        url: &Url,
        ns: &str,
        alt_ns: Option<&str>,
        method: &'static str,
        action: Option<&str>,
        include_wsa: bool,
        payload: &str,
        clock: Option<OffsetDateTime>,
        timeout: Option<Duration>,
    ) -> Result<String> {
        self.soap_ex_checked(
            url,
            ns,
            alt_ns,
            method,
            action,
            include_wsa,
            payload,
            clock,
            timeout.map(|t| std::time::Instant::now() + t),
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    pub(crate) async fn soap_ex_checked(
        &self,
        url: &Url,
        ns: &str,
        alt_ns: Option<&str>,
        method: &'static str,
        action: Option<&str>,
        include_wsa: bool,
        payload: &str,
        clock: Option<OffsetDateTime>,
        deadline: Option<std::time::Instant>,
        validate: Option<Box<dyn Fn(&Http, &roxmltree::Document<'_>) -> Result<()> + Send + Sync>>,
    ) -> Result<String> {
        let discovering_auth = !self.anonymous_only
            && method == "GetDeviceInformation"
            && clock.is_none()
            && !self.soap_digest.load(Ordering::Relaxed);
        let clock = if self.anonymous_only {
            None
        } else {
            clock.filter(|_| {
                self.wsse_selected.load(Ordering::Relaxed)
                    && !self.soap_digest.load(Ordering::Relaxed)
            })
        };
        let (content_type, plain, token) =
            self.envelope(url, ns, method, action, include_wsa, payload, clock)?;
        self.guarded(self.request(
            method,
            Method::POST,
            url.clone(),
            Some(SoapRequest {
                namespace: ns,
                alt_namespace: alt_ns,
                method,
                content_type,
                plain,
                token,
                deadline,
                validate,
            }),
            if method == "GetSystemDateAndTime" {
                Auth::Anonymous
            } else if self.anonymous_only {
                Auth::AnonymousOnly
            } else if discovering_auth && self.valid_clock.load(Ordering::Relaxed) {
                Auth::Discover
            } else if clock.is_some() {
                Auth::Token
            } else {
                Auth::Challenge
            },
        ))
        .await
        .map(|(body, _)| body)
    }

    /// The content type and body of a SOAP request, and with a `clock` its body carrying the login's token as well.
    #[allow(clippy::too_many_arguments)]
    fn envelope(
        &self,
        url: &Url,
        ns: &str,
        method: &str,
        action: Option<&str>,
        include_wsa: bool,
        payload: &str,
        clock: Option<OffsetDateTime>,
    ) -> Result<(String, String, Option<String>)> {
        let security = if let Some(now) = clock {
            let nonce = Uuid::new_v4();
            let ts = now
                .replace_nanosecond(0)
                .map_err(|_| Error::Invalid)?
                .format(&Rfc3339)
                .map_err(|_| Error::Invalid)?;
            let mut hash = Sha1::new();
            hash.update(nonce.as_bytes());
            hash.update(ts.as_bytes());
            hash.update(self.login.password.as_bytes());
            let digest = STANDARD.encode(hash.finalize());
            let oasis = "http://docs.oasis-open.org/wss/2004/01";
            format!(
                r#"<w:Security xmlns:w="{oasis}/oasis-200401-wss-wssecurity-secext-1.0.xsd" xmlns:u="{oasis}/oasis-200401-wss-wssecurity-utility-1.0.xsd"><w:UsernameToken><w:Username>{}</w:Username><w:Password Type="{oasis}/oasis-200401-wss-username-token-profile-1.0#PasswordDigest">{digest}</w:Password><w:Nonce EncodingType="{oasis}/oasis-200401-wss-soap-message-security-1.0#Base64Binary">{}</w:Nonce><u:Created>{ts}</u:Created></w:UsernameToken></w:Security>"#,
                xml(&self.login.username),
                STANDARD.encode(nonce.as_bytes())
            )
        } else {
            String::new()
        };
        let soap_action = action
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{ns}/{method}"));
        let wsa = if include_wsa {
            format!(
                r#"<a:Action xmlns:a="{WSA}">{}</a:Action><a:To xmlns:a="{WSA}">{}</a:To>"#,
                xml(&soap_action),
                xml(url.as_str())
            )
        } else {
            String::new()
        };
        let with = |security: &str| {
            format!(
                r#"<s:Envelope xmlns:s="{SOAP_ENV}" xmlns:m="{ns}" xmlns:tt="{TT}"><s:Header>{wsa}{security}</s:Header><s:Body><m:{method}>{payload}</m:{method}></s:Body></s:Envelope>"#
            )
        };
        let content_type = format!("application/soap+xml; charset=utf-8; action=\"{soap_action}\"");
        Ok((content_type, with(""), clock.map(|_| with(&security))))
    }

    /// Execute a SOAP POST whose entire XML parse, fault detection, namespace validation, and
    /// response decoding run once on the blocking pool inside the login gate.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn soap_ex_blocking<T, F>(
        &self,
        url: &Url,
        ns: &str,
        method: &'static str,
        action: Option<&str>,
        include_wsa: bool,
        payload: &str,
        clock: Option<OffsetDateTime>,
        timeout: Option<Duration>,
        decode: F,
    ) -> Result<T>
    where
        T: Send + 'static,
        F: Fn(String) -> BlockingSoap<T> + Send + Sync + 'static,
    {
        let forbid_unproven_pull =
            self.strict_events_gate && !self.anonymous_only && !self.proven.load(Ordering::Acquire);
        let clock = if self.anonymous_only || forbid_unproven_pull {
            None
        } else {
            clock.filter(|_| {
                self.wsse_selected.load(Ordering::Relaxed)
                    && !self.soap_digest.load(Ordering::Relaxed)
            })
        };
        let (content_type, plain, token) =
            self.envelope(url, ns, method, action, include_wsa, payload, clock)?;
        let policy = if self.anonymous_only || forbid_unproven_pull {
            Auth::AnonymousOnly
        } else if clock.is_some() {
            Auth::Token
        } else {
            Auth::Challenge
        };
        let decode = Arc::new(decode);
        let url = url.clone();
        self.guarded(async move {
            let client = self.soap_after_timeout.get().unwrap_or(&self.client);
            let mut retry_client = None;
            let mut scheme_sent: Option<PasswordClient> = None;
            let mut authorization: Option<String> = None;
            let mut stale_retried = false;
            let mut active_attempt: Option<Box<dyn LoginAttemptGuard>> = None;
            let exchange_deadline = timeout.map(|t| std::time::Instant::now() + t);
            loop {
                let token_sent = policy == Auth::Token && scheme_sent.is_none();
                let credential_sent = token_sent || scheme_sent.is_some();
                let unproven_cred = credential_sent && !self.events_proven();
                let remaining_budget = if let Some(dl) = exchange_deadline {
                    let rem = dl.saturating_duration_since(std::time::Instant::now());
                    if rem.is_zero() {
                        if let Some(a) = active_attempt.take() {
                            if stale_retried {
                                a.not_refused();
                            } else {
                                drop(a);
                            }
                        }
                        return Err(if unproven_cred && !stale_retried {
                            Error::LoginUnknown
                        } else if stale_retried {
                            Error::Temporary
                        } else {
                            Error::Offline
                        });
                    }
                    Some(rem)
                } else {
                    None
                };
                let auth_label = scheme_sent
                    .as_ref()
                    .map_or(if token_sent { "token" } else { "anonymous" }, scheme);
                let mut trace = Step::new(self.login.trace, "http", method, auth_label);
                let remaining_budget = if let Some(hooks) = &self.hooks {
                    self.prepare_events_send(
                        hooks,
                        method,
                        credential_sent,
                        exchange_deadline,
                        stale_retried,
                        &mut active_attempt,
                    )
                    .await?
                } else {
                    remaining_budget
                };
                let unproven_cred = credential_sent && !self.events_proven();
                let step_result: Result<Option<T>> = async {
                    let mut req = retry_client
                        .as_ref()
                        .unwrap_or(client)
                        .request(Method::POST, url.clone())
                        .header(header::CONTENT_TYPE, &content_type)
                        .body(
                            if authorization.is_none() {
                                token.as_ref().unwrap_or(&plain)
                            } else {
                                &plain
                            }
                            .clone(),
                        );
                    if let Some(rem) = remaining_budget.or(timeout) {
                        req = req.timeout(rem);
                    }
                    if let Some(a) = authorization.take() {
                        req = req.header(header::AUTHORIZATION, a);
                    }
                    let response = match req.send().await {
                        Ok(resp) => resp,
                        Err(e) => {
                            trace.http_error(&e);
                            return Err(if unproven_cred {
                                Error::LoginUnknown
                            } else {
                                Error::Offline
                            });
                        }
                    };
                    let status = response.status();
                    trace.status = Some(status.as_u16());
                    if matches!(status.as_u16(), 423 | 429) {
                        return Err(Error::Locked);
                    }
                    let headers = response
                        .headers()
                        .get_all(header::WWW_AUTHENTICATE)
                        .iter()
                        .cloned()
                        .collect::<Vec<_>>();
                    if matches!(status.as_u16(), 401 | 403) {
                        trace.offers(headers.iter().map(|h| h.to_str().unwrap_or("")));
                    }
                    if let Some(auth_res) = self.classify_auth_status(
                        status.as_u16(),
                        &headers,
                        policy,
                        token_sent,
                        scheme_sent.as_ref(),
                        &mut stale_retried,
                    ) {
                        let mut offered = auth_res.map_err(|e| {
                            if forbid_unproven_pull && e == Error::NoCredential {
                                Error::PullAuthUnproven
                            } else {
                                e
                            }
                        })?;
                        if response.content_length() != Some(0) {
                            retry_client = Some(pinned_client(self.addr, &self.origin)?);
                        }
                        let value = offered
                            .respond(&PasswordParams {
                                username: &self.login.username,
                                password: &self.login.password,
                                uri: &url[url::Position::BeforePath..],
                                method: "POST",
                                body: Some(plain.as_bytes()),
                            })
                            .map_err(|_| Error::Protocol)?;
                        trace.outcome = if matches!(offered, PasswordClient::Digest(_)) {
                            "try_digest"
                        } else {
                            "try_basic"
                        };
                        scheme_sent = Some(offered);
                        authorization = Some(value);
                        return Ok(None);
                    }
                    let body_res = if let Some(dl) = exchange_deadline {
                        let rem = dl.saturating_duration_since(std::time::Instant::now());
                        if rem.is_zero() {
                            Err(Error::Offline)
                        } else {
                            tokio::time::timeout(rem, bounded(response, &mut trace))
                                .await
                                .unwrap_or(Err(Error::Offline))
                        }
                    } else {
                        bounded(response, &mut trace).await
                    };
                    let (data, _incomplete) = body_res.map_err(|e| {
                        if unproven_cred {
                            Error::LoginUnknown
                        } else {
                            e
                        }
                    })?;

                    // Single-pass XML parse, lockout scan, fault detection, and payload decode off the
                    // shared async worker threads.
                    let decode_fn = Arc::clone(&decode);
                    let parsed = tokio::task::spawn_blocking(move || decode_fn(data))
                        .await
                        .map_err(|_| {
                            if unproven_cred {
                                Error::LoginUnknown
                            } else {
                                Error::Protocol
                            }
                        })?;

                    if matches!(parsed, BlockingSoap::Locked) {
                        return Err(Error::Locked);
                    }
                    let unauthorized = matches!(parsed, BlockingSoap::UnauthorizedFault);
                    let is_fault = matches!(
                        parsed,
                        BlockingSoap::UnauthorizedFault
                            | BlockingSoap::ExpiredFault
                            | BlockingSoap::OtherFault
                    );

                    if token_sent && unauthorized {
                        return Err(Error::Refused);
                    }
                    if policy == Auth::AnonymousOnly && unauthorized {
                        return Err(if forbid_unproven_pull {
                            Error::PullAuthUnproven
                        } else {
                            Error::NoCredential
                        });
                    }
                    if unauthorized {
                        return Err(
                            if scheme_sent.is_some()
                                || (policy == Auth::Token
                                    && self.wsse_offered.load(Ordering::Relaxed))
                            {
                                Error::Refused
                            } else {
                                Error::LoginUnknown
                            },
                        );
                    }
                    if !status.is_success() || is_fault {
                        if matches!(parsed, BlockingSoap::ExpiredFault)
                            && (!self.strict_events_gate || self.proven.load(Ordering::Relaxed))
                        {
                            return Err(Error::Expired);
                        }
                        if self.strict_events_gate {
                            return Err(if matches!(status.as_u16(), 404 | 405) {
                                Error::Unsupported
                            } else {
                                Error::Temporary
                            });
                        }
                        return Err(
                            if (scheme_sent.is_some() || token_sent)
                                && !matches!(status.as_u16(), 404 | 405 | 501)
                                && !is_fault
                            {
                                Error::LoginUnknown
                            } else {
                                Error::Unsupported
                            },
                        );
                    }
                    match parsed {
                        BlockingSoap::Ok(value) => {
                            if scheme_sent.is_some() {
                                self.soap_digest.store(true, Ordering::Relaxed);
                            } else if token_sent {
                                self.wsse_offered.store(true, Ordering::Relaxed);
                            }
                            Ok(Some(value))
                        }
                        _ => Err(if unproven_cred {
                            Error::LoginUnknown
                        } else {
                            Error::Protocol
                        }),
                    }
                }
                .await;
                match step_result {
                    Ok(None) => continue,
                    Ok(Some(value)) => {
                        if credential_sent {
                            self.proven.store(true, Ordering::Relaxed);
                        }
                        if let Some(a) = active_attempt.take() {
                            a.accepted();
                        }
                        trace.outcome = "ok";
                        return Ok(value);
                    }
                    Err(e) => {
                        if let Some(a) = active_attempt.take() {
                            settle_attempt_err(a, e);
                        } else if credential_sent
                            && self.proven.load(Ordering::Acquire)
                            && matches!(e, Error::Refused | Error::Locked)
                        {
                            self.proven.store(false, Ordering::Release);
                            if let Some(hooks) = &self.hooks {
                                hooks.record_later_refusal_now();
                            }
                        }
                        trace.error(e);
                        return Err(e);
                    }
                }
            }
        })
        .await
    }
}
fn cgi_query(params: &[(&str, &str)]) -> Result<String> {
    let mut query = Vec::new();
    for (key, value) in params {
        if key.is_empty()
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._[]".contains(&b))
        {
            return Err(Error::Invalid);
        }
        let encoded: String = url::form_urlencoded::byte_serialize(value.as_bytes()).collect();
        query.push(format!("{key}={encoded}"));
    }
    Ok(query.join("&"))
}

// A 401 selects authentication from its headers. Read any available lockout
// indication or SOAP fault, but a missing receipt cannot erase that challenge.
async fn bounded(mut r: Response, trace: &mut Step) -> Result<(String, bool)> {
    const MAX_BYTES: usize = 2 * 1024 * 1024;
    let challenge = r.status().as_u16() == 401;
    let mut data = Vec::new();
    let read = async {
        while let Some(chunk) = r.chunk().await.map_err(|e| {
            trace.http_error(&e);
            Error::Offline
        })? {
            let room = MAX_BYTES - data.len();
            data.extend_from_slice(&chunk[..room.min(chunk.len())]);
            if chunk.len() > room {
                return Err(Error::Protocol);
            }
        }
        Ok(())
    };
    if challenge {
        // One deadline for the entire body, including slowly arriving chunks.
        let incomplete = match tokio::time::timeout(Duration::from_millis(500), read).await {
            Ok(result) => result.is_err(),
            Err(_) => {
                trace.transport = Some("timeout");
                true
            }
        };
        return Ok((String::from_utf8_lossy(&data).into_owned(), incomplete));
    }
    read.await?;
    Ok((String::from_utf8(data).map_err(|_| Error::Protocol)?, false))
}

fn locked(lower: &str) -> bool {
    [
        "accountlocked",
        "userlocked",
        "account locked",
        "account is locked",
        "loginlocked",
        "login locked",
        "too many attempts",
    ]
    .iter()
    .any(|s| lower.contains(s))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cgi_keys_stay_literal_and_values_round_trip() {
        for key in ["", "a&b", "a=b", "a#b", "a\rb", "a\nb", "%61", "a b"] {
            assert_eq!(cgi_query(&[(key, "1")]), Err(Error::Invalid));
        }
        let value = "&=#\r\n%";
        let query = cgi_query(&[("Encode[0].FPS", value), ("action", "getConfig")]).unwrap();
        assert_eq!(query, "Encode[0].FPS=%26%3D%23%0D%0A%25&action=getConfig");
        assert_eq!(
            url::form_urlencoded::parse(query.as_bytes())
                .next()
                .unwrap()
                .1,
            value
        );
    }

    #[test]
    fn repeated_challenges_require_the_same_fresh_scheme_realm_and_algorithm() {
        let digest = |realm: &str, algorithm: &str, stale: bool| {
            format!(
                r#"Digest realm="{realm}", nonce="test", algorithm={algorithm}, qop="auth", stale={stale}"#
            )
        };
        let offered = |header: &str| challenge(std::iter::once(header), true).unwrap();
        let original = offered(&digest("fixture", "MD5", false));
        for (header, expected) in [
            (digest("fixture", "MD5", false), Error::Refused),
            (digest("fixture", "MD5", true), Error::LoginUnknown),
            (digest("changed", "MD5", false), Error::LoginUnknown),
            (digest("fixture", "SHA-256", false), Error::LoginUnknown),
            (r#"Basic realm="fixture""#.to_owned(), Error::LoginUnknown),
        ] {
            assert_eq!(refusal(&original, &offered(&header)), expected);
        }
    }
    #[test]
    fn query_and_path_style_credentials_are_never_exported() {
        let login = Login::new("fixture".into(), "private-test-pair".into());
        for path in [
            "/user=example&password=test",
            "/video?access_token=abc",
            "/video/%70wd=abc",
            "/video?custom=private-test-pair",
        ] {
            let url = Url::parse(&format!("rtsp://127.0.0.1{path}")).unwrap();
            assert!(!clean_endpoint(&url, Some(&login)));
        }
        assert!(clean_endpoint(
            &Url::parse("rtsp://127.0.0.1/video?channel=1&subtype=0").unwrap(),
            Some(&login)
        ));
    }
}
