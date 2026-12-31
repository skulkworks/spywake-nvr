//! POST /retention-previews and POST /retention-previews/{id}/apply (the retention estimate).
//!
//! A preview resolves the change in one configuration transaction that also reserves its key, then estimates on a
//! blocking thread with nothing held (no transaction, no lock of an archive's), in a task a client going away cannot
//! stop. The preview is kept in memory for its apply, for [`PREVIEW_US`] and at most [`MAX_PREVIEWS`] at once, and its
//! key gets the answer; a failure before then releases the key. A request with the same key meanwhile waits for it, as
//! a video plan's preview does. The apply runs in the writer's own transaction, as the write it stands for does.
//!
//! Every estimate, a preview's or an import preview's, runs through one bound: at most [`MAX_ESTIMATES`] at once and
//! [`ESTIMATE_QUEUE`] more waiting for them. Past that a preview is rate limited and an import preview answers without
//! its estimate. An import preview whose key already has its answer starts no estimate, and one whose key is in use
//! by a request still estimating waits for that request and then replays its answer.
use super::*;
use std::{
    collections::HashMap,
    sync::Mutex,
    sync::atomic::{AtomicUsize, Ordering},
};
use sw_api::{RetentionChange, RetentionPreview};
use sw_control::{RetentionPlan, Settled};

/// How long a preview stays for its apply.
pub(crate) const PREVIEW_US: i64 = 600_000_000;
/// Previews kept or being estimated at once; beyond this a preview is rate limited.
pub(crate) const MAX_PREVIEWS: usize = 32;

/// Estimates running at once, across both routes that estimate.
pub(crate) const MAX_ESTIMATES: usize = 2;
/// Estimates waiting for one of those to finish; past this a new one is refused.
pub(crate) const ESTIMATE_QUEUE: usize = 2;

/// Previews by ID, those still estimating by principal and key, import previews estimating by principal and key, and
/// the bound every estimate runs through.
pub(crate) struct RetentionPreviews {
    entries: Mutex<HashMap<Id, Arc<Kept>>>,
    running: super::setup::Running,
    importing: super::setup::Running,
    /// Estimates admitted: running or waiting for a permit.
    admitted: AtomicUsize,
    permits: Arc<tokio::sync::Semaphore>,
}

impl Default for RetentionPreviews {
    fn default() -> Self {
        Self {
            entries: Default::default(),
            running: Default::default(),
            importing: Default::default(),
            admitted: AtomicUsize::new(0),
            permits: Arc::new(tokio::sync::Semaphore::new(MAX_ESTIMATES)),
        }
    }
}

/// An estimate's place within the bound, from [`admit`]: given back when dropped.
struct Admission(Arc<Shared>);

impl Drop for Admission {
    fn drop(&mut self) {
        self.0.retention.admitted.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A place for one more estimate, `None` when [`MAX_ESTIMATES`] run and [`ESTIMATE_QUEUE`] wait already.
fn admit(s: &Arc<Shared>) -> Option<Admission> {
    s.retention
        .admitted
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
            (n < MAX_ESTIMATES + ESTIMATE_QUEUE).then_some(n + 1)
        })
        .ok()?;
    Some(Admission(s.clone()))
}

impl Admission {
    /// The estimate of `scope`, once a permit is free, on a blocking thread that holds the permit and this place
    /// until it ends, so a request that goes away meanwhile does not free them early.
    async fn run(
        self,
        scope: sw_control::RetentionScope,
        configured: Vec<(Id, String)>,
    ) -> Result<sw_api::RetentionEstimate> {
        let permit = self
            .0
            .retention
            .permits
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| Error::Unavailable)?;
        let open = self.0.recorder.locations()?;
        let sample =
            crate::retention::recent_sample(self.0.recorder.status().ok(), sw_control::now_us()?);
        tokio::task::spawn_blocking(move || {
            let _held = (permit, &self);
            crate::test_hooks! {
                if let Some(pause) = crate::test_duration("SW_TEST_RETENTION_ESTIMATE_MS") {
                    std::thread::sleep(pause);
                }
            }
            let routes = self
                .0
                .analysis
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let reader = routes.as_ref().map(|r| r.reader.as_ref() as &_);
            crate::retention::estimate(
                &scope,
                &configured,
                &open,
                sample.as_deref(),
                reader,
                crate::retention::clean_up_now()?,
            )
        })
        .await
        .map_err(|_| Error::Unavailable)?
    }
}

