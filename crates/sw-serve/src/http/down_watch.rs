//! The settings page's email when this server is down. Administrators only (`route_allowed`).
use super::*;

pub(super) const PATH: &str = "/v0/down-watch";

pub(super) fn routes() -> Router<Arc<Shared>> {
    Router::new().route(PATH, get(handle).put(handle))
}

fn answer(s: &Shared) -> Result<Response> {
    let status = s.down_watch.status()?;
    let version = u64::from(status.version).to_string();
    Ok(([("x-resource-version", version)], Json(status)).into_response())
}

/// GET, which first finds out whether there is such a thing and how the addresses stand.
pub(super) async fn read(s: Arc<Shared>, proof: Proof) -> Result<Response> {
    s.read(move |c| proof.read_only(c, |a| a.admin())).await?;
    s.down_watch.look(&s.remote).await;
    answer(&s)
}

/// PUT, which waits for our service.
pub(super) async fn write(s: Arc<Shared>, proof: Proof, input: Input) -> Result<Response> {
    s.read(move |c| proof.read_only(c, |a| a.admin())).await?;
    let condition = precondition(&input.headers)?;
    let change = input.json()?;
    // In a task of its own: a page that goes away meanwhile doesn't leave the service with something this server doesn't know.
    tokio::spawn(async move {
        let about = crate::down_watch::about(&s);
        s.down_watch
            .change(&s.remote, about, change, condition)
            .await?;
        answer(&s)
    })
    .await
    .map_err(|_| Error::Unavailable)?
}
