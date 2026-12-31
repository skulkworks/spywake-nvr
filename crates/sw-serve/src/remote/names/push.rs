use super::{Names, reply_json};
use crate::remote::{Fault, Settings, name_client, private_load};
use axum::http::{Method, StatusCode, header};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::{path::Path, time::Duration};
use tokio::time::{Instant, sleep, timeout_at};

/// APNs endpoint for the device build that issued its token.
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PushEnvironment {
    /// Sandbox APNs.
    Development,
    /// Production APNs.
    Production,
}

/// One short-lived delivery. Retain its identifier and fields across retries.
pub struct PushDelivery<'a> {
    /// Opaque identifier for this delivery, also used to collapse APNs retries.
    pub id: uuid::Uuid,
    /// Expiry in Unix seconds, at most five minutes from issue.
    pub expires_at: i64,
    /// Destination APNs endpoint.
    pub environment: PushEnvironment,
    /// APNs topic, normally the app bundle ID.
    pub topic: &'a str,
    /// APNs token as ASCII hex.
    pub token: &'a str,
    /// Opaque envelope or random tap reference.
    pub blob: &'a [u8],
    /// Show the generic CLI test alert instead of the generic camera alert.
    pub test: bool,
}

/// Outcome of a request to the push relay.
#[derive(Debug, PartialEq, Eq)]
pub enum PushOutcome {
    /// APNs accepted the alert.
    Accepted,
    /// APNs reported an invalid token.
    InvalidToken {
        /// APNs invalidation time in Unix milliseconds, when supplied.
        invalidated_at_ms: Option<u64>,
    },
    /// A relay or provider quota deferred delivery.
    RateLimited {
        /// Time to wait, in seconds.
        retry_after: u64,
    },
    /// A temporary interruption or unconfirmed delivery.
    TransientFailure {
        /// The relay’s Retry-After delay in seconds, if supplied.
        retry_after: Option<u64>,
    },
    /// The relay sends alerts only for a server with Spywake+, and this one has none. Nothing is wrong with the device.
    NeedsPlus,
    /// The relay refused the installation, topic or signing configuration.
    ConfigurationFailure,
}

/// Local configuration or input error before a push delivery can be attempted.
#[derive(Debug, thiserror::Error)]
pub enum PushError {
    /// The server has no usable name registration or installation key.
    #[error("a registered server name and its installation key are required")]
    Registration,
    /// The destination, expiry or opaque blob is out of range.
    #[error("invalid APNs destination, expiry or opaque blob")]
    InvalidDelivery,
}

/// The relay and signing credentials prepared before an Apple queue claims a delivery.
pub struct PushRelay {
    names: Names,
    id: String,
}

impl PushRelay {
    /// Prepare the registered destination and signer without contacting the relay.
    pub fn open(data: &Path) -> Result<Self, PushError> {
        let settings: Settings =
            private_load(&data.join("remote-access.json")).map_err(|_| PushError::Registration)?;
        let (base, _) = settings.endpoints().map_err(|_| PushError::Registration)?;
        let id = settings
            .id
            .filter(|id| super::valid_id(id) && !settings.moved && !settings.rebind_pending)
            .ok_or(PushError::Registration)?;
        let client = name_client().map_err(|_| PushError::Registration)?;
        let names = Names::open(&client, &base, data, true).map_err(|_| PushError::Registration)?;
        Ok(Self { names, id })
    }

    /// Make a single attempt so the queue can recheck authorization before each retry.
    pub async fn send(&self, delivery: &PushDelivery<'_>) -> Result<PushOutcome, PushError> {
        self.names.push_attempts(&self.id, delivery, 1).await
    }
}

/// Deliver an alert using the server's existing registered name and installation key.
pub async fn send_push(data: &Path, delivery: &PushDelivery<'_>) -> Result<PushOutcome, PushError> {
    let relay = PushRelay::open(data)?;
    relay.names.push_attempts(&relay.id, delivery, 3).await
}