/// A preview kept for its apply.
struct Kept {
    expires_us: i64,
    change: RetentionChange,
    plan: RetentionPlan,
}

fn lock<T>(m: &Mutex<T>) -> Result<std::sync::MutexGuard<'_, T>> {
    m.lock().map_err(|_| Error::Unavailable)
}

/// The preview's lifetime from now, from `SW_TEST_RETENTION_PREVIEW_MS` in test builds.
fn lifetime_us() -> i64 {
    crate::test_duration("SW_TEST_RETENTION_PREVIEW_MS").map_or(PREVIEW_US, |d| {
        i64::try_from(d.as_micros()).unwrap_or(PREVIEW_US)
    })
}

impl RetentionPreviews {
    /// The kept preview `id`, if it has not expired.
    fn get(&self, id: &Id, now: i64) -> Result<Option<(RetentionChange, RetentionPlan)>> {
        let mut entries = lock(&self.entries)?;
        entries.retain(|_, k| k.expires_us > now);
        Ok(entries.get(id).map(|k| (k.change.clone(), k.plan.clone())))
    }
}

/// How one look at a preview's key went.
enum Look {
    Done(RetentionPreview),
    Running(tokio::sync::watch::Receiver<bool>),
    Started(tokio::sync::oneshot::Receiver<Result<RetentionPreview>>),
}

/// POST /v0/retention-previews.
pub(super) async fn preview(s: Arc<Shared>, proof: Proof, input: Input) -> Result<Response> {
    let input = Arc::new(input);
    let deadline = std::time::Instant::now() + super::setup::add_wait();
    let mut ended = false;
    loop {
        if std::time::Instant::now() >= deadline {
            return Err(Error::Rule("rate_limited"));
        }
        let (s2, p2, i2) = (s.clone(), proof.clone(), input.clone());
        let look = tokio::spawn(async move { start(s2, p2, i2).await })
            .await
            .map_err(|_| Error::Unavailable)??;
        let answer = match look {
            Look::Done(answer) => answer,
            Look::Running(running) => {
                super::setup::wait_running(running, deadline, &mut ended).await?;
                continue;
            }
            Look::Started(answer) => answer.await.map_err(|_| Error::Unavailable)??,
        };
        return Ok(respond(StatusCode::CREATED, answer));
    }
}

/// Reserve the key and resolve the change in one transaction, then start the estimate; or find the stored answer, or
/// the preview already estimating with this key.
async fn start(s: Arc<Shared>, proof: Proof, input: Arc<Input>) -> Result<Look> {
    let (shared, p) = (s.clone(), proof.clone());
    let registered: super::setup::Registered = Default::default();
    let entry = registered.clone();
    let begun = s
        .database(move |c| {
            p.authorize(c, |a| {
                a.admin()?;
                let key = input.key()?;
                let principal = a.session().principal_id.clone();
                match a.replayed::<RetentionPreview>(&input.receipt(&key)?) {
                    Ok(Some(earlier)) => return Ok(Err(Look::Done(earlier))),
                    Ok(None) => {}
                    Err(Error::Rule("conflict")) => {
                        return match shared.retention.running.get(&(principal, key))? {
                            Some(running) => Ok(Err(Look::Running(running))),
                            None => Err(Error::Rule("conflict")),
                        };
                    }
                    Err(e) => return Err(e),
                }
                // Everything below refuses the whole request, so the key is released with the transaction.
                let change: RetentionChange = input.json()?;
                let plan = a.retention_plan(&change)?;
                let configured = a.footage_locations()?;
                let now = sw_control::now_us()?;
                {
                    let mut entries = lock(&shared.retention.entries)?;
                    entries.retain(|_, k| k.expires_us > now);
                    if entries.len() + shared.retention.running.len()? >= MAX_PREVIEWS {
                        return Err(Error::Rule("rate_limited"));
                    }
                }
                let admitted = admit(&shared).ok_or(Error::Rule("rate_limited"))?;
                let reservation = a.reservation(&key)?;
                let ticket = shared
                    .retention
                    .running
                    .register((principal.clone(), key.clone()))?;
                *lock(&entry)? = Some(((principal, key), ticket.token));
                Ok(Ok((
                    reservation,
                    change,
                    plan,
                    configured,
                    ticket,
                    admitted,
                )))
            })
        })
        .await;
    if begun.is_err()
        && let Some(entry) = registered.lock().ok().and_then(|mut e| e.take())
    {
        // Registered, but the reservation did not commit.
        s.retention.running.remove(&entry.0, entry.1);
    }
    let (reservation, change, plan, configured, ticket, admitted) = match begun? {
        Ok(started) => started,
        Err(look) => return Ok(look),
    };
    let registration = super::setup::Registration::new(
        s.clone(),
        |s| &s.retention.running,
        reservation.clone(),
        ticket,
    );
    let (reply, answer) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let outcome = estimate(&s, &reservation, change, plan, configured, admitted).await;
        registration.settle();
        let _ = reply.send(outcome);
    });
    Ok(Look::Started(answer))
}

