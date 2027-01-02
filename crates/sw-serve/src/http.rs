mod accounts;
pub(crate) mod backup;
mod clip_links;
mod credentials;
mod down_watch;
mod notifications;
mod own_name;
mod peer;
mod plans;
mod plus;
mod receipts;
mod recorded_sound;
pub(crate) mod removal;
pub(crate) mod reruns;
mod resources;
mod retention;
pub(crate) mod setup;
#[cfg(test)]
mod tests;
pub(crate) mod trials;
use crate::{Peer, Shared};
pub(crate) use accounts::settings_page;
use axum::{
    Json, Router,
    body::{Bytes, to_bytes},
    extract::{Extension, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use flate2::{Compression, write::GzEncoder};
pub(crate) use plans::{Plans, overlays as camera_overlays};
pub(crate) use retention::RetentionPreviews;
use serde::{Serialize, de::DeserializeOwned};
use std::{io::Write, sync::Arc, time::Duration};
use sw_api::{
    ApiError, Delivery, Id, Invitation, PageQuery, PairingPayload, PrincipalKind, SpkiSha256,
};
use sw_control::{
    Authorized, CheckedDrives, Collection, Condition, Control, Credential, Error, Prepared,
    Receipt, Result,
};

async fn method_not_allowed_get_only() -> Response {
    let mut r = error(Error::Rule("method_not_allowed"));
    r.headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("GET"));
    r
}

pub(crate) fn routes() -> Router<Arc<Shared>> {
    Router::new()
        .merge(resources::routes())
        .route(
            "/v0/media",
            get(crate::media::upgrade)
                .head(method_not_allowed_get_only)
                .fallback(method_not_allowed_get_only),
        )
        .route(
            "/v0/events",
            get(crate::events::events)
                .head(method_not_allowed_get_only)
                .fallback(method_not_allowed_get_only),
        )
        .route("/v0/snapshot", get(handle))
        .route("/v0/status", get(handle))
        .route("/v0/server-settings", get(handle))
        .route("/v0/remote-access", get(handle).put(handle))
        .route("/v0/remote-access/test", post(handle))
        .route("/v0/remote-access/echo/{nonce}", get(handle))
        .route("/v0/remote-access/recovery-code", post(handle))
        .route("/v0/remote-access/rebind", post(handle))
        .merge(peer::routes())
        .merge(plus::routes())
        .merge(own_name::routes())
        .merge(down_watch::routes())
        .merge(clip_links::routes())
        .merge(accounts::routes())
        .route("/v0/recorder/actions", post(handle))
        .route("/v0/cameras/{id}/export", get(handle))
        .route("/v0/cameras/{id}/coverage", get(handle))
        .route("/v0/cameras/{id}/picture", get(handle))
        .route("/v0/cameras/{id}/pictures", get(handle))
        .route("/v0/cameras/{id}/stills", get(handle))
        .route("/v0/cameras/{id}/stills/nearest", get(handle))
        .route("/v0/cameras/{id}/stills/{time_us}", get(handle))
        .route("/v0/cameras/{id}/frame", get(handle))
        .route("/v0/cameras/{id}/enhanced", get(handle).post(handle))
        .route("/v0/cameras/{id}/sound-levels", get(handle).put(handle))
        .route("/v0/cameras/{id}/sound/coverage", get(handle))
        .route("/v0/cameras/{id}/sound/delete", post(handle))
        .route("/v0/cameras/{id}/tracks", get(handle))
        .route(
            "/v0/cameras/{id}/talk",
            get(crate::talk::socket)
                .head(method_not_allowed_get_only)
                .fallback(method_not_allowed_get_only),
        )
        .route("/v0/cameras/{id}/talks", get(handle))
        .route("/v0/cameras/{id}/speaker/check", post(handle))
        .route("/v0/coverage", get(handle))
        .route("/v0/incidents", get(handle))
        .route("/v0/incidents/search", get(handle))
        .route("/v0/incidents/{id}", get(handle))
        .route("/v0/snapshots/{id}", get(handle))
        .route("/v0/tracks/{id}", get(handle))
        .route("/v0/movement", get(handle))
        .route("/v0/activity", get(handle))
        .route("/v0/activity/days", get(handle))
        .route("/v0/info", get(handle))
        .route("/v0/connection", get(handle))
        .route("/v0/session", get(handle))
        .route("/v0/logout", post(handle))
        .route("/v0/apple-push/{environment}", put(handle).delete(handle))
        .route("/v0/apple-push/taps/{id}", get(handle))
        .route("/v0/apple-push/pictures/{id}", get(handle))
        .route("/v0/users", get(handle))
        .route("/v0/users/{id}", get(handle).put(handle).delete(handle))
        .route("/v0/devices", get(handle))
        .route("/v0/devices/{id}", delete(handle))
        .route("/v0/keys", get(handle).post(handle))
        .route("/v0/keys/{id}", delete(handle))
        .route("/v0/pairings", post(handle))
        .route("/v0/pairings/redeem", post(handle))
        .route("/v0/credentials", get(handle))
        .route(
            "/v0/credentials/{id}",
            get(handle).put(handle).delete(handle),
        )
        .route("/v0/notification-rules", get(handle))
        .route(
            "/v0/notification-rules/{id}",
            get(handle).put(handle).delete(handle),
        )
        .route("/v0/notification-channels", get(handle))
        .route(
            "/v0/notification-channels/{id}",
            get(handle).put(handle).delete(handle),
        )
        .route("/v0/notification-channels/{id}/test", post(handle))
        .route("/v0/notification-deliveries", get(handle))
        .route("/v0/backup", get(handle).put(handle))
        .route("/v0/backup-places", get(handle))
        .route(
            "/v0/backup-places/{id}",
            get(handle).put(handle).delete(handle),
        )
        .route("/v0/backup-places/{id}/try", post(handle))
        .route("/v0/backup-places/{id}/test", post(handle))
        .route("/v0/backup-key", post(handle))
        .route("/v0/backup-key/confirm", post(handle))
        .route("/v0/discoveries", post(handle))
        .route("/v0/discoveries/{id}", get(handle))
        .route("/v0/discoveries/{id}/add", post(handle))
        .route("/v0/video-plans", post(handle))
        .route("/v0/video-plans/{id}", get(handle))
        .route("/v0/video-plans/{id}/apply", post(handle))
        .route("/v0/video-plans/{id}/save-own", post(handle))
        .route("/v0/settings/copy", post(handle))
        .route("/v0/reruns", get(handle).post(handle))
        .route("/v0/reruns/video", get(handle))
        .route("/v0/reruns/declined", put(handle))
        .route("/v0/reruns/{id}", get(handle).delete(handle))
        .route("/v0/reruns/{id}/paused", put(handle))
        .route("/v0/reruns/{id}/stop", post(handle))
        .route("/v0/trials", post(handle))
        .route("/v0/trials/{id}", get(handle).delete(handle))
        .route("/v0/trials/{id}/paused", put(handle))
        .route("/v0/trials/{id}/pictures/{picture}", get(handle))
        .route("/v0/trials/{id}/events", get(handle))
        .route("/v0/retention-previews", post(handle))
        .route("/v0/retention-previews/{id}/apply", post(handle))
}
/// There only on a server that was started as a demo; without it the address is as unknown as any other.
pub(crate) fn demo_routes() -> Router<Arc<Shared>> {
    Router::new().route("/v0/visits", post(handle))
}
pub(crate) fn local_routes() -> Router<Arc<Shared>> {
    Router::new()
        .route("/local/bootstrap", post(handle))
        .route("/local/invite", post(handle))
        .route("/local/invitations", get(handle))
        .route(accounts::MINT_LOCAL_TICKET, post(handle))
        .route("/local/next-pins", put(handle))
        .route("/local/name", put(handle))
}

pub(crate) fn error(e: Error) -> Response {
    refusal(e, None)
}

/// The answer to `e`, saying `body` instead of what the error says of itself.
pub(crate) fn refusal(e: Error, body: Option<ApiError>) -> Response {
    // Refusals whose code a client already knows, with the reason and message that say which one it is.
    let known = match e {
        Error::Rule(reason @ "sign_in_email_not_configured") => Some((
            "account_email_unavailable",
            reason,
            "This server can't send sign-in codes because email isn't set up.",
        )),
        Error::Rule(reason @ "full_sign_in_required") => Some((
            "forbidden",
            reason,
            "To change this, sign in with your password.",
        )),
        Error::Rule(reason @ "signed_in_as_another") => Some((
            "conflict",
            reason,
            "This browser is signed in as someone else.",
        )),
        _ => None,
    };
    let reason = known.map(|(_, reason, _)| reason).or(e.reason());
    let retry = if let Error::Throttled(seconds) = e {
        seconds
    } else {
        60
    };
    let (code, version, detail) = match e {
        Error::Unavailable => ("unavailable", None, None),
        Error::Throttled(_) => ("rate_limited", None, None),
        Error::Stale(v) => ("stale_version", v, None),
        Error::Rule(s) => match known {
            Some((code, _, message)) => (code, None, Some((message.to_owned(), None))),
            None => (s, None, None),
        },
        Error::Detail {
            code,
            message,
            field,
        } => (code, None, Some((message, field))),
        Error::Invalid { message, field, .. } => ("invalid_value", None, Some((message, field))),
    };
    let status = match code {
        "malformed" | "invalid_cursor" => 400,
        "unauthenticated" => 401,
        "forbidden" => 403,
        "not_found" => 404,
        "method_not_allowed" => 405,
        "expired" => 410,
        "stale_version" => 412,
        "too_large" => 413,
        "invalid_value" | "unsupported_feature" => 422,
        "precondition_required" => 428,
        "rate_limited" => 429,
        "unavailable" | "search_unavailable" => 503,
        _ => 409,
    };
    let (message, field) = detail.unwrap_or_else(|| {
        let message = match code {
            "account_email_unavailable" => "Account email is unavailable. Ask the owner to set it up before signing in away from home.".to_owned(),
            "account_email_missing" => "Add an email address for this person first.".to_owned(),
            "account_email_failed" => "The server could not send the account email.".to_owned(),
            "images_offline" => "the images location changes only with `spywake analysis images move`, with the server stopped".to_owned(),
            "search_unavailable" => "Search isn't available on this server right now.".to_owned(),
            "not_searchable" => "This event has no picture yet, or its picture hasn't been gone through.".to_owned(),
            code => code.replace('_', " "),
        };
        (message, None)
    });
    let body = body.unwrap_or_else(|| ApiError {
        code: code.into(),
        message,
        field,
        current_version: version.and_then(|v| v.try_into().ok()),
        reason: reason.map(str::to_owned),
    });
    let mut r = (
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        Json(body),
    )
        .into_response();
    let headers = r.headers_mut();
    // The code again as a header: a HEAD, which has no body, still says which error it is.
    if let Ok(value) = HeaderValue::from_str(code) {
        headers.insert("x-error-code", value);
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if status == 429
        && let Ok(value) = HeaderValue::from_str(&retry.to_string())
    {
        headers.insert(header::RETRY_AFTER, value);
    }
    r
}

/// A new sign-in's answer, with its cookie and how many seconds that lasts.
pub(crate) fn issued(
    token: sw_api::IssuedToken,
    secret: Option<(&sw_api::Secret, i64)>,
) -> Result<Response> {
    let mut r = respond(StatusCode::CREATED, token);
    if let Some((secret, lasts)) = secret {
        cookie(&mut r, secret.expose(), lasts.try_into().unwrap_or(0))?;
    }
    Ok(r)
}

fn respond<T: Serialize>(status: StatusCode, value: T) -> Response {
    (status, Json(value)).into_response()
}
fn field<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>> {
    let mut fields = headers.get_all(name).into_iter();
    let first = fields
        .next()
        .map(|v| v.to_str().map_err(|_| Error::Rule("malformed")))
        .transpose()?;
    if fields.next().is_some() {
        return Err(Error::Rule("malformed"));
    }
    Ok(first)
}

#[derive(Clone)]
pub(crate) struct Proof {
    token: Option<(String, bool)>,
    pub(crate) peer: Peer,
}
impl Proof {
    pub(crate) fn read(peer: Peer, h: &HeaderMap, method: &Method, origin: &str) -> Result<Self> {
        let seen = field(h, "origin")?;
        if seen.is_some_and(|s| s != peer.origin(origin)) {
            return Err(Error::Rule("forbidden"));
        }
        let cookie = session_cookie(field(h, "cookie")?.unwrap_or(""))?;
        let auth = field(h, "authorization")?;
        if cookie.is_some() && auth.is_some() {
            return Err(Error::Rule("malformed"));
        }
        if cookie.is_some()
            && (!matches!(*method, Method::GET | Method::HEAD) || h.contains_key(header::UPGRADE))
            && seen.is_none()
        {
            return Err(Error::Rule("forbidden"));
        }
        let token = if let Some(s) = auth {
            Some((
                s.strip_prefix("Bearer ")
                    .ok_or(Error::Rule("unauthenticated"))?
                    .to_owned(),
                false,
            ))
        } else {
            cookie.map(|s| (s.to_owned(), true))
        };
        if matches!(peer, Peer::Owner) && (token.is_some() || seen.is_some()) {
            return Err(Error::Rule("forbidden"));
        }
        Ok(Self { token, peer })
    }
    pub(crate) fn cookie(&self) -> bool {
        self.token.as_ref().is_some_and(|(_, c)| *c)
    }
    /// Authorize and run an operation that only reads, in a read transaction.
    pub(crate) fn read_only<T>(
        &self,
        c: &mut Control,
        f: impl FnOnce(&mut Authorized<'_>) -> Result<T>,
    ) -> Result<T> {
        let (credential, source) = self.credential()?;
        c.read(credential, &source, f)
    }
    /// The server's own recheck for an open socket: reads only and never restarts a browser session's idle clock.
    pub(crate) fn recheck<T>(
        &self,
        c: &mut Control,
        f: impl FnOnce(&mut Authorized<'_>) -> Result<T>,
    ) -> Result<T> {
        let (credential, source) = self.credential()?;
        c.recheck(credential, &source, f)
    }
    fn credential(&self) -> Result<(Credential<'_>, String)> {
        let credential = match &self.peer {
            Peer::Owner => Credential::Owner,
            Peer::Tls(_) | Peer::Named { .. } | Peer::Tunnel { .. } => {
                let (value, cookie) = self.token.as_ref().ok_or(Error::Rule("unauthenticated"))?;
                Credential::Token {
                    value,
                    cookie: *cookie,
                }
            }
        };
        Ok((credential, self.peer.source()))
    }
    /// Authorize and run an operation that may write, in a write transaction.
    pub(crate) fn authorize<T>(
        &self,
        c: &mut Control,
        f: impl FnOnce(&mut Authorized<'_>) -> Result<T>,
    ) -> Result<T> {
        let (credential, source) = self.credential()?;
        c.authorized(credential, &source, f)
    }
    /// The first step of a write that may register storage locations ([`Control::plan_staged`]).
    pub(crate) fn plan_staged<T>(
        &self,
        c: &mut Control,
        f: impl FnOnce(&mut Authorized<'_>) -> Result<T>,
    ) -> Result<Prepared<T>> {
        let (credential, source) = self.credential()?;
        c.plan_staged(credential, &source, f)
    }
    /// The last step of a write that may register storage locations ([`Control::finish_staged`]).
    pub(crate) fn finish_staged<T>(
        &self,
        c: &mut Control,
        checked: CheckedDrives,
        f: impl FnOnce(&mut Authorized<'_>) -> Result<T>,
    ) -> Result<T> {
        let (credential, source) = self.credential()?;
        c.finish_staged(credential, &source, checked, f)
    }
}

/// Requests that may wait for a control permit at once; beyond this a request is refused at once.
const QUEUE: usize = 512;
/// Longest wait for a control permit before an HTTP request gets rate_limited.
const QUEUE_WAIT: Duration = Duration::from_secs(5);

struct Waiting<'a>(&'a std::sync::atomic::AtomicUsize);
impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// Read connections to the control database.
pub(crate) const READERS: usize = 4;

/// Picture reads (`/picture`, `/snapshots`) at once: a pool of their own, so reads stalled on a drive that does not
/// answer never take the API's read permits.
pub(crate) const PICTURE_READERS: usize = 2;
/// Picture reads that may wait for a picture permit at once; beyond this one is refused at once.
const PICTURE_QUEUE: usize = 64;
/// Longest wait for a picture permit before the read gets `rate_limited`: a picture read takes milliseconds, so a longer
/// wait means the image directory does not answer.
const PICTURE_QUEUE_WAIT: Duration = Duration::from_secs(2);

/// A reader connection lent to one operation, returned to the pool when it ends, even by a panic.
struct Lent {
    pool: Arc<std::sync::Mutex<Vec<Control>>>,
    control: Option<Control>,
}
impl Drop for Lent {
    fn drop(&mut self) {
        if let (Some(control), Ok(mut pool)) = (self.control.take(), self.pool.lock()) {
            pool.push(control);
        }
    }
}

impl Shared {
    /// Wait for a permit, with the queue bounded in length and time: a busy moment queues the caller instead of
    /// refusing it.
    async fn permit(
        &self,
        permits: &Arc<tokio::sync::Semaphore>,
    ) -> Result<tokio::sync::OwnedSemaphorePermit> {
        Self::permit_in(permits, &self.waiting, QUEUE, QUEUE_WAIT).await
    }

    /// [`Shared::permit`] from `permits`, counted in `waiting`, refused at once beyond `queue` waiting and after
    /// `wait`.
    pub(crate) async fn permit_in(
        permits: &Arc<tokio::sync::Semaphore>,
        waiting: &std::sync::atomic::AtomicUsize,
        queue: usize,
        wait: Duration,
    ) -> Result<tokio::sync::OwnedSemaphorePermit> {
        let queued = Waiting(waiting);
        if waiting.fetch_add(1, std::sync::atomic::Ordering::AcqRel) >= queue {
            return Err(Error::Rule("rate_limited"));
        }
        let permit = tokio::time::timeout(wait, permits.clone().acquire_owned())
            .await
            .map_err(|_| Error::Rule("rate_limited"))?
            .map_err(|_| Error::Unavailable)?;
        drop(queued);
        Ok(permit)
    }

    /// Run one control operation that may write, on the writer connection, on a blocking worker. The writer is
    /// waited for at most as long as a permit.
    pub(crate) async fn database<T: Send + 'static>(
        &self,
        op: impl FnOnce(&mut Control) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        crate::trace_control("write");
        let permit = self.permit(&self.operations).await?;
        let mut control = tokio::time::timeout(QUEUE_WAIT, self.control.clone().lock_owned())
            .await
            .map_err(|_| Error::Rule("rate_limited"))?;
        crate::test_hooks! {
            // Test builds only: while the file `SW_TEST_WRITER_HOLD` names exists, a write that has the writer keeps
            // it, so every other write waits past its wait, with `<that file>.held` written so a
            // test knows a write has the writer.
            if let Some(hold) = std::env::var_os("SW_TEST_WRITER_HOLD") {
                receipts::hold(std::path::Path::new(&hold)).await;
            }
        }
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            op(&mut control)
        })
        .await
        .map_err(|_| Error::Unavailable)?
    }

    /// Run one control operation that only reads, on one of the reader connections, so it never queues behind the
    /// writer or another read.
    pub(crate) async fn read<T: Send + 'static>(
        &self,
        op: impl FnOnce(&mut Control) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        crate::trace_control("read");
        // Test builds: once an add has created its camera with `fixture-add-then-reads-unavailable` in the data
        // directory, every read answers unavailable until the file is removed.
        crate::test_hooks! {
            if setup::READS_DOWN.load(std::sync::atomic::Ordering::SeqCst)
                && self.fixtures.join("fixture-add-then-reads-unavailable").exists()
            {
                return Err(Error::Unavailable);
            }
        }
        let permit = self.permit(&self.read_permits).await?;
        let pool = self.readers.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let control = pool
                .lock()
                .map_err(|_| Error::Unavailable)?
                .pop()
                .ok_or(Error::Unavailable)?;
            let mut lent = Lent {
                pool,
                control: Some(control),
            };
            op(lent.control.as_mut().ok_or(Error::Unavailable)?)
        })
        .await
        .map_err(|_| Error::Unavailable)?
    }

    /// Run one blocking read of stored pictures behind the picture pool's own permits ([`PICTURE_READERS`]), answering
    /// `rate_limited` or `unavailable` as [`Shared::run_read`] does. Nothing else waits for these permits.
    pub(crate) async fn run_picture_read<T: Send + 'static>(
        &self,
        op: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let permit = Self::permit_in(
            &self.picture_permits,
            &self.picture_waiting,
            PICTURE_QUEUE,
            PICTURE_QUEUE_WAIT,
        )
        .await?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            // Test builds only: a picture read that does not answer, for as long as the file
            // `SW_TEST_PICTURE_STALL` names exists.
            if crate::TEST_HOOKS
                && let Some(stall) = std::env::var_os("SW_TEST_PICTURE_STALL")
            {
                while std::path::Path::new(&stall).exists() {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            op()
        })
        .await
        .map_err(|_| Error::Unavailable)?
    }

    /// Run one blocking read behind the existing `read_permits` semaphore, answering
    /// `rate_limited` or `unavailable` the same way control reads do when no permit is free.
    pub(crate) async fn run_read<T: Send + 'static>(
        &self,
        op: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let permit = self.permit(&self.read_permits).await?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            op()
        })
        .await
        .map_err(|_| Error::Unavailable)?
    }
}

