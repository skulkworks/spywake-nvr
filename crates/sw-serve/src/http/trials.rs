//! Trying a change on a day that has been: POST /trials and its reads. What is
//! worked out comes from the server through [`TrialMaker`]; here are who may ask, one at a time, and what is kept.
//!
//! A trial writes nothing anywhere. Its result is kept in memory only, for a day at most, and only these routes read it, so
//! none of its events can be in another answer, in the event stream or in an alert. One is worked out at a time, with a
//! read connection of its own: live detection, the recorder and the store's writer never wait for one.
//!
//! One that looks at the day's video goes on after its answer ([`VideoCheck`]): reads ask it how it is, and it is cancelled
//! when its trial is forgotten: deleted, replaced, or a day old.
use super::*;
use crate::analysis::{get_routes, map_store_error, time_us_clamped};
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};
use sw_analysis_store::StoreReader;
use sw_api::{
    NewTrial, Trial, TrialCheck, TrialCheckState, TrialEvent, TrialEvents, TrialEventsQuery,
    TrialVerdict,
};
use uuid::Uuid;

/// How long a result is kept.
const KEPT_FOR: Duration = Duration::from_secs(24 * 3600);
/// Results kept at once: the oldest goes first.
const KEPT: usize = 32;
/// Longest wait for the one being worked out.
const TURN_WAIT: Duration = Duration::from_secs(10);
const DEFAULT_LIMIT: u16 = 50;
const MAX_LIMIT: u16 = 200;

/// An event or alert of a trial, as it is kept.
#[derive(Clone, Debug, PartialEq)]
pub struct Tried {
    /// What the change does to it.
    pub verdict: TrialVerdict,
    /// The event's start, or the moment the alert is about.
    pub at_us: i64,
    /// The event's end, or the same moment.
    pub end_us: i64,
    /// The camera.
    pub camera: Id,
    /// The classes recognised in it.
    pub classes: Vec<u16>,
    /// The stored event it is.
    pub stored: Option<Uuid>,
    /// Its picture, when a look at the video found it and it isn't stored ([`VideoCheck::picture`]).
    pub picture: Option<Uuid>,
}

/// What a trial came to.
pub struct TrialResult {
    /// The answer.
    pub trial: Trial,
    /// Its events or alerts, in time order.
    pub events: Vec<Tried>,
    /// The look at the day's video that goes on, when there is one: what it says now stands in place of the rest of this.
    pub check: Option<Arc<dyn VideoCheck>>,
}

/// A look at a day's video under way, or finished.
pub trait VideoCheck: Send + Sync {
    /// The answer as it is now.
    fn now(&self) -> Result<Arc<TrialResult>>;
    /// Pauses it, or lets it go on.
    fn pause(&self, paused: bool);
    /// Ends it for good; its results may go.
    fn cancel(&self);
    /// The WebP picture of an event it found.
    fn picture(&self, id: Uuid) -> Option<Arc<Vec<u8>>>;
}

/// The work of a trial, once everything it needs of the configuration has been read.
pub type TrialWork = Box<dyn FnOnce(&StoreReader, Id) -> Result<TrialResult> + Send>;

/// A trial about to be worked out.
pub struct Prepared {
    /// The name of what is tried: a newer trial of the same takes its place.
    pub about: String,
    /// For one that looks at the video, everything its answer depends on: asked for again with the same, the look there is
    /// goes on and its trial is the answer.
    pub same: Option<String>,
    /// The work.
    pub work: TrialWork,
}

