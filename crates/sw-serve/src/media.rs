//! Authenticated media upgrades and a single ordered writer for each connection.
mod admission;
pub(crate) mod archive;
mod input;
mod live;
mod picture;
mod playback;
mod sound;
pub(crate) mod stored;
mod tracks;
use crate::{
    Peer, Shared,
    http::{Proof, error, transient},
};
pub(crate) use admission::{INSTANCES_PER_CREDENTIAL, Registry};
use axum::{
    Extension,
    extract::{
        FromRequestParts, Request, State,
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade},
    },
    http::header,
    response::{IntoResponse, Response},
};
use futures_util::{FutureExt, SinkExt, StreamExt, stream::SplitSink};
use std::{
    collections::BTreeMap,
    future::Future,
    num::NonZeroU16,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::Poll,
    time::Duration,
};
use sw_api::{
    ApiError, Id, Lane, MediaCommand, MediaConnection, MediaPurpose, MediaReply, Subscriptions,
    TimeUs, Uint,
};
use sw_control::{Error, Lifecycle, Result};
use sw_media::StreamKey;
use tokio::{
    sync::mpsc,
    time::{Instant, timeout},
};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    instance: Id,
    purpose: MediaPurpose,
    initial: String,
    connection: Option<u8>,
}
fn timestamp() -> Result<TimeUs> {
    Ok(sw_control::now_us()?.try_into()?)
}
struct Binding {
    spec: Lane,
    key: StreamKey,
    live: Option<live::Live>,
    archive: Option<archive::Archive>,
    /// The tracks side of a live lane that asked for tracks.
    tracks: Option<tracks::LaneTracks>,
    /// The sound of a live lane that asked for it, while its caller may hear the camera.
    sound: Option<sound::LaneSound>,
    /// The tracks side of a recorded lane that asked for tracks.
    stored: Option<stored::StoredTracks>,
    /// A recorded lane that reached its end and drains its track records before it closes, until this deadline.
    ending: Option<Pin<Box<tokio::time::Sleep>>>,
    epoch: u32,
    closed: bool,
    /// The camera's lifecycle generation when the lane was bound: a lane outlives no change into or out of Disabled.
    generation: u64,
}
/// What a recorded lane's tracks have ready.
#[derive(Debug, PartialEq)]
enum Stored {
    /// Records are due.
    Due,
    /// The lane reached its end and has drained (or its drain timed out): it closes as ended.
    Ended,
}
impl Binding {
    /// Whether it has the sound it may have asked for.
    fn hears(&self) -> bool {
        self.sound.is_some() || self.archive.as_ref().is_some_and(|a| a.sound.is_some())
    }
    /// Takes its sound up, or leaves it. Its pictures go on untouched.
    fn listen(&mut self, shared: &Shared, on: bool) -> Result<()> {
        self.spec.sound = on;
        match &mut self.archive {
            Some(a) => {
                a.listen(on);
            }
            None => self.sound = lane_sound(shared, &self.spec, &self.key)?,
        }
        Ok(())
    }
    /// The lane reached the end of its binding. A recorded lane with tracks in an epoch drains them first: it reads no
    /// more pictures, finishes its store reads up to its last picture and sends the records due, for at most
    /// `stored::DRAIN`. Returns whether it does; otherwise it closes now.
    fn finish(&mut self) -> bool {
        let draining = self.stored.as_mut().is_some_and(|s| s.finish());
        if draining {
            self.ending = Some(Box::pin(tokio::time::sleep(stored::DRAIN)));
            if let Some(s) = self.stored.as_mut() {
                s.pump();
            }
        }
        draining
    }
    /// Poll a recorded lane's tracks: records due, or a drain finished.
    fn poll_stored(&mut self, cx: &mut std::task::Context<'_>) -> Poll<Stored> {
        let Some(s) = self.stored.as_mut() else {
            return Poll::Pending;
        };
        if s.poll_ready(cx).is_ready() {
            return Poll::Ready(Stored::Due);
        }
        let Some(deadline) = self.ending.as_mut() else {
            return Poll::Pending;
        };
        if s.drained() || deadline.as_mut().poll(cx).is_ready() {
            Poll::Ready(Stored::Ended)
        } else {
            Poll::Pending
        }
    }
}
type Bindings = BTreeMap<u16, Binding>;
type Writer = SplitSink<WebSocket, Message>;
/// Records fed one after another go to the network once they are this many bytes, or at the next flush.
const WRITE_TOGETHER: usize = 64 * 1024;
// The remainder of 64 MiB covers a maximum incoming and outgoing picture plus bounded control traffic.
const PREFIX_BUDGET: usize = 28 * 1024 * 1024;
/// Memory the lanes hold: retained live pictures and the estimated size of each recorded binding.
fn retained(lanes: &Bindings) -> usize {
    lanes
        .values()
        .map(|b| {
            b.live.as_ref().map_or(0, |l| l.retained)
                + b.archive.as_ref().map_or(0, |a| a.charge.bytes)
        })
        .sum()
}
fn problem(code: &str) -> ApiError {
    ApiError {
        code: code.into(),
        message: code.replace('_', " "),
        field: None,
        current_version: None,
        reason: None,
    }
}
async fn send(w: &mut Writer, msg: Message) -> Result<()> {
    in_time(w.send(msg)).await
}
/// Queue a record to be written together with those that follow it at once; `flush` must come before any wait.
async fn feed(w: &mut Writer, record: axum::body::Bytes) -> Result<()> {
    in_time(w.feed(Message::Binary(record))).await
}
async fn flush(w: &mut Writer) -> Result<()> {
    in_time(w.flush()).await
}
/// How long one write may take. On a long line a 4K key picture can take 7 s after a loss; cut off then, the viewer
/// connects again and the same large pictures start over.
const WRITE_LIMIT: Duration = Duration::from_secs(10);
async fn in_time(
    written: impl Future<Output = std::result::Result<(), axum::Error>>,
) -> Result<()> {
    timeout(WRITE_LIMIT, written)
        .await
        .map_err(|_| Error::Unavailable)?
        .map_err(|_| Error::Unavailable)
}
async fn reply(w: &mut Writer, msg: MediaReply) -> Result<()> {
    send(w, Message::Text(serde_json::to_string(&msg)?.into())).await
}
async fn rejected(w: &mut Writer, request: Uint, code: &str) -> Result<()> {
    reply(
        w,
        MediaReply::Rejected {
            request,
            error: problem(code),
        },
    )
    .await
}
/// Whether a subscription set may be admitted; `still_offered` when `GET /v0/info` lists analysis.still (with
/// analysis.v1), without which a lane that asks for operation 6 is refused.
fn allowed(conn: &MediaConnection, set: &Subscriptions, still_offered: bool) -> Result<()> {
    conn.validate_set(set)
        .map_err(|_| Error::Rule("invalid_value"))?;
    let limits = crate::http::limits(false)?;
    if set.lanes.iter().any(|l| {
        matches!(&l.source, sw_api::Source::Recorded { range, .. } if !limits.allows_binding(range))
    }) {
        return Err(Error::Rule("invalid_value"));
    }
    // A following binding must end after the server's time: there is nothing left to follow otherwise.
    let now = sw_control::now_us()?;
    if set.lanes.iter().any(|l| {
        matches!(&l.source, sw_api::Source::Recorded { range, follow: true, .. } if i64::from(range.end_us) <= now)
    }) {
        return Err(Error::Rule("invalid_value"));
    }
    // Tracks are sent on live and recorded lanes (whether or not analysis.v1 is advertised yet: a lane for a camera
    // with no analysis simply gets none). A recorded lane draws the live runs; choosing a run (analysis.runs) is not
    // offered.
    if set.lanes.iter().any(|l| {
        l.allow_reorder
            || l.tentative
            || (l.still && !still_offered)
            || matches!(
                l.source,
                sw_api::Source::Recorded {
                    analysis_run_id: Some(_),
                    ..
                }
            )
    }) {
        return Err(Error::Rule("unsupported_feature"));
    }
    Ok(())
}
/// Whether the caller may hear what this lane asks for: the camera now, or what it recorded.
fn may_listen(a: &sw_control::Authorized<'_>, lane: &Lane) -> Result<()> {
    match lane.source {
        sw_api::Source::Live {} => a.camera_sound(&lane.camera_id),
        sw_api::Source::Recorded { .. } => a.recorded_sound(&lane.camera_id),
    }
}
/// Resolve new lanes, and check open ones whose sound is asked for now (`listen`).
async fn resolve(
    shared: &Shared,
    proof: &Proof,
    specs: Vec<Lane>,
    listen: Vec<Lane>,
) -> Result<(Id, Vec<(Lane, StreamKey, u64)>)> {
    let proof = proof.clone();
    shared
        .read(move |c| {
            proof.read_only(c, |a| {
                for lane in &listen {
                    may_listen(a, lane)?;
                }
                let lanes = specs
                    .into_iter()
                    .map(|spec| {
                        let key = a.media_stream(&spec)?;
                        let generation = a.lifecycle_generation(&spec.camera_id)?;
                        if spec.sound {
                            may_listen(a, &spec)?;
                        }
                        Ok((spec, key, generation))
                    })
                    .collect::<Result<_>>()?;
                Ok((a.session().principal_id.clone(), lanes))
            })
        })
        .await
}
/// Those of `lanes` that this caller may hear now.
async fn may_hear(shared: &Shared, proof: &Proof, lanes: Vec<Lane>) -> Result<Vec<Lane>> {
    let proof = proof.clone();
    shared
        .read(move |c| {
            proof.read_only(c, |a| {
                let mut heard = Vec::new();
                for lane in lanes {
                    match may_listen(a, &lane) {
                        Ok(()) => heard.push(lane),
                        Err(Error::Rule(_)) => {}
                        Err(e) => return Err(e),
                    }
                }
                Ok(heard)
            })
        })
        .await
}
pub(crate) async fn upgrade(
    State(shared): State<Arc<Shared>>,
    Extension(peer): Extension<Peer>,
    req: Request,
) -> Response {
    match prepare(shared, peer, req).await {
        Ok(r) => r,
        Err(e) => error(e),
    }
}
async fn prepare(shared: Arc<Shared>, peer: Peer, req: Request) -> Result<Response> {
    let (mut parts, _) = req.into_parts();
    let proof = Proof::read(peer, &parts.headers, &parts.method, &shared.origin)?;
    resolve(&shared, &proof, vec![], vec![]).await?;
    if parts
        .uri
        .path_and_query()
        .is_some_and(|q| q.as_str().len() > 16384)
    {
        return Err(Error::Rule("too_large"));
    }
    if !parts
        .headers
        .get_all(header::SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|s| s.to_str().ok())
        .flat_map(|s| s.split(','))
        .any(|s| s.trim() == "sw.media.v0")
    {
        return Err(Error::Rule("malformed"));
    }
    let q: Query = serde_urlencoded::from_str(parts.uri.query().unwrap_or(""))
        .map_err(|_| Error::Rule("malformed"))?;
    if q.initial.len() > 4096 {
        return Err(Error::Rule("too_large"));
    }
    let set: Subscriptions =
        serde_json::from_str(&q.initial).map_err(|_| Error::Rule("malformed"))?;
    let conn = MediaConnection {
        instance: q.instance,
        purpose: q.purpose,
        connection: q.connection,
    };
    let number = conn.number().ok_or(Error::Rule("malformed"))?;
    allowed(&conn, &set, shared.still_offered())?;
    let (principal, desired) = resolve(&shared, &proof, set.lanes, vec![]).await?;
    let ws = WebSocketUpgrade::from_request_parts(&mut parts, &())
        .await
        .map_err(|_| Error::Rule("malformed"))?;
    crate::test_hooks! {
        if std::env::var("SW_TEST_REFUSE_MEDIA_INSTANCE").as_deref() == Ok(conn.instance.as_str()) {
            return Err(Error::Rule("unsupported_feature"));
        }
    }
    // Admission is checked first, so a client at its cap opens no archive; the slot is taken once the set is ready. At
    // its credential's cap the upgrade is accepted and closed at once with a code a browser can read (a refused upgrade
    // looks to one like any failed socket); it takes no slot and is sent nothing else. The final, locked admission
    // keeps which cap refused, so an upgrade that loses the last slot to another after the first check is told the
    // same.
    let refused = |refused: admission::NoRoom, ws: WebSocketUpgrade| match refused {
        admission::NoRoom::Credential => Ok(cap_close(ws)),
        admission::NoRoom::Installation => Err(Error::from(refused)),
    };
    if let Err(no_room) =
        shared
            .admission
            .has_room(&principal, &conn.instance, conn.purpose, number)?
    {
        return refused(no_room, ws);
    }
    crate::test_hooks! {
        // Test builds only: while `fixture-admission-hold` exists in the data directory, an upgrade that passed the
        // first check waits here, before the final locked admission, having written `fixture-admission-held-N`, so a
        // test can race two upgrades to the last slot past the first check.
        let hold = shared.fixtures.join("fixture-admission-hold");
        if hold.exists() {
            static HELD: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let n = HELD.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _ = std::fs::write(shared.fixtures.join(format!("fixture-admission-held-{n}")), b"");
            while hold.exists() {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        }
    }
    let visitor = parts.extensions.get::<crate::visits::Visitor>().cloned();
    let socket = match conn.purpose {
        MediaPurpose::Live => crate::visits::Socket::Live,
        MediaPurpose::Archive => crate::visits::Socket::Recorded,
    };
    let mut watching = crate::visits::Watching::begin(&shared, visitor, socket)?;
    if let Some(watching) = &mut watching {
        let (live, recorded) = streams(desired.iter().map(|(lane, ..)| lane));
        watching.reserve(live, recorded)?;
    }
    let initial = apply(&shared, &mut Bindings::new(), desired).await?;
    let lease =
        match shared
            .admission
            .admit(principal, conn.instance.clone(), conn.purpose, number)?
        {
            Ok(lease) => lease,
            Err(no_room) => return refused(no_room, ws),
        };
    Ok(ws
        .protocols(["sw.media.v0"])
        .max_message_size(65536)
        .max_frame_size(65536)
        .write_buffer_size(WRITE_TOGETHER)
        .max_write_buffer_size(17 * 1024 * 1024)
        .on_upgrade(move |ws| {
            run(
                ws,
                shared,
                proof,
                conn,
                set.request,
                initial,
                lease,
                watching,
            )
        })
        .into_response())
}
/// How many of these lanes are live and how many recorded.
fn streams<'a>(lanes: impl Iterator<Item = &'a Lane>) -> (usize, usize) {
    lanes.fold((0, 0), |(live, recorded), lane| {
        if matches!(lane.source, sw_api::Source::Live {}) {
            (live + 1, recorded)
        } else {
            (live, recorded + 1)
        }
    })
}
/// The answer to an upgrade at its credential's cap: accepted, then closed at once with 4429 and nothing else sent.
fn cap_close(ws: WebSocketUpgrade) -> Response {
    ws.protocols(["sw.media.v0"])
        .on_upgrade(|mut socket| async move {
            let close = CloseFrame {
                code: admission::CAP_CLOSE_CODE,
                reason: admission::CAP_CLOSE_REASON.into(),
            };
            let _ = timeout(
                Duration::from_secs(3),
                socket.send(Message::Close(Some(close))),
            )
            .await;
        })
        .into_response()
}
async fn apply(
    shared: &Shared,
    old: &mut Bindings,
    desired: Vec<(Lane, StreamKey, u64)>,
) -> Result<Bindings> {
    let mut lanes = Bindings::new();
    let kept: std::collections::BTreeSet<u16> = desired.iter().map(|(l, _, _)| l.lane).collect();
    let mut available = PREFIX_BUDGET.saturating_sub(
        old.iter()
            .filter(|(id, _)| kept.contains(id))
            .map(|(_, b)| {
                b.live.as_ref().map_or(0, |l| l.retained)
                    + b.archive.as_ref().map_or(0, |a| a.charge.bytes)
            })
            .sum(),
    );
    let mut keep = Vec::new();
    for (spec, key, generation) in desired {
        let id = spec.lane;
        if old.contains_key(&id) {
            keep.push(id);
            continue;
        }
        let live = if matches!(spec.source, sw_api::Source::Live {}) {
            let live = live::Live::new(shared.recorder.live(&key.to_string())?, available);
            if live
                .parameters()
                .is_some_and(|p| !picture::permitted(&spec, p))
            {
                return Err(Error::Rule("unsupported_feature"));
            }
            available = available.saturating_sub(live.retained);
            Some(live)
        } else {
            None
        };
        let tracks = live
            .is_some()
            .then(|| lane_tracks(&spec, &key, shared.live_tracks().as_deref()))
            .flatten();
        let sound = lane_sound(shared, &spec, &key)?;
        let mut stored = None;
        let mut archive = if let sw_api::Source::Recorded { range, follow, .. } = &spec.source {
            let (start, end) = (i64::from(range.start_us), i64::from(range.end_us));
            // A binding's memory counts against this connection's budget and the installation's, its tracks included.
            let mut cost =
                crate::footage::binding_cost(end.abs_diff(start), shared.recorder.segment_us());
            if spec.tracks {
                cost = cost.saturating_add(stored::CHARGE);
                stored = Some(stored_tracks(
                    &spec,
                    &key,
                    end,
                    shared.live_tracks().as_deref(),
                ));
            }
            if cost > available {
                return Err(Error::Rule("rate_limited"));
            }
            available -= cost;
            Some(
                archive::Archive::bind(
                    shared.footage.clone(),
                    shared.bindings.charge(cost)?,
                    shared.recorder.archives()?,
                    key.clone(),
                    start..end,
                    *follow,
                )
                .await?,
            )
        } else {
            None
        };
        if let Some(a) = archive.as_mut() {
            a.listen(spec.sound);
        }
        lanes.insert(
            id,
            Binding {
                archive,
                spec,
                key,
                live,
                tracks,
                sound,
                stored,
                ending: None,
                epoch: 0,
                closed: false,
                generation,
            },
        );
    }
    for id in keep {
        if let Some(b) = old.remove(&id) {
            lanes.insert(id, b);
        }
    }
    Ok(lanes)
}
async fn replacement(
    shared: &Shared,
    proof: &Proof,
    conn: &MediaConnection,
    set: Subscriptions,
    lanes: &mut Bindings,
    watching: Option<&mut crate::visits::Watching>,
) -> Result<()> {
    allowed(conn, &set, shared.still_offered())?;
    // One that has closed is still named until the client leaves it out, and streams nothing.
    let closed = |lane: &&Lane| lanes.get(&lane.lane).is_some_and(|b| b.closed);
    let (live, recorded) = streams(set.lanes.iter().filter(|lane| !closed(lane)));
    let mut fresh = Vec::new();
    let mut keep = Vec::new();
    let mut turned = Vec::new();
    let mut listen = Vec::new();
    // Lanes that want sound and were told that there is none for them any more.
    let mut silenced = Vec::new();
    for spec in set.lanes {
        if let Some(old) = lanes.get(&spec.lane) {
            // Its sound is the one thing that may change on a lane that stays, so turning it on costs the picture nothing.
            let mut before = old.spec.clone();
            before.sound = spec.sound;
            if serde_json::to_value(&before)? != serde_json::to_value(&spec)? {
                return Err(Error::Rule("conflict"));
            }
            if old.spec.sound != spec.sound {
                turned.push((spec.lane, spec.sound));
                if spec.sound {
                    listen.push(spec.clone());
                }
            } else if spec.sound && !old.hears() && !old.closed {
                silenced.push(spec.clone());
            }
            keep.push((spec, old.key.clone(), old.generation));
        } else {
            fresh.push(spec)
        }
    }
    if fresh.is_empty() && turned.is_empty() && keep.len() == lanes.len() {
        // Nothing else is asked for, so it is the sound that is asked for again.
        listen.extend(silenced.iter().cloned());
    } else if !silenced.is_empty() {
        // A change of pictures is never refused for it: a lane that still may not be heard stays silent.
        silenced = may_hear(shared, proof, silenced).await?;
    }
    turned.extend(silenced.into_iter().map(|spec| (spec.lane, true)));
    let (_, mut desired) = resolve(shared, proof, fresh, listen).await?;
    desired.extend(keep);
    if let Some(watching) = watching {
        watching.reserve(live, recorded)?;
    }
    *lanes = apply(shared, lanes, desired).await?;
    for (id, on) in turned {
        if let Some(b) = lanes.get_mut(&id).filter(|b| !b.closed) {
            b.listen(shared, on)?;
        }
    }
    Ok(())
}
#[allow(clippy::too_many_arguments)]
async fn run(
    ws: WebSocket,
    shared: Arc<Shared>,
    proof: Proof,
    conn: MediaConnection,
    request: Uint,
    lanes: Bindings,
    mut lease: admission::Lease,
    watching: Option<crate::visits::Watching>,
) {
    let (mut writer, reader) = ws.split();
    let (tx, mut rx) = mpsc::channel(32);
    let pending = Arc::new(AtomicBool::new(false));
    let input = input::read(reader, tx, pending.clone(), request, conn.purpose);
    let relayed = match &proof.peer {
        Peer::Tunnel { relayed, .. } => Some(relayed.clone()),
        _ => None,
    };
    let _away = from_away(&shared, &proof.peer).then(|| shared.recorder.watching_from_away());
    let mut session = Session {
        fence: shared.recorder.access(),
        recheck_owed: false,
        shared,
        proof,
        conn,
        lanes,
        pending,
        touched: sw_control::now_us().ok(),
        relayed,
        full: None,
        watching,
    };
    let frame = tokio::select! {
        biased;
        _=lease.cancelled.changed()=>input::close(1000),
        code=input=>input::close(code),
        result=session.drive(&mut writer,&mut rx,request)=>match result {
            Ok(())=>input::close(1000),
            // As on /events: a revoked, logged-out or expired credential closes with 1008 and the next upgrade gets 401.
            Err(Error::Rule("unauthenticated"))=>Message::Close(Some(CloseFrame{code:1008,reason:"unauthenticated".into()})),
            Err(_)=>input::close(1011),
        },
    };
    let _ = send(&mut writer, frame).await;
}
/// Whether pictures to this peer leave the house.
fn from_away(shared: &Shared, peer: &Peer) -> bool {
    match peer {
        Peer::Owner => false,
        Peer::Tunnel { .. } => true,
        Peer::Tls(ip) | Peer::Named { ip, .. } => {
            let ip = ip.to_canonical();
            let at_home = *shared.lan_peer.read().unwrap_or_else(|e| e.into_inner());
            !ip.is_loopback() && !at_home(ip)
        }
    }
}
/// How long an archive lane may stay paused or without progress before it closes with idle: 30 s. Test builds can
/// shorten it with `SW_TEST_LANE_IDLE_MS`.
fn lane_idle() -> Duration {
    crate::test_duration("SW_TEST_LANE_IDLE_MS").unwrap_or(Duration::from_secs(30))
}
struct Session {
    shared: Arc<Shared>,
    proof: Proof,
    conn: MediaConnection,
    lanes: Bindings,
    pending: Arc<AtomicBool>,
    /// Server time of the last recorded activity, which the upgrade request itself was.
    touched: Option<i64>,
    /// Committed changes not yet checked against the lanes: what an awaited footage operation's result waits for
    /// ([`Session::fence`]).
    fence: tokio::sync::watch::Receiver<u64>,
    /// A signalled change still waits for a recheck that succeeded. Set by every signal, cleared
    /// only by a recheck that read the database: one that failed leaves it set, so nothing goes out unchecked while
    /// the retry waits.
    recheck_owed: bool,
    /// Whether this connection's pictures go through our relay right now; `None` when it didn't come through the tunnel.
    relayed: Option<tokio::sync::watch::Receiver<bool>>,
    /// The camera sent in full over the relay, because its viewer asked.
    full: Option<Id>,
    /// What this socket has open, for a visit to a demo.
    watching: Option<crate::visits::Watching>,
}
/// The sound of a live lane, if it asks for it. A recorded one has its own in its archive.
fn lane_sound(shared: &Shared, spec: &Lane, key: &StreamKey) -> Result<Option<sound::LaneSound>> {
    if !spec.sound || !matches!(spec.source, sw_api::Source::Live {}) {
        return Ok(None);
    }
    let bus = shared.recorder.sound(&key.to_string())?;
    Ok(Some(sound::LaneSound::new(bus)))
}
/// The tracks side of a new live lane, if it asked for tracks, subscribed now to its camera's bus.
fn lane_tracks(
    spec: &Lane,
    key: &StreamKey,
    lookup: Option<&dyn crate::LiveTracks>,
) -> Option<tracks::LaneTracks> {
    // The camera's API id, which the analysis keys cameras by; never the archive name in `key`.
    let camera = spec.camera_id.as_str();
    spec.tracks
        .then(|| tracks::LaneTracks::new(camera, key.kind(), lookup.and_then(|l| l.camera(camera))))
}
/// The tracks side of a new recorded lane that asked for tracks. Its boxes are the camera's stored ones, measured on
/// the stream analysis read; a stream that the camera's analysis says shows a different view gets none. With no
/// current analysis for the camera, the stored boxes are taken to fit both streams, as `overlay_view: same` does.
fn stored_tracks(
    spec: &Lane,
    key: &StreamKey,
    end: i64,
    lookup: Option<&dyn crate::LiveTracks>,
) -> stored::StoredTracks {
    let camera = spec.camera_id.as_str();
    let carries = lookup
        .and_then(|l| l.camera(camera))
        .is_none_or(|c| c.carries(key.kind()));
    stored::StoredTracks::new(camera, carries, end, spec.still)
}
/// What one picture sends on its lane, in order. A picture that resets the decoder starts a new epoch: a Timing
/// message first, then the picture, then (on a tracks lane, for a picture that is not a still) the track seed. A key
/// becomes a reset when the lane's tracks need a fresh epoch (see `tracks::LaneTracks::wants_reset`); `lookup` is
/// read only at a reset. `None` when the client cannot decode the picture.
fn messages(
    b: &mut Binding,
    id: u16,
    unit: sw_media::AccessUnit,
    reset: bool,
    still: bool,
    edge: bool,
    lookup: Option<&dyn crate::LiveTracks>,
) -> Result<Option<Vec<axum::body::Bytes>>> {
    let reset = reset || (unit.key && !still && b.tracks.as_ref().is_some_and(|t| t.wants_reset()));
    if reset {
        b.epoch = b.epoch.checked_add(1).ok_or(Error::Unavailable)?;
        if let Some(t) = b.tracks.as_mut() {
            t.refresh_at_reset(lookup);
        }
    }
    let Ok(packet) = picture::encode(&b.spec, b.epoch, unit, reset, still, edge) else {
        return Ok(None);
    };
    if !reset {
        return Ok(Some(vec![packet]));
    }
    let (period, delay) = b.tracks.as_ref().map_or((0, 0), |t| t.timing());
    let mut out = vec![picture::timing(id, b.epoch, period, delay)?, packet];
    if let Some(seed) = b.tracks.as_mut().and_then(|t| t.reset(still)) {
        // A record that cannot be encoded (only a time beyond the wire's ±2^53 µs) is left out.
        out.extend(
            tracks::seed_records(&seed)
                .into_iter()
                .filter_map(|(at, entries)| picture::tracks(&b.spec, b.epoch, at, entries).ok()),
        );
    }
    Ok(Some(out))
}
/// A recorded lane's due track records, at most `stored::RECORDS_PER_TURN`, in its current epoch. A record that
/// cannot be encoded (only a time beyond the wire's ±2^53 µs) is left out.
fn stored_messages(b: &mut Binding) -> Vec<axum::body::Bytes> {
    let Some(s) = b.stored.as_mut() else {
        return vec![];
    };
    s.take(stored::RECORDS_PER_TURN)
        .into_iter()
        .filter_map(|(at, entries)| picture::tracks(&b.spec, b.epoch, at, entries).ok())
        .collect()
}
/// The records of one bus batch on its lane, in the lane's current epoch.
fn track_messages(b: &Binding, batch: &tracks::Out) -> Vec<axum::body::Bytes> {
    tracks::batch_records(batch)
        .into_iter()
        .filter_map(|(at, entries)| picture::tracks(&b.spec, b.epoch, at, entries).ok())
        .collect()
}