/// The estimate, on a blocking thread. Afterwards the preview is kept and its key's answer stored, or, when either
/// fails or the preview expired first, nothing is kept and the key is released: storing the answer and releasing the key are one writer operation,
/// retried until it runs, so a preview never leaves its key reserved without an answer. The
/// running entry settles only after it, so a request repeated meanwhile waits for the outcome rather than finding the
/// key still reserved.
async fn estimate(
    s: &Arc<Shared>,
    reservation: &sw_control::Reservation,
    change: RetentionChange,
    plan: RetentionPlan,
    configured: Vec<(Id, String)>,
    admitted: Admission,
) -> Result<RetentionPreview> {
    let outcome = async {
        let estimate = admitted.run(plan.scope.clone(), configured).await?;
        let id: Id = uuid::Uuid::new_v4().to_string().try_into()?;
        let expires_us = sw_control::now_us()? + lifetime_us();
        // The preview exists before its key's answer is stored, so a replay that finds the answer can apply it.
        lock(&s.retention.entries)?.insert(
            id.clone(),
            Arc::new(Kept {
                expires_us,
                change,
                plan,
            }),
        );
        let answer = RetentionPreview {
            id,
            expires_us: expires_us.try_into()?,
            estimate,
        };
        Ok((answer, expires_us))
    }
    .await;
    let (answer, expires_us) = match &outcome {
        Ok((answer, expires_us)) => (Some(answer.clone()), *expires_us),
        Err(_) => (None, i64::MAX),
    };
    // The preview lives while the clock is before its expiry, as its apply finds it ([`RetentionPreviews::get`]). It
    // is checked once the settle's transaction holds the write lock, and again just before the response:
    // a preview that expired at either point is no answer, and its key is released.
    let unexpired = move || sw_control::now_us().is_ok_and(|now| now < expires_us);
    const WHAT: &str = "a retention preview";
    let mut settled =
        super::receipts::settle_while(s, WHAT, reservation, answer.clone(), unexpired).await;
    if matches!(settled, Settled::Kept) {
        // Test builds: the kept answer waits here while `fixture-answer-hold-a-retention-preview` exists.
        #[cfg(any(test, feature = "test-fixtures"))]
        super::receipts::hold(&super::receipts::hold_file(
            &s.data,
            "fixture-answer-hold",
            WHAT,
        ))
        .await;
        if !unexpired() {
            settled = super::receipts::settle_while(s, WHAT, reservation, answer, unexpired).await;
        }
    }
    match (outcome, settled) {
        (Ok((answer, _)), Settled::Kept) => Ok(answer),
        (Ok((answer, _)), settled) => {
            // An answer its key couldn't replay, or one that expired, is no answer: the preview goes, and the key is
            // already released.
            if let Ok(mut entries) = lock(&s.retention.entries) {
                entries.remove(&answer.id);
            }
            Err(match settled {
                Settled::Refused(e) => e,
                Settled::Kept | Settled::Released | Settled::Lost => Error::Unavailable,
            })
        }
        (Err(e), _) => Err(e),
    }
}

/// POST /v0/retention-previews/{id}/apply, in the writer's transaction: the change through the write it stands for.
pub(super) fn apply(s: &Shared, i: &Input, a: &mut Authorized<'_>, raw: &str) -> Result<Response> {
    let id = Id::try_from(raw.to_owned()).map_err(|_| Error::Rule("malformed"))?;
    let preview = s.retention.get(&id, sw_control::now_us()?)?;
    let items = a.retention_apply(
        preview.as_ref().map(|(change, plan)| (change, plan)),
        i.receipt(&i.key()?)?,
    )?;
    Ok(Json(items).into_response())
}

