//! Sends a locked piece to our service. The line belongs to whoever watches first: while somebody does from away, a clip
//! goes as slowly as the copies of events do.
use crate::Recorder;
use axum::body::Bytes;
use hyper::body::{Body, Frame, SizeHint};
use std::{
    convert::Infallible,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};
use tokio::time::{Instant, Sleep};
use tokio_util::sync::CancellationToken;

/// How much is handed over at once.
const PART: usize = 16 * 1024;
/// Bytes a second while somebody watches from away: 2 Mb/s.
const BESIDE_VIEWERS: f64 = 250_000.0;
/// A line that takes nothing for this long is given up, and the piece is sent again.
const SILENCE: Duration = Duration::from_secs(60);

/// Why a piece didn't arrive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Refused {
    /// Nobody answered, or not now. It is worth another try.
    Unreachable,
    /// Not so soon: in this many seconds.
    Wait(u64),
    /// The permission to send has run out.
    TooLate,
    /// The clip has been ended.
    Stopped,
    /// The service wants something else than this server has.
    Wrong,
    /// Nobody wants it any more.
    Cancelled,
}

/// A connection of its own, so that a clip on its way keeps nothing else from the service.
pub(super) fn client() -> Option<reqwest::Client> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(10))
        .pool_max_idle_per_host(1)
        .user_agent("clip-client/1")
        .build()
        .ok()
}

/// A piece, handed over part by part, each at its turn.
struct Paced {
    data: Bytes,
    recorder: Recorder,
    /// When the next part may go.
    next: Instant,
    wait: Option<Pin<Box<Sleep>>>,
    moved: Arc<Mutex<Instant>>,
    /// The bytes handed over, for whoever looks on.
    sent: Arc<AtomicU64>,
}

impl Paced {
    fn mark(&self) {
        *self.moved.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }
}

impl Body for Paced {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        if self.data.is_empty() {
            return Poll::Ready(None);
        }
        let now = Instant::now();
        // Looked at for every part, so somebody who begins to watch has the line at once.
        if self.recorder.watched_from_away() && self.next > now {
            let next = self.next;
            let wait = self
                .wait
                .get_or_insert_with(|| Box::pin(tokio::time::sleep_until(next)));
            if wait.as_mut().poll(cx).is_pending() {
                // Waiting for its turn isn't silence.
                self.mark();
                return Poll::Pending;
            }
        }
        self.wait = None;
        let n = self.data.len().min(PART);
        self.next = self.next.max(now) + Duration::from_secs_f64(n as f64 / BESIDE_VIEWERS);
        if !self.recorder.watched_from_away() {
            self.next = now;
        }
        self.mark();
        self.sent.fetch_add(n as u64, Ordering::Relaxed);
        Poll::Ready(Some(Ok(Frame::data(self.data.split_to(n)))))
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.data.len() as u64)
    }
}

/// Sends one piece. `sent` counts on while it goes; whoever calls sets it right again afterwards.
pub(super) async fn piece(
    client: &reqwest::Client,
    address: url::Url,
    token: &str,
    data: Bytes,
    recorder: &Recorder,
    sent: Arc<AtomicU64>,
    cancel: &CancellationToken,
) -> Result<(), Refused> {
    let moved = Arc::new(Mutex::new(Instant::now()));
    let length = data.len();
    let body = Paced {
        data,
        recorder: recorder.clone(),
        next: Instant::now(),
        wait: None,
        moved: moved.clone(),
        sent,
    };
    // `bearer_auth` keeps the token out of anything that prints the request.
    let sending = client
        .put(address)
        .bearer_auth(token)
        .header("content-length", length)
        .header("content-type", "application/octet-stream")
        .body(reqwest::Body::wrap(body))
        .send();
    let silent = async {
        loop {
            let since = *moved.lock().unwrap_or_else(|e| e.into_inner());
            if since.elapsed() >= SILENCE {
                return;
            }
            tokio::time::sleep_until(since + SILENCE).await;
        }
    };
    let answer = tokio::select! {
        answer = sending => answer,
        () = silent => return Err(Refused::Unreachable),
        () = cancel.cancelled() => return Err(Refused::Cancelled),
    };
    if let Ok(answer) = &answer
        && answer.status().as_u16() == 429
        && let Some(wait) = answer.headers().get(axum::http::header::RETRY_AFTER)
        && let Some(seconds) = wait.to_str().ok().and_then(|s| s.trim().parse().ok())
    {
        return Err(Refused::Wait(seconds));
    }
    // The error has the address in it, which is half of the link: it is never printed.
    match answer.map(|answer| answer.status().as_u16()) {
        Ok(204) => Ok(()),
        Ok(400 | 411 | 413) => Err(Refused::Wrong),
        Ok(401 | 403) => Err(Refused::TooLate),
        Ok(404 | 410) => Err(Refused::Stopped),
        _ => Err(Refused::Unreachable),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::poll_fn;

    /// How long 100 KB take.
    async fn lasts(recorder: &Recorder) -> Duration {
        let sent = Arc::new(AtomicU64::new(0));
        let mut body = Paced {
            data: vec![0; 100_000].into(),
            recorder: recorder.clone(),
            next: Instant::now(),
            wait: None,
            moved: Arc::new(Mutex::new(Instant::now())),
            sent: sent.clone(),
        };
        let started = Instant::now();
        while poll_fn(|cx| Pin::new(&mut body).poll_frame(cx))
            .await
            .is_some()
        {}
        assert_eq!(sent.load(Ordering::Relaxed), 100_000);
        started.elapsed()
    }

    #[tokio::test(start_paused = true)]
    async fn a_clip_goes_slowly_only_while_somebody_watches_from_away() {
        let recorder = Recorder::default();
        assert!(lasts(&recorder).await < Duration::from_millis(5));
        let away = recorder.watching_from_away();
        let slow = lasts(&recorder).await;
        assert!((300..450).contains(&slow.as_millis()), "{slow:?}");
        drop(away);
        assert!(lasts(&recorder).await < Duration::from_millis(5));
    }
}