/// Works trials out. The server installs one with [`crate::Server::set_trials`].
pub trait TrialMaker: Send + Sync {
    /// Checks the change as saving it would and reads the settings it is compared with, in a transaction that only
    /// reads.
    fn prepare(&self, a: &mut Authorized<'_>, new: &NewTrial) -> Result<Prepared>;
    /// Whether it can look at a day's video.
    fn checks(&self) -> bool;
}

struct Kept {
    made: Instant,
    /// Who asked, and what about.
    of: (Id, String),
    same: Option<String>,
    result: Arc<TrialResult>,
}

impl Drop for Kept {
    fn drop(&mut self) {
        if let Some(check) = &self.result.check {
            check.cancel();
        }
    }
}

/// The trials' state.
pub(crate) struct Trials {
    pub(crate) maker: std::sync::RwLock<Option<Arc<dyn TrialMaker>>>,
    kept: Mutex<Vec<(Id, Kept)>>,
    /// The newest trial asked for by each device about each thing, so one overtaken while it waited isn't worked out.
    newest: Mutex<HashMap<(Id, String), Id>>,
    turn: Arc<tokio::sync::Semaphore>,
}

impl Trials {
    pub(crate) fn new() -> Trials {
        Trials {
            maker: Default::default(),
            kept: Default::default(),
            newest: Default::default(),
            turn: Arc::new(tokio::sync::Semaphore::new(1)),
        }
    }

