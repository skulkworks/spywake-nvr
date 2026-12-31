//! Enhance (`/v0/cameras/{id}/enhanced`, capability `cameras.enhance`): a part of a picture that stands still, enlarged by a
//! model, for looking at something small in it.
//!
//! - **`GET`: from the best recorded picture of that moment.** The recorded main-stream picture nearest it, found and decoded
//!   as a snapshot's rendition is ([`crate::renditions::group`]), when that is the moment's own ([`is_the_moment`]);
//!   otherwise the nearer one of the two streams, and none that is further off than [`NEAREST_US`].
//! - **`POST`: from what the client sends.** The part itself, cut out of the live main-stream picture that was on the screen
//!   when it was paused: most cameras record that stream only around events. For whoever may see the camera live. An empty
//!   body only asks whether the model is there, so that a client sends the part once it is.
//! - **After everything else.** One at a time in the whole server and [`WAITING`] waiting at most: the ask after that
//!   is `rate_limited`. The decode takes the low-priority decoder permit, so camera frames keep theirs, and the server's
//!   maker works at a lower priority and in small pieces, between which live detection has its turn.
//! - **For somebody who waits.** When the request is given up, or its time is over, the work ends with the picture or
//!   the piece at hand ([`Until`]).
//! - **Nothing is kept**, by the server or by an HTTP cache: neither what is made nor what was sent.
//!
//! The model and the encoding live in the server binary ([`EnhanceMaker`], installed with
//! [`crate::Server::set_enhance_maker`]), and only where the model can run.

use crate::{
    Shared,
    analysis::require_camera_playback,
    frames::FrameImage,
    http::Proof,
    renditions::{Group, Missing},
};
use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::Response,
};
use std::{
    any::Any,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use sw_api::{EnhancedQuery, Id};
use sw_control::{Error, Result};
use sw_media::{AccessUnit, StreamKey, StreamKind};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    time::Instant,
};

/// Requests waiting for the one being made at most.
pub const WAITING: usize = 4;
/// The longest a request may take, waiting for its turn included.
pub const TIME_LIMIT: Duration = Duration::from_secs(20);
/// An answer is made no narrower than this for a client that shows it smaller: it can be saved too.
const NARROWEST: u32 = 1280;
/// How far apart, in µs, the two streams' times of one moment can be: their encoders' delays differ.
const STREAMS_APART_US: u64 = 100_000;
/// The time between two pictures, in µs, of a stream of which only one is at hand.
const INTERVAL_US: u64 = 100_000;
/// The longest time between two pictures, in µs, that is allowed for: a slow camera sends five a second.
const LONGEST_INTERVAL_US: u64 = 200_000;
/// A picture further than this from the moment, in µs, is another moment's, and is never given for it.
const NEAREST_US: u64 = 500_000;
/// A moment this far ahead of the clock, in µs, has no picture yet; a stream's times may run a little ahead of it.
const AHEAD_US: i64 = 1_000_000;
/// How often a moment whose footage is not there yet, or a busy drive, is tried again.
const AGAIN: Duration = Duration::from_millis(300);
/// The longest a moment that is only being recorded now is waited for, on each stream.
const PENDING: Duration = Duration::from_millis(1_500);
/// The longest one stream's pictures are read for: with a drive that stalls, the other stream still has its try.
const READING: Duration = Duration::from_secs(6);
/// The most bytes a picture sent may have: 1920x1920 pixels in a JPEG of high quality take about 3 MB.
pub const LARGEST_SENT: usize = 6 * 1024 * 1024;
/// The error code while the model is being fetched (409): ask again in a moment.
pub const PREPARING: &str = "enhance_preparing";
/// The error code when the model could not be fetched or loaded; fetching needs the internet once (409).
pub const NO_MODEL: &str = "enhance_no_model";
/// The error code when no video of the moment is kept (409).
pub const GONE: &str = "footage_gone";

/// Whether the model can be used now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnhanceModel {
    /// It is there.
    Ready,
    /// It is being fetched.
    Fetching,
    /// It could not be fetched; the next ask tries again.
    Failed,
}