/// An ID from the path, answered `malformed` only after the credential is checked.
async fn path_id(s: &Arc<Shared>, proof: &Proof, raw: &str) -> Result<Id> {
    match Id::try_from(raw.to_owned()) {
        Ok(id) => Ok(id),
        Err(_) => {
            let proof = proof.clone();
            s.read(move |c| proof.read_only(c, |a| a.admin())).await?;
            Err(Error::Rule("malformed"))
        }
    }
}

/// Errors that mean "try again shortly" to a socket that is behaving: it waits and retries instead of closing.
pub(crate) fn transient(e: &Error) -> bool {
    matches!(e, Error::Unavailable | Error::Rule("rate_limited"))
}

fn precondition(headers: &HeaderMap) -> Result<Condition> {
    let missing = Error::Rule("precondition_required");
    match (
        field(headers, "if-match")?,
        field(headers, "if-none-match")?,
    ) {
        (None, None) => Err(missing),
        (None, Some("*")) => Ok(Condition::Create),
        (Some(raw), None) => {
            let (weak, value) = raw
                .strip_prefix("W/")
                .map(|s| (true, s))
                .unwrap_or((false, raw));
            let n = value
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .filter(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or(Error::Rule("malformed"))?;
            if weak {
                Ok(Condition::Weak)
            } else {
                Ok(Condition::Match(n))
            }
        }
        _ => Err(Error::Rule("malformed")),
    }
}

struct Input {
    headers: HeaderMap,
    method: Method,
    uri: Uri,
    body: Bytes,
}

impl Input {
    fn json<T: DeserializeOwned>(&self) -> Result<T> {
        let content = field(&self.headers, "content-type")?.unwrap_or("");
        if !content
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("application/json")
        {
            return Err(Error::Rule("malformed"));
        }
        serde_json::from_slice(&self.body).map_err(|_| Error::Rule("malformed"))
    }
    fn key(&self) -> Result<Id> {
        field(&self.headers, "idempotency-key")?
            .ok_or(Error::Rule("precondition_required"))?
            .to_owned()
            .try_into()
            .map_err(|_| Error::Rule("malformed"))
    }
    fn receipt<'a>(&'a self, key: &'a Id) -> Result<Receipt<'a>> {
        Ok(Receipt {
            key,
            method: self.method.as_str(),
            target: self
                .uri
                .path_and_query()
                .map(|p| p.as_str())
                .unwrap_or(self.uri.path()),
            content_type: field(&self.headers, "content-type")?.unwrap_or(""),
            body: &self.body,
        })
    }
}

/// The browser's session. Homes have their servers side by side under one domain, and without this prefix any of them
/// could set a cookie that the others get. With it a browser takes the cookie only from the host itself, and only for the
/// whole host.
const COOKIE: &str = "__Host-sw_session";
/// The name before. Sessions from then go on in it until they run out, after 30 days at most; a newer one doesn't count in
/// it (`for_host_cookie`), so nobody can be signed in as somebody else with it.
const OLD_COOKIE: &str = "sw_session";

/// The session in a `Cookie` header.
pub(crate) fn session_cookie(header: &str) -> Result<Option<&str>> {
    let named = |name: &'static str| {
        let parts = header
            .split(';')
            .filter_map(|part| part.trim().split_once('='));
        parts.filter_map(move |(found, value)| (found == name).then_some(value))
    };
    let mut found = named(COOKIE);
    if let Some(value) = found.next() {
        return match found.next() {
            None => Ok(Some(value)),
            Some(_) => Err(Error::Rule("malformed")),
        };
    }
    // Two of them: somebody else's is among them. Neither counts, and the person signs in.
    let mut old = named(OLD_COOKIE);
    Ok(old
        .next()
        .filter(|value| old.next().is_none() && !sw_control::for_host_cookie(value)))
}