/// The next live picture, taking the lanes after the one served last first so that no lane starves the others.
/// Each lane keeps its own wait for the whole socket; polling allocates nothing.
///
/// A turn that comes to a lane whose first picture waits goes to the smallest first picture there is, so that something
/// shows sooner. Each lane has one such turn, so the largest waits for one picture of each other lane at most, as it may
/// in any order.
fn poll_live(
    lanes: &mut Bindings,
    last: u16,
    cx: &mut std::task::Context<'_>,
) -> Poll<(u16, live::Output)> {
    use std::ops::Bound::{Excluded, Included, Unbounded};
    'first: {
        for range in [(Excluded(last), Unbounded), (Unbounded, Included(last))] {
            for (&lane, b) in lanes.range_mut(range) {
                let Some(live) = b.live.as_mut() else {
                    continue;
                };
                if live.first_bytes().is_some() {
                    break 'first;
                }
                if let Poll::Ready(item) = live.poll_next(cx) {
                    return Poll::Ready((lane, item));
                }
            }
        }
        return Poll::Pending;
    }
    let firsts = lanes.iter_mut().filter_map(|(&lane, b)| {
        let live = b.live.as_mut()?;
        Some((live.first_bytes()?, lane, live))
    });
    match firsts.min_by_key(|(bytes, lane, _)| (*bytes, *lane)) {
        Some((_, lane, live)) => live.poll_next(cx).map(|item| (lane, item)),
        None => Poll::Pending,
    }
}
#[cfg(test)]
fn next_live(lanes: &mut Bindings, last: u16) -> impl Future<Output = (u16, live::Output)> + '_ {
    std::future::poll_fn(move |cx| poll_live(lanes, last, cx))
}
/// The next track batch of a live lane, taking the lanes after `last` (the lane of the last batch) first, so no lane
/// waits for another's backlog.
fn poll_tracks(
    lanes: &mut Bindings,
    last: u16,
    cx: &mut std::task::Context<'_>,
) -> Poll<(u16, tracks::Out)> {
    use std::ops::Bound::{Excluded, Unbounded};
    for (&lane, b) in lanes.range_mut((Excluded(last), Unbounded)) {
        if let Some(Poll::Ready(batch)) = b.tracks.as_mut().map(|t| t.poll_next(cx)) {
            return Poll::Ready((lane, batch));
        }
    }
    for (&lane, b) in lanes.range_mut(..=last) {
        if let Some(Poll::Ready(batch)) = b.tracks.as_mut().map(|t| t.poll_next(cx)) {
            return Poll::Ready((lane, batch));
        }
    }
    Poll::Pending
}
/// The next record of sound of a live lane that has sent a picture, taking the lanes after `last` first.
fn poll_sound(
    lanes: &mut Bindings,
    last: u16,
    cx: &mut std::task::Context<'_>,
) -> Poll<(u16, sw_wire::Sound)> {
    use std::ops::Bound::{Excluded, Unbounded};
    let mut ready = |b: &mut Binding| match b.sound.as_mut() {
        Some(sound) if b.epoch > 0 => sound.poll_next(cx),
        _ => Poll::Pending,
    };
    for (&lane, b) in lanes.range_mut((Excluded(last), Unbounded)) {
        if let Poll::Ready(sound) = ready(b) {
            return Poll::Ready((lane, sound));
        }
    }
    for (&lane, b) in lanes.range_mut(..=last) {
        if let Poll::Ready(sound) = ready(b) {
            return Poll::Ready((lane, sound));
        }
    }
    Poll::Pending
}
/// What the socket's lanes have ready: a live picture, a track batch, following archive lanes that should look
/// again, or a recorded lane's due track records.
enum Ready {
    Live(u16, live::Output),
    Tracks(u16, tracks::Out),
    Sound(u16, sw_wire::Sound),
    Woken,
    Stored(u16),
    Ended(u16),
}
/// Where the socket's lanes take turns: the lane of the last picture (or archive record) and of the last track batch,
/// and whether a track batch goes before a picture on the next turn.
///
/// Pictures and track batches alternate while both are ready: after a picture a ready batch goes first, after a batch
/// a ready picture. A Tracks record is a few hundred bytes against tens of KB for a picture, so a picture waits behind
/// at most one record (well under 1% of its own write time) while tracks can never starve behind a stream of
/// pictures; with only one kind ready, it simply goes.
#[derive(Clone, Copy, Debug, Default)]
struct Turn {
    picture: u16,
    tracks: u16,
    tracks_first: bool,
    /// The lane of the last recorded lane's track records (or end), so the next turn goes to a lane after it.
    stored: u16,
    /// The lane of the last record of sound, and whether that was the last thing written. A record of sound is as small
    /// as one of tracks; after one, whatever else is ready goes first.
    sound: u16,
    sound_last: bool,
}
impl Turn {
    /// Take note of what was just written.
    fn note(&mut self, ready: &Ready) {
        self.sound_last = matches!(ready, Ready::Sound(..));
        match ready {
            Ready::Sound(lane, _) => self.sound = *lane,
            Ready::Live(lane, _) => {
                self.picture = *lane;
                self.tracks_first = true;
            }
            Ready::Tracks(lane, _) => {
                self.tracks = *lane;
                self.tracks_first = false;
            }
            Ready::Stored(lane) | Ready::Ended(lane) => self.stored = *lane,
            Ready::Woken => {}
        }
    }
}
/// Each lane keeps its own wait for the whole socket. Every waiting archive lane is polled, so each keeps its waker.
fn next_ready(lanes: &mut Bindings, turn: Turn) -> impl Future<Output = Ready> + '_ {
    std::future::poll_fn(move |cx| {
        let mut woken = false;
        for b in lanes.values_mut() {
            if let Some(a) = b.archive.as_mut() {
                woken |= a.poll_wake(cx).is_ready();
            }
        }
        if woken {
            return Poll::Ready(Ready::Woken);
        }
        // Every recorded tracks lane is polled, so each takes in its reads and keeps its waker; of those ready, the
        // first after the lane of the last turn goes, so no lane waits for another's backlog.
        let (mut after, mut first) = (None, None);
        for (&lane, b) in lanes.iter_mut() {
            if let Poll::Ready(stored) = b.poll_stored(cx) {
                let ready = match stored {
                    Stored::Due => Ready::Stored(lane),
                    Stored::Ended => Ready::Ended(lane),
                };
                if lane > turn.stored {
                    after = after.or(Some(ready));
                } else {
                    first = first.or(Some(ready));
                }
            }
        }
        if let Some(ready) = after.or(first) {
            return Poll::Ready(ready);
        }
        if !turn.sound_last
            && let Poll::Ready((lane, sound)) = poll_sound(lanes, turn.sound, cx)
        {
            return Poll::Ready(Ready::Sound(lane, sound));
        }
        if let Poll::Ready(ready) = poll_seen(lanes, turn, cx) {
            return Poll::Ready(ready);
        }
        if !turn.sound_last {
            return Poll::Pending;
        }
        poll_sound(lanes, turn.sound, cx).map(|(lane, sound)| Ready::Sound(lane, sound))
    })
}
/// The next live picture or track batch, whichever's turn it is.
fn poll_seen(lanes: &mut Bindings, turn: Turn, cx: &mut std::task::Context<'_>) -> Poll<Ready> {
    if turn.tracks_first
        && let Poll::Ready((lane, batch)) = poll_tracks(lanes, turn.tracks, cx)
    {
        return Poll::Ready(Ready::Tracks(lane, batch));
    }
    if let Poll::Ready((lane, item)) = poll_live(lanes, turn.picture, cx) {
        return Poll::Ready(Ready::Live(lane, item));
    }
    if turn.tracks_first {
        return Poll::Pending;
    }
    poll_tracks(lanes, turn.tracks, cx).map(|(lane, batch)| Ready::Tracks(lane, batch))
}
impl Session {
    /// Recheck the credential and every open lane's grant. Returns when the credential would next expire. `inflight`
    /// is a lane's command whose footage operation just returned: when that lane closes, the command is rejected first.
    async fn recheck(
        &mut self,
        w: &mut Writer,
        inflight: Option<(u16, Uint)>,
    ) -> Result<Option<i64>> {
        // Every change signalled so far is covered by this read; until it succeeds, a recheck is still owed.
        self.fence.borrow_and_update();
        self.recheck_owed = true;
        if self.shared.footage.fail_recheck() {
            return Err(Error::Unavailable);
        }
        let specs = self
            .lanes
            .values()
            .filter(|b| !b.closed)
            .map(|b| (b.spec.clone(), b.generation))
            .collect::<Vec<_>>();
        let proof = self.proof.clone();
        let (dead, silent, expires) = self
            .shared
            .read(move |c| {
                proof.recheck(c, |a| {
                    let mut dead = Vec::new();
                    let mut silent = Vec::new();
                    for (spec, generation) in specs {
                        let live = matches!(spec.source, sw_api::Source::Live {});
                        // The camera's lifecycle comes first, so a disabled or removed camera's lanes close with their own
                        // reasons, and a pending command is rejected with the code a new binding would get.
                        match a.camera_lifecycle(&spec.camera_id)? {
                            Lifecycle::Removed => {
                                dead.push((spec.lane, ("removed", "not_found")));
                                continue;
                            }
                            Lifecycle::Disabled
                                if a.camera_access(&spec.camera_id, live, !live).is_ok() =>
                            {
                                dead.push((spec.lane, ("disabled", "camera_disabled")));
                                continue;
                            }
                            // Disabled and made Active or Hidden again since the lane was bound.
                            _ if a.lifecycle_generation(&spec.camera_id)? != generation
                                && a.camera_access(&spec.camera_id, live, !live).is_ok() =>
                            {
                                dead.push((spec.lane, ("disabled", "camera_disabled")));
                                continue;
                            }
                            _ => {}
                        }
                        // A grant withdrawn from an open lane is "forbidden"; a camera or stream that went away is "unavailable".
                        if a.camera_access(&spec.camera_id, live, !live).is_err() {
                            dead.push((spec.lane, ("forbidden", "superseded")));
                            continue;
                        }
                        match a.media_stream(&spec) {
                            // Hearing may be withdrawn while seeing goes on, and the camera's sound turned off.
                            Ok(_) if spec.sound => match may_listen(a, &spec) {
                                Ok(()) => {}
                                Err(Error::Rule(_)) => silent.push(spec.lane),
                                Err(e) => return Err(e),
                            },
                            Ok(_) => {}
                            Err(Error::Rule("not_found")) => {
                                dead.push((spec.lane, ("unavailable", "superseded")))
                            }
                            Err(e) => return Err(e),
                        }
                    }
                    Ok((dead, silent, a.expires_us()))
                })
            })
            .await?;
        for (lane, (reason, pending)) in dead {
            if let Some((_, request)) = inflight.filter(|(id, _)| *id == lane) {
                rejected(w, request, pending).await?;
            }
            self.close_lane_rejecting(w, lane, reason, pending).await?;
        }
        for lane in silent {
            let Some(b) = self.lanes.get_mut(&lane) else {
                continue;
            };
            // Nothing more of it goes out. The client has to ask again.
            let recorded = b.archive.as_mut().and_then(|a| a.listen(false));
            let Some(end) = b.sound.take().map(|live| live.end()).or(recorded) else {
                continue;
            };
            if b.epoch > 0 {
                let record = picture::sound(&b.spec, b.epoch, end)?;
                send(w, Message::Binary(record)).await?;
            }
        }
        self.recheck_owed = false;
        Ok(expires)
    }
    /// Whether a recheck is owed: a change was signalled since the last recheck that succeeded. Reads only the
    /// in-memory watch.
    fn owed(&mut self) -> bool {
        if self.fence.has_changed().unwrap_or(true) {
            self.recheck_owed = true;
        }
        self.recheck_owed
    }
    /// The output boundary of an awaited footage operation of `lane`: called after the operation
    /// returns and before anything of it is sent. A committed change signalled while it ran is checked first, so a
    /// camera disabled or removed meanwhile closes the lane (its command `request` rejected first) and nothing read
    /// before the change goes out after the change's reply. Returns whether the lane is still open. Without a signalled
    /// change it reads nothing.
    async fn fence(&mut self, w: &mut Writer, lane: u16, request: Option<Uint>) -> Result<bool> {
        if !self.owed() {
            return Ok(self.lanes.get(&lane).is_some_and(|b| !b.closed));
        }
        let give_up = Instant::now() + Duration::from_secs(5);
        loop {
            match self.recheck(w, request.map(|r| (lane, r))).await {
                Ok(_) => break,
                // A busy database holds the output back for a while; it is never sent unchecked.
                Err(e) if transient(&e) && Instant::now() < give_up => {
                    tokio::time::sleep(Duration::from_millis(250)).await
                }
                Err(e) => return Err(e),
            }
        }
        Ok(self.lanes.get(&lane).is_some_and(|b| !b.closed))
    }
    /// A Subscribe or Playback command is the person's activity: restart a browser session's idle clock, at most once
    /// a minute of server time. The touch counts as done only once its write commits; a busy moment tries again at the
    /// next command.
    /// Count an accepted command as activity of a browser session, at most once a minute. Only a cookie has an idle
    /// limit, so apps and keys never take the write lock for it, and a visit has only its end.
    async fn activity(&mut self) -> Result<()> {
        if !self.proof.cookie() || self.watching.is_some() {
            return Ok(());
        }
        let now = sw_control::now_us()?;
        // An absolute difference, so a backward clock step does not hold off the touch.
        if self.touched.is_some_and(|t| now.abs_diff(t) < 60_000_000) {
            return Ok(());
        }
        let proof = self.proof.clone();
        match self
            .shared
            .database(move |c| proof.authorize(c, |_| Ok(())))
            .await
        {
            Ok(()) => {
                self.touched = Some(now);
                Ok(())
            }
            Err(e) if transient(&e) => Ok(()),
            Err(e) => Err(e),
        }
    }
    /// Reattach live lanes whose source restarted. Memory only; no database work.
    fn reattach(&mut self) -> Result<()> {
        let mut available = PREFIX_BUDGET.saturating_sub(retained(&self.lanes));
        for b in self
            .lanes
            .values_mut()
            .filter(|b| b.live.as_ref().is_some_and(|l| l.detached()))
        {
            let live = live::Live::new(self.shared.recorder.live(&b.key.to_string())?, available);
            available = available.saturating_sub(live.retained);
            b.live = Some(live);
        }
        // A camera whose analysis started, stopped or moved to a new bus is noticed here, within a second.
        let lookup = self.shared.live_tracks();
        for t in self.lanes.values_mut().filter_map(|b| b.tracks.as_mut()) {
            t.refresh_from(lookup.as_deref());
        }
        for b in self.lanes.values_mut() {
            if let Some(sound) = b.sound.as_mut().filter(|s| s.detached()) {
                sound.attach(self.shared.recorder.sound(&b.key.to_string())?);
            }
        }
        Ok(())
    }
    /// Through the relay only small streams are sent, except one camera's main stream where the viewer asked for it
    /// (`full_quality`). Every other main lane closes as relayed before a picture of it goes out, whether it was just
    /// opened or the direct path was just lost.
    async fn hold_to_small(&mut self, w: &mut Writer) -> Result<()> {
        if !self.relayed.as_ref().is_some_and(|r| *r.borrow()) {
            return Ok(());
        }
        let main = |b: &&Binding| !b.closed && matches!(b.spec.stream, sw_api::Profile::Main);
        let asked = |b: &&Binding| b.spec.full_quality;
        let mut open = self.lanes.values().filter(main).filter(asked);
        let first = open.next();
        // The camera that is being shown in full stays the one.
        let kept = |b: &Binding| Some(&b.spec.camera_id) == self.full.as_ref();
        if !first.is_some_and(kept) && !open.any(kept) {
            self.full = first.map(|b| b.spec.camera_id.clone());
        }
        let over = self
            .lanes
            .iter()
            .filter(|(_, b)| main(b))
            .filter(|(_, b)| !asked(b) || Some(&b.spec.camera_id) != self.full.as_ref())
            .map(|(&id, _)| id)
            .collect::<Vec<_>>();
        for id in over {
            self.close_lane(w, id, "relayed").await?;
        }
        Ok(())
    }
    /// Tell the demo's count what this socket streams now.
    fn settle(&mut self) {
        if let Some(watching) = &mut self.watching {
            let open = self.lanes.values().filter(|b| !b.closed);
            let (live, recorded) = streams(open.map(|b| &b.spec));
            watching.settle(live, recorded);
        }
    }
    async fn close_lane(&mut self, w: &mut Writer, lane: u16, reason: &str) -> Result<()> {
        self.close_lane_rejecting(w, lane, reason, "superseded")
            .await
    }
    /// Close a lane with `reason`, first rejecting its pending seek or step, if any, with `pending`.
    async fn close_lane_rejecting(
        &mut self,
        w: &mut Writer,
        lane: u16,
        reason: &str,
        pending: &str,
    ) -> Result<()> {
        if let Some(b) = self.lanes.get_mut(&lane) {
            b.live = None;
            b.tracks = None;
            b.sound = None;
            b.stored = None;
            b.ending = None;
            if let Some((request, _)) = b.archive.as_mut().and_then(|a| a.pending.take()) {
                rejected(w, request, pending).await?;
            }
            b.archive = None;
            b.closed = true;
        }
        self.settle();
        reply(
            w,
            MediaReply::Closed {
                lane: NonZeroU16::new(lane).ok_or(Error::Unavailable)?,
                reason: reason.into(),
            },
        )
        .await
    }
    async fn picture(&mut self, w: &mut Writer, id: u16, item: live::Output) -> Result<()> {
        let live::Output::Picture {
            unit,
            reset,
            still,
            edge,
        } = item
        else {
            return Ok(());
        };
        // The live analysis is read only for a key, the only picture that can reset the lane.
        let lookup = if unit.key {
            self.shared.live_tracks()
        } else {
            None
        };
        let b = self.lanes.get_mut(&id).ok_or(Error::Unavailable)?;
        let Some(out) = messages(b, id, unit, reset, still, edge, lookup.as_deref())? else {
            return self.close_lane(w, id, "unsupported").await;
        };
        for message in out {
            feed(w, message).await?;
        }
        Ok(())
    }
    /// The lane reached the end of its binding: it closes as ended, after draining its track records if it has some
    /// in flight (`Binding::finish`).
    async fn end_lane(&mut self, w: &mut Writer, id: u16) -> Result<()> {
        if self.lanes.get_mut(&id).is_some_and(Binding::finish) {
            return Ok(());
        }
        self.close_lane(w, id, "ended").await
    }
    /// Feed a recorded lane's due track records, at most `stored::RECORDS_PER_TURN`, in its current epoch.
    async fn stored(&mut self, w: &mut Writer, id: u16) -> Result<()> {
        let Some(b) = self.lanes.get_mut(&id).filter(|b| !b.closed) else {
            return Ok(());
        };
        for message in stored_messages(b) {
            feed(w, message).await?;
        }
        Ok(())
    }
    /// Feed one track batch on its lane, in the lane's current epoch.
    async fn tracks(&mut self, w: &mut Writer, id: u16, batch: tracks::Out) -> Result<()> {
        let Some(b) = self.lanes.get(&id).filter(|b| !b.closed) else {
            return Ok(());
        };
        for message in track_messages(b, &batch) {
            feed(w, message).await?;
        }
        Ok(())
    }
    /// Feed one record of sound on its lane. While a change is signalled that hasn't been checked, none goes out.
    async fn sound(&mut self, w: &mut Writer, id: u16, sound: sw_wire::Sound) -> Result<()> {
        let unchecked = self.owed();
        let Some(b) = self.lanes.get_mut(&id).filter(|b| !b.closed) else {
            return Ok(());
        };
        if unchecked {
            if let Some(s) = b.sound.as_mut() {
                s.skip();
            }
            return Ok(());
        }
        // A record that cannot be encoded (a time beyond the wire's ±2^53 µs, an empty or huge block) is left out. It may
        // have been the one with the format, so the next starts afresh.
        match picture::sound(&b.spec, b.epoch, sound) {
            Ok(record) => feed(w, record).await?,
            Err(_) => {
                if let Some(s) = b.sound.as_mut() {
                    s.skip();
                }
            }
        }
        Ok(())
    }
    async fn drive(
        &mut self,
        w: &mut Writer,
        rx: &mut mpsc::Receiver<input::Input>,
        initial: Uint,
    ) -> Result<()> {
        reply(w, MediaReply::Accepted { request: initial }).await?;
        let mut turn = Turn::default();
        let mut idle = Instant::now() + Duration::from_secs(10);
        let mut pong = false;
        let mut empty = Some(Instant::now());
        let mut changes = self.shared.recorder.access();
        // Authorization is rechecked when a change is signalled, when the credential reaches its deadline, or after a busy moment; never on a timer.
        let mut deadline: Option<Instant> = None;
        // The credential's expiry in server time, so its deadline is set again if the server clock moves.
        let mut expiry: Option<i64> = None;
        let mut clock = self.shared.clock.subscribe();
        let mut retry: Option<Instant> = None;
        let mut due = true;
        let mut path = self.relayed.clone();
        let mut check = tokio::time::interval(Duration::from_secs(1));
        check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            if self.lanes.values().all(|b| b.closed) {
                if empty.get_or_insert_with(Instant::now).elapsed() >= Duration::from_secs(30) {
                    break;
                }
            } else {
                empty = None;
            }
            if due {
                due = false;
                match self.recheck(w, None).await {
                    Ok(expires) => {
                        expiry = expires;
                        deadline = crate::events::at_server_time(expires);
                    }
                    Err(e) if transient(&e) => {
                        retry = Some(
                            Instant::now()
                                + crate::test_duration("SW_TEST_RECHECK_RETRY_MS")
                                    .unwrap_or(Duration::from_millis(250)),
                        )
                    }
                    Err(e) => return Err(e),
                }
            }
            self.hold_to_small(w).await?;
            // Taken after the recheck, so a lane it closed is never picked.
            let archive_ready = self
                .lanes
                .iter()
                .filter(|(_, b)| {
                    !b.closed
                        && b.ending.is_none()
                        && b.archive
                            .as_ref()
                            .is_some_and(|a| a.credit > 0 && !a.waiting())
                })
                .map(|(id, _)| *id)
                .min_by_key(|id| (*id <= turn.picture, *id));
            tokio::select! {
                biased;
                _=changes.changed()=>{due=true;continue;},
                // The path became the relay or a direct one: the loop's top decides what may still be sent.
                here=async{match path.as_mut(){Some(p)=>p.changed().await.is_ok(),None=>std::future::pending().await}}=>{
                    if !here{path=None;}
                    continue;
                },
                _=async{tokio::time::sleep_until(retry.unwrap_or_else(Instant::now)).await},if retry.is_some()=>{retry=None;due=true;continue;},
                _=async{tokio::time::sleep_until(deadline.unwrap_or_else(Instant::now)).await},if deadline.is_some()=>{
                    // Woken to look at the wall clock: only a credential that is due by it is checked again.
                    if crate::events::still_ahead(expiry){deadline=crate::events::at_server_time(expiry);}else{deadline=None;due=true;}
                    continue;
                },
                moved=clock.changed()=>{
                    if moved.is_err(){break;}
                    if expiry.is_some(){deadline=crate::events::at_server_time(expiry);}
                    continue;
                },
                _=check.tick()=>{
                    self.reattach()?;
                    let expired=self.lanes.iter().filter(|(_,b)|b.archive.as_ref().is_some_and(|a|a.progress.elapsed()>=lane_idle())).map(|(&id,_)|id).collect::<Vec<_>>();
                    let any=!expired.is_empty();
                    for id in expired {self.close_lane(w,id,"idle").await?;}
                    if any && self.lanes.values().all(|b|b.closed){break}
                    continue;
                },
                _=tokio::time::sleep_until(idle)=>{
                    if pong {break}
                    send(w,Message::Ping(b"sw".as_slice().into())).await?;
                    pong=true;idle=Instant::now()+Duration::from_secs(10);
                }
                input=rx.recv()=>{
                    // Only accepted commands count; clock probes, pings, pongs and rejected input never do.
                    match input {
                    Some(input::Input::Command(MediaCommand::Subscribe(set)))=>{
                        let request=set.request;
                        let omitted=self.lanes.iter().filter(|(id,_)|!set.lanes.iter().any(|l|l.lane==**id))
                            .filter_map(|(_,b)|b.archive.as_ref()?.pending.as_ref().map(|p|p.0)).collect::<Vec<_>>();
                        let replaced=replacement(&self.shared,&self.proof,&self.conn,set,&mut self.lanes,self.watching.as_mut()).await;
                        self.settle();
                        match replaced{
                            Ok(())=>{for old in omitted {rejected(w,old,"superseded").await?;}reply(w,MediaReply::Accepted{request}).await?;self.activity().await?},
                            // A credential that stopped authorizing ends the socket; it is not a /media rejection code.
                            Err(Error::Rule("unauthenticated"))=>return Err(Error::Rule("unauthenticated")),
                            Err(Error::Rule(code))=>rejected(w,request,code).await?,
                            // A database or storage failure refuses this replacement only; the socket and its open lanes carry on.
                            Err(e)=>{eprintln!("media subscribe refused: {e}");rejected(w,request,"unavailable").await?},
                        }
                        self.pending.store(false,Ordering::Release);
                    }
                    Some(input::Input::Command(MediaCommand::Playback{request,lane,action}))=>if self.playback(w,lane,request,action).await? {self.activity().await?},
                    Some(input::Input::Clock{id,client_us,received})=>reply(w,MediaReply::Clock{id,client_us,server_rx_us:received,server_tx_us:timestamp()?}).await?,
                    Some(input::Input::Reject(request,code))=>rejected(w,request,code).await?,
                    Some(input::Input::Pong)=>pong=false,
                    Some(input::Input::Ping(bytes))=>send(w,Message::Pong(bytes)).await?,
                    _=>break,
                }},
                Some(id)=std::future::ready(archive_ready)=>{turn.picture=id;self.deliver(w,id).await?;},
                ready=next_ready(&mut self.lanes,turn)=>{
                    // What the other lanes have ready by now goes in the same write, a turn each, unless a change was
                    // signalled; nothing waits for more.
                    let (mut next,mut more,mut woken)=(Some(ready),self.lanes.len(),false);
                    while let Some(ready)=next.take() {
                        turn.note(&ready);
                        match ready {
                            Ready::Live(lane,item)=>self.picture(w,lane,item).await?,
                            Ready::Tracks(lane,batch)=>self.tracks(w,lane,batch).await?,
                            Ready::Sound(lane,sound)=>self.sound(w,lane,sound).await?,
                            Ready::Stored(lane)=>self.stored(w,lane).await?,
                            Ready::Ended(lane)=>self.close_lane(w,lane,"ended").await?,
                            // A following lane at the newest picture looks again on the next turn.
                            Ready::Woken=>{woken=true;break;}
                        }
                        if more>0 && !self.owed() {
                            more-=1;
                            next=next_ready(&mut self.lanes,turn).now_or_never();
                        }
                    }
                    flush(w).await?;
                    if woken {continue;}
                },
            }
            if !pong {
                idle = Instant::now() + Duration::from_secs(10);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod stored_tests;
#[cfg(test)]
mod tracks_tests;
#[cfg(test)]
mod write_tests {
    use super::*;

    /// A viewer on a long line lost its connection, and all its pictures with it, over one slow key picture.
    #[tokio::test(start_paused = true)]
    async fn a_slow_picture_keeps_its_connection_and_a_stuck_one_does_not() {
        let after = |seconds| async move {
            tokio::time::sleep(Duration::from_secs(seconds)).await;
            Ok(())
        };
        assert!(in_time(after(7)).await.is_ok());
        assert!(in_time(after(11)).await.is_err());
    }
}
#[cfg(test)]
mod live_tests {
    use super::*;
    use std::{
        alloc::{GlobalAlloc, Layout, System},
        cell::Cell,
    };

    /// Counts the allocations made on the current thread.
    struct Counting;
    thread_local! {
        static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
    }
    // SAFETY: every call is passed straight to the system allocator; the count is a thread-local integer.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let _ = ALLOCATIONS.try_with(|n| n.set(n.get() + 1));
            // SAFETY: the caller's contract for `alloc` is forwarded unchanged.
            unsafe { System.alloc(layout) }
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            // SAFETY: the caller's contract for `dealloc` is forwarded unchanged.
            unsafe { System.dealloc(ptr, layout) }
        }
    }
    #[global_allocator]
    static COUNTING: Counting = Counting;
    pub(super) fn allocations() -> u64 {
        ALLOCATIONS.with(Cell::get)
    }

    /// Two live lanes deliver a hundred pictures between them without a single allocation: each lane keeps its own
    /// wait for the whole socket, and taking turns between them builds nothing.
    #[test]
    fn live_pictures_are_delivered_without_allocating_per_lane_or_picture() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let bus = sw_ingest::PacketBus::new(0);
        let key = StreamKey::new("gate", sw_media::StreamKind::Main).unwrap();
        let init = include_bytes!("../../sw-store/tests/synthetic-avc.init");
        let at = init.windows(4).rposition(|p| p == b"avc1").unwrap() - 4;
        let len = u32::from_be_bytes(init[at..at + 4].try_into().unwrap()) as usize;
        let parameters = Arc::new(sw_media::Parameters {
            codec: sw_media::Codec::H264,
            width: 640,
            height: 360,
            sample_entry: init[at..at + len].to_vec().into(),
        });
        let mut lanes: Bindings = (1..=2u16)
            .map(|lane| {
                let spec: Lane = serde_json::from_value(serde_json::json!({
                    "lane": lane, "camera_id": "11111111-0000-4000-8000-000000000001", "stream": "main",
                    "source": {"kind": "live"}, "codecs": ["avc"], "tracks": false
                }))
                .unwrap();
                let binding = Binding {
                    spec,
                    key: key.clone(),
                    live: Some(live::Live::new(Some(bus.clone()), PREFIX_BUDGET)),
                    archive: None,
                    tracks: None,
                    stored: None,
                    sound: None,
                    ending: None,
                    epoch: 0,
                    closed: false,
                    generation: 0,
                };
                (lane, binding)
            })
            .collect();
        for n in 0..50u64 {
            bus.publish(sw_media::AccessUnit {
                parameters: parameters.clone(),
                key: n == 0,
                wall_us: n as i64 * 50_000,
                arrival_us: n as i64 * 50_000,
                sequence: n,
                camera_tick: n as i64 * 4500,
                nominal_ticks: 4500,
                data: axum::body::Bytes::from_static(&[0, 0, 0, 3, 0x65, 1, 1]),
            });
        }
        runtime.block_on(async {
            let mut last = 0;
            let mut served = [0u64; 3];
            let before = allocations();
            for _ in 0..100 {
                let (lane, item) = next_live(&mut lanes, last).await;
                last = lane;
                let live::Output::Picture { unit, .. } = item else {
                    panic!("detached")
                };
                assert_eq!(unit.sequence, served[lane as usize]);
                served[lane as usize] += 1;
                drop(unit);
            }
            let made = allocations() - before;
            assert_eq!(made, 0, "{made} allocations for 100 pictures");
            // The lanes took turns.
            assert_eq!(served, [0, 50, 50]);
        });
    }

