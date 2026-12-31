//! The settings page's Spywake+ key. Administrators only (`route_allowed`).
use super::*;

pub(super) const PATH: &str = "/v0/plus";

pub(super) fn routes() -> Router<Arc<Shared>> {
    Router::new().route(PATH, get(handle).put(handle).delete(handle))
}

fn answer(s: &Shared) -> Result<Response> {
    let status = s.plus.status()?;
    let version = u64::from(status.version).to_string();
    Ok(([("x-resource-version", version)], Json(status)).into_response())
}

/// GET, which first finds out whether there is such a thing.
pub(super) async fn read(s: Arc<Shared>, proof: Proof) -> Result<Response> {
    s.read(move |c| proof.read_only(c, |a| a.admin())).await?;
    s.plus.look(&s.remote).await;
    answer(&s)
}

/// PUT and DELETE, which wait for our service.
pub(super) async fn write(s: Arc<Shared>, proof: Proof, input: Input) -> Result<Response> {
    s.read(move |c| proof.read_only(c, |a| a.admin())).await?;
    let condition = precondition(&input.headers)?;
    let change = match input.method {
        Method::PUT => Some(input.json()?),
        _ => None,
    };
    // In a task of its own: a page that goes away meanwhile doesn't leave a seat taken and the key unsaved.
    tokio::spawn(async move {
        match change {
            Some(change) => s.plus.enter(&s.remote, change, condition).await?,
            None => s.plus.remove(&s.remote, condition).await?,
        }
        answer(&s)
    })
    .await
    .map_err(|_| Error::Unavailable)?
}
