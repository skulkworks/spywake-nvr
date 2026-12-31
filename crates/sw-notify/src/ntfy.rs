use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use reqwest::Client;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use serde::Serialize;
use url::Url;

use crate::http::{
    DEFAULT_CONNECT_TIMEOUT, DEFAULT_REQUEST_TIMEOUT, build_client, execute_request,
};
use crate::types::{
    Channel, ConfigError, Delivered, Image, Notification, Priority, REDACTED, Reason, SendError,
    parse_header_value, validate_http_url, validate_notification, validate_topic,
};

/// Maximum image attachment size accepted by the ntfy channel (15 MiB).
const MAX_NTFY_IMAGE_BYTES: usize = 15 * 1024 * 1024;
/// Maximum wire byte length for any encoded ntfy PUT header value.
const MAX_NTFY_HEADER_BYTES: usize = 4_000;
/// RFC 2047 UTF-8 Base64 wrapper overhead: `=?UTF-8?B?` (10 bytes) + `?=` (2 bytes).
const RFC2047_WRAPPER_BYTES: usize = 12;
/// Maximum raw UTF-8 bytes whose single RFC 2047 Base64 word fits in `MAX_NTFY_HEADER_BYTES`.
const MAX_RFC2047_RAW_BYTES: usize = ((MAX_NTFY_HEADER_BYTES - RFC2047_WRAPPER_BYTES) / 4) * 3;
/// Ellipsis appended when truncating an oversized header value.
const TRUNCATION_ELLIPSIS: &str = "…";

/// Configuration for the [`Ntfy`] channel.
#[derive(Clone, PartialEq, Eq)]
pub struct NtfyConfig {
    /// Base URL of the ntfy server (for example `https://ntfy.example.net/` or `https://example.net/ntfy/`).
    pub server: Url,
    /// Target topic name (1..=64 ASCII letters, digits, `'-'` and `'_'`).
    pub topic: String,
    /// Bearer access token. A secret.
    pub token: Option<String>,
}

impl fmt::Debug for NtfyConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NtfyConfig")
            .field("server", &REDACTED)
            .field("topic", &REDACTED)
            .field("token", &self.token.as_ref().map(|_| REDACTED))
            .finish()
    }
}

struct NtfyInner {
    client: Client,
    server: Url,
    is_https: bool,
    topic: String,
    auth_header: Option<HeaderValue>,
}

/// Delivers notifications to an ntfy server using its HTTP publishing interface.
#[derive(Clone)]
pub struct Ntfy {
    inner: Arc<NtfyInner>,
}

impl fmt::Debug for Ntfy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ntfy")
            .field("server", &REDACTED)
            .field("topic", &REDACTED)
            .field("token", &self.inner.auth_header.as_ref().map(|_| REDACTED))
            .finish()
    }
}

impl NtfyConfig {
    /// Checks the configuration as [`Ntfy::new`] does, without building a client: a stored configuration that
    /// passes is one the sender accepts.
    pub fn validate(&self) -> Result<(), ConfigError> {
        self.checked().map(drop)
    }

    /// Checks the configuration and returns its authorization header, marked sensitive.
    fn checked(&self) -> Result<Option<HeaderValue>, ConfigError> {
        validate_http_url(&self.server, "server")?;
        validate_topic(&self.topic)?;

        match self.token {
            Some(ref token) if token.is_empty() => Err(ConfigError::EmptySecret { field: "token" }),
            Some(ref token) => {
                let mut value = String::with_capacity(7 + token.len());
                value.push_str("Bearer ");
                value.push_str(token);
                let mut header = parse_header_value(&value, "token")?;
                header.set_sensitive(true);
                Ok(Some(header))
            }
            None => Ok(None),
        }
    }
}

impl Ntfy {
    /// Creates a new ntfy channel after validating `config`.
    pub fn new(config: NtfyConfig) -> Result<Self, ConfigError> {
        Self::with_timeouts(config, DEFAULT_CONNECT_TIMEOUT, DEFAULT_REQUEST_TIMEOUT)
    }

