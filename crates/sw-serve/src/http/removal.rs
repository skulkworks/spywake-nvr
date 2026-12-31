//! GET /cameras/{id}/removal and POST /cameras/{id}/remove. The count reads each
//! open location's index and the analysis store at the request; the removal is one configuration transaction, taken
//! with every notification channel's request gate, after which the pruner and the analysis sweep delete the data.
use super::*;
use crate::removal::{analysis_figures, count as count_of, footage_left, measure_within};
use sw_api::RemovalCount;

/// Who asks: a request with its credential, or the server's owner (the CLI, through the running server).
#[derive(Clone)]
pub(crate) enum Caller {
    Request(Proof),
    Owner,
}

impl Caller {
    fn read_only<T>(
        &self,
        c: &mut Control,
        f: impl FnOnce(&mut Authorized<'_>) -> Result<T>,
    ) -> Result<T> {
        match self {
            Caller::Request(proof) => proof.read_only(c, f),
            Caller::Owner => c.read(Credential::Owner, "unix", f),
        }
    }
    fn authorize<T>(
        &self,
        c: &mut Control,
        f: impl FnOnce(&mut Authorized<'_>) -> Result<T>,
    ) -> Result<T> {
        match self {
            Caller::Request(proof) => proof.authorize(c, f),
            Caller::Owner => c.authorized(Credential::Owner, "unix", f),
        }
    }
}

/// GET /cameras/{id}/removal: what removing the camera would delete, counted now. Admin only.
pub(super) async fn count(s: Arc<Shared>, proof: Proof, raw: &str) -> Result<Response> {
    let id = path_id(&s, &proof, raw).await?;
    Ok(Json(count_for(&s, Caller::Request(proof), id).await?).into_response())
}

/// The count, for any caller.
pub(crate) async fn count_for(s: &Arc<Shared>, caller: Caller, id: Id) -> Result<RemovalCount> {
    let subject = id.clone();
    let (archive, rules, configured) = s
        .read(move |c| {
            caller.read_only(c, |a| {
                let (_, archive, rules) = a.removal_subject(&subject)?;
                Ok((archive, rules, a.footage_locations()?))
            })
        })
        .await?;
    let open = s.recorder.locations()?;
    let figures = measure_within(configured, open, archive).await;
    let shared = s.clone();
    tokio::task::spawn_blocking(move || {
        count_of(&figures, analysis_figures(&shared, &id).as_ref(), rules)
    })
    .await
    .map_err(|_| Error::Unavailable)?
}

/// POST /cameras/{id}/remove, in a task of its own, so a client that goes away cannot leave the notification gates
/// taken or the removal half done.
pub(super) async fn remove(
    s: Arc<Shared>,
    proof: Proof,
    input: Input,
    raw: &str,
) -> Result<Response> {
    let raw = raw.to_owned();
    tokio::spawn(async move {
        let id = path_id(&s, &proof, &raw).await?;
        // Admin first: a caller who may not remove learns nothing from the rest of the request.
        let checking = proof.clone();
        s.read(move |c| checking.read_only(c, |a| a.admin()))
            .await?;
        if !input.body.is_empty() {
            return Err(Error::Rule("malformed"));
        }
        // Read now, judged later: a retry of a committed removal replays its receipt whatever the If-Match says.
        let condition = precondition(&input.headers);
        let key = input.key()?;
        let request = Request {
            key,
            target: input
                .uri
                .path_and_query()
                .map_or_else(|| input.uri.path().to_owned(), |p| p.as_str().to_owned()),
            content_type: field(&input.headers, "content-type")?
                .unwrap_or("")
                .to_owned(),
        };
        let removed = remove_for(&s, Caller::Request(proof), id, condition, request).await?;
        Ok(Json(removed).into_response())
    })
    .await
    .map_err(|_| Error::Unavailable)?
}

/// What the removal's receipt is keyed by: the Idempotency-Key and the request it came with (an empty body).
pub(crate) struct Request {
    pub(crate) key: Id,
    pub(crate) target: String,
    pub(crate) content_type: String,
}

impl Request {
    fn receipt(&self) -> Receipt<'_> {
        Receipt {
            key: &self.key,
            method: "POST",
            target: &self.target,
            content_type: &self.content_type,
            body: b"",
        }
    }
}

/// The removal, for any caller: what the `removal` entry starts from is counted, every channel's
/// request gate is taken, and the transaction commits; the gates are let go after it.
pub(crate) async fn remove_for(
    s: &Arc<Shared>,
    caller: Caller,
    id: Id,
    condition: Result<Condition>,
    request: Request,
) -> Result<sw_api::Removed> {
    let condition = match condition {
        Ok(condition) => condition,
        // A missing or malformed If-Match still replays a committed removal: the receipt is found by its key before
        // the header is judged. Without one the header's refusal stands, and the lookup's reservation of the key
        // is rolled back with it. Admin is checked in the same transaction as the lookup, as `remove_camera` does
        // on the valid-header path.
        Err(refused) => {
            return s
                .database(move |c| {
                    caller.authorize(c, |a| {
                        a.admin()?;
                        match a.replayed(&request.receipt())? {
                            Some(done) => Ok(done),
                            None => Err(refused),
                        }
                    })
                })
                .await;
        }
    };
    let checking = caller.clone();
    let subject = id.clone();
    // A camera already removed or unknown has nothing to count: the transaction replays the receipt of a committed
    // removal, or refuses.
    let measured = s
        .read(move |c| {
            checking.read_only(c, |a| match a.removal_subject(&subject) {
                Ok((_, archive, _)) => Ok(Some((archive, a.footage_locations()?))),
                Err(Error::Rule("not_found")) => Ok(None),
                Err(error) => Err(error),
            })
        })
        .await?;
    let footage = match measured {
        Some((archive, configured)) => {
            let open = s.recorder.locations()?;
            footage_left(&measure_within(configured, open, archive).await)?
        }
        None => footage_left(&[])?,
    };
    let hook = s
        .camera_removal
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let guard = match hook {
        Some(hook) => Some(hook().await),
        None => None,
    };
    let removed = s
        .database(move |c| {
            caller.authorize(c, |a| {
                a.remove_camera(&id, condition, Some(request.receipt()), footage)
            })
        })
        .await;
    if let Some(guard) = guard {
        guard.removed();
    }
    let removed = removed?;
    // The tombstone fences every socket: each rechecks its cameras now.
    s.recorder.changed();
    Ok(removed)
}
