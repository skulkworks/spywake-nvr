//! Talking through a camera (`GET /v0/cameras/{id}/talk`, capability `camera.talk`): the socket `sw.talk.v0`.
//!
//! - **The socket** stays open while the client's bar is, and carries one talk after another. Each runs in a task of its
//!   own ([`one`]), which the socket only hands the blocks to, so a slow camera never holds up a `stop`.
//! - **One talker for each camera** ([`desk`]). The connection to the camera is opened at `start` and closed at the end.
//! - **Every way out is written down:** once a talk is in the log, its end is too, and everybody is told.
pub(crate) mod ask;
mod desk;
mod voice;
use crate::{
    Peer, Shared,
    events::{at_server_time, still_ahead},
    http::{Proof, error, transient},
    sockets::{Kind, Slot},
};
use axum::{
    Extension,
    extract::{
        FromRequestParts, Path, Request, State,
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade},
    },
    http::header,
    response::{IntoResponse, Response},
};
pub(crate) use desk::Desk;
use desk::{Claim, Tail};
use std::{sync::Arc, time::Duration};
use sw_api::{Id, TALK_LONGEST_US, TALK_PROTOCOL, TalkCommand, TalkReply};
use sw_control::{Credential, Error, Result};
use tokio::{
    sync::{Semaphore, mpsc, oneshot, watch},
    task::JoinHandle,
    time::{Instant, sleep_until, timeout},
};
use voice::{Arrivals, Block, Way};

/// A talk is over when nothing has come for this long.
const SILENCE: Duration = Duration::from_secs(1);
/// Blocks a talk may have waiting: two seconds of the usual ones. More are dropped, as they would be too late anyway.
const WAITING: usize = 100;
/// How long after a talk began its camera's recording is looked at.
const GUARD: Duration = Duration::from_secs(5);
/// Talks of one socket that may be on their way out as the next begins. More come only from a client gone wrong.
const ENDING: usize = 4;
const PING: Duration = Duration::from_secs(10);

pub(crate) async fn socket(
    State(shared): State<Arc<Shared>>,
    Extension(peer): Extension<Peer>,
    Path(raw): Path<String>,
    req: Request,
) -> Response {
    match upgrade(shared, peer, raw, req).await {
        Ok(r) => r,
        Err(e) => error(e),
    }
}

async fn upgrade(shared: Arc<Shared>, peer: Peer, raw: String, req: Request) -> Result<Response> {
    let (mut parts, _) = req.into_parts();
    let proof = Proof::read(peer, &parts.headers, &parts.method, &shared.origin)?;
    let auth = proof.clone();
    let (principal, camera) = shared
        .read(move |c| {
            auth.read_only(c, |a| {
                // Only somebody signed in learns that an ID isn't one.
                let camera = Id::try_from(raw).map_err(|_| Error::Rule("malformed"))?;
                a.talk_right(&camera)?;
                Ok((a.session().principal_id.clone(), camera))
            })
        })
        .await?;
    if !parts
        .headers
        .get_all(header::SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|v| v.trim() == TALK_PROTOCOL)
    {
        return Err(Error::Rule("malformed"));
    }
    let ws = WebSocketUpgrade::from_request_parts(&mut parts, &())
        .await
        .map_err(|_| Error::Rule("malformed"))?;
    let slot = shared.sockets.open(Kind::Talk, principal)?;
    Ok(ws
        .max_message_size(4096)
        .max_frame_size(4096)
        .protocols([TALK_PROTOCOL])
        .on_upgrade(move |ws| run(ws, shared, proof, camera, slot))
        .into_response())
}

async fn send(ws: &mut WebSocket, msg: Message) -> bool {
    matches!(
        timeout(Duration::from_secs(3), ws.send(msg)).await,
        Ok(Ok(()))
    )
}

/// Why the socket is closed by the server.
fn close(code: u16, reason: &'static str) -> Option<CloseFrame> {
    Some(CloseFrame {
        code,
        reason: reason.into(),
    })
}

