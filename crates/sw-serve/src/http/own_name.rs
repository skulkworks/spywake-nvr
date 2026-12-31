//! The settings page's chosen spywake.me name. Administrators only (`route_allowed`).
use super::*;

pub(super) const PATH: &str = "/v0/own-name";
const CHECK: &str = "/v0/own-name/check";

pub(super) fn routes() -> Router<Arc<Shared>> {
    Router::new()
        .route(PATH, get(handle).put(handle).delete(handle))
        .route(CHECK, post(handle))
}

pub(super) fn handles(path: &str) -> bool {
    matches!(path, PATH | CHECK)
}

fn answer(s: &Shared) -> Result<Response> {
    let status = s.remote.own_status()?;
    let version = u64::from(status.version).to_string();
    Ok(([("x-resource-version", version)], Json(status)).into_response())
}

/// GET, which first finds out whether there is such a thing.
pub(super) async fn read(s: Arc<Shared>, proof: Proof) -> Result<Response> {
    let person = !matches!(proof.peer, Peer::Owner);
    s.read(move |c| proof.read_only(c, |a| a.admin())).await?;
    // Not for the programs on this computer that look every few seconds.
    if person {
        s.remote.look_own().await;
    }
    answer(&s)
}

/// Whether a name can be had, and PUT and DELETE. They wait for our service.
pub(super) async fn write(s: Arc<Shared>, proof: Proof, input: Input) -> Result<Response> {
    s.read(move |c| proof.read_only(c, |a| a.admin())).await?;
    if input.uri.path() == CHECK {
        let wanted: sw_api::PutOwnName = input.json()?;
        return Ok(Json(s.remote.check_own(&wanted.name).await?).into_response());
    }
    let condition = precondition(&input.headers)?;
    let wanted: Option<sw_api::PutOwnName> = match input.method {
        Method::PUT => Some(input.json()?),
        _ => None,
    };
    // In a task of its own: a page that goes away meanwhile doesn't leave a name taken that nobody knows of.
    tokio::spawn(async move {
        match wanted {
            Some(wanted) => s.remote.choose_own(&wanted.name, condition).await?,
            None => s.remote.give_up_own(condition).await?,
        }
        answer(&s)
    })
    .await
    .map_err(|_| Error::Unavailable)?
}
