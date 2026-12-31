//! The Apple receiver for matched notification rules.

use super::Inner;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, Weak},
    time::Duration,
};
use sw_control::apple_push::{Environment, Keys, Outcome};
use sw_rules::IncidentNotice;
use sw_serve::{PushDelivery, PushEnvironment, PushOutcome, PushRelay};
use tokio::{sync::Notify, task::JoinHandle};

pub(super) struct Delivery {
    keys: OnceLock<Keys>,
    pub(super) wake: Notify,
    data: PathBuf,
    task: Mutex<Option<JoinHandle<()>>>,
    /// Told when the relay refuses an alert for want of Spywake+.
    pub(super) plus_refused: OnceLock<Arc<dyn Fn() + Send + Sync>>,
}

impl Delivery {
    pub(super) fn new(data: &Path) -> Self {
        Self {
            keys: OnceLock::new(),
            wake: Notify::new(),
            data: data.to_owned(),
            task: Mutex::new(None),
            plus_refused: OnceLock::new(),
        }
    }

    pub(super) fn keys(&self) -> sw_control::Result<&Keys> {
        if let Some(keys) = self.keys.get() {
            return Ok(keys);
        }
        let keys = Keys::open(&self.data)?;
        Ok(self.keys.get_or_init(|| keys))
    }

    pub(super) fn start(&self, inner: Weak<Inner>) {
        *self.task.lock().unwrap_or_else(|e| e.into_inner()) = Some(tokio::spawn(run(inner)));
    }

    pub(super) fn stop(&self) {
        if let Some(task) = self.task.lock().unwrap_or_else(|e| e.into_inner()).take() {
            task.abort();
        }
    }
}

pub(super) fn class(notice: &IncidentNotice) -> &str {
    notice
        .class_names
        .first()
        .map_or(&notice.kind, String::as_str)
}

async fn run(inner: Weak<Inner>) {
    loop {
        let Some(inner) = inner.upgrade() else { return };
        let apple = &inner.apple;
        let now = sw_control::now_us().unwrap_or(0) / 1_000_000;
        match inner.blocking(|db| db.apple_due_at()).await {
            Some(Some(at)) if at <= now => {}
            // Nothing is pending until `queue_apple`, which wakes this.
            Some(None) => {
                idle(apple, Duration::from_secs(60)).await;
                continue;
            }
            _ => {
                idle(apple, LOOK_AGAIN).await;
                continue;
            }
        }
        let path = apple.data.clone();
        let relay = tokio::task::spawn_blocking(move || PushRelay::open(&path))
            .await
            .ok()
            .and_then(Result::ok);
        #[cfg(test)]
        inner.paused().await;
        let handing_off = relay.is_some();
        let worker = inner.clone();
        // Claim only after configuration I/O. This transaction is the handoff point:
        // it checks the device, generation and grant and records the attempt for tap resolution.
        let next = inner
            .blocking(move |db| db.next_apple(worker.apple.keys()?, handing_off))
            .await;
        let Some(Some(due)) = next else {
            idle(apple, LOOK_AGAIN).await;
            continue;
        };
        let push = PushDelivery {
            id: due.id,
            expires_at: due.expires,
            environment: match due.environment {
                Environment::Development => PushEnvironment::Development,
                Environment::Production => PushEnvironment::Production,
            },
            topic: &due.topic,
            token: &due.token,
            blob: &due.blob,
            test: false,
        };
        let outcome = match relay {
            Some(relay) => match relay.send(&push).await {
                Ok(PushOutcome::Accepted) => Outcome::Accepted,
                Ok(PushOutcome::InvalidToken { .. }) => Outcome::InvalidToken,
                Ok(PushOutcome::RateLimited { retry_after }) => Outcome::RateLimited(retry_after),
                Ok(PushOutcome::TransientFailure { retry_after }) => {
                    Outcome::Transient(retry_after)
                }
                Ok(PushOutcome::NeedsPlus) => {
                    if let Some(tell) = apple.plus_refused.get() {
                        tell();
                    }
                    Outcome::NeedsPlus
                }
                Ok(PushOutcome::ConfigurationFailure) | Err(_) => Outcome::Configuration,
            },
            None => Outcome::Configuration,
        };
        if inner
            .blocking(move |db| db.finish_apple(&due, outcome))
            .await
            .is_none()
        {
            inner.log_once("an Apple delivery outcome could not be recorded".into());
            tokio::time::sleep(super::DATABASE_PAUSE).await;
        }
    }
}

/// How soon the queue is read again while a delivery waits in it.
const LOOK_AGAIN: Duration = Duration::from_secs(2);

async fn idle(apple: &Delivery, wait: Duration) {
    let _ = tokio::time::timeout(wait, apple.wake.notified()).await;
}
