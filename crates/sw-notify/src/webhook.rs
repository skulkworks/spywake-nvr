use std::fmt::{self, Write as _};
use std::sync::Arc;
use std::time::Duration;

use hmac::{Hmac, Mac};
use reqwest::Client;
use reqwest::header::{CONTENT_TYPE, HeaderName, HeaderValue};
use serde::Serialize;
use sha2::Sha256;
use url::Url;

use crate::http::{
    DEFAULT_CONNECT_TIMEOUT, DEFAULT_REQUEST_TIMEOUT, build_client, execute_request,
};
use crate::types::{
    Channel, ConfigError, Delivered, Notification, Priority, REDACTED, Reason, SendError,
    parse_extra_header_name, parse_header_value, validate_http_url, validate_notification,
};

type HmacSha256 = Hmac<Sha256>;

/// Configuration for the HTTP [`Webhook`] channel.
#[derive(Clone, PartialEq, Eq)]
pub struct WebhookConfig {
    /// Destination URL (`http` or `https`, without user info).
    pub url: Url,
    /// Extra request headers, for example an Authorization value. Values are secrets.
    pub headers: Vec<(String, String)>,
    /// When set, the request carries a signature of its body made with this secret.
    pub signing_secret: Option<String>,
}

impl fmt::Debug for WebhookConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Nothing of the receiver: not its address, not even its header names.
        f.debug_struct("WebhookConfig")
            .field("url", &REDACTED)
            .field("headers", &self.headers.len())
            .field(
                "signing_secret",
                &self.signing_secret.as_ref().map(|_| REDACTED),
            )
            .finish()
    }
}

struct WebhookInner {
    client: Client,
    url: Url,
    is_https: bool,
    headers: Vec<(HeaderName, HeaderValue)>,
    signing_secret: Option<String>,
}

/// Delivers notifications as signed or unsigned JSON `POST` requests to a webhook URL.
#[derive(Clone)]
pub struct Webhook {
    inner: Arc<WebhookInner>,
}

impl fmt::Debug for Webhook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Webhook")
            .field("url", &REDACTED)
            .field("headers", &self.inner.headers.len())
            .field(
                "signing_secret",
                &self.inner.signing_secret.as_ref().map(|_| REDACTED),
            )
            .finish()
    }
}

impl WebhookConfig {
    /// Checks the configuration as [`Webhook::new`] does, without building a client: a stored configuration that
    /// passes is one the sender accepts.
    pub fn validate(&self) -> Result<(), ConfigError> {
        self.checked().map(drop)
    }

    /// Checks the configuration and returns its extra headers, parsed and marked sensitive.
    fn checked(&self) -> Result<Vec<(HeaderName, HeaderValue)>, ConfigError> {
        validate_http_url(&self.url, "url")?;

        let mut parsed_headers = Vec::with_capacity(self.headers.len());
        for (name, value) in &self.headers {
            let header_name = parse_extra_header_name(name)?;
            let mut header_value = parse_header_value(value, "headers")?;
            header_value.set_sensitive(true);
            parsed_headers.push((header_name, header_value));
        }

        if let Some(ref secret) = self.signing_secret
            && secret.is_empty()
        {
            return Err(ConfigError::EmptySecret {
                field: "signing_secret",
            });
        }
        Ok(parsed_headers)
    }
}

impl Webhook {
    /// Creates a new webhook channel after validating `config`.
    pub fn new(config: WebhookConfig) -> Result<Self, ConfigError> {
        Self::with_timeouts(config, DEFAULT_CONNECT_TIMEOUT, DEFAULT_REQUEST_TIMEOUT)
    }