/// POST /v0/config/import-preview, with the retention estimate of the change the file makes: estimated first,
/// with nothing held, then the preview in the writer's transaction as before. An estimate that fails or finds the bound
/// full leaves the answer without one rather than refusing the preview. A key that already has its answer starts no
/// estimate (the preview replays it), and a request with a key whose estimate is still running waits for it, even when
/// the request that started it has gone.
pub(super) async fn import_preview(s: Arc<Shared>, proof: Proof, input: Input) -> Result<Response> {
    // The credential before anything about the request is judged, as on every route.
    let (p, path, method) = (
        proof.clone(),
        input.uri.path().to_owned(),
        input.method.clone(),
    );
    let principal = s
        .read(move |c| {
            p.read_only(c, |a| {
                route_allowed(a, &path, &method)?;
                Ok(a.session().principal_id.clone())
            })
        })
        .await?;
    let condition = precondition(&input.headers)?;
    let text = super::resources::toml_body(&input)?.to_owned();
    let key = input.key()?;
    let deadline = std::time::Instant::now() + super::setup::add_wait();
    let mut ended = false;
    // Held until the preview is written, so a request with the same key meanwhile waits for its answer.
    let claimed = loop {
        match s
            .retention
            .importing
            .claim((principal.clone(), key.clone()))?
        {
            Ok(ticket) => break Claimed(s.clone(), (principal.clone(), key.clone()), ticket),
            Err(running) => super::setup::wait_running(running, deadline, &mut ended).await?,
        }
    };
    // From here one task owns the claim, the estimate and the write, so a client that goes away meanwhile frees
    // nothing: the key stays claimed until the answer is kept or the preview refused.
    let work = async move {
        let (p, k) = (proof.clone(), key.clone());
        let settled = s.read(move |c| p.read_only(c, |a| a.settled(&k))).await?;
        let retention = if settled {
            None
        } else {
            match import(&s, &proof, condition, text.clone()).await {
                Ok(estimate) => estimate,
                Err(e @ (Error::Rule("forbidden") | Error::Rule("unauthenticated"))) => {
                    return Err(e);
                }
                Err(error) => {
                    eprintln!("an import preview's retention estimate failed: {error:?}");
                    None
                }
            }
        };
        let shared = s.clone();
        let written = s
            .database(move |c| {
                proof.authorize(c, |a| {
                    route_allowed(a, input.uri.path(), &input.method)?;
                    let preview = a.import_preview(
                        condition,
                        &text,
                        input.receipt(&key)?,
                        |a, id| crate::removal::removal_hold(a, &shared.recorder, id),
                        retention,
                    )?;
                    Ok(Json(preview).into_response())
                })
            })
            .await;
        drop(claimed);
        written
    };
    tokio::spawn(work).await.map_err(|_| Error::Unavailable)?
}

/// An import preview's claim on its key while it estimates and writes; dropping it lets requests waiting on the key
/// look again.
struct Claimed(Arc<Shared>, (Id, Id), super::setup::Ticket);

impl Drop for Claimed {
    fn drop(&mut self) {
        self.0.retention.importing.remove(&self.1, self.2.token);
        self.2.done.send_replace(true);
    }
}

/// The estimate of an import (POST /config/import-preview): the change from the configuration at `condition` to the
/// file `text`, estimated as a retention preview is. `None` when the preview will refuse the file itself, or when the
/// bound on estimates is full.
pub(super) async fn import(
    s: &Arc<Shared>,
    proof: &Proof,
    condition: Condition,
    text: String,
) -> Result<Option<sw_api::RetentionEstimate>> {
    let p = proof.clone();
    let planned = s
        .read(move |c| {
            p.read_only(c, |a| {
                let scope = a.import_retention_scope(condition, &text)?;
                Ok(scope.map(|scope| (scope, a.footage_locations())))
            })
        })
        .await?;
    let Some((scope, configured)) = planned else {
        return Ok(None);
    };
    let configured = configured?;
    let Some(admitted) = admit(s) else {
        eprintln!(
            "an import preview answered without its retention estimate: estimates are at their bound"
        );
        return Ok(None);
    };
    Ok(Some(admitted.run(scope, configured).await?))
}