    /// Creates an ntfy channel with explicit timeouts (for crate-internal tests).
    pub(crate) fn with_timeouts(
        config: NtfyConfig,
        connect_timeout: Duration,
        request_timeout: Duration,
    ) -> Result<Self, ConfigError> {
        let auth_header = config.checked()?;
        let client = build_client(connect_timeout, request_timeout)?;
        let server = normalize_server_dir(config.server);
        let is_https = server.scheme() == "https";

        Ok(Self {
            inner: Arc::new(NtfyInner {
                client,
                server,
                is_https,
                topic: config.topic,
                auth_header,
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

        match notification.image {
            Some(ref image) => self.send_with_image(notification, image).await,
            None => self.send_json(notification).await,
        }
    }

    async fn send_with_image(
        &self,
        notification: &Notification,
        image: &Image,
    ) -> (Result<Delivered, SendError>, usize) {
        if notification.tags.iter().any(|tag| tag.contains(',')) {
            return (Err(SendError::Invalid("tags")), 0);
        }

        if image.bytes.len() > MAX_NTFY_IMAGE_BYTES {
            return (
                Err(SendError::Permanent {
                    reason: Reason::TooLarge,
                }),
                0,
            );
        }

        let url = match topic_url(&self.inner.server, &self.inner.topic) {
            Ok(url) => url,
            Err(()) => {
                return (
                    Err(SendError::Permanent {
                        reason: Reason::Protocol,
                    }),
                    0,
                );
            }
        };

        let mut req = self
            .inner
            .client
            .put(url)
            .header("Filename", image.media_type.filename())
            .header("Priority", ntfy_priority_str(notification.priority));

        if notification.body.is_empty() {
            let message_val = match encode_ntfy_header(&notification.title) {
                Ok(val) => val,
                Err(()) => {
                    return (
                        Err(SendError::Permanent {
                            reason: Reason::Protocol,
                        }),
                        0,
                    );
                }
            };
            req = req.header("Message", message_val);
        } else {
            let title_val = match encode_ntfy_header(&notification.title) {
                Ok(val) => val,
                Err(()) => {
                    return (
                        Err(SendError::Permanent {
                            reason: Reason::Protocol,
                        }),
                        0,
                    );
                }
            };
            let message_val = match encode_ntfy_header(&notification.body) {
                Ok(val) => val,
                Err(()) => {
                    return (
                        Err(SendError::Permanent {
                            reason: Reason::Protocol,
                        }),
                        0,
                    );
                }
            };
            req = req
                .header("Title", title_val)
                .header("Message", message_val);
        }

        if !notification.tags.is_empty() {
            let joined = notification.tags.join(",");
            let tags_val = match encode_ntfy_header(&joined) {
                Ok(val) => val,
                Err(()) => {
                    return (
                        Err(SendError::Permanent {
                            reason: Reason::Protocol,
                        }),
                        0,
                    );
                }
            };
            req = req.header("Tags", tags_val);
        }

        if let Some(ref link) = notification.link {
            let click_val = match encode_ntfy_header(link.as_str()) {
                Ok(val) => val,
                Err(()) => {
                    return (
                        Err(SendError::Permanent {
                            reason: Reason::Protocol,
                        }),
                        0,
                    );
                }
            };
            req = req.header("Click", click_val);
        }

        if let Some(ref auth) = self.inner.auth_header {
            req = req.header(AUTHORIZATION, auth);
        }

        let outcome = execute_request(req.body(image.bytes.clone()), self.inner.is_https).await;
        (outcome.result, outcome.response_bytes_read)
    }

    async fn send_json(
        &self,
        notification: &Notification,
    ) -> (Result<Delivered, SendError>, usize) {
        let (title, message) = if notification.body.is_empty() {
            (None, notification.title.as_str())
        } else {
            (
                Some(notification.title.as_str()),
                notification.body.as_str(),
            )
        };

        let payload = NtfyJsonPayload {
            topic: &self.inner.topic,
            title,
            message,
            priority: ntfy_priority(notification.priority),
            tags: &notification.tags,
            click: notification.link.as_ref().map(Url::as_str),
        };

        let body_bytes = match serde_json::to_vec(&payload) {
            Ok(bytes) => bytes,
            Err(_) => {
                return (
                    Err(SendError::Permanent {
                        reason: Reason::Protocol,
                    }),
                    0,
                );
            }
        };

        let mut req = self
            .inner
            .client
            .post(self.inner.server.clone())
            .header(CONTENT_TYPE, "application/json");

        if let Some(ref auth) = self.inner.auth_header {
            req = req.header(AUTHORIZATION, auth);
        }

        let outcome = execute_request(req.body(body_bytes), self.inner.is_https).await;
        (outcome.result, outcome.response_bytes_read)
    }

    #[cfg(test)]
    pub(crate) fn auth_header(&self) -> Option<&HeaderValue> {
        self.inner.auth_header.as_ref()
    }
}

#[async_trait::async_trait]
impl Channel for Ntfy {
    async fn send(&self, notification: &Notification) -> Result<Delivered, SendError> {
        self.send_detailed(notification).await.0
    }
}

#[derive(Serialize)]
struct NtfyJsonPayload<'a> {
    topic: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<&'a str>,
    message: &'a str,
    priority: u8,
    tags: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    click: Option<&'a str>,
}

fn ntfy_priority(priority: Priority) -> u8 {
    match priority {
        Priority::Low => 2,
        Priority::Normal => 3,
        Priority::High => 5,
    }
}

fn ntfy_priority_str(priority: Priority) -> &'static str {
    match priority {
        Priority::Low => "2",
        Priority::Normal => "3",
        Priority::High => "5",
    }
}

fn normalize_server_dir(mut server: Url) -> Url {
    if !server.path().ends_with('/') {
        let mut path = server.path().to_owned();
        path.push('/');
        server.set_path(&path);
    }
    server
}

fn topic_url(server: &Url, topic: &str) -> Result<Url, ()> {
    let mut url = server.clone();
    {
        let mut segments = url.path_segments_mut().map_err(|_| ())?;
        segments.pop_if_empty();
        segments.push(topic);
    }
    Ok(url)
}

/// Encodes an ntfy PUT header value so it is valid ASCII, preserves literal `=?` prefixes and
/// leading/trailing spaces, and never exceeds 4,000 bytes on the wire.
///
/// Printable ASCII values (`0x20..=0x7E`) without a `=?` prefix or leading/trailing space that
/// fit within 4,000 bytes are sent as is. Other values are sent as a single RFC 2047 UTF-8 Base64
/// word (`=?UTF-8?B?<base64>?=`). If the wire value would exceed 4,000 bytes, the text is cut at
/// a UTF-8 character boundary and ends with `…` so the encoded word fits in at most 4,000 bytes.
fn encode_ntfy_header(value: &str) -> Result<HeaderValue, ()> {
    let needs_encoding = value.starts_with("=?")
        || value.starts_with(' ')
        || value.ends_with(' ')
        || !value.bytes().all(|b| (0x20..=0x7E).contains(&b));

    let encoded = if !needs_encoding && value.len() <= MAX_NTFY_HEADER_BYTES {
        value.to_owned()
    } else if value.len() <= MAX_RFC2047_RAW_BYTES {
        format!("=?UTF-8?B?{}?=", STANDARD.encode(value.as_bytes()))
    } else {
        let max_prefix_bytes = MAX_RFC2047_RAW_BYTES.saturating_sub(TRUNCATION_ELLIPSIS.len());
        let mut end = 0usize;
        for (idx, ch) in value.char_indices() {
            let next = idx + ch.len_utf8();
            if next > max_prefix_bytes {
                break;
            }
            end = next;
        }
        let prefix = value.get(..end).ok_or(())?;
        let mut truncated = String::with_capacity(prefix.len() + TRUNCATION_ELLIPSIS.len());
        truncated.push_str(prefix);
        truncated.push_str(TRUNCATION_ELLIPSIS);
        format!("=?UTF-8?B?{}?=", STANDARD.encode(truncated.as_bytes()))
    };

    HeaderValue::from_str(&encoded).map_err(|_| ())
}
