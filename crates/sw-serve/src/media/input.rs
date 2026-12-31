//! Bounded ingress. Request ordering and token buckets precede every lookup.
use super::*;
use axum::extract::ws::CloseFrame;
use futures_util::{StreamExt, stream::SplitStream};
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::mpsc;

struct Bucket {
    tokens: f64,
    at: Instant,
    capacity: f64,
    per_second: f64,
}
impl Bucket {
    fn new(capacity: u32, per_second: f64) -> Self {
        Self {
            tokens: capacity.into(),
            at: Instant::now(),
            capacity: capacity.into(),
            per_second,
        }
    }
    fn take(&mut self) -> bool {
        let now = Instant::now();
        self.tokens =
            (self.tokens + (now - self.at).as_secs_f64() * self.per_second).min(self.capacity);
        self.at = now;
        if self.tokens < 1.0 {
            return false;
        }
        self.tokens -= 1.;
        true
    }
}
pub(super) enum Input {
    Command(MediaCommand),
    Reject(Uint, &'static str),
    Clock {
        id: Uint,
        client_us: TimeUs,
        received: TimeUs,
    },
    Pong,
    Ping(axum::body::Bytes),
}
pub(super) async fn read(
    mut stream: SplitStream<WebSocket>,
    tx: mpsc::Sender<Input>,
    pending: Arc<AtomicBool>,
    mut last: Uint,
    purpose: MediaPurpose,
) -> u16 {
    let mut commands = Bucket::new(64, 64.);
    let mut clocks = Bucket::new(5, 0.5);
    // Consecutive excess commands and consecutive excess clock probes are counted apart: a jittered probe now and then must not add up to a close over a long session.
    let mut throttled = 0;
    let mut clock_throttled = 0;
    while let Some(message) = stream.next().await {
        // A frame over the 64 KiB limit, invalid UTF-8 or another protocol violation is malformed input, not a normal close.
        let Ok(message) = message else {
            return 1002;
        };
        let input = match message {
            Message::Text(raw) => {
                let Ok(command) = serde_json::from_str::<MediaCommand>(raw.as_str()) else {
                    let Some(request) = serde_json::from_str::<serde_json::Value>(&raw)
                        .ok()
                        .and_then(|v| serde_json::from_value::<Uint>(v["request"].clone()).ok())
                    else {
                        return 1002;
                    };
                    if request <= last {
                        return 1002;
                    }
                    last = request;
                    if !commands.take() {
                        throttled += 1;
                        if throttled > 2 {
                            return 1008;
                        }
                    }
                    if tx.try_send(Input::Reject(request, "malformed")).is_err() {
                        return 1008;
                    }
                    continue;
                };
                match command {
                    MediaCommand::Clock { id, client_us } => {
                        if purpose != MediaPurpose::Live {
                            return 1002;
                        }
                        if !clocks.take() {
                            clock_throttled += 1;
                            if clock_throttled > 5 {
                                return 1008;
                            }
                            continue;
                        }
                        clock_throttled = 0;
                        let Ok(received) = timestamp() else {
                            return 1011;
                        };
                        Input::Clock {
                            id,
                            client_us,
                            received,
                        }
                    }
                    command => {
                        let request = match &command {
                            MediaCommand::Subscribe(set) => set.request,
                            MediaCommand::Playback { request, .. } => *request,
                            _ => return 1002,
                        };
                        if request <= last {
                            return 1002;
                        }
                        last = request;
                        if !commands.take() {
                            throttled += 1;
                            if throttled > 2 {
                                return 1008;
                            }
                            Input::Reject(request, "rate_limited")
                        } else if matches!(command, MediaCommand::Subscribe(_))
                            && pending.swap(true, Ordering::AcqRel)
                        {
                            Input::Reject(request, "conflict")
                        } else {
                            throttled = 0;
                            Input::Command(command)
                        }
                    }
                }
            }
            Message::Pong(bytes) if bytes.as_ref() == b"sw" => Input::Pong,
            Message::Pong(_) => continue,
            Message::Ping(bytes) => Input::Ping(bytes),
            Message::Close(_) => return 1000,
            Message::Binary(_) => return 1002,
        };
        if tx.try_send(input).is_err() {
            return 1008;
        }
    }
    1000
}
pub(super) fn close(code: u16) -> Message {
    Message::Close(Some(CloseFrame {
        code,
        reason: "".into(),
    }))
}