    pub(super) fn avc() -> Arc<sw_media::Parameters> {
        let init = include_bytes!("../../sw-store/tests/synthetic-avc.init");
        let at = init.windows(4).rposition(|p| p == b"avc1").unwrap() - 4;
        let len = u32::from_be_bytes(init[at..at + 4].try_into().unwrap()) as usize;
        Arc::new(sw_media::Parameters {
            codec: sw_media::Codec::H264,
            width: 640,
            height: 360,
            sample_entry: init[at..at + len].to_vec().into(),
        })
    }

    /// Three cameras start together: their first pictures go out smallest first, then all take turns in lane order, each
    /// camera's pictures in their own order.
    #[test]
    fn the_smallest_first_picture_goes_first() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let _in = runtime.enter();
        let avc = avc();
        let mut lanes = Bindings::new();
        for (id, bytes) in [(1, 900), (2, 100), (3, 400)] {
            let bus = sw_ingest::PacketBus::new(0);
            for n in 0..3u64 {
                bus.publish(sw_media::AccessUnit {
                    parameters: avc.clone(),
                    key: n == 0,
                    wall_us: n as i64 * 50_000,
                    arrival_us: n as i64 * 50_000,
                    sequence: n,
                    camera_tick: n as i64 * 4500,
                    nominal_ticks: 4500,
                    data: vec![0; if n == 0 { bytes } else { 10 }].into(),
                });
            }
            lanes.insert(id, lane(&bus).remove(&1).unwrap());
        }
        let (mut last, mut sent) = (0, vec![]);
        while let Some((lane, live::Output::Picture { unit, .. })) =
            next_live(&mut lanes, last).now_or_never()
        {
            last = lane;
            sent.push((lane, unit.sequence));
        }
        assert_eq!(
            sent,
            [
                (2, 0),
                (3, 0),
                (1, 0),
                (2, 1),
                (3, 1),
                (1, 1),
                (2, 2),
                (3, 2),
                (1, 2)
            ]
        );
    }

    pub(super) fn publish(
        bus: &sw_ingest::PacketBus,
        parameters: &Arc<sw_media::Parameters>,
        n: u64,
        key: bool,
    ) {
        bus.publish(sw_media::AccessUnit {
            parameters: parameters.clone(),
            key,
            wall_us: n as i64 * 100_000,
            arrival_us: n as i64 * 100_000,
            sequence: n,
            camera_tick: n as i64 * 9000,
            nominal_ticks: 9000,
            data: axum::body::Bytes::from_static(&[0, 0, 0, 3, 0x65, 1, 1]),
        });
    }

    /// One live lane on `bus`, joined now.
    fn lane(bus: &sw_ingest::PacketBus) -> Bindings {
        let spec: Lane = serde_json::from_value(serde_json::json!({
            "lane": 1, "camera_id": "11111111-0000-4000-8000-000000000001", "stream": "main",
            "source": {"kind": "live"}, "codecs": ["avc"], "tracks": false
        }))
        .unwrap();
        let binding = Binding {
            spec,
            key: StreamKey::new("gate", sw_media::StreamKind::Main).unwrap(),
            live: Some(live::Live::new(Some(bus.clone()), PREFIX_BUDGET)),
            archive: None,
            tracks: None,
            stored: None,
            sound: None,
            ending: None,
            epoch: 0,
            closed: false,
            generation: 0,
        };
        [(1, binding)].into()
    }

    /// What the lane sends for its next picture, read when the test chooses: whether a Timing message for a new
    /// epoch went first, the epoch, the picture's sequence, and whether it is a key and a still.
    async fn sent(lanes: &mut Bindings) -> (bool, u32, u64, bool, bool) {
        let (id, item) = next_live(lanes, 0).await;
        let live::Output::Picture {
            unit,
            reset,
            still,
            edge,
        } = item
        else {
            panic!("detached")
        };
        let (sequence, key) = (unit.sequence, unit.key);
        let b = lanes.get_mut(&id).unwrap();
        let out = messages(b, id, unit, reset, still, edge, None)
            .unwrap()
            .unwrap();
        let timing = out.len() == 2;
        if timing {
            assert_eq!(out[0], picture::timing(id, b.epoch, 0, 0).unwrap());
        }
        (timing, b.epoch, sequence, key, still)
    }

    /// A viewer that falls behind the live stream overflows its lane's queue. What follows is a fresh epoch: its
    /// Timing message, then a key that resets the decoder, before any other picture.
    #[test]
    fn a_lane_that_overflows_resumes_with_a_fresh_epoch_timing_and_a_reset_key() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let bus = sw_ingest::PacketBus::new(0);
        let avc = avc();
        for n in 0..5 {
            publish(&bus, &avc, n, n == 0);
        }
        let mut lanes = lane(&bus);
        runtime.block_on(async {
            assert_eq!(sent(&mut lanes).await, (true, 1, 0, true, false));
            for n in 1..5 {
                assert_eq!(sent(&mut lanes).await, (false, 1, n, false, false));
            }
            // Far more than the queue holds arrive while the viewer reads nothing.
            for n in 5..400 {
                publish(&bus, &avc, n, n % 10 == 0);
            }
            let (timing, epoch, first, key, still) = sent(&mut lanes).await;
            assert!(
                timing && key && !still,
                "the first picture after the overflow is not a reset key"
            );
            assert_eq!(epoch, 2);
            assert!(first > 5 && first % 10 == 0, "resumed at {first}");
            for n in first + 1..first + 5 {
                assert_eq!(sent(&mut lanes).await, (false, 2, n, false, false));
            }
        });
    }

    /// A lane that joins while the source is away is given its still key, marked as a still; the next key the
    /// source sends resets the decoder in a new epoch, and the deltas between are never sent.
    #[test]
    fn a_still_key_is_followed_by_the_natural_reset_key() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let bus = sw_ingest::PacketBus::new(0);
        let avc = avc();
        for n in 0..4 {
            publish(&bus, &avc, n, n == 0);
        }
        bus.reset();
        let mut lanes = lane(&bus);
        runtime.block_on(async {
            assert_eq!(sent(&mut lanes).await, (true, 1, 0, true, true));
            for n in 4..8 {
                publish(&bus, &avc, n, n == 6);
            }
            assert_eq!(sent(&mut lanes).await, (true, 2, 6, true, false));
            assert_eq!(sent(&mut lanes).await, (false, 2, 7, false, false));
        });
    }
}