async fn run(mut ws: WebSocket, shared: Arc<Shared>, proof: Proof, camera: Id, _slot: Slot) {
    let (replies, mut answers) = mpsc::channel::<TalkReply>(16);
    // The talk that goes on, if one does: dropping its sender ends it.
    let mut blocks: Option<mpsc::Sender<Block>> = None;
    let mut last = 0;
    let mut before: Option<JoinHandle<()>> = None;
    // Each talk that isn't over yet holds one.
    let places = Arc::new(Semaphore::new(ENDING));
    let mut access = shared.recorder.access();
    let mut idle = Instant::now() + PING;
    let mut waiting_pong = false;
    // Whether the caller is still signed in: looked at now, whenever something changed, and when the sign-in runs out.
    let mut look = Some(Instant::now());
    let mut expiry = None;
    let mut deadline: Option<Instant> = None;
    let closing = loop {
        tokio::select! {
            changed = access.changed() => {
                if changed.is_err() { break None; }
                look = Some(Instant::now());
            }
            () = async { sleep_until(look.unwrap_or_else(Instant::now)).await }, if look.is_some() => {
                look = None;
                let auth = proof.clone();
                match shared.read(move |c| auth.recheck(c, |a| Ok(a.expires_us()))).await {
                    Ok(expires) => {
                        expiry = expires;
                        deadline = at_server_time(expires);
                    }
                    Err(e) if transient(&e) => {
                        look = Some(Instant::now() + Duration::from_millis(250));
                    }
                    Err(Error::Rule("unauthenticated")) => break close(1008, "unauthenticated"),
                    Err(_) => break None,
                }
            }
            () = async { sleep_until(deadline.unwrap_or_else(Instant::now)).await }, if deadline.is_some() => {
                if still_ahead(expiry) {
                    deadline = at_server_time(expiry);
                } else {
                    deadline = None;
                    look = Some(Instant::now());
                }
            }
            // This function keeps a sender, so there is always one.
            Some(reply) = answers.recv() => {
                let Ok(text) = serde_json::to_string(&reply) else { break None };
                if !send(&mut ws, Message::Text(text.into())).await { break None; }
            }
            () = sleep_until(idle) => {
                if waiting_pong || !send(&mut ws, Message::Ping(b"sw".as_slice().into())).await {
                    break None;
                }
                waiting_pong = true;
                idle = Instant::now() + PING;
            }
            message = ws.recv() => {
                let message = match message {
                    Some(Ok(message)) => message,
                    _ => break None,
                };
                if !waiting_pong {
                    idle = Instant::now() + PING;
                }
                match message {
                    Message::Pong(v) if v.as_ref() == b"sw" => {
                        waiting_pong = false;
                        idle = Instant::now() + PING;
                    }
                    Message::Ping(_) | Message::Pong(_) => {}
                    Message::Close(_) => break None,
                    Message::Binary(bytes) => {
                        let Some(block) = Block::read(&bytes) else {
                            break close(1002, "malformed");
                        };
                        // One that comes when nobody talks was on its way as the talk ended.
                        if let Some(talk) = &blocks {
                            let _ = talk.try_send(block);
                        }
                    }
                    Message::Text(text) => match serde_json::from_str(&text) {
                        Ok(TalkCommand::Start { talk }) if talk > last => {
                            last = talk;
                            blocks = None;
                            let Ok(place) = places.clone().try_acquire_owned() else {
                                let reply = TalkReply::Refused {
                                    talk,
                                    reason: "unavailable".into(),
                                    name: None,
                                };
                                let Ok(text) = serde_json::to_string(&reply) else { break None };
                                if !send(&mut ws, Message::Text(text.into())).await { break None; }
                                continue;
                            };
                            let (sender, receiver) = mpsc::channel(WAITING);
                            // The one before ends, and this one waits for it.
                            blocks = Some(sender);
                            let talking = one(
                                shared.clone(),
                                proof.clone(),
                                camera.clone(),
                                (talk, replies.clone()),
                                receiver,
                                before.take(),
                            );
                            before = Some(tokio::spawn(async move {
                                talking.await;
                                drop(place);
                            }));
                        }
                        Ok(TalkCommand::Stop { talk }) if talk <= last => {
                            if talk == last {
                                blocks = None;
                            }
                        }
                        _ => break close(1002, "malformed"),
                    },
                }
            }
        }
    };
    drop(blocks);
    let _ = send(&mut ws, Message::Close(closing)).await;
}

