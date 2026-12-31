use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use reqwest::Client;
use reqwest::header::CONTENT_TYPE;
use url::Url;

use crate::http::{
    DEFAULT_CONNECT_TIMEOUT, DEFAULT_REQUEST_TIMEOUT, build_client, execute_request,
};
use crate::multipart::{File, form_data};
use crate::types::{
    Channel, ConfigError, Delivered, Notification, REDACTED, SendError, validate_http_url,
    validate_notification,
};

/// Default Pushover API base URL.
pub(crate) const DEFAULT_BASE_URL: &str = "https://api.pushover.net";
/// Maximum image attachment size accepted by Pushover (2.5 MiB = 2,621,440 bytes).
/// Larger pictures are skipped rather than failing the notification.
pub(crate) const MAX_PUSHOVER_IMAGE_BYTES: usize = 2_621_440;
/// Maximum Pushover message length in Unicode scalar values.
const MAX_PUSHOVER_MESSAGE_CHARS: usize = 1024;
/// Maximum Pushover `url` field length in bytes.
const MAX_PUSHOVER_URL_BYTES: usize = 512;
/// Maximum length of a Pushover application token or user key in bytes.
const MAX_PUSHOVER_SECRET_BYTES: usize = 128;
/// Maximum length of a Pushover device name in ASCII bytes.
const MAX_PUSHOVER_DEVICE_LEN: usize = 25;
/// Label sent alongside `url` when a notification carries a link.
const URL_TITLE: &str = "View event";
/// Ellipsis appended when truncating an oversized message.
const TRUNCATION_ELLIPSIS: &str = "…";
/// Configuration for the [`Pushover`] channel.
#[derive(Clone, PartialEq, Eq)]
pub struct PushoverConfig {
    /// Pushover application API token. A secret.
    pub application_token: String,
    /// Pushover user or group key. A secret.
    pub user_key: String,
    /// Optional target device name (1..=25 ASCII letters, digits, `'-'` and `'_'`).
    pub device: Option<String>,
    /// Message priority from `-2` (lowest) to `2` (emergency). Defaults to `0` (normal).
    pub priority: i8,
}

impl fmt::Debug for PushoverConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PushoverConfig")
            .field("application_token", &REDACTED)
            .field("user_key", &REDACTED)
            .field("device", &self.device.as_ref().map(|_| REDACTED))
            .field("priority", &REDACTED)
            .finish()
    }
}

struct PushoverInner {
    client: Client,
    endpoint: Url,
    is_https: bool,
    application_token: String,
    user_key: String,
    device: Option<String>,
    priority: i8,
}

/// Delivers notifications to Pushover using `POST /1/messages.json` as `multipart/form-data`.
#[derive(Clone)]
pub struct Pushover {
    inner: Arc<PushoverInner>,
}

impl fmt::Debug for Pushover {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pushover")
            .field("application_token", &REDACTED)
            .field("user_key", &REDACTED)
            .field("device", &self.inner.device.as_ref().map(|_| REDACTED))
            .field("priority", &REDACTED)
            .finish()
    }
}

impl PushoverConfig {
    /// Checks the configuration as [`Pushover::new`] does, without building a client: a stored configuration that
    /// passes is one the sender accepts.
    pub fn validate(&self) -> Result<(), ConfigError> {
        validate_secret(&self.application_token, "application_token")?;
        validate_secret(&self.user_key, "user_key")?;
        if let Some(ref device) = self.device {
            validate_device(device)?;
        }
        if !(-2..=2).contains(&self.priority) {
            return Err(ConfigError::InvalidPriority);
        }
        Ok(())
    }
}

impl Pushover {
    /// Creates a new Pushover channel pointing at `https://api.pushover.net` after validating `config`.
    pub fn new(config: PushoverConfig) -> Result<Self, ConfigError> {
        let base_url = Url::parse(DEFAULT_BASE_URL).map_err(|_| ConfigError::HttpClient)?;
        Self::build(
            config,
            base_url,
            DEFAULT_CONNECT_TIMEOUT,
            DEFAULT_REQUEST_TIMEOUT,
        )
    }

    /// Creates a Pushover channel pointing at `base_url` with explicit timeouts (for crate-internal tests).
    #[cfg(test)]
    pub(crate) fn with_base_url(
        config: PushoverConfig,
        base_url: Url,
        connect_timeout: Duration,
        request_timeout: Duration,
    ) -> Result<Self, ConfigError> {
        Self::build(config, base_url, connect_timeout, request_timeout)
    }