    /// Creates a webhook channel with explicit timeouts (for crate-internal tests).
    pub(crate) fn with_timeouts(
        config: WebhookConfig,
        connect_timeout: Duration,
        request_timeout: Duration,
    ) -> Result<Self, ConfigError> {
        let parsed_headers = config.checked()?;
        let client = build_client(connect_timeout, request_timeout)?;
        let is_https = config.url.scheme() == "https";

        Ok(Self {
            inner: Arc::new(WebhookInner {
                client,
                url: config.url,
                is_https,
                headers: parsed_headers,
                signing_secret: config.signing_secret,
            }),
        })
    }

    /// Sends `notification` and returns both the delivery outcome and response bytes read.
    pub(crate) async fn send_detailed(
        &self,
        notification: &Notification,
    ) -> (Result<Delivered, SendError>, usize) {
        if let Err(err) = validate_notification(notification) {
            return (Err(err), 0);
        }

        let body_bytes = match notification_json_bytes(notification) {
            Ok(bytes) => bytes,
            Err(err) => return (Err(err), 0),
        };

        let mut req = self
            .inner
            .client
            .post(self.inner.url.clone())
            .header(CONTENT_TYPE, "application/json");

        for (name, value) in &self.inner.headers {
            req = req.header(name, value);
        }

        if let Some(ref secret) = self.inner.signing_secret {
            let signature = match sign_body(secret.as_bytes(), &body_bytes) {
                Ok(sig) => sig,
                Err(()) => {
                    return (
                        Err(SendError::Permanent {
                            reason: Reason::Protocol,
                        }),
                        0,
                    );
                }
            };
            req = req.header("x-signature-256", signature);
        }

        let outcome = execute_request(req.body(body_bytes), self.inner.is_https).await;
        (outcome.result, outcome.response_bytes_read)
    }

    #[cfg(test)]
    pub(crate) fn extra_headers(&self) -> &[(HeaderName, HeaderValue)] {
        &self.inner.headers
    }
}

#[async_trait::async_trait]
impl Channel for Webhook {
    async fn send(&self, notification: &Notification) -> Result<Delivered, SendError> {
        self.send_detailed(notification).await.0
    }
}

#[derive(Serialize)]
struct WebhookPayload<'a> {
    id: &'a str,
    time_us: i64,
    title: &'a str,
    body: &'a str,
    link: Option<&'a str>,
    priority: &'static str,
    tags: &'a [String],
    image: Option<WebhookImage>,
    event: &'a serde_json::Value,
}

#[derive(Serialize)]
struct WebhookImage {
    media_type: &'static str,
    width: u32,
    height: u32,
}

/// Serializes `notification` into the canonical JSON payload shared by the webhook and MQTT channels.
pub(crate) fn notification_json_bytes(notification: &Notification) -> Result<Vec<u8>, SendError> {
    let payload = WebhookPayload {
        id: &notification.id,
        time_us: notification.time_us,
        title: &notification.title,
        body: &notification.body,
        link: notification.link.as_ref().map(Url::as_str),
        priority: priority_str(notification.priority),
        tags: &notification.tags,
        image: notification.image.as_ref().map(|img| WebhookImage {
            media_type: img.media_type.media_type_str(),
            width: img.width,
            height: img.height,
        }),
        event: &notification.event,
    };

    serde_json::to_vec(&payload).map_err(|_| SendError::Permanent {
        reason: Reason::Protocol,
    })
}

fn priority_str(priority: Priority) -> &'static str {
    match priority {
        Priority::Low => "low",
        Priority::Normal => "normal",
        Priority::High => "high",
    }
}

pub(crate) fn sign_body(secret: &[u8], body: &[u8]) -> Result<HeaderValue, ()> {
    let mut mac = HmacSha256::new_from_slice(secret).map_err(|_| ())?;
    mac.update(body);
    let digest = mac.finalize().into_bytes();

    let mut value = String::with_capacity(7 + digest.len() * 2);
    value.push_str("sha256=");
    for byte in digest {
        let _ = write!(&mut value, "{byte:02x}");
    }
    let mut header = HeaderValue::from_str(&value).map_err(|_| ())?;
    header.set_sensitive(true);
    Ok(header)
}