/// How a talk that never began was refused: the reason, and with `busy` who is talking.
type No = (&'static str, Option<String>);

/// One talk, from `start` to its end. `blocks` closes when the button is let go, or the socket is gone.
async fn one(
    shared: Arc<Shared>,
    proof: Proof,
    camera: Id,
    (talk, replies): (u32, mpsc::Sender<TalkReply>),
    mut blocks: mpsc::Receiver<Block>,
    before: Option<JoinHandle<()>>,
) {
    if let Some(before) = before {
        let _ = before.await;
    }
    let ended = |reason: &str| TalkReply::Ended {
        talk,
        reason: reason.into(),
    };
    // Before anything is asked of it, so that no change is missed.
    let access = shared.recorder.access();
    let (claim, way) = match begin(&shared, &proof, &camera, &mut blocks).await {
        Ok(Some(begun)) => begun,
        Ok(None) => {
            let _ = replies.send(ended("stopped")).await;
            return;
        }
        Err((reason, name)) => {
            let reply = TalkReply::Refused {
                talk,
                reason: reason.into(),
                name,
            };
            let _ = replies.send(reply).await;
            return;
        }
    };
    let (auth, id) = (proof.clone(), camera.clone());
    let began = shared
        .database(move |c| auth.authorize(c, |a| a.talk_began(&id)))
        .await;
    let began = match began {
        Ok(Ok(began)) => began,
        no => {
            let reason = match no {
                Ok(Err(no)) => no.as_str(),
                _ => "unavailable",
            };
            let reply = TalkReply::Refused {
                talk,
                reason: reason.into(),
                name: None,
            };
            claim.leave(Tail::new(|_| way.close()));
            let _ = replies.send(reply).await;
            return;
        }
    };
    shared.recorder.journal_grew();
    let start = Instant::now();
    let mut talking = Talking {
        shared: &shared,
        proof: &proof,
        camera: &camera,
        blocks,
        access,
        way,
        doubt: None,
    };
    let reason = talking.run(claim.quiet_there(), talk, &replies).await;
    let way = talking.way;
    let lasted = i64::try_from(start.elapsed().as_micros()).unwrap_or(i64::MAX);
    // The camera is still told the last words while everybody hears that it is over.
    let gone = reason == "camera";
    let tail = Tail::new(move |cut| async move {
        if !gone {
            way.last_words(cut).await;
        }
    });
    // Whoever hears that it is over may start at once, so the place is free by then, unless the database keeps us waiting.
    let mut untold = Some(ended(reason));
    for _ in 0..10 {
        let id = camera.clone();
        let written = shared
            .database(move |c| {
                c.authorized(Credential::Owner, "server", |a| {
                    a.talk_ended(&id, began.seq, lasted)
                })
            })
            .await;
        match written {
            Err(e) if transient(&e) => {
                if let Some(ended) = untold.take() {
                    let _ = replies.send(ended).await;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            Err(e) => {
                eprintln!("the end of a talk could not be written down: {e}");
                break;
            }
            Ok(()) => break,
        }
    }
    shared.recorder.journal_grew();
    claim.spoke(tail);
    if let Some(ended) = untold {
        let _ = replies.send(ended).await;
    }
}

/// Gets the camera to listen: checks, the camera's one place, and a connection. None when the button was let go meanwhile.
async fn begin(
    shared: &Arc<Shared>,
    proof: &Proof,
    camera: &Id,
    blocks: &mut mpsc::Receiver<Block>,
) -> std::result::Result<Option<(Claim, Way)>, No> {
    // Let go while the talk before it was still ending.
    if blocks.is_closed() {
        return Ok(None);
    }
    let (auth, id) = (proof.clone(), camera.clone());
    let may = shared
        .read(move |c| auth.recheck(c, |a| Ok((a.may_talk(&id)?, a.talker()?))))
        .await;
    let name = match may {
        Ok((Ok(()), name)) => name,
        Ok((Err(no), _)) => return Err((no.as_str(), None)),
        Err(Error::Rule("unauthenticated")) => return Err(("forbidden", None)),
        Err(_) => return Err(("unavailable", None)),
    };
    let mut claim = shared
        .talks
        .claim(camera, &name)
        .map_err(|who| ("busy", Some(who)))?;
    let id = camera.clone();
    let target = shared
        .read(move |c| c.read(Credential::Owner, "server", |a| a.speaker_target(&id)))
        .await
        .map_err(|_| ("unavailable", None))?
        .ok_or(("off", None))?;
    let tail = claim.tail();
    let lanes = shared.recorder.monitors(&target.archive_name);
    let connecting = {
        let shared = shared.clone();
        tokio::spawn(async move {
            // The connection before this one goes first: a camera may have room for one.
            if let Some(tail) = tail {
                tail.end().await;
            }
            let recording = desk::Recording::now(lanes);
            Ok((ask::open(&shared, &target).await?, recording))
        })
    };
    // Never cut off in the middle: a login left without an answer counts as refused.
    let mut connecting = connecting;
    let opened = tokio::select! {
        opened = &mut connecting => opened.map_err(|_| ("unavailable", None))?,
        () = async { while blocks.recv().await.is_some() {} } => {
            claim.leave(Tail::new(|_| async move {
                if let Ok(Ok((way, _))) = connecting.await {
                    way.close().await;
                }
            }));
            return Ok(None);
        }
    };
    let (way, recording): (Way, _) = opened.map_err(|reason| (reason, None))?;
    tokio::spawn(guard(shared.clone(), camera.clone(), recording));
    Ok(Some((claim, way)))
}

/// Looks at the camera's recording five seconds after its speaker was opened. One that broke off twice costs the camera
/// its speaker.
async fn guard(shared: Arc<Shared>, camera: Id, recording: desk::Recording) {
    tokio::time::sleep(GUARD).await;
    if !shared.talks.recording_held(&camera, !recording.broke()) {
        return;
    }
    let id = camera.clone();
    let turned = shared
        .database(move |c| c.authorized(Credential::Owner, "server", |a| a.turn_speaker_off(&id)))
        .await;
    match turned {
        Ok(()) => {
            eprintln!(
                "a camera's speaker was turned off: its recording broke off twice as somebody began to talk"
            );
            shared.recorder.changed();
        }
        Err(e) => eprintln!("a camera's speaker could not be turned off: {e}"),
    }
}

/// What a talk waits for.
enum Next {
    Block(Block),
    LetGo,
    Gone,
    Changed,
    Time,
}

/// A talk with the camera listening.
struct Talking<'a> {
    shared: &'a Arc<Shared>,
    proof: &'a Proof,
    camera: &'a Id,
    blocks: mpsc::Receiver<Block>,
    access: watch::Receiver<u64>,
    way: Way,
    /// When to look at the right again after a busy moment kept us from it.
    doubt: Option<Instant>,
}

impl Talking<'_> {
    async fn next(&mut self, until: Instant) -> Next {
        let until = self.doubt.map_or(until, |doubt| doubt.min(until));
        tokio::select! {
            block = self.blocks.recv() => block.map_or(Next::LetGo, Next::Block),
            () = self.way.gone() => Next::Gone,
            _ = self.access.changed() => Next::Changed,
            () = sleep_until(until) => Next::Time,
        }
    }

    /// Why this talk may not go on, if it may not.
    async fn withdrawn(&mut self) -> Option<&'static str> {
        self.doubt = None;
        let (auth, id) = (self.proof.clone(), self.camera.clone());
        let may = self
            .shared
            .read(move |c| auth.recheck(c, |a| a.may_talk(&id)))
            .await;
        match may {
            Ok(Ok(())) => None,
            Ok(Err(sw_control::NoTalk::Forbidden)) => Some("forbidden"),
            Ok(Err(_)) => Some("off"),
            Err(e) if transient(&e) => {
                self.doubt = Some(Instant::now() + Duration::from_millis(250));
                None
            }
            Err(_) => Some("forbidden"),
        }
    }

    /// Waits until `until`, or until the talk has to end. Blocks that come meanwhile are too early.
    async fn wait(&mut self, until: Instant) -> Option<&'static str> {
        loop {
            match self.next(until).await {
                Next::Block(_) => {}
                Next::LetGo => return Some("stopped"),
                Next::Gone => return Some("camera"),
                Next::Time if Instant::now() >= until => return None,
                Next::Changed | Next::Time => {
                    if let Some(reason) = self.withdrawn().await {
                        return Some(reason);
                    }
                }
            }
        }
    }

    /// The tone, `ready`, and the voice, until something ends it: what did.
    async fn run(
        &mut self,
        tone: bool,
        talk: u32,
        replies: &mpsc::Sender<TalkReply>,
    ) -> &'static str {
        if tone {
            let mut at = Instant::now();
            for part in sw_talk::tone().chunks(voice::BLOCK) {
                if self.way.say(part, 0).await.is_err() {
                    return "camera";
                }
                at += voice::BLOCK_TIME;
                if let Some(reason) = self.wait(at).await {
                    return reason;
                }
            }
        }
        while self.blocks.try_recv().is_ok() {}
        let ready = TalkReply::Ready {
            talk,
            rate: sw_api::TALK_RATE,
            block_samples: sw_api::TALK_BLOCK_SAMPLES,
            // A minute fits.
            longest_us: (TALK_LONGEST_US as u64).try_into().expect("a minute"),
        };
        if replies.send(ready).await.is_err() {
            return "stopped";
        }
        let mut voice = sw_talk::Voice::default();
        let mut arrivals = Arrivals::default();
        let mut heard = Instant::now();
        let longest = heard + Duration::from_micros(TALK_LONGEST_US.unsigned_abs());
        loop {
            match self.next(longest.min(heard + SILENCE)).await {
                Next::Block(mut block) => {
                    heard = block.came;
                    let Some(gap) = arrivals.take(&block) else {
                        continue;
                    };
                    voice.process(&mut block.samples);
                    if self.way.say(&block.samples, gap).await.is_err() {
                        return "camera";
                    }
                }
                Next::LetGo => return "stopped",
                Next::Gone => return "camera",
                Next::Time if Instant::now() >= longest => return "longest",
                Next::Time if Instant::now() >= heard + SILENCE => return "silence",
                Next::Changed | Next::Time => {
                    if let Some(reason) = self.withdrawn().await {
                        return reason;
                    }
                }
            }
            // Blocks that never stop coming must not hide the end.
            if Instant::now() >= longest {
                return "longest";
            }
        }
    }
}

/// Signals a [`Tail`] to hurry.
type Cut = oneshot::Receiver<()>;