fn cookie(r: &mut Response, value: &str, age: u32) -> Result<()> {
    for text in [
        format!("{COOKIE}={value}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age={age}"),
        format!("{OLD_COOKIE}=; Path=/v0; Secure; HttpOnly; SameSite=Strict; Max-Age=0"),
    ] {
        r.headers_mut().append(
            header::SET_COOKIE,
            HeaderValue::from_str(&text).map_err(|_| Error::Unavailable)?,
        );
    }
    Ok(())
}

/// Answers sent compressed to a client that takes gzip. A compressed answer's length tells something of what is in it to
/// whoever can add text of their own and watch the line, so only one that never carries a secret may be here: a snapshot
/// says of every password, token and key at most that it is set.
const PACKED: &[&str] = &["/v0/snapshot"];
/// A shorter answer fits in the first packets as it is.
const PACK_FROM: usize = 1024;

/// The answer, compressed if it is large enough to gain by it.
async fn packed(response: Response) -> Response {
    let (mut parts, body) = response.into_parts();
    // Made whole in memory just now, so there is nothing to wait for and no limit to keep.
    let Ok(plain) = to_bytes(body, usize::MAX).await else {
        return error(Error::Unavailable);
    };
    if plain.len() < PACK_FROM {
        return Response::from_parts(parts, plain.into());
    }
    let whole = plain.clone();
    let made = tokio::task::spawn_blocking(move || {
        let mut out = GzEncoder::new(Vec::new(), Compression::fast());
        out.write_all(&whole)?;
        out.finish()
    })
    .await;
    let Ok(Ok(small)) = made else {
        return Response::from_parts(parts, plain.into());
    };
    parts.headers.remove(header::CONTENT_LENGTH);
    let gzip = HeaderValue::from_static("gzip");
    parts.headers.insert(header::CONTENT_ENCODING, gzip);
    Response::from_parts(parts, small.into())
}

