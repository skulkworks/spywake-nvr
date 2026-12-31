//! Resume from durable revisions on one ordered writer; stalled clients hold no SQLite transaction.
use super::{
    Peer, Shared,
    http::{Proof, error, transient},
    sockets::{Kind, Slot},
    visits::{Socket, Visitor, Watching},
};
use axum::{
    Extension,
    extract::{
        FromRequestParts, Request, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::header,
    response::{IntoResponse, Response},
};
use std::{sync::Arc, time::Duration};
use sw_api::{Event, Resume};
use sw_control::{Error, Result};
use tokio::time::{Instant, sleep_until, timeout};

pub(crate) async fn events(
    State(shared): State<Arc<Shared>>,
    Extension(peer): Extension<Peer>,
    req: Request,
) -> Response {
    match upgrade(shared, peer, req).await {
        Ok(r) => r,
        Err(e) => error(e),
    }
}

async fn upgrade(shared: Arc<Shared>, peer: Peer, req: Request) -> Result<Response> {
    let (mut parts, _) = req.into_parts();
    let proof = Proof::read(peer, &parts.headers, &parts.method, &shared.origin)?;
    let auth = proof.clone();
    let principal = shared
        .read(move |c| auth.read_only(c, |a| Ok(a.session().principal_id.clone())))
        .await?;
    if !parts
        .headers
        .get_all(header::SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|v| v.trim() == "sw.events.v0")
    {
        return Err(Error::Rule("malformed"));
    }
    let resume: Resume = serde_urlencoded::from_str(parts.uri.query().unwrap_or(""))
        .map_err(|_| Error::Rule("malformed"))?;
    let ws = WebSocketUpgrade::from_request_parts(&mut parts, &())
        .await
        .map_err(|_| Error::Rule("malformed"))?;
    let visitor = parts.extensions.get::<Visitor>().cloned();
    let watching = Watching::begin(&shared, visitor, Socket::Events)?;
    let slot = (shared.sockets.open(Kind::Events, principal)?, watching);
    Ok(ws
        .max_message_size(65536)
        .max_frame_size(65536)
        .protocols(["sw.events.v0"])
        .on_upgrade(move |ws| run(ws, shared, proof, resume, slot))
        .into_response())
}

/// Wall-clock instant for a server time in microseconds, for rechecking a credential when it would expire. It is
/// never more than ten minutes away, so a step of the wall clock in either direction is noticed within ten minutes
/// even in a build where nothing signals it: see [`still_ahead`].
pub(crate) fn at_server_time(us: Option<i64>) -> Option<Instant> {
    let now = sw_control::now_us().ok()?;
    let wait = Duration::from_micros(u64::try_from(us?.saturating_sub(now)).unwrap_or(0));
    Some(Instant::now() + wait.min(recheck_wait()))
}

/// The longest a socket sleeps before looking at the wall clock again.
fn recheck_wait() -> Duration {
    crate::test_duration("SW_TEST_CLOCK_RECHECK_MS").unwrap_or(Duration::from_secs(600))
}

/// Whether a server time is still in the future by the wall clock, so a timer from [`at_server_time`] that fired
/// early only needs setting again, with no database work.
pub(crate) fn still_ahead(us: Option<i64>) -> bool {
    us.zip(sw_control::now_us().ok())
        .is_some_and(|(at, now)| at > now)
}

/// When to look again for the checkpoint slot after `slot`: when it is due by server time, and at least every ten
/// minutes, so a step of the wall clock is noticed without any database work.
fn slot_timer(slot: i64) -> Instant {
    let at = at_server_time(Some(slot.saturating_add(sw_control::CHECKPOINT_US)))
        .unwrap_or_else(Instant::now);
    at.min(Instant::now() + Duration::from_secs(600))
}

async fn send(ws: &mut WebSocket, msg: Message) -> bool {
    matches!(
        timeout(Duration::from_secs(3), ws.send(msg)).await,
        Ok(Ok(()))
    )
}

async fn run(
    mut ws: WebSocket,
    shared: Arc<Shared>,
    proof: Proof,
    resume: Resume,
    _slot: (Slot, Option<Watching>),
) {
    // `after` is the last revision delivered to the client; `scanned` may run ahead over transactions it cannot see.
    let mut after = u64::from(resume.after);
    let mut scanned = after;
    let generation = resume.generation;
    let mut idle = Instant::now() + Duration::from_secs(10);
    let mut waiting_pong = false;
    let mut access = shared.recorder.access();
    let mut journal = shared.recorder.journal();
    // An idle socket touches the database only when access may have changed, the journal has grown past what it
    // scanned, its credential reaches its deadline, or a busy moment asked it to retry.
    let mut due = true;
    let mut retry: Option<Instant> = None;
    let mut deadline: Option<Instant> = None;
    // The credential's expiry in server time, so its deadline is set again if the server clock moves.
    let mut expiry: Option<i64> = None;
    let mut closing = None;
    // Skipped history is checkpointed on fixed slots of server time: once when the socket opens, then as each slot
    // passes. A change never prompts one, so a checkpoint never tells a viewer when something it cannot see happened.
    let mut clock = shared.clock.subscribe();
    let mut slot = sw_control::now_us().map_or(0, sw_control::checkpoint_slot);
    let mut checkpoint = Some(slot);
    let mut next_slot = slot_timer(slot);
    loop {
        if due {
            let auth = proof.clone();
            let g = generation.clone();
            let result = shared
                .read(move |c| {
                    auth.recheck(c, |a| {
                        Ok((a.next_event(&g, after, scanned)?, a.expires_us()))
                    })
                })
                .await;
            match result {
                Ok(((Some(event), _), expires)) => {
                    expiry = expires;
                    deadline = at_server_time(expires);
                    let Ok(text) = serde_json::to_string(&event) else {
                        break;
                    };
                    if !send(&mut ws, Message::Text(text.into())).await {
                        break;
                    }
                    match event {
                        Event::Transaction { revision, .. } => {
                            after = u64::from(revision);
                            scanned = after;
                        }
                        Event::Reset { .. } => break,
                    }
                    if !waiting_pong {
                        idle = Instant::now() + Duration::from_secs(10);
                    }
                    due = shared.journal.get() > scanned;
                    if due {
                        continue;
                    }
                }
                Ok(((None, position), expires)) => {
                    expiry = expires;
                    deadline = at_server_time(expires);
                    // Keep scanning while invisible transactions advance the position.
                    due = position > scanned;
                    scanned = position;
                    if due {
                        continue;
                    }
                }
                Err(e) if transient(&e) => {
                    due = false;
                    retry = Some(Instant::now() + Duration::from_millis(250));
                }
                Err(Error::Rule("unauthenticated")) => {
                    closing = Some(1008);
                    break;
                }
                Err(_) => break,
            }
        }
        // A due checkpoint runs once the journal is scanned up to date, so it covers everything committed by its slot.
        if !due
            && retry.is_none()
            && let Some(at) = checkpoint
        {
            let auth = proof.clone();
            let g = generation.clone();
            let result = shared
                .read(move |c| auth.recheck(c, |a| a.checkpoint(&g, after, scanned, at)))
                .await;
            match result {
                Ok(event) => {
                    checkpoint = None;
                    if let Some(event) = event {
                        let Ok(text) = serde_json::to_string(&event) else {
                            break;
                        };
                        if !send(&mut ws, Message::Text(text.into())).await {
                            break;
                        }
                        if let Event::Transaction { revision, .. } = event {
                            after = u64::from(revision);
                        }
                    }
                }
                Err(e) if transient(&e) => {
                    retry = Some(Instant::now() + Duration::from_millis(250))
                }
                Err(Error::Rule("unauthenticated")) => {
                    closing = Some(1008);
                    break;
                }
                Err(_) => break,
            }
        }
        tokio::select! {
            changed=access.changed()=>{if changed.is_err(){break;} due=true;},
            grown=journal.changed()=>{if grown.is_err(){break;} due|=shared.journal.get()>scanned;},
            _=sleep_until(next_slot)=>{
                let now=sw_control::now_us().map_or(slot,sw_control::checkpoint_slot);
                if now>slot {slot=now;checkpoint=Some(slot);due=true;}
                next_slot=slot_timer(slot);
            }
            moved=clock.changed()=>{if moved.is_err(){break;} next_slot=slot_timer(slot); deadline=at_server_time(expiry);},
            _=async{sleep_until(retry.unwrap_or_else(Instant::now)).await},if retry.is_some()=>{retry=None;due=true;},
            _=async{sleep_until(deadline.unwrap_or_else(Instant::now)).await},if deadline.is_some()=>{
                if still_ahead(expiry){deadline=at_server_time(expiry);}else{deadline=None;due=true;}
            },
            _=sleep_until(idle)=>{
                if waiting_pong || !send(&mut ws,Message::Ping(b"sw".as_slice().into())).await{break;}
                waiting_pong=true;
                idle=Instant::now()+Duration::from_secs(10);
            }
            msg=ws.recv()=>match msg{
                Some(Ok(Message::Pong(v))) if v.as_ref()==b"sw"=>{waiting_pong=false;idle=Instant::now()+Duration::from_secs(10);}
                // Nothing on the event socket is the person's activity, a ping included.
                Some(Ok(Message::Ping(_)))=>{
                    if !waiting_pong {idle=Instant::now()+Duration::from_secs(10);}
                }
                _=>break,
            }
        }
    }
    // A credential that stopped authorizing (revoked, logged out or expired) closes with 1008; the client's next upgrade gets 401.
    let close = closing.map(|code| axum::extract::ws::CloseFrame {
        code,
        reason: "unauthenticated".into(),
    });
    let _ = send(&mut ws, Message::Close(close)).await;
}
