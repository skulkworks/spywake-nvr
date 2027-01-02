//! Clips sent with a link: making one, how they stand, and ending one. Who may is checked in the clip's own first read.
use super::*;
use crate::clip_links::{Refusal, limited};
use sw_api::{ClipLink, ClipLinks, NewClipLink};

pub(super) const PATH: &str = "/v0/clip-links";
const ONE: &str = "/v0/clip-links/{id}";

pub(super) fn routes() -> Router<Arc<Shared>> {
    Router::new()
        .route(PATH, get(handle).post(handle))
        .route(ONE, get(handle).delete(handle))
}

pub(super) fn handles(path: &str) -> bool {
    path == PATH || path.starts_with("/v0/clip-links/")
}

/// Somebody's own device, not a key and not a visitor to a demo. Links of one's own stay in sight when the right to make
/// more of them is taken away.
pub(super) fn allowed(a: &Authorized<'_>) -> Result<()> {
    match matches!(a.session().kind, PrincipalKind::Device) && !a.visiting() {
        true => Ok(()),
        false => Err(Error::Rule("forbidden")),
    }
}

/// The links the caller sees, as they stand.
async fn seen(s: &Arc<Shared>, proof: &Proof) -> Result<Vec<ClipLink>> {
    let (shared, proof) = (s.clone(), proof.clone());
    s.read(move |c| {
        proof.read_only(c, |a| {
            allowed(a)?;
            shared.clip_links.seen_by(a, &shared.remote)
        })
    })
    .await
}

async fn one(s: &Arc<Shared>, proof: &Proof, id: &Id) -> Result<ClipLink> {
    let links = seen(s, proof).await?;
    let found = links.into_iter().find(|link| link.id == *id);
    found.ok_or(Error::Rule("not_found"))
}

pub(super) async fn answer(s: Arc<Shared>, proof: Proof, input: Input) -> Result<Response> {
    let auth = proof.clone();
    let (user, admin) = s
        .read(move |c| {
            auth.read_only(c, |a| {
                allowed(a)?;
                Ok((a.session().user_id.clone(), a.admin().is_ok()))
            })
        })
        .await?;
    let raw = input.uri.path().strip_prefix(PATH).unwrap_or_default();
    let id = raw.strip_prefix('/').map(|raw| {
        let id = Id::try_from(raw.to_owned());
        id.map_err(|_| Error::Rule("malformed"))
    });
    match (&input.method, id.transpose()?) {
        (&Method::GET, None) => {
            s.clip_links.look(&s).await;
            let links = seen(&s, &proof).await?;
            Ok(Json(ClipLinks { links }).into_response())
        }
        (&Method::GET, Some(id)) => {
            s.clip_links.look(&s).await;
            Ok(Json(one(&s, &proof, &id).await?).into_response())
        }
        (&Method::POST, None) => {
            let (new, key): (NewClipLink, Id) = (input.json()?, input.key()?);
            match s.clip_links.create(&s, proof.clone(), new, key).await {
                Ok(id) => Ok(respond(StatusCode::ACCEPTED, one(&s, &proof, &id).await?)),
                Err(Refusal::Error(error)) => Err(error),
                // The part before the change, [start_us, at_us), can be sent.
                Err(Refusal::FormatChange(at_us)) => {
                    let mut refused = error(Error::Rule("format_change"));
                    let headers = refused.headers_mut();
                    headers.insert("x-format-change-us", at_us.into());
                    Ok(refused)
                }
                Err(Refusal::Limit(limit)) => {
                    let (error, body) = limited(limit);
                    Ok(refusal(error, Some(body)))
                }
            }
        }
        (&Method::DELETE, Some(id)) => {
            // In a task of its own: a page that goes away meanwhile doesn't leave a link that is half ended.
            tokio::spawn(async move {
                let user = (!admin).then_some(&user);
                s.clip_links.end(&s, user, &id).await?;
                Ok(StatusCode::NO_CONTENT.into_response())
            })
            .await
            .map_err(|_| Error::Unavailable)?
        }
        _ => Err(Error::Rule("not_found")),
    }
}