async fn handle(
    State(s): State<Arc<Shared>>,
    Extension(peer): Extension<Peer>,
    req: Request,
) -> Response {
    #[cfg(feature = "test-fixtures")]
    let lose = loses_response(&s, req.method(), req.uri().path());
    let demo = s.demo.get().is_some();
    let pack = PACKED.contains(&req.uri().path()) && crate::web::takes(req.headers(), "gzip");
    let mut response = match process(s, peer, req).await {
        Ok(r) if pack => packed(r).await,
        Ok(r) => r,
        Err(e) => crate::visits::hint(demo, e),
    };
    #[cfg(feature = "test-fixtures")]
    if lose && response.status().is_success() {
        // Committed, and never answered within any client's patience: the request's answer is lost.
        tokio::time::sleep(LOST_RESPONSE_HOLD).await;
    }
    let headers = response.headers_mut();
    headers
        .entry(header::CACHE_CONTROL)
        .or_insert_with(|| HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if response.status() == StatusCode::NOT_MODIFIED {
        // axum's top-level RouteFuture inserts Content-Length: 0 whenever a body has an exact
        // size hint of 0. Hyper strips that header on GET 304 but keeps it on HEAD 304; an
        // unsized empty stream avoids the spurious header so HEAD 304 matches GET 304.
        *response.body_mut() = axum::body::Body::from_stream(futures_util::stream::empty::<
            std::result::Result<Bytes, std::convert::Infallible>,
        >());
    }
    response
}

/// Test builds only: a camera state change (PUT /cameras/{id}/state) or removal (POST /cameras/{id}/remove) made while
/// `fixture-lose-response` exists in the data directory loses its answer. The file is taken away as the request
/// arrives, so only that one request is affected; the request runs and commits as usual, and a successful answer is
/// then held for [`LOST_RESPONSE_HOLD`], longer than a client waits, as a network that drops the reply would.
#[cfg(feature = "test-fixtures")]
fn loses_response(s: &Shared, method: &Method, path: &str) -> bool {
    let camera_write = path.starts_with("/v0/cameras/")
        && ((method == Method::PUT && path.ends_with("/state"))
            || (method == Method::POST && path.ends_with("/remove")));
    camera_write && std::fs::remove_file(s.fixtures.join("fixture-lose-response")).is_ok()
}

/// How long [`loses_response`] holds a lost answer.
#[cfg(feature = "test-fixtures")]
const LOST_RESPONSE_HOLD: Duration = Duration::from_secs(30);

/// What each route requires of the principal beyond a valid credential.
fn route_allowed(a: &Authorized<'_>, path: &str, method: &Method) -> Result<()> {
    match path {
        "/v0/info" | "/v0/session" | "/v0/connection" | "/v0/snapshot" | "/v0/catalog" => Ok(()),
        "/v0/zones" | "/v0/masks" if method == Method::GET => Ok(()),
        // Viewing is the same for everyone; the camera order answers each principal's own projection.
        "/v0/viewing" | "/v0/camera-order" if method == Method::GET => Ok(()),
        // Who may read and who may switch the mode is sw-control's to say.
        "/v0/mode" => Ok(()),
        _ if clip_links::handles(path) => clip_links::allowed(a),
        "/v0/logout" | "/v0/devices" | peer::KEYS => {
            if matches!(a.session().kind, PrincipalKind::Device) {
                Ok(())
            } else {
                Err(Error::Rule("forbidden"))
            }
        }
        _ if path.starts_with("/v0/apple-push/") => {
            if matches!(a.session().kind, PrincipalKind::Device) {
                Ok(())
            } else {
                Err(Error::Rule("forbidden"))
            }
        }
        _ if path.starts_with("/v0/devices/")
            && method == Method::DELETE
            && matches!(a.session().kind, PrincipalKind::Device) =>
        {
            Ok(())
        }
        _ if (path.starts_with("/v0/zones/") || path.starts_with("/v0/masks/"))
            && method == Method::GET =>
        {
            Ok(())
        }
        _ if path.starts_with("/v0/cameras/") && path.ends_with("/health") => Ok(()),
        // All other routes, including writes and analysis settings (and effective_analysis, which
        // sw-control restricts to admins), require an admin principal.
        _ => a.admin(),
    }
}

/// Whether the request carries no body: no transfer coding and no length, or a length of zero.
fn bodiless(headers: &HeaderMap) -> bool {
    !headers.contains_key(header::TRANSFER_ENCODING)
        && headers
            .get(header::CONTENT_LENGTH)
            .is_none_or(|v| v.as_bytes() == b"0")
}

/// A refused logout from a browser also clears its cookie.
fn refused(e: Error, logout: bool, proof: &Proof) -> Result<Response> {
    if logout && proof.cookie() && matches!(e, Error::Rule("unauthenticated")) {
        let mut r = error(e);
        cookie(&mut r, "", 0)?;
        return Ok(r);
    }
    Err(e)
}

/// Each request authenticates once, inside the one database operation that answers it. The exception is a request
/// with a body: it is authenticated before its body is read, so no one without a credential can make the server read
/// up to 2 MiB, and its operation checks the credential again in its own transaction.
async fn process(s: Arc<Shared>, peer: Peer, req: Request) -> Result<Response> {
    let (mut parts, body) = req.into_parts();
    if parts.uri.path() == crate::visits::PATH {
        return crate::visits::begin(&s, &peer, &parts.headers, body).await;
    }
    if parts.method == Method::GET
        && let Some(nonce) = parts.uri.path().strip_prefix("/v0/remote-access/echo/")
    {
        return Ok(Json(crate::remote::echo(&s.remote, peer, nonce)?).into_response());
    }

    // Every routed GET handler serves HEAD with GET's authorization and dispatch, while HEAD
    // always runs read-only and keeps no cursor page; axum and hyper drop the body while keeping
    // Content-Length and other headers.
    let head = parts.method == Method::HEAD;
    if head {
        parts.method = Method::GET;
    }
    // The one route a notification's ticket opens, before anything that takes a session.
    if let Some(delivery) = parts.uri.path().strip_prefix("/v0/apple-push/pictures/") {
        let ticket = field(&parts.headers, "authorization")
            .ok()
            .flatten()
            .and_then(|value| value.strip_prefix("Spywake-Picture "))
            .ok_or(Error::Rule("not_found"))?;
        return crate::images::notification(s, peer.source(), delivery, ticket).await;
    }
    let proof = Proof::read(peer.clone(), &parts.headers, &parts.method, &s.origin)?;
    if parts.method == Method::POST && parts.uri.path() == "/v0/remote-access/test" {
        s.read(move |c| proof.read_only(c, |a| a.admin())).await?;
        return Ok(Json(s.remote.test_public().await?).into_response());
    }
    if parts.method == Method::POST && parts.uri.path() == peer::TEST {
        return peer::test(s, proof).await;
    }
    if parts.method == Method::GET && parts.uri.path() == peer::ACCESS {
        return peer::read(s, proof).await;
    }
    if parts.method == Method::GET && parts.uri.path() == plus::PATH {
        return plus::read(s, proof).await;
    }
    if parts.method == Method::GET && parts.uri.path() == own_name::PATH {
        return own_name::read(s, proof).await;
    }
    if parts.method == Method::GET && parts.uri.path() == down_watch::PATH {
        return down_watch::read(s, proof).await;
    }
    let redeem = parts.uri.path() == "/v0/pairings/redeem";
    let account_public = accounts::public(parts.uri.path());
    let logout = parts.uri.path() == "/v0/logout";
    if parts.uri.path() == "/v0/incidents" {
        return crate::analysis::incidents(s, proof, parts.uri.query().unwrap_or("")).await;
    }
    if parts.uri.path() == "/v0/incidents/search" {
        return crate::search::incidents(s, proof, parts.uri.query().unwrap_or("")).await;
    }
    if let Some(id) = parts.uri.path().strip_prefix("/v0/incidents/") {
        return crate::analysis::incident(s, proof, id).await;
    }
    if let Some(id) = parts.uri.path().strip_prefix("/v0/snapshots/") {
        return crate::images::snapshot(
            s,
            proof,
            id,
            parts.uri.query().unwrap_or(""),
            &parts.headers,
        )
        .await;
    }
    if let Some(id) = parts.uri.path().strip_prefix("/v0/tracks/") {
        return crate::analysis::track(s, proof, id, parts.uri.query().unwrap_or("")).await;
    }
    if let Some(camera) = parts
        .uri
        .path()
        .strip_prefix("/v0/cameras/")
        .and_then(|p| p.strip_suffix("/picture"))
    {
        return crate::images::picture(
            s,
            proof,
            camera,
            parts.uri.query().unwrap_or(""),
            &parts.headers,
        )
        .await;
    }
    if let Some(camera) = parts
        .uri
        .path()
        .strip_prefix("/v0/cameras/")
        .and_then(|p| p.strip_suffix("/pictures"))
    {
        return crate::images::pictures(
            s,
            proof,
            camera,
            parts.uri.query().unwrap_or(""),
            &parts.headers,
        )
        .await;
    }
    if let Some(camera) = parts
        .uri
        .path()
        .strip_prefix("/v0/cameras/")
        .and_then(|p| p.strip_suffix("/stills"))
    {
        return crate::images::timed_stills_list(s, proof, camera, parts.uri.query().unwrap_or(""))
            .await;
    }
    if let Some(camera) = parts
        .uri
        .path()
        .strip_prefix("/v0/cameras/")
        .and_then(|p| p.strip_suffix("/stills/nearest"))
    {
        return crate::images::timed_still_nearest(
            s,
            proof,
            camera,
            parts.uri.query().unwrap_or(""),
            &parts.headers,
        )
        .await;
    }
    if let Some((camera, time_us)) = parts
        .uri
        .path()
        .strip_prefix("/v0/cameras/")
        .and_then(|p| p.split_once("/stills/"))
        && !time_us.contains('/')
    {
        return crate::images::timed_still_get(s, proof, camera, time_us, &parts.headers).await;
    }
    if let Some(camera) = parts
        .uri
        .path()
        .strip_prefix("/v0/cameras/")
        .and_then(|p| p.strip_suffix("/frame"))
    {
        return crate::frames::frame(s, proof, camera).await;
    }
    if let Some(camera) = parts
        .uri
        .path()
        .strip_prefix("/v0/cameras/")
        .and_then(|p| p.strip_suffix("/enhanced"))
    {
        let query = parts.uri.query().unwrap_or("");
        if parts.method == Method::POST {
            return crate::enhance::enhanced_sent(s, proof, camera, query, &parts.headers, body)
                .await;
        }
        return crate::enhance::enhanced(s, proof, camera, query).await;
    }
    if let Some(camera) = parts
        .uri
        .path()
        .strip_prefix("/v0/cameras/")
        .and_then(|p| p.strip_suffix("/tracks"))
    {
        return crate::analysis::camera_tracks(s, proof, camera, parts.uri.query().unwrap_or(""))
            .await;
    }
    if parts.uri.path() == "/v0/movement" {
        return crate::analysis::movement(s, proof, parts.uri.query().unwrap_or("")).await;
    }
    if parts.uri.path() == "/v0/activity" {
        return crate::analysis::activity(s, proof, parts.uri.query().unwrap_or("")).await;
    }
    if parts.uri.path() == "/v0/activity/days" {
        return crate::analysis::activity_days(s, proof, parts.uri.query().unwrap_or("")).await;
    }
    if parts.uri.path() == "/v0/coverage" {
        // Like per-camera coverage, it authorizes in its own first read, and a malformed query is answered only
        // after the credential is checked.
        let Some(q) = serde_urlencoded::from_str(parts.uri.query().unwrap_or(""))
            .ok()
            .and_then(crate::recorder::SummaryRequest::parse)
        else {
            s.read(move |c| proof.read_only(c, |_| Ok(()))).await?;
            return Err(Error::Rule("malformed"));
        };
        return crate::recorder::summary(s, proof, q).await;
    }
    if let Some(camera) = (parts.uri.path().strip_prefix("/v0/cameras/"))
        .and_then(|p| p.strip_suffix("/sound/coverage"))
    {
        let query = parts.uri.query().unwrap_or("");
        return recorded_sound::coverage(s, proof, camera, query).await;
    }
    if let Some(camera) = parts.uri.path().strip_prefix("/v0/cameras/").and_then(|p| {
        p.strip_suffix("/coverage")
            .or_else(|| p.strip_suffix("/export"))
    }) {
        // Coverage and export authorize in their own first read. A malformed request is answered only after its
        // credential is checked, so one without a credential learns nothing from it.
        let query = parts.uri.query().unwrap_or("");
        let parsed = Id::try_from(camera.to_owned());
        // A camera the caller may not see answers as a missing one does, malformed query or not.
        let malformed = |proof: Proof, s: Arc<Shared>, id: Option<Id>| async move {
            s.read(move |c| {
                proof.read_only(c, |a| match &id {
                    Some(id) => a.camera_access(id, false, true),
                    None => Ok(()),
                })
            })
            .await?;
            Err(Error::Rule("malformed"))
        };
        let Ok(id) = parsed else {
            return malformed(proof, s, None).await;
        };
        if parts.uri.path().ends_with("/export") {
            let Ok(q) = serde_urlencoded::from_str(query) else {
                return malformed(proof, s, Some(id)).await;
            };
            let key = parts
                .uri
                .path_and_query()
                .map_or_else(|| parts.uri.path().to_owned(), |p| p.as_str().to_owned());
            // `head`: the method before it was turned into GET above.
            return crate::export::export(s, proof, id, q, key, head).await;
        }
        let Ok(q) = serde_urlencoded::from_str(query) else {
            return malformed(proof, s, Some(id)).await;
        };
        return crate::recorder::coverage(s, proof, id, q).await;
    }
    // The camera setup writes parse their input before their database work, so even without a body they are
    // authenticated first.
    let setup = matches!(parts.method, Method::POST | Method::PUT)
        && (parts.uri.path().starts_with("/v0/credentials/")
            || parts.uri.path().starts_with("/v0/notification-channels/")
            || parts.uri.path().starts_with("/v0/backup-places/")
            || parts.uri.path().starts_with("/v0/backup-key")
            || parts.uri.path().starts_with("/v0/discoveries")
            || parts.uri.path().starts_with("/v0/video-plans"));
    let early = !redeem
        && !account_public
        && (!bodiless(&parts.headers) || setup || accounts::handles(parts.uri.path()));
    if early {
        let auth = proof.clone();
        let path = parts.uri.path().to_owned();
        let method = parts.method.clone();
        let checked = s
            .read(move |c| auth.read_only(c, |a| route_allowed(a, &path, &method)))
            .await;
        if let Err(e) = checked {
            return refused(e, logout, &proof);
        }
    }
    let bytes = tokio::time::timeout(
        Duration::from_secs(5),
        to_bytes(
            body,
            // A settings file, imported or previewed, has the same budget.
            if matches!(
                parts.uri.path(),
                "/v0/configuration" | "/v0/config/import-preview"
            ) {
                2 * 1024 * 1024
            } else {
                256 * 1024
            },
        ),
    )
    .await
    .map_err(|_| Error::Rule("malformed"))?
    .map_err(|_| Error::Rule("too_large"))?;
    let input = Input {
        headers: parts.headers,
        method: parts.method,
        uri: parts.uri,
        body: bytes,
    };
    if input.uri.path() == accounts::MINT_LOCAL_TICKET {
        return accounts::mint_local_ticket(s, peer, input).await;
    }
    if accounts::handles(input.uri.path()) {
        return accounts::process(s, peer, proof, input).await;
    }
    if input.method == Method::PUT && input.uri.path() == peer::KEYS {
        return peer::keys(s, proof, input).await;
    }
    if input.uri.path() == plus::PATH {
        return plus::write(s, proof, input).await;
    }
    if own_name::handles(input.uri.path()) {
        return own_name::write(s, proof, input).await;
    }
    if input.uri.path() == down_watch::PATH {
        return down_watch::write(s, proof, input).await;
    }
    if clip_links::handles(input.uri.path()) {
        return clip_links::answer(s, proof, input).await;
    }
    if input.method == Method::PUT
        && input.uri.path().starts_with("/v0/apple-push/")
        && !proof.cookie()
        && s.remote.has_name()
    {
        // `relay_ready` says whether alerts will come, so it has to be known whether they need Spywake+.
        s.plus.look(&s.remote).await;
    }
    if input.method == Method::POST
        && matches!(
            input.uri.path(),
            "/v0/remote-access/recovery-code" | "/v0/remote-access/rebind"
        )
    {
        // Authenticate on the control database, then release it before contacting the name service.
        s.read(move |c| proof.read_only(c, |a| a.full_sign_in()))
            .await?;
        let condition = precondition(&input.headers)?;
        return tokio::spawn(async move {
            if input.uri.path() == "/v0/remote-access/rebind" {
                let change = input.json()?;
                let old = s.down_watch.before_a_new_number(&s.remote).await;
                let answer = s.remote.rebind(change, condition).await;
                s.down_watch.after_a_new_number(&s.remote, old).await;
                let answer = answer?;
                return Ok((
                    [(
                        "x-resource-version",
                        u64::from(answer.status.version).to_string(),
                    )],
                    Json(answer),
                )
                    .into_response());
            }
            let change: sw_api::RequestRemoteRecoveryCode = input.json()?;
            let (version, code) = s.remote.recovery_code(change.replace, condition).await?;
            Ok(([("x-resource-version", version.to_string())], Json(code)).into_response())
        })
        .await
        .map_err(|_| Error::Unavailable)?;
    }
    if let Some(rest) = input.uri.path().strip_prefix("/v0/discoveries") {
        let rest = rest.to_owned();
        return match (input.method.as_str(), rest.as_str()) {
            ("POST", "") => setup::start(s, proof, input).await,
            ("POST", r) if r.ends_with("/add") => {
                setup::add(
                    s,
                    proof,
                    input,
                    r.trim_start_matches('/').trim_end_matches("/add"),
                )
                .await
            }
            ("GET", r) => setup::poll(s, proof, r.trim_start_matches('/')).await,
            _ => Err(Error::Rule("not_found")),
        };
    }
    if let Some(rest) = input.uri.path().strip_prefix("/v0/video-plans") {
        let rest = rest.to_owned();
        return match (input.method.as_str(), rest.as_str()) {
            ("POST", "") => plans::preview(s, proof, input).await,
            ("POST", r) if r.ends_with("/apply") => {
                plans::apply(
                    s,
                    proof,
                    input,
                    r.trim_start_matches('/').trim_end_matches("/apply"),
                )
                .await
            }
            ("POST", r) if r.ends_with("/save-own") => {
                plans::save_own_reviewed(
                    s,
                    proof,
                    input,
                    r.trim_start_matches('/').trim_end_matches("/save-own"),
                )
                .await
            }
            ("GET", r) => plans::read(s, proof, r.trim_start_matches('/')).await,
            _ => Err(Error::Rule("not_found")),
        };
    }
    if let Some(rest) = input.uri.path().strip_prefix("/v0/reruns") {
        let rest = rest.trim_start_matches('/').to_owned();
        return reruns::answer(s, proof, input, &rest).await;
    }
    if let Some(rest) = input.uri.path().strip_prefix("/v0/trials") {
        let rest = rest.trim_start_matches('/').to_owned();
        return match input.method {
            Method::POST => trials::start(s, proof, input).await,
            Method::GET => trials::read(s, proof, input, &rest).await,
            Method::PUT | Method::DELETE => trials::change(s, proof, input, &rest).await,
            _ => Err(Error::Rule("not_found")),
        };
    }
    if input.method == Method::POST && input.uri.path() == "/v0/retention-previews" {
        return retention::preview(s, proof, input).await;
    }
    if input.method == Method::POST && input.uri.path() == "/v0/config/import-preview" {
        return retention::import_preview(s, proof, input).await;
    }
    if (input.method == Method::PUT || input.method == Method::DELETE)
        && let Some(raw) = input.uri.path().strip_prefix("/v0/credentials/")
    {
        let raw = raw.to_owned();
        return credentials::write(s, proof, input, &raw).await;
    }
    if let Some(rest) = input.uri.path().strip_prefix("/v0/cameras/") {
        if let Some(raw) = rest.strip_suffix("/sound-levels") {
            let raw = raw.to_owned();
            return if input.method == Method::PUT {
                plans::sound::set_level(s, proof, input, &raw).await
            } else {
                plans::sound::levels(s, proof, &raw).await
            };
        }
        if input.method == Method::GET
            && let Some(raw) = rest.strip_suffix("/removal")
        {
            let raw = raw.to_owned();
            return removal::count(s, proof, &raw).await;
        }
        if input.method == Method::POST
            && let Some(raw) = rest.strip_suffix("/remove")
        {
            let raw = raw.to_owned();
            return removal::remove(s, proof, input, &raw).await;
        }
        if input.method == Method::POST
            && let Some(raw) = rest.strip_suffix("/sound/delete")
        {
            let raw = raw.to_owned();
            return recorded_sound::delete(s, proof, input, &raw).await;
        }
        if input.method == Method::POST
            && let Some(raw) = rest.strip_suffix("/speaker/check")
        {
            let id = path_id(&s, &proof, raw).await?;
            let auth = proof.clone();
            s.read(move |c| auth.read_only(c, |a| a.admin())).await?;
            return Ok(Json(crate::talk::ask::check(&s, &id).await?).into_response());
        }
    }
    if let Some(raw) = input.uri.path().strip_prefix("/v0/notification-channels/") {
        let raw = raw.to_owned();
        if input.method == Method::POST {
            return match raw.strip_suffix("/test") {
                Some(id) => notifications::test(s, proof, input, id).await,
                None => Err(Error::Rule("not_found")),
            };
        }
        if input.method == Method::PUT || input.method == Method::DELETE {
            return notifications::write(s, proof, input, &raw).await;
        }
    }
    if input.method != Method::GET
        && let Some(raw) = input.uri.path().strip_prefix("/v0/backup-places/")
    {
        let raw = raw.to_owned();
        return backup::write(s, proof, input, &raw).await;
    }
    if input.uri.path().starts_with("/v0/backup-key") {
        return backup::key(&s, proof, input).await;
    }
    let input = Arc::new(input);
    // A storage location's registration checks its drive, and the configuration import may register several: checked
    // with no write transaction open and without the shared writer held.
    let staged = (input.method == Method::PUT
        && (input.uri.path() == "/v0/configuration"
            || input.uri.path().starts_with("/v0/storage/")))
    .then(|| (proof.clone(), input.clone()));
    let shared = s.clone();
    let proof_for_refusal = proof.clone();
    let changed = input.method != Method::GET;
    let paged = PAGED.contains(&input.uri.path()) || talks_of(input.uri.path()).is_some();
    // A visit writes nothing: its pages are held in memory, and so is its end.
    let visiting = matches!((s.demo.get(), &proof.token), (Some(demo), Some((token, cookie))) if demo.knows(token, *cookie));
    let writes = redeem || (!visiting && (changed || (!head && paged)));
    let op = move |c: &mut Control| {
        if redeem {
            if matches!(peer, Peer::Owner) {
                return Err(Error::Rule("forbidden"));
            }
            let data: sw_api::Redeem = input.json()?;
            if matches!(data.delivery, Delivery::Cookie)
                && field(&input.headers, "origin")? != Some(peer.origin(&shared.origin))
            {
                return Err(Error::Rule("forbidden"));
            }
            let issued = c.redeem(data, input.receipt(&input.key()?)?, &peer.source())?;
            let mut r = respond(StatusCode::CREATED, issued.response);
            if let Some(secret) = issued.cookie {
                cookie(&mut r, secret.expose(), 2592000)?;
            }
            return Ok(r);
        }
        let answer = |a: &mut Authorized<'_>| {
            if head {
                a.without_keeping_pages();
            }
            route_allowed(a, input.uri.path(), &input.method)?;
            dispatch(&shared, &proof, &input, a)
        };
        if writes {
            proof.authorize(c, answer)
        } else {
            proof.read_only(c, answer)
        }
    };
    // A write and the file work that follows it run in a task of their own, so a client that goes away after the
    // commit cannot leave a dropped credential's password file behind.
    let finish = async move {
        let mut result = if let Some((proof, input)) = staged {
            staged_write(&s, proof, input).await
        } else if writes {
            s.database(op).await
        } else {
            s.read(op).await
        };
        if let Ok(r) = &mut result
            && let Some(resources::Dropped(files)) =
                r.extensions_mut().remove::<resources::Dropped>()
        {
            // An import that dropped a credential or changed a username: its files and the camera vault follow.
            for f in files {
                if s.secrets.remove(&f).is_err() {
                    eprintln!("a dropped credential's file could not be removed");
                }
            }
            setup::follow(&s).await;
        }
        // Signalled once a changed username's secret file and its reference are in place.
        if changed && result.is_ok() {
            s.recorder.changed();
        }
        // A deleted storage location is answered only once the recorder has shut its archive down, so nothing on it
        // is unlinked after the deletion succeeds.
        if let Ok(r) = &mut result
            && let Some(resources::Closing(ids)) = r.extensions_mut().remove::<resources::Closing>()
            && !s.recorder.closed(&ids, STORAGE_CLOSE_WAIT).await
        {
            return Err(Error::Detail {
                code: "unavailable",
                message: "The location was deleted, but the server has not closed it yet. Nothing more is deleted \
                          from it once it has; check the storage list again shortly."
                    .into(),
                field: None,
            });
        }
        result
    };
    let result = if writes {
        tokio::spawn(finish).await.map_err(|_| Error::Unavailable)?
    } else {
        finish.await
    };
    match result {
        Err(e) => refused(e, logout, &proof_for_refusal),
        ok => ok,
    }
}

