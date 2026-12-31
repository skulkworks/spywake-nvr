//! Look again: /reruns, for admins. The work and its notes are the server's
//! ([`RerunMaker`]); here is only who may ask.
use super::*;
use sw_api::{NewRerun, Rerun, RerunVideo, RerunVideoQuery, Reruns};

/// Something to work out or do once what it needs of the configuration has been read.
pub type Later<T> = Box<dyn FnOnce() -> Result<T> + Send>;

/// Looks again at kept video. The server installs one with [`crate::Server::set_reruns`].
pub trait RerunMaker: Send + Sync {
    /// The days with video of `camera`, or of every one.
    fn video(&self, a: &mut Authorized<'_>, camera: Option<&Id>) -> Result<Later<RerunVideo>>;
    /// Begins one, behind those there are. The same asked for again while it goes on is the one there is.
    fn start(&self, a: &mut Authorized<'_>, new: &NewRerun) -> Result<Later<Rerun>>;
    /// Every one there is, and one to offer.
    fn all(&self) -> Result<Reruns>;
    /// Pauses one, or lets it go on.
    fn pause(&self, id: &Id, paused: bool) -> Result<Rerun>;
    /// Ends one; what it added stays.
    fn stop(&self, id: &Id) -> Result<Rerun>;
    /// Ends one and takes away what it added.
    fn take_away(&self, id: &Id) -> Result<()>;
    /// Doesn't offer one with `model` any more.
    fn decline(&self, model: &str) -> Result<()>;
}

/// Every request under /v0/reruns, `rest` being what follows that.
pub(super) async fn answer(
    s: Arc<Shared>,
    proof: Proof,
    input: Input,
    rest: &str,
) -> Result<Response> {
    let maker = s.reruns.read().map_err(|_| Error::Unavailable)?.clone();
    let id = |raw: &str| Id::try_from(raw.to_owned()).map_err(|_| Error::Rule("malformed"));
    match (&input.method, rest) {
        (&Method::GET, "video") => {
            let work = s
                .read(move |c| {
                    proof.read_only(c, |a| {
                        a.admin()?;
                        let q: RerunVideoQuery =
                            serde_urlencoded::from_str(input.uri.query().unwrap_or(""))
                                .map_err(|_| Error::Rule("malformed"))?;
                        let maker = maker.ok_or(Error::Unavailable)?;
                        maker.video(a, q.camera_id.as_ref())
                    })
                })
                .await?;
            Ok(Json(blocking(work).await?).into_response())
        }
        (&Method::POST, "") => {
            let work = s
                .read(move |c| {
                    proof.read_only(c, |a| {
                        a.admin()?;
                        input.key()?;
                        let new: NewRerun = input.json()?;
                        maker.ok_or(Error::Unavailable)?.start(a, &new)
                    })
                })
                .await?;
            Ok((StatusCode::ACCEPTED, Json(blocking(work).await?)).into_response())
        }
        (&Method::GET, rest) => {
            s.read(move |c| proof.read_only(c, |a| a.admin())).await?;
            let one = (!rest.is_empty()).then(|| id(rest)).transpose()?;
            let maker = maker.ok_or(Error::Unavailable)?;
            let all = blocking(Box::new(move || maker.all())).await?;
            let Some(one) = one else {
                return Ok(Json(all).into_response());
            };
            let found = all.items.into_iter().find(|r| r.id == one);
            Ok(Json(found.ok_or(Error::Rule("not_found"))?).into_response())
        }
        (_, rest) => {
            enum Do {
                Pause(Id, bool),
                Stop(Id),
                TakeAway(Id),
                Decline(String),
            }
            // Who asks is judged first, then what they ask: the body is read in there.
            let rest = rest.to_owned();
            let what = s
                .read(move |c| {
                    proof.read_only(c, |a| {
                        a.admin()?;
                        Ok(match (&input.method, rest.split_once('/')) {
                            (&Method::PUT, None) if rest == "declined" => {
                                Do::Decline(input.json()?)
                            }
                            (&Method::PUT, Some((raw, "paused"))) => {
                                Do::Pause(id(raw)?, input.json()?)
                            }
                            (&Method::POST, Some((raw, "stop"))) => {
                                input.key()?;
                                Do::Stop(id(raw)?)
                            }
                            (&Method::DELETE, None) => Do::TakeAway(id(&rest)?),
                            _ => return Err(Error::Rule("not_found")),
                        })
                    })
                })
                .await?;
            let maker = maker.ok_or(Error::Unavailable)?;
            let now = blocking(Box::new(move || match what {
                Do::Pause(id, paused) => maker.pause(&id, paused).map(Some),
                Do::Stop(id) => maker.stop(&id).map(Some),
                Do::TakeAway(id) => maker.take_away(&id).map(|()| None),
                Do::Decline(model) => maker.decline(&model).map(|()| None),
            }))
            .await?;
            Ok(match now {
                Some(now) => Json(now).into_response(),
                None => StatusCode::NO_CONTENT.into_response(),
            })
        }
    }
}

async fn blocking<T: Send + 'static>(work: Later<T>) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| Error::Unavailable)?
}