    fn build(
        config: PushoverConfig,
        base_url: Url,
        connect_timeout: Duration,
        request_timeout: Duration,
    ) -> Result<Self, ConfigError> {
        config.validate()?;
        validate_http_url(&base_url, "server")?;
        let endpoint = endpoint_url(&base_url).map_err(|_| ConfigError::HttpClient)?;
        let is_https = endpoint.scheme() == "https";
        let client = build_client(connect_timeout, request_timeout)?;

        Ok(Self {
            inner: Arc::new(PushoverInner {
                client,
                endpoint,
                is_https,
                application_token: config.application_token,
                user_key: config.user_key,
                device: config.device,
                priority: config.priority,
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

        let (title, raw_message) = if notification.body.is_empty() {
            (None, notification.title.as_str())
        } else {
            (
                Some(notification.title.as_str()),
                notification.body.as_str(),
            )
        };
        let message = truncate_chars(raw_message, MAX_PUSHOVER_MESSAGE_CHARS);
        let priority_str = (self.inner.priority != 0).then(|| self.inner.priority.to_string());
        let timestamp_str = incident_timestamp_secs(notification).map(|secs| secs.to_string());
        let url_str = notification
            .link
            .as_ref()
            .map(Url::as_str)
            .filter(|url| url.len() <= MAX_PUSHOVER_URL_BYTES);
        let attachment = notification
            .image
            .as_ref()
            .filter(|image| image.bytes.len() <= MAX_PUSHOVER_IMAGE_BYTES);

        let mut fields: Vec<(&str, &str)> = vec![
            ("token", &self.inner.application_token),
            ("user", &self.inner.user_key),
        ];
        if let Some(title) = title {
            fields.push(("title", title));
        }
        fields.push(("message", &message));
        if let Some(ref device) = self.inner.device {
            fields.push(("device", device));
        }
        if let Some(ref priority) = priority_str {
            fields.push(("priority", priority));
        }
        if let Some(ref timestamp) = timestamp_str {
            fields.push(("timestamp", timestamp));
        }
        if let Some(url) = url_str {
            fields.push(("url", url));
            fields.push(("url_title", URL_TITLE));
        }

        let files: Vec<File<'_>> = attachment.map(File::from).into_iter().collect();
        let (content_type, body) = form_data(&fields, "attachment", &files);

        let req = self
            .inner
            .client
            .post(self.inner.endpoint.clone())
            .header(CONTENT_TYPE, content_type)
            .body(body);

        let outcome = execute_request(req, self.inner.is_https).await;
        (outcome.result, outcome.response_bytes_read)
    }
}

#[async_trait::async_trait]
impl Channel for Pushover {
    async fn send(&self, notification: &Notification) -> Result<Delivered, SendError> {
        self.send_detailed(notification).await.0
    }
}

pub(crate) fn endpoint_url(base: &Url) -> Result<Url, ()> {
    let mut url = base.clone();
    {
        let mut segments = url.path_segments_mut().map_err(|_| ())?;
        segments.pop_if_empty();
        segments.push("1");
        segments.push("messages.json");
    }
    Ok(url)
}

fn validate_secret(value: &str, field: &'static str) -> Result<(), ConfigError> {
    if value.is_empty() {
        return Err(ConfigError::EmptySecret { field });
    }
    if value.len() > MAX_PUSHOVER_SECRET_BYTES || !value.bytes().all(|b| (0x21..=0x7E).contains(&b))
    {
        return Err(ConfigError::InvalidPushoverCredential { field });
    }
    Ok(())
}

fn validate_device(device: &str) -> Result<(), ConfigError> {
    if device.is_empty()
        || device.len() > MAX_PUSHOVER_DEVICE_LEN
        || !device
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(ConfigError::InvalidDevice);
    }
    Ok(())
}

fn incident_timestamp_secs(notification: &Notification) -> Option<i64> {
    let time_us = notification
        .event
        .get("start_us")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(notification.time_us);
    let secs = time_us.div_euclid(1_000_000);
    (secs > 0).then_some(secs)
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_owned();
    }
    let keep = max_chars.saturating_sub(1);
    let end = value
        .char_indices()
        .nth(keep)
        .map_or(value.len(), |(idx, _)| idx);
    let mut out = String::with_capacity(end + TRUNCATION_ELLIPSIS.len());
    out.push_str(&value[..end]);
    out.push_str(TRUNCATION_ELLIPSIS);
    out
}