#[derive(Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
enum Reply {
    Accepted,
    InvalidToken { invalidated_at_ms: Option<u64> },
    RateLimited,
    TransientFailure,
    ConfigurationFailure,
}

impl Names {
    async fn push_attempts(
        &self,
        installation: &str,
        delivery: &PushDelivery<'_>,
        attempts: u32,
    ) -> Result<PushOutcome, PushError> {
        let remaining = delivery
            .expires_at
            .saturating_sub(time::OffsetDateTime::now_utc().unix_timestamp());
        if !(1..=300).contains(&remaining)
            || delivery.blob.is_empty()
            || delivery.blob.len() > 1050
            || !(32..=200).contains(&delivery.token.len())
            || !delivery.token.len().is_multiple_of(2)
            || !delivery.token.bytes().all(|byte| byte.is_ascii_hexdigit())
            || !(1..=128).contains(&delivery.topic.len())
            || !delivery
                .topic
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-".contains(&byte))
        {
            return Err(PushError::InvalidDelivery);
        }
        let body = serde_json::json!({
            "installation_id": installation,
            "delivery_id": delivery.id.to_string(),
            "expires_at": delivery.expires_at,
            "environment": delivery.environment,
            "topic": delivery.topic,
            "token": delivery.token,
            "collapse_id": delivery.id.to_string(),
            "payload": {
                "alert": if delivery.test { "Spywake test notification" } else { "Camera event" },
                "blob": STANDARD.encode(delivery.blob),
            },
        })
        .to_string();

        let deadline = Instant::now() + Duration::from_secs(24.min(remaining as u64));
        for attempt in 0..attempts {
            let response = timeout_at(deadline, self.push_once(body.clone())).await;
            let outcome = response.unwrap_or(PushOutcome::TransientFailure { retry_after: None });
            let retry = match outcome {
                PushOutcome::RateLimited { retry_after } => retry_after,
                PushOutcome::TransientFailure { retry_after } => {
                    retry_after.unwrap_or(1 << attempt)
                }
                _ => return Ok(outcome),
            };
            if attempt + 1 == attempts
                || deadline.saturating_duration_since(Instant::now()) <= Duration::from_secs(retry)
            {
                return Ok(outcome);
            }
            sleep(Duration::from_secs(retry)).await;
        }
        Ok(PushOutcome::TransientFailure { retry_after: None })
    }

    async fn push_once(&self, body: String) -> PushOutcome {
        let response = match self.send_signed(Method::POST, "/v1/push", body).await {
            Ok(response) => response,
            Err(Fault::Names) => return PushOutcome::TransientFailure { retry_after: None },
            Err(_) => return PushOutcome::ConfigurationFailure,
        };
        let status = response.status();
        let retry = response
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok()?.parse::<u64>().ok())
            .filter(|seconds| *seconds > 0);
        let reply = reply_json::<Reply>(response, 1024).await.ok();
        match (status, reply) {
            (StatusCode::OK, Some(Reply::Accepted)) => PushOutcome::Accepted,
            (StatusCode::OK, None) => PushOutcome::TransientFailure { retry_after: retry },
            (StatusCode::OK, Some(Reply::InvalidToken { invalidated_at_ms })) => {
                PushOutcome::InvalidToken { invalidated_at_ms }
            }
            (StatusCode::TOO_MANY_REQUESTS, _) => PushOutcome::RateLimited {
                retry_after: retry.unwrap_or(10),
            },
            (StatusCode::PAYMENT_REQUIRED, _) => PushOutcome::NeedsPlus,
            (StatusCode::BAD_GATEWAY, Some(Reply::ConfigurationFailure)) => {
                PushOutcome::ConfigurationFailure
            }
            (status, _) if status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT => {
                PushOutcome::TransientFailure { retry_after: retry }
            }
            _ => PushOutcome::ConfigurationFailure,
        }
    }
}

#[cfg(test)]
mod tests;