    /// Whether the server can work one out.
    pub(crate) fn available(&self) -> bool {
        self.maker
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    /// Whether it can look at a day's video.
    pub(crate) fn checks(&self) -> bool {
        let maker = self.maker.read().unwrap_or_else(|e| e.into_inner());
        maker.as_ref().is_some_and(|m| m.checks())
    }

    fn overtaken(&self, of: &(Id, String), id: &Id) -> bool {
        let newest = self.newest.lock().unwrap_or_else(|e| e.into_inner());
        newest.get(of) != Some(id)
    }

    /// The trial that looks, or has looked, at the video for the same question.
    fn looking(&self, of: &(Id, String), same: &Option<String>) -> Option<Id> {
        let kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        let found = kept.iter().find(|(_, k)| {
            same.is_some() && k.of == *of && k.same == *same && k.made.elapsed() < KEPT_FOR
        });
        found.map(|(id, _)| id.clone())
    }

    /// Works one out and keeps it in one go. A request can be given up at any moment, and a look at the video nobody can
    /// find any more couldn't be ended either. The one before about the same thing goes first when it looks at the video:
    /// nobody waits for its answer now, and it has the place the new one needs.
    fn make(
        &self,
        id: Id,
        of: (Id, String),
        same: Option<String>,
        work: impl FnOnce(Id) -> Result<TrialResult>,
    ) -> Result<Arc<TrialResult>> {
        if same.is_some() {
            let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
            kept.retain(|(_, k)| k.of != of);
        }
        let result = Arc::new(work(id.clone())?);
        self.keep(id, of, same, result.clone());
        Ok(result)
    }

    fn keep(&self, id: Id, of: (Id, String), same: Option<String>, result: Arc<TrialResult>) {
        let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        kept.retain(|(_, k)| k.of != of && k.made.elapsed() < KEPT_FOR);
        if kept.len() >= KEPT {
            // One that was only worked out can be asked for again in a moment; a look at the video took an hour.
            let place = kept.iter().position(|(_, k)| k.result.check.is_none());
            kept.remove(place.unwrap_or(0));
        }
        let made = Instant::now();
        let one = Kept {
            made,
            of,
            same,
            result,
        };
        kept.push((id, one));
    }

    /// The kept result; one that isn't is forgotten, as far as anyone can tell.
    fn find(&self, id: &Id) -> Result<Arc<TrialResult>> {
        let kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        kept.iter()
            .find(|(i, k)| i == id && k.made.elapsed() < KEPT_FOR)
            .map(|(_, k)| k.result.clone())
            .ok_or(Error::Rule("expired"))
    }

    fn forget(&self, id: &Id) -> Result<()> {
        let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        let place = kept.iter().position(|(i, _)| i == id);
        kept.remove(place.ok_or(Error::Rule("expired"))?);
        Ok(())
    }
}

/// POST /v0/trials.
pub(super) async fn start(s: Arc<Shared>, proof: Proof, input: Input) -> Result<Response> {
    let maker = s
        .trials
        .maker
        .read()
        .map_err(|_| Error::Unavailable)?
        .clone();
    let (principal, prepared) = s
        .read(move |c| {
            proof.read_only(c, |a| {
                a.admin()?;
                // The key is checked as every POST's; a trial changes nothing, so the same key simply works it out again.
                input.key()?;
                let new: NewTrial = input.json()?;
                let maker = maker.ok_or(Error::Unavailable)?;
                let prepared = maker.prepare(a, &new)?;
                Ok((a.session().principal_id.clone(), prepared))
            })
        })
        .await?;
    let Prepared { about, same, work } = prepared;
    let id: Id = Uuid::new_v4().to_string().try_into()?;
    let of = (principal, about);
    if let Some(there) = s.trials.looking(&of, &same) {
        let result = now(&s, &there).await?;
        let ended =
            |c: &TrialCheck| matches!(c.state, TrialCheckState::Failed | TrialCheckState::Stopped);
        if !result.trial.check.as_ref().is_some_and(ended) {
            return Ok(Json(&result.trial).into_response());
        }
    }
    {
        let mut newest = s.trials.newest.lock().map_err(|_| Error::Unavailable)?;
        // Only what is being waited for matters: the map never grows with what was asked long ago.
        if newest.len() >= 4 * KEPT {
            newest.clear();
        }
        newest.insert(of.clone(), id.clone());
    }
    let turn = tokio::time::timeout(TURN_WAIT, s.trials.turn.clone().acquire_owned())
        .await
        .map_err(|_| Error::Rule("rate_limited"))?
        .map_err(|_| Error::Unavailable)?;
    if s.trials.overtaken(&of, &id) {
        return Err(Error::Rule("conflict"));
    }
    let routes = get_routes(&s)?;
    let shared = s.clone();
    let result = tokio::task::spawn_blocking(move || {
        // Held by the work, which goes on when the request is given up.
        let _turn = turn;
        let reader = (routes.reader)().map_err(map_store_error)?;
        let work = |id| work(&reader, id);
        shared.trials.make(id, of, same, work)
    })
    .await
    .map_err(|_| Error::Unavailable)??;
    Ok(Json(&result.trial).into_response())
}

/// What a trial says now.
async fn now(s: &Arc<Shared>, id: &Id) -> Result<Arc<TrialResult>> {
    let result = s.trials.find(id)?;
    match result.check.clone() {
        Some(check) => s.run_read(move || check.now()).await,
        None => Ok(result),
    }
}

/// PUT /v0/trials/{id}/paused and DELETE /v0/trials/{id}.
pub(super) async fn change(
    s: Arc<Shared>,
    proof: Proof,
    input: Input,
    rest: &str,
) -> Result<Response> {
    let delete = input.method == Method::DELETE;
    let raw = if delete {
        rest
    } else {
        rest.strip_suffix("/paused")
            .ok_or(Error::Rule("not_found"))?
    };
    let raw = raw.to_owned();
    let (id, paused) = s
        .read(move |c| {
            proof.read_only(c, |a| {
                a.admin()?;
                input.key()?;
                let id = Id::try_from(raw).map_err(|_| Error::Rule("malformed"))?;
                let paused = if delete { false } else { input.json()? };
                Ok((id, paused))
            })
        })
        .await?;
    if delete {
        s.trials.forget(&id)?;
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    let result = s.trials.find(&id)?;
    let check = result.check.as_ref().ok_or(Error::Rule("conflict"))?;
    check.pause(paused);
    Ok(Json(&now(&s, &id).await?.trial).into_response())
}

/// GET /v0/trials/{id}/pictures/{picture}.
fn picture(s: &Shared, id: &Id, raw: &str) -> Result<Response> {
    let picture = Uuid::parse_str(raw).map_err(|_| Error::Rule("malformed"))?;
    let result = s.trials.find(id)?;
    let check = result.check.as_ref().ok_or(Error::Rule("not_found"))?;
    let bytes = check.picture(picture).ok_or(Error::Rule("not_found"))?;
    let headers = [
        ("content-type", "image/webp"),
        ("cache-control", "no-store"),
    ];
    Ok((headers, bytes.to_vec()).into_response())
}

/// GET /v0/trials/{id}, GET /v0/trials/{id}/events and GET /v0/trials/{id}/pictures/{picture}.
pub(super) async fn read(
    s: Arc<Shared>,
    proof: Proof,
    input: Input,
    rest: &str,
) -> Result<Response> {
    s.read(move |c| proof.read_only(c, |a| a.admin())).await?;
    if let Some((raw, name)) = rest.split_once("/pictures/") {
        let id = Id::try_from(raw.to_owned()).map_err(|_| Error::Rule("malformed"))?;
        return picture(&s, &id, name);
    }
    let (raw, events) = match rest.strip_suffix("/events") {
        Some(raw) => (raw, true),
        None => (rest, false),
    };
    let id = Id::try_from(raw.to_owned()).map_err(|_| Error::Rule("malformed"))?;
    if !events {
        return Ok(Json(&now(&s, &id).await?.trial).into_response());
    }
    let q: TrialEventsQuery = serde_urlencoded::from_str(input.uri.query().unwrap_or(""))
        .map_err(|_| Error::Rule("malformed"))?;
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(Error::Rule("invalid_value"));
    }
    let result = now(&s, &id).await?;
    let routes = get_routes(&s)?;
    let page = s
        .run_read(move || {
            let from = q.from.unwrap_or(0);
            let wanted = |e: &&Tried| q.verdict.is_none_or(|v| v == e.verdict);
            let mut found = result
                .events
                .iter()
                .filter(wanted)
                .skip(usize::try_from(from).unwrap_or(usize::MAX));
            let page: Vec<&Tried> = found.by_ref().take(usize::from(limit)).collect();
            let reader = (routes.reader)().map_err(map_store_error)?;
            let items = page
                .into_iter()
                .map(|e| {
                    let stored = match e.stored {
                        Some(id) => reader.incident(id).map_err(map_store_error)?,
                        None => None,
                    };
                    Ok(TrialEvent {
                        verdict: e.verdict,
                        at_us: time_us_clamped(e.at_us),
                        end_us: time_us_clamped(e.end_us),
                        camera_id: e.camera.clone(),
                        classes: e.classes.clone(),
                        incident: stored.as_ref().map(crate::incident_to_api),
                        picture: e.picture.map(|p| p.to_string().try_into()).transpose()?,
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            Ok(TrialEvents {
                items,
                next: found.next().map(|_| from.saturating_add(u32::from(limit))),
            })
        })
        .await?;
    Ok(Json(page).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[derive(Default)]
    struct Look(AtomicBool);

    impl VideoCheck for Look {
        fn now(&self) -> Result<Arc<TrialResult>> {
            Err(Error::Unavailable)
        }
        fn pause(&self, _paused: bool) {}
        fn cancel(&self) {
            self.0.store(true, Ordering::Release);
        }
        fn picture(&self, _id: Uuid) -> Option<Arc<Vec<u8>>> {
            None
        }
    }

    fn id() -> Id {
        Uuid::new_v4().to_string().try_into().unwrap()
    }

    #[test]
    fn a_look_can_always_be_found_and_a_new_one_ends_the_one_before_first() {
        let trials = Trials::new();
        let of = (id(), "video of a mask".to_owned());
        let answer = |check: &Arc<Look>| {
            let trial = serde_json::json!({"id":id(),"day":"2026-12-27","start_us":0,"end_us":1,"oldest_day":null,"camera_ids":[],"counted":"events","before":0,"after":0,"stays":0,"goes":0,"new":0,"unsure":0,"also":null,"rules":[],"dots":[],"unknown":[],"changed":null,"uncovered":false,"stays_unsure":false,"check":null});
            Ok(TrialResult {
                trial: serde_json::from_value(trial).unwrap(),
                events: vec![],
                check: Some(check.clone()),
            })
        };
        let (first, second) = (Arc::new(Look::default()), Arc::new(Look::default()));
        // The request was given up meanwhile: nobody takes the answer.
        let made = trials.make(id(), of.clone(), Some("a".into()), |_| answer(&first));
        drop(made);
        assert!(trials.looking(&of, &Some("a".into())).is_some());
        assert!(!first.0.load(Ordering::Acquire));
        let ended = |_| {
            assert!(first.0.load(Ordering::Acquire), "its place is free");
            answer(&second)
        };
        trials
            .make(id(), of.clone(), Some("b".into()), ended)
            .ok()
            .unwrap();
        assert!(trials.looking(&of, &Some("a".into())).is_none());
        assert!(!second.0.load(Ordering::Acquire));
    }
}