/// A part of a picture in fractions of it: left, top, width, height.
pub type Part = [f64; 4];

/// An enlarged part.
#[derive(Clone, Debug, PartialEq)]
pub struct Enhanced {
    /// The enlarged picture.
    pub image: FrameImage,
    /// The part it really shows: whole pixels of the recorded picture.
    pub part: Part,
}

/// Why a part was not enlarged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotEnhanced {
    /// The part holds more pixels than the model takes.
    TooLarge,
    /// What was sent is not a picture that can be used.
    Unreadable,
    /// It could not be done; says why, for the log.
    Failed(String),
}

/// The place at the video decoder, held for as long as this exists.
pub type Decoder = Box<dyn Any + Send>;

/// How long to go on: until the time is over, or nobody waits for the answer any more.
#[derive(Debug)]
pub struct Until {
    deadline: std::time::Instant,
    gone: Arc<AtomicBool>,
}

impl Until {
    /// Whether to stop, asked between two pictures and between two pieces.
    pub fn is_over(&self) -> bool {
        self.gone.load(Ordering::Relaxed) || std::time::Instant::now() >= self.deadline
    }

    /// How long there is left.
    pub fn left(&self) -> std::time::Duration {
        self.deadline
            .saturating_duration_since(std::time::Instant::now())
    }
}

/// Part of the request: when that is dropped, unanswered or not, the work for it stops.
struct Waiting(Arc<AtomicBool>);

impl Drop for Waiting {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Enlarges a part of one picture. Installed by the server binary where the model exists.
pub trait EnhanceMaker: Send + Sync {
    /// Whether the model is there, and has it fetched when it isn't. Returns at once.
    fn model(&self) -> EnhanceModel;

    /// Whether `part` of a picture this large is small enough for the model.
    fn fits(&self, width: u16, height: u16, part: Part) -> bool;

    /// Decodes `units` (a key picture and the pictures after it, in decode order) up to `units[target]`, lets go of
    /// `decoder`, and enlarges `part` of that picture, giving up once `until` is over. Blocks: called on a blocking
    /// thread, whose priority the maker lowers for the call. The result is made `wide` pixels wide when it would be wider.
    fn enhance(
        &self,
        units: &[AccessUnit],
        target: usize,
        part: Part,
        wide: Option<u32>,
        decoder: Decoder,
        until: &Until,
    ) -> std::result::Result<Enhanced, NotEnhanced>;

    /// Enlarges `sent`, a JPEG file of `part` of a picture in that picture's own pixels, giving up once `until` is over.
    /// Blocks, as [`enhance`](Self::enhance) does.
    fn enhance_sent(
        &self,
        sent: &[u8],
        part: Part,
        wide: Option<u32>,
        until: &Until,
    ) -> std::result::Result<Enhanced, NotEnhanced>;
}

/// What enlarges, and the turns.
pub(crate) struct Enhances {
    maker: RwLock<Option<Arc<dyn EnhanceMaker>>>,
    /// One being made.
    turn: Arc<Semaphore>,
    /// The one being made and those waiting.
    places: Arc<Semaphore>,
}

impl Default for Enhances {
    fn default() -> Self {
        Enhances {
            maker: RwLock::new(None),
            turn: Arc::new(Semaphore::new(1)),
            places: Arc::new(Semaphore::new(1 + WAITING)),
        }
    }
}

impl Enhances {
    pub(crate) fn set_maker(&self, maker: Arc<dyn EnhanceMaker>) {
        *self.maker.write().unwrap_or_else(|e| e.into_inner()) = Some(maker);
    }

    fn maker(&self) -> Option<Arc<dyn EnhanceMaker>> {
        self.maker.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Whether a maker is installed, so `/info` lists `cameras.enhance`.
    pub(crate) fn available(&self) -> bool {
        self.maker().is_some()
    }

    /// Whether every place is taken, so the next is turned away.
    #[cfg(test)]
    pub(crate) fn full(&self) -> bool {
        self.places.available_permits() == 0
    }

    /// A place among those waiting; `rate_limited` when too many wait already.
    fn place(&self) -> Result<OwnedSemaphorePermit> {
        self.places
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Throttled(2))
    }