/// A write that may register storage locations, in three steps: a planning run under the shared writer, the drive
/// checks with nothing held, so that other writes go on meanwhile, and the write itself under the shared writer again.
/// A version that changed meanwhile is refused with 412 `stale_version`.
async fn staged_write(s: &Arc<Shared>, proof: Proof, input: Arc<Input>) -> Result<Response> {
    fn answer(
        shared: Arc<Shared>,
        proof: Proof,
        input: Arc<Input>,
    ) -> impl FnOnce(&mut Authorized<'_>) -> Result<Response> {
        move |a: &mut Authorized<'_>| {
            route_allowed(a, input.uri.path(), &input.method)?;
            dispatch(&shared, &proof, &input, a)
        }
    }
    let first = {
        let (shared, proof, input) = (s.clone(), proof.clone(), input.clone());
        s.database(move |c| proof.plan_staged(c, answer(shared, proof.clone(), input)))
            .await?
    };
    let checks = match first {
        Prepared::Done(response) => return Ok(response),
        Prepared::Checks(checks) => checks,
    };
    let checked = tokio::task::spawn_blocking(move || checks.run())
        .await
        .map_err(|_| Error::Unavailable)??;
    crate::test_hooks! {
        // Test builds only: hold the write between its drive checks and its last step while this file exists.
        if let Some(hold) = std::env::var_os("SW_TEST_STAGED_HOLD") {
            while std::path::Path::new(&hold).exists() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
    let shared = s.clone();
    s.database(move |c| proof.finish_staged(c, checked, answer(shared, proof.clone(), input)))
        .await
}

/// How long a storage deletion's answer waits for the recorder to close the location's archive.
const STORAGE_CLOSE_WAIT: Duration = Duration::from_secs(30);

/// Collections whose GET keeps cursor pages in the control database, so it takes a write transaction. Every other GET (and every HEAD) only reads. Entries are literal request paths matched directly against `uri.path()`, not templates with path parameters.
const PAGED: &[&str] = &[
    "/v0/snapshot",
    "/v0/users",
    "/v0/keys",
    "/v0/devices",
    "/v0/cameras",
    "/v0/catalog",
    "/v0/templates",
    "/v0/storage",
    "/v0/credentials",
    "/v0/zones",
    "/v0/masks",
    "/v0/notification-rules",
    "/v0/notification-channels",
    "/v0/backup-places",
    "/v0/mode/switches",
];

/// The camera of `/v0/cameras/{id}/talks`, whose GET keeps pages like those of [`PAGED`].
fn talks_of(path: &str) -> Option<&str> {
    path.strip_prefix("/v0/cameras/")?.strip_suffix("/talks")
}

fn dispatch(s: &Shared, proof: &Proof, i: &Input, a: &mut Authorized<'_>) -> Result<Response> {
    if let ("GET", Some(raw)) = (i.method.as_str(), talks_of(i.uri.path())) {
        let id = Id::try_from(raw.to_owned()).map_err(|_| Error::Rule("malformed"))?;
        let q: PageQuery = serde_urlencoded::from_str(i.uri.query().unwrap_or(""))
            .map_err(|_| Error::Rule("malformed"))?;
        let page = a.talks(&id, q.limit.unwrap_or(50), q.cursor.as_deref())?;
        return Ok(Json(page).into_response());
    }
    if let Some(response) = resources::dispatch(s, a, i)? {
        return Ok(response);
    }
    let path = i.uri.path();
    let method = i.method.as_str();
    let (base, tail) = path.rsplit_once('/').ok_or(Error::Rule("not_found"))?;
    if path.starts_with("/v0/apple-push/") {
        use sw_control::apple_push::{Environment, Keys};
        if proof.cookie() {
            return Err(Error::Rule("forbidden"));
        }
        let mut response = match (method, base) {
            ("GET", "/v0/apple-push/taps") => {
                let id = uuid::Uuid::parse_str(tail).map_err(|_| Error::Rule("malformed"))?;
                Json(a.apple_tap(id)?).into_response()
            }
            ("PUT" | "DELETE", "/v0/apple-push") => {
                let environment = match tail {
                    "development" => Environment::Development,
                    "production" => Environment::Production,
                    _ => return Err(Error::Rule("not_found")),
                };
                if method == "PUT" {
                    let keys = Keys::open(&s.data)?;
                    Json(a.register_apple(
                        &keys,
                        environment,
                        i.json()?,
                        crate::PushRelay::open(&s.data).is_ok() && s.plus.ready(),
                    )?)
                    .into_response()
                } else {
                    a.disable_apple(environment)?;
                    StatusCode::NO_CONTENT.into_response()
                }
            }
            _ => return Err(Error::Rule("not_found")),
        };
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return Ok(response);
    }
    let id = || {
        tail.to_owned()
            .try_into()
            .map_err(|_| Error::Rule("malformed"))
    };
    match (method, path) {
        ("GET", "/v0/snapshot") => {
            let q: PageQuery = serde_urlencoded::from_str(i.uri.query().unwrap_or(""))
                .map_err(|_| Error::Rule("malformed"))?;
            Ok(Json(a.snapshot(q.limit.unwrap_or(50), q.cursor.as_deref())?).into_response())
        }
        ("GET", "/v0/status") => {
            a.admin()?;
            Ok(Json(s.recorder.status()?).into_response())
        }
        // Admin only (route_allowed): read from the running server and, for the cap the CLI changes while it runs,
        // from the current configuration at each request.
        ("GET", "/v0/remote-access") => Ok(Json(s.remote.status()?).into_response()),
        ("PUT", "/v0/remote-access") => {
            a.full_sign_in()?;
            let change: sw_api::PutRemoteAccess = i.json()?;
            let status = s.remote.configure(change, precondition(&i.headers)?)?;
            Ok((
                [("x-resource-version", u64::from(status.version).to_string())],
                Json(status),
            )
                .into_response())
        }
        (_, path) if path.starts_with(peer::ACCESS) => peer::access(s, i, a),
        ("GET", "/v0/server-settings") => {
            let (quota, location) = a.footage_cap()?;
            let certificate_sha256 = s
                .identity
                .read()
                .map_err(|_| Error::Unavailable)?
                .fingerprint
                .clone();
            Ok(Json(sw_api::ServerSettings {
                listen: s.listen.to_string(),
                origin: s.origin.clone(),
                certificate_sha256: Some(certificate_sha256),
                data_directory: s.data.to_string_lossy().into_owned(),
                segment_us: s.recorder.segment_us().try_into()?,
                quota_bytes: quota.and_then(reportable_quota),
                quota_location_id: location,
                account_email_channel_id: a.account_email_sender()?,
                time_format: a.viewing()?.value.time_format,
            })
            .into_response())
        }
        ("POST", "/v0/recorder/actions") => {
            let input: sw_api::RecorderCommand = i.json()?;
            Ok(respond(
                StatusCode::ACCEPTED,
                a.recorder_action(input, i.receipt(&i.key()?)?, s.recorder.status()?)?,
            ))
        }
        ("POST", _) if base.starts_with("/v0/retention-previews/") && tail == "apply" => {
            let raw = base.trim_start_matches("/v0/retention-previews/");
            retention::apply(s, i, a, raw)
        }
        ("POST", "/v0/settings/copy") => {
            Ok(Json(a.copy_settings(i.json()?, i.receipt(&i.key()?)?)?).into_response())
        }
        ("GET", "/v0/session") => Ok(Json(a.session()).into_response()),
        ("GET", "/v0/notification-deliveries") => {
            let q: sw_api::DeliveriesQuery =
                serde_urlencoded::from_str(i.uri.query().unwrap_or(""))
                    .map_err(|_| Error::Rule("malformed"))?;
            Ok(Json(a.deliveries(&q, sw_control::now_us()?)?).into_response())
        }
        ("GET", "/v0/connection") => {
            let current = s
                .identity
                .read()
                .map_err(|_| Error::Unavailable)?
                .spki
                .clone();
            let mut direct_spki_sha256 = a.pins()?;
            direct_spki_sha256.retain(|pin| pin != &current);
            direct_spki_sha256.insert(0, current);
            Ok(Json(sw_api::ConnectionDescriptor {
                direct_origin: s.origin.clone(),
                direct_spki_sha256,
                named: s.remote.published_connection(),
                // A browser can't use it, and an integration key is not a person's device.
                peer: if proof.cookie() || !matches!(a.session().kind, PrincipalKind::Device) {
                    None
                } else {
                    s.tunnel.connection(a.tunnel_keys()?)
                },
            })
            .into_response())
        }
        ("GET", "/v0/info") => {
            let tls = s.identity.read().map_err(|_| Error::Unavailable)?;
            let mut pins = if proof.peer.named().is_some() {
                Vec::new()
            } else {
                a.pins()?
            };
            pins.retain(|p| p != &tls.spki);
            let mut capabilities: Vec<String> = [
                "video.configure",
                "video.camera_text",
                "footage.mirror",
                "coverage.summary",
                "playback.follow",
                "export.skip_gaps",
                sw_api::CAMERA_STATES,
                sw_api::VIEWING_V1,
                sw_api::VIEWING_TEXT_OVERLAYS,
                sw_api::CAMERA_ORDER,
                sw_api::MODES_V1,
                sw_api::CONFIG_IMPORT_PREVIEW,
                sw_api::ANALYSIS_PREVIEW,
                sw_api::ANALYSIS_RECORD_CLASSES,
                sw_api::SERVER_SETTINGS,
                sw_api::REMOTE_ACCESS,
                sw_api::CONNECTION_V1,
                sw_api::CONNECTION_PEER_V1,
                sw_api::SERVER_PLUS_V1,
                sw_api::SERVER_OWN_NAME_V1,
                sw_api::SERVER_DOWN_WATCH_V1,
                sw_api::SIGN_IN_BROWSER_TICKET,
                sw_api::RETENTION_PREVIEW,
                sw_api::REFUSAL_REASONS_V1,
                sw_api::HEALTH_OFFLINE,
                sw_api::INCIDENTS_CAMERA_EVENTS,
                sw_api::ANALYSIS_CAMERA_DETECTION,
                sw_api::NOTIFICATIONS_APPLE,
                sw_api::NOTIFICATIONS_APPLE_PICTURES,
                sw_api::NOTIFICATIONS_MQTT,
                sw_api::MEDIA_SOUND,
                sw_api::MEDIA_SOUND_RECORDED,
                sw_api::CAMERAS_SOUND_LEVELS,
                sw_api::MEDIA_CONNECTIONS,
                sw_api::CAMERA_TALK,
            ]
            .map(String::from)
            .into();
            if cfg!(target_os = "linux") {
                capabilities.push(sw_api::ANALYSIS_DETECTOR_PLACE.into());
            }
            if plans::saves_own() {
                capabilities.push(sw_api::VIDEO_SAVE_OWN.into());
            }
            if s.analysis_available
                .load(std::sync::atomic::Ordering::Acquire)
            {
                capabilities.push("analysis.v1".into());
                // Recorded lanes send operation 6, still, to a subscription that asks (parked replay).
                capabilities.push(sw_api::ANALYSIS_STILL.into());
                // GET /cameras/{id}/tracks gives each sample's still bit when asked (`still=true`).
                capabilities.push(sw_api::TRACKS_STILL_SAMPLES.into());
                // Zones can watch for left and removed objects (`left_object` / `object_removed` incidents).
                capabilities.push(sw_api::INCIDENTS_LEFT_OBJECTS.into());
                // What reached an outline drawn on the picture, and GET /movement.
                capabilities.push(sw_api::INCIDENTS_AREA.into());
                if s.trials.available() {
                    capabilities.push(sw_api::ANALYSIS_TRIALS.into());
                    if s.trials.checks() {
                        capabilities.push(sw_api::ANALYSIS_CHECKS.into());
                    }
                }
                if s.reruns.read().is_ok_and(|r| r.is_some()) {
                    capabilities.push(sw_api::ANALYSIS_RERUNS.into());
                }
            }
            if s.backups
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .is_some()
            {
                capabilities.push(sw_api::BACKUP_V1.into());
                capabilities.push(sw_api::BACKUP_ONLINE_V1.into());
            }
            if s.searches.serving().is_some() {
                capabilities.push(sw_api::INCIDENTS_SEARCH.into());
            }
            if s.frames.available() {
                capabilities.push(sw_api::CAMERAS_FRAME.into());
            }
            if s.enhances.available() {
                capabilities.push(sw_api::CAMERAS_ENHANCE.into());
                capabilities.push(sw_api::CAMERAS_ENHANCE_SENT.into());
            }
            if s.renditions.available(s) {
                capabilities.push(sw_api::SNAPSHOTS_MAIN.into());
            }
            if s.frames.available() && crate::analysis::get_routes(s).is_ok() {
                capabilities.push(sw_api::STILLS_TIMED.into());
            }
            if s.clip_links.available(&s.plus) {
                capabilities.push(sw_api::SERVER_CLIP_LINKS_V1.into());
                capabilities.push(sw_api::SERVER_CLIP_LINKS_LIST_V1.into());
            } else if s.clip_links.any_out() {
                capabilities.push(sw_api::SERVER_CLIP_LINKS_LIST_V1.into());
            }
            if a.visiting() {
                capabilities.retain(|c| !crate::visits::WITHHELD.contains(&c.as_str()));
            }
            Ok(Json(sw_api::Info {
                demo: a.visiting(),
                id: a.installation().clone(),
                name: s
                    .computer_name
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone(),
                next_spki_sha256: pins,
                versions: vec!["v0".into()],
                capabilities,
                timezone: s.timezone.read().unwrap_or_else(|e| e.into_inner()).clone(),
                now_us: sw_control::now_us()?.try_into()?,
                build: env!("CARGO_PKG_VERSION").into(),
                classes: sw_geom::builtin_classes()
                    .into_iter()
                    .map(|c| sw_api::TrackClass {
                        code: c.code,
                        name: c.name,
                        parent: c.parent,
                    })
                    .collect(),
                limits: limits(a.visiting())?,
            })
            .into_response())
        }
        ("POST", "/v0/logout") => {
            if !i.body.is_empty() {
                return Err(Error::Rule("malformed"));
            }
            a.logout()?;
            let mut r = StatusCode::NO_CONTENT.into_response();
            if proof.cookie() {
                cookie(&mut r, "", 0)?;
            }
            Ok(r)
        }
        ("PUT", "/local/next-pins") => {
            let pins: Vec<SpkiSha256> = i.json()?;
            a.stage_pins(&pins)?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        ("PUT", "/local/name") => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct LocalName {
                enabled: bool,
            }
            let change = sw_api::PutRemoteAccess {
                enabled: Some(i.json::<LocalName>()?.enabled),
                ..Default::default()
            };
            let version = s.remote.status()?.version;
            Ok(Json(
                s.remote
                    .configure(change, Condition::Match(version.into()))?,
            )
            .into_response())
        }
        ("GET", "/local/invitations") => {
            let (used, signed_in) = a.invitations()?;
            Ok(Json(serde_json::json!({"used":used,"signed_in":signed_in})).into_response())
        }
        ("POST", "/local/bootstrap" | "/local/invite" | "/v0/pairings") => {
            let tls = s.identity.read().map_err(|_| Error::Unavailable)?;
            let (code, expires) = if path == "/local/bootstrap" {
                a.bootstrap()?
            } else if path == "/local/invite" {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct LocalInvite {
                    minutes: u32,
                }
                let minutes = if i.body.is_empty() {
                    10
                } else {
                    i.json::<LocalInvite>()?.minutes
                };
                a.owner_invite(minutes)?
            } else {
                let p: sw_api::IssuePairing = i.json()?;
                a.pair(&p.user_id, i.receipt(&i.key()?)?)?
            };
            let invitation = Invitation {
                payload: PairingPayload {
                    // An app remembers this one.
                    origin: s.remote.lasting_origin(proof.peer.origin(&s.origin)),
                    installation_id: a.installation().clone(),
                    spki_sha256: proof
                        .peer
                        .named()
                        .map_or(&tls.spki, |(_, spki)| spki)
                        .clone(),
                    code,
                },
                expires_us: expires.try_into()?,
                address: s.remote.own_origin(),
            };
            if path == "/local/bootstrap" || path == "/local/invite" {
                Ok(respond(
                    StatusCode::CREATED,
                    serde_json::json!({"invitation":invitation,"certificate_sha256":tls.fingerprint}),
                ))
            } else {
                Ok(respond(StatusCode::CREATED, invitation))
            }
        }
        ("POST", "/v0/keys") => Ok(respond(
            StatusCode::CREATED,
            a.key(i.json()?, i.receipt(&i.key()?)?)?,
        )),
        ("GET", "/v0/users" | "/v0/keys" | "/v0/devices") => {
            let page: PageQuery = serde_urlencoded::from_str(i.uri.query().unwrap_or(""))
                .map_err(|_| Error::Rule("malformed"))?;
            let collection = match path {
                "/v0/users" => Collection::Users,
                "/v0/keys" => Collection::Keys,
                _ => Collection::Devices,
            };
            Ok(
                Json(a.list(collection, page.limit.unwrap_or(50), page.cursor.as_deref())?)
                    .into_response(),
            )
        }
        ("GET", _) if base == "/v0/users" => {
            let item = a.user(&id()?)?;
            let tag = format!("\"{}\"", u64::from(item.version));
            Ok(([(header::ETAG, tag)], Json(item)).into_response())
        }
        ("PUT", _) if base == "/v0/users" => {
            let condition = precondition(&i.headers)?;
            let item = a.put_user(&id()?, condition, i.json()?)?;
            let status = if matches!(condition, Condition::Create) {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            Ok((
                status,
                [("x-resource-version", u64::from(item.version).to_string())],
                Json(item),
            )
                .into_response())
        }
        ("DELETE", _) if base == "/v0/users" => {
            Ok(Json(a.delete_user(&id()?, precondition(&i.headers)?)?).into_response())
        }
        ("DELETE", _) if base == "/v0/devices" || base == "/v0/keys" => Ok(Json(a.revoke(
            if base == "/v0/keys" {
                Collection::Keys
            } else {
                Collection::Devices
            },
            &id()?,
        )?)
        .into_response()),
        _ => {
            a.admin()?;
            Err(Error::Rule("unsupported_feature"))
        }
    }
}

/// The export size limit. Test builds may lower it with `SW_TEST_EXPORT_MAX_BYTES` so the refusal can be tested without gigabytes of footage.
fn export_max_bytes() -> u64 {
    #[cfg(feature = "test-fixtures")]
    if let Some(bytes) = std::env::var("SW_TEST_EXPORT_MAX_BYTES")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        return bytes;
    }
    crate::export::MAX_BYTES
}

/// The limits this server enforces, as /info advertises them. A visit to a demo saves short clips only.
pub(crate) fn limits(visiting: bool) -> Result<sw_api::ServerLimits> {
    let longest = if visiting {
        crate::visits::limits::EXPORT_US
    } else {
        crate::export::MAX_DURATION
    };
    Ok(sw_api::ServerLimits {
        export_max_duration_us: longest.try_into()?,
        export_max_bytes: export_max_bytes().try_into()?,
        playback_credit_max: 64,
        playback_max_duration_us: sw_api::PLAYBACK_MAX_DURATION_US.try_into()?,
        media_instances_per_credential: Some(crate::media::INSTANCES_PER_CREDENTIAL),
        coverage_max_cameras: Some(sw_control::recording::COVERAGE_MAX_CAMERAS),
        coverage_max_buckets: Some(sw_control::recording::COVERAGE_MAX_BUCKETS),
        export_max_gaps: Some(crate::export::MAX_GAPS),
    })
}

/// A stored footage cap as the API reports it: `None` for one outside the API's exact integer range, which the CLI
/// refuses but an older installation may hold. Logged once per process rather than failing `GET /server-settings`.
fn reportable_quota(bytes: u64) -> Option<sw_api::Uint> {
    static LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let reported = sw_api::Uint::try_from(bytes).ok();
    if reported.is_none() && !LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        eprintln!(
            "the stored footage cap of {bytes} bytes is above the largest the API can report ({}); server settings show no cap until it is set again",
            sw_api::MAX_EXACT
        );
    }
    reported
}
