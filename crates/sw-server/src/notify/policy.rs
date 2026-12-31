//! What an attempt's result means for its delivery: delivered, tried again later, or given up. No I/O.
use std::time::Duration;
use sw_control::notifications::Outcome;
use sw_notify::{Delivered, Reason, SendError};

/// The retry policy and the time limits of delivery.
#[derive(Clone, Debug)]
pub struct Policy {
    /// The wait before the second attempt; each later wait doubles it.
    pub first_retry_us: i64,
    /// The longest wait between attempts, also the most a receiver's Retry-After can ask for.
    pub max_retry_us: i64,
    /// Most attempts in all.
    pub max_attempts: u32,
    /// A delivery is never attempted this long after it was queued.
    pub expiry_us: i64,
    /// An attempt that takes longer than this counts as timed out (sw-notify's own limits are shorter: 5 s to
    /// connect, 15 s in all).
    pub send_timeout: Duration,
    /// How often the record of finished deliveries is pruned (it is also pruned at the start).
    pub prune_every: Duration,
    /// How long a channel's task waits with an empty queue before it ends, taking its `sw-notify` channel with it.
    pub idle_after: Duration,
}

impl Default for Policy {
    /// 10 s, then 20, 40, 80 and 160 s: six attempts within about five minutes, never more than an hour after queueing;
    /// the record pruned every hour; a channel's task ended after a minute with nothing to send.
    fn default() -> Policy {
        Policy {
            first_retry_us: 10_000_000,
            max_retry_us: 300_000_000,
            max_attempts: 6,
            expiry_us: 3_600_000_000,
            send_timeout: Duration::from_secs(30),
            prune_every: Duration::from_secs(3600),
            idle_after: Duration::from_secs(60),
        }
    }
}

/// The picture of an attempt's notification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Picture {
    /// The notification has none.
    None,
    /// It was sent with it.
    Attached,
    /// A channel refused it as too large, and the notification went without it.
    Dropped,
}

impl Picture {
    fn shown(self) -> &'static str {
        match self {
            Picture::None => "none",
            Picture::Attached => "sent",
            Picture::Dropped => "dropped",
        }
    }
}

/// The error code and reply code a delivery records for a failed attempt.
pub fn failure(error: &SendError) -> (String, Option<u16>) {
    let reason = match error {
        SendError::Invalid(_) => return ("invalid".into(), None),
        SendError::Retryable { reason, .. } | SendError::Permanent { reason } => reason,
    };
    let code = match reason {
        Reason::Connect => "connect",
        Reason::Timeout => "timeout",
        Reason::Tls => "tls",
        Reason::Status(status) => return ("status".into(), Some(*status)),
        Reason::Redirect => "redirect",
        Reason::TooLarge => "too_large",
        Reason::Protocol => "protocol",
        Reason::Auth => "auth",
        Reason::NotEncrypted => "not_encrypted",
    };
    (code.into(), None)
}

/// Whether the channel refused the notification as too large: `sw-notify`'s own size check, or the receiver's 413.
pub fn too_large(result: &Result<Delivered, SendError>) -> bool {
    matches!(
        result,
        Err(SendError::Permanent {
            reason: Reason::TooLarge | Reason::Status(413)
        })
    )
}

/// The outcome of an attempt at `now_us`, `attempts` counting it, of a delivery queued at `created_us`. A retryable
/// failure waits `first_retry_us` doubled for each attempt before this one (at most `max_retry_us`, and never less than
/// the receiver's Retry-After up to that), and fails instead after `max_attempts` attempts or when the next attempt
/// would fall after `expiry_us`. Any other failure fails at once.
pub fn outcome(
    policy: &Policy,
    attempts: u32,
    created_us: i64,
    now_us: i64,
    result: &Result<Delivered, SendError>,
    picture: Picture,
) -> Outcome {
    let error = match result {
        Ok(delivered) => {
            return Outcome::Delivered {
                status: delivered.status,
                picture: picture.shown(),
            };
        }
        Err(error) => error,
    };
    let (code, status) = failure(error);
    // Retried: could not connect, timed out, the connection broke before an answer, or a temporary refusal from the
    // receiver (3 is an MQTT broker's "server unavailable").
    let retry_after = match error {
        SendError::Retryable {
            reason:
                Reason::Connect | Reason::Timeout | Reason::Protocol | Reason::Status(3 | 400..=599),
            retry_after,
        } => retry_after,
        _ => {
            return Outcome::Failed {
                status,
                error: code,
            };
        }
    };
    let doublings = attempts.saturating_sub(1).min(20);
    let backoff = policy
        .first_retry_us
        .saturating_mul(1 << doublings)
        .min(policy.max_retry_us);
    let asked = retry_after
        .map(|s| i64::from(s).saturating_mul(1_000_000))
        .unwrap_or(0)
        .min(policy.max_retry_us);
    let at_us = now_us.saturating_add(backoff.max(asked));
    if attempts >= policy.max_attempts || at_us > created_us.saturating_add(policy.expiry_us) {
        return Outcome::Failed {
            status,
            error: code,
        };
    }
    Outcome::Retry {
        at_us,
        status,
        error: code,
        drop_image: picture == Picture::Dropped,
    }
}