    /// The turn of the one in `place`, by `deadline`; `rate_limited` when that passes. Both permits are held until the work
    /// has really ended.
    async fn turn(
        &self,
        place: OwnedSemaphorePermit,
        deadline: Instant,
    ) -> Result<(OwnedSemaphorePermit, OwnedSemaphorePermit)> {
        let turn = tokio::time::timeout_at(deadline, self.turn.clone().acquire_owned())
            .await
            .map_err(|_| Error::Throttled(2))?
            .map_err(|_| Error::Unavailable)?;
        Ok((place, turn))
    }
}

/// The pictures that decode to the one nearest `at_us` on `stream`, trying again for a while when they may still come.
async fn find(
    s: &Arc<Shared>,
    stream: &StreamKey,
    at_us: i64,
    deadline: Instant,
) -> Result<Option<Group>> {
    let started = Instant::now();
    let (until, reading) = (
        deadline.min(started + PENDING),
        deadline.min(started + READING),
    );
    loop {
        let now_us = sw_ingest::wall_clock_us();
        let group = crate::renditions::group(s, stream, at_us, now_us, reading.into_std());
        // A read that hangs is left behind.
        match tokio::time::timeout_at(reading, group)
            .await
            .unwrap_or(Err(Missing::None))
        {
            Ok(group) => return Ok(Some(group)),
            Err(Missing::FootageGone) => return Ok(None),
            Err(Missing::Pending) if Instant::now() + AGAIN < until => {
                tokio::time::sleep(AGAIN).await;
            }
            Err(Missing::Pending | Missing::None) => return Err(Error::Unavailable),
        }
    }
}

/// How far the picture found is from the moment asked for, in µs.
fn off(group: &Group, at_us: i64) -> u64 {
    group
        .units
        .get(group.target)
        .map_or(u64::MAX, |unit| unit.wall_us.abs_diff(at_us))
}

/// Whether the picture found is the one of the moment asked for: no further from it than one picture is from the next,
/// and what the two streams' times differ by.
fn is_the_moment(group: &Group, at_us: i64) -> bool {
    let mut times: Vec<i64> = group.units.iter().map(|unit| unit.wall_us).collect();
    times.sort_unstable();
    let mut steps: Vec<u64> = times.windows(2).map(|w| w[1].abs_diff(w[0])).collect();
    steps.sort_unstable();
    let usual = steps.get(steps.len() / 2).copied().unwrap_or(INTERVAL_US);
    off(group, at_us) <= usual.min(LONGEST_INTERVAL_US) + STREAMS_APART_US
}

/// Of what the two streams have, the nearer to the moment, the main stream's when they are equally near; `footage_gone`
/// when neither is near enough, unless one could not be read, which is told then.
pub(crate) fn nearer(
    main: Result<Option<Group>>,
    small: Result<Option<Group>>,
    at_us: i64,
) -> Result<(Group, StreamKind)> {
    let mut unread = None;
    let mut best: Option<(Group, StreamKind)> = None;
    for (found, kind) in [(main, StreamKind::Main), (small, StreamKind::Sub)] {
        match found {
            Ok(Some(group)) if off(&group, at_us) <= NEAREST_US => {
                if best
                    .as_ref()
                    .is_none_or(|(b, _)| off(&group, at_us) < off(b, at_us))
                {
                    best = Some((group, kind));
                }
            }
            Ok(_) => {}
            Err(error) => unread = unread.or(Some(error)),
        }
    }
    best.ok_or_else(|| unread.unwrap_or(Error::Rule(GONE)))
}

/// The query, checked: the moment, the part, and how wide the answer may be.
fn asked(query: &str) -> Result<(i64, Part, Option<u32>)> {
    let q: EnhancedQuery =
        serde_urlencoded::from_str(query).map_err(|_| Error::Rule("malformed"))?;
    let inside = |from: f64, size: f64| {
        from.is_finite()
            && size.is_finite()
            && from >= 0.0
            && size > 0.0
            && from + size <= 1.000_001
    };
    if !inside(q.x, q.w) || !inside(q.y, q.h) {
        return Err(Error::Rule("invalid_value"));
    }
    let wide = q.shown_width.map(|wide| wide.max(NARROWEST));
    Ok((i64::from(q.at_us), [q.x, q.y, q.w, q.h], wide))
}

/// The maker, with its model there; else what to tell the client.
async fn ready(s: &Shared) -> Result<Arc<dyn EnhanceMaker>> {
    let maker = s
        .enhances
        .maker()
        .ok_or(Error::Rule("unsupported_feature"))?;
    let asked = maker.clone();
    match tokio::task::spawn_blocking(move || asked.model()).await {
        Ok(EnhanceModel::Ready) => Ok(maker),
        Ok(EnhanceModel::Fetching) => Err(Error::Rule(PREPARING)),
        Ok(EnhanceModel::Failed) => Err(Error::Rule(NO_MODEL)),
        Err(_) => Err(Error::Unavailable),
    }
}

/// Runs `work` where it may block, until `deadline` and for as long as the request is waited for.
async fn made(
    deadline: Instant,
    work: impl FnOnce(&Until) -> std::result::Result<Enhanced, NotEnhanced> + Send + 'static,
) -> Result<Enhanced> {
    let waiting = Waiting(Arc::default());
    let until = Until {
        deadline: deadline.into_std(),
        gone: waiting.0.clone(),
    };
    let made = tokio::task::spawn_blocking(move || work(&until))
        .await
        .map_err(|_| Error::Unavailable)?;
    made.map_err(|why| match why {
        NotEnhanced::TooLarge => Error::Rule("too_large"),
        NotEnhanced::Unreadable => Error::Rule("invalid_value"),
        NotEnhanced::Failed(reason) => {
            eprintln!("a picture could not be enhanced: {reason}");
            Error::Unavailable
        }
    })
}

/// `GET /v0/cameras/{id}/enhanced`: the playback grant and the camera's lifecycle, as an export checks them, then the
/// enlarged part; and the same checks again before answering, since the request may have waited.
pub(crate) async fn enhanced(
    s: Arc<Shared>,
    proof: Proof,
    raw_camera: &str,
    query: &str,
) -> Result<Response> {
    let deadline = Instant::now() + TIME_LIMIT;
    let parsed = Id::try_from(raw_camera.to_owned()).ok();
    let (camera, auth) = (parsed.clone(), proof.clone());
    // A malformed camera ID is told only to a caller whose credential holds.
    let source = s
        .read(move |c| {
            auth.read_only(c, |a| match &camera {
                Some(id) => {
                    require_camera_playback(a, id)?;
                    a.camera_video(id)?;
                    Ok(Some((a.archive_name(id)?, a.lifecycle_generation(id)?)))
                }
                None => Ok(None),
            })
        })
        .await?;
    let (Some((name, generation)), Some(id)) = (source, parsed) else {
        return Err(Error::Rule("malformed"));
    };
    let (at_us, part, wide) = asked(query)?;
    // Before a turn is taken: waiting for a moment that hasn't come would keep everyone else from theirs.
    if at_us > sw_ingest::wall_clock_us().saturating_add(AHEAD_US) {
        return Err(Error::Rule(GONE));
    }
    let maker = ready(&s).await?;
    let turn = s.enhances.turn(s.enhances.place()?, deadline).await?;
    let stream = |kind| StreamKey::new(&name, kind).map_err(|_| Error::Unavailable);
    let (Group { units, target, .. }, kind) =
        match find(&s, &stream(StreamKind::Main)?, at_us, deadline).await {
            Ok(Some(main)) if is_the_moment(&main, at_us) => (main, StreamKind::Main),
            main => {
                let small = find(&s, &stream(StreamKind::Sub)?, at_us, deadline).await;
                nearer(main, small, at_us)?
            }
        };
    if units
        .get(target)
        .is_some_and(|unit| !maker.fits(unit.parameters.width, unit.parameters.height, part))
    {
        return Err(Error::Rule("too_large"));
    }
    let picture_us = units.get(target).map_or(at_us, |unit| unit.wall_us);
    let permit = tokio::time::timeout_at(deadline, s.frames.acquire_low_priority())
        .await
        .ok()
        .flatten()
        .ok_or(Error::Unavailable)?;
    let made = made(deadline, move |until| {
        let _turn = turn;
        maker.enhance(&units, target, part, wide, Box::new(permit), until)
    })
    .await?;
    s.read(move |c| {
        proof.read_only(c, |a| {
            require_camera_playback(a, &id)?;
            a.camera_video_since(&id, generation)
        })
    })
    .await?;
    response(made, picture_us, kind)
}

/// `POST /v0/cameras/{id}/enhanced`: the same for a picture the client sends, a JPEG file of the part in the picture's own
/// pixels. It was live on the client's screen, so whoever may see the camera live may ask; that and the camera's lifecycle are
/// checked before the body is read, and again before answering. The time and the part are the client's own and come back as they
/// were sent.
pub(crate) async fn enhanced_sent(
    s: Arc<Shared>,
    proof: Proof,
    raw_camera: &str,
    query: &str,
    headers: &HeaderMap,
    body: Body,
) -> Result<Response> {
    let deadline = Instant::now() + TIME_LIMIT;
    let parsed = Id::try_from(raw_camera.to_owned()).ok();
    let (camera, auth) = (parsed.clone(), proof.clone());
    let generation = s
        .read(move |c| {
            auth.read_only(c, |a| match &camera {
                Some(id) => {
                    a.camera_access(id, true, false)?;
                    a.camera_video(id)?;
                    Ok(Some(a.lifecycle_generation(id)?))
                }
                None => Ok(None),
            })
        })
        .await?;
    let (Some(generation), Some(id)) = (generation, parsed) else {
        return Err(Error::Rule("malformed"));
    };
    let (at_us, part, wide) = asked(query)?;
    if headers.get(header::CONTENT_TYPE).map(|v| v.as_bytes()) != Some(b"image/jpeg") {
        return Err(Error::Rule("invalid_value"));
    }
    let length = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse::<usize>().ok());
    if length.is_some_and(|length| length > LARGEST_SENT) {
        return Err(Error::Rule("too_large"));
    }
    let maker = ready(&s).await?;
    // Its place first, so that no more is read at once than there are places. Its turn after that, so a slow line keeps nobody
    // from theirs.
    let place = s.enhances.place()?;
    let sent = tokio::time::timeout_at(deadline, to_bytes(body, LARGEST_SENT))
        .await
        .map_err(|_| Error::Rule("malformed"))?
        .map_err(|_| Error::Rule("too_large"))?;
    if sent.is_empty() {
        let mut there = Response::new(Body::empty());
        *there.status_mut() = StatusCode::NO_CONTENT;
        there
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return Ok(there);
    }
    let turn = s.enhances.turn(place, deadline).await?;
    let made = made(deadline, move |until| {
        let _turn = turn;
        maker.enhance_sent(&sent, part, wide, until)
    })
    .await?;
    s.read(move |c| {
        proof.read_only(c, |a| {
            a.camera_access(&id, true, false)?;
            a.camera_video_since(&id, generation)
        })
    })
    .await?;
    response(made, at_us, StreamKind::Main)
}

fn response(made: Enhanced, picture_us: i64, stream: StreamKind) -> Result<Response> {
    let [x, y, w, h] = made.part;
    let part = HeaderValue::from_str(&format!("{x:.7},{y:.7},{w:.7},{h:.7}"))
        .map_err(|_| Error::Unavailable)?;
    let size = HeaderValue::from_str(&format!("{}x{}", made.image.width, made.image.height))
        .map_err(|_| Error::Unavailable)?;
    let kind = HeaderValue::from_str(made.image.media_type).map_err(|_| Error::Unavailable)?;
    let len = made.image.bytes.len();
    let mut response = Response::new(Body::from(made.image.bytes));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, kind);
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert("x-picture-us", HeaderValue::from(picture_us));
    headers.insert(
        "x-picture-stream",
        HeaderValue::from_static(match stream {
            StreamKind::Main => "main",
            StreamKind::Sub => "sub",
        }),
    );
    headers.insert("x-enhanced-part", part);
    headers.insert("x-enhanced-size", size);
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok(response)
}
