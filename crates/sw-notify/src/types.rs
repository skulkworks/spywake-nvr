use std::fmt;

use bytes::Bytes;
use reqwest::header::{HeaderName, HeaderValue};
use url::Url;

use crate::letter::AccountEmail;

/// Maximum length of [`Notification::id`] in ASCII bytes.
pub(crate) const MAX_ID_LEN: usize = 128;
/// Maximum length of [`Notification::title`] in Unicode scalar values.
pub(crate) const MAX_TITLE_CHARS: usize = 200;
/// Maximum length of [`Notification::body`] in Unicode scalar values.
pub(crate) const MAX_BODY_CHARS: usize = 2000;
/// Maximum number of tags in [`Notification::tags`].
pub(crate) const MAX_TAGS: usize = 16;
/// Maximum length of a single tag in [`Notification::tags`] in Unicode scalar values.
pub(crate) const MAX_TAG_CHARS: usize = 64;
/// Maximum length of an ntfy topic in ASCII characters.
pub(crate) const MAX_TOPIC_LEN: usize = 64;

/// A finished notification. The caller has already chosen the words.
#[derive(Clone, PartialEq, Eq)]
pub struct Notification {
    /// Stable identifier of what this is about, so a receiver can drop repeats. 1..=128 ASCII characters.
    pub id: String,
    /// When it happened, microseconds since the Unix epoch, UTC.
    pub time_us: i64,
    /// Short summary, 1..=200 characters.
    pub title: String,
    /// Longer detail text, 0..=2000 characters.
    pub body: String,
    /// Where a person goes to see it (an https link into the server's web interface).
    pub link: Option<Url>,
    /// Urgency level of the notification.
    pub priority: Priority,
    /// Short labels such as "person" or a camera name. At most 16, each 1..=64 characters.
    pub tags: Vec<String>,
    /// A still picture, already encoded.
    pub image: Option<Image>,
    /// Machine-readable detail for receivers that are programs. Sent as is by the webhook channel.
    pub event: serde_json::Value,
}

impl fmt::Debug for Notification {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let link = self.link.as_ref().map(redacted_url);
        f.debug_struct("Notification")
            .field("id", &self.id)
            .field("time_us", &self.time_us)
            .field("title", &self.title)
            .field("body", &"[redacted]")
            .field("link", &link)
            .field("priority", &self.priority)
            .field("tags", &self.tags)
            .field("image", &self.image)
            .field("event", &self.event)
            .finish()
    }
}

/// Urgency level of a [`Notification`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    /// Low urgency.
    Low,
    /// Normal urgency.
    Normal,
    /// High urgency.
    High,
}

/// An encoded still picture attached to a [`Notification`].
#[derive(Clone, PartialEq, Eq)]
pub struct Image {
    /// Encoded image bytes.
    pub bytes: Bytes,
    /// Format of the encoded image.
    pub media_type: ImageType,
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
}

impl fmt::Debug for Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Image")
            .field("media_type", &self.media_type)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("byte_len", &self.bytes.len())
            .finish()
    }
}

/// Supported image formats for [`Image`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageType {
    /// JPEG image (`image/jpeg`).
    Jpeg,
    /// PNG image (`image/png`).
    Png,
    /// WebP image (`image/webp`), the server's snapshot format.
    Webp,
}

impl ImageType {
    /// MIME media type string for this image format.
    pub(crate) fn media_type_str(self) -> &'static str {
        match self {
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
            Self::Webp => "image/webp",
        }
    }

    /// Default filename used when uploading an image attachment.
    pub(crate) fn filename(self) -> &'static str {
        match self {
            Self::Jpeg => "snapshot.jpg",
            Self::Png => "snapshot.png",
            Self::Webp => "snapshot.webp",
        }
    }
}

/// One way of delivering. Implementations are cheap to clone and safe to use from many tasks.
#[async_trait::async_trait]
pub trait Channel: Send + Sync {
    /// Deliver `notification` over this channel.
    async fn send(&self, notification: &Notification) -> Result<Delivered, SendError>;

    /// Deliver an email about somebody's account, which only the email channels do. `id` tells repeats apart as
    /// [`Notification::id`] does, and `time_us` is when it is sent.
    async fn send_account(
        &self,
        _id: &str,
        _time_us: i64,
        _email: &AccountEmail,
    ) -> Result<Delivered, SendError> {
        Err(SendError::Invalid("channel"))
    }
}

/// Confirmation that a receiver accepted a notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Delivered {
    /// The receiver's reply code: an HTTP status, an SMTP reply code, or 0 for a channel whose protocol has none.
    pub status: u16,
}

/// Errors returned when delivering a notification.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SendError {
    /// The notification itself breaks a limit above. Nothing was sent.
    #[error("invalid notification field `{0}`")]
    Invalid(&'static str),
    /// Worth trying again later, for example after a timeout or a temporary receiver refusal.
    /// `retry_after` is the receiver's Retry-After in whole seconds when it sent one.
    #[error("retryable delivery failure: {reason}")]
    Retryable {
        /// Why the attempt failed.
        reason: Reason,
        /// Whole-second delay from the receiver's `Retry-After` header, in seconds or as an HTTP-date (0 once it has
        /// passed), if present and well formed; a number too large for `u32` is `u32::MAX`.
        retry_after: Option<u32>,
    },
    /// Requires a change before another send, for example after an authentication refusal or a TLS failure.
    #[error("permanent delivery failure: {reason}")]
    Permanent {
        /// Why delivery failed.
        reason: Reason,
    },
}

/// Underlying cause of a failed delivery attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// Could not establish a network connection to the receiver.
    Connect,
    /// Connecting or waiting for the receiver exceeded the timeout.
    Timeout,
    /// TLS handshake or certificate verification failed.
    Tls,
    /// The receiver answered with a refusal code: a non-2xx HTTP status, an SMTP reply code, or an MQTT connect return code.
    Status(u16),
    /// The receiver answered with a 3xx redirect, which channels never follow.
    Redirect,
    /// The payload exceeded the channel's size limit before sending.
    TooLarge,
    /// The exchange failed at the protocol level.
    Protocol,
    /// The receiver refused the credentials.
    Auth,
    /// The receiver is outside the home network and the password would have gone there unencrypted. Nothing was sent.
    NotEncrypted,
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connect => f.write_str("connection failed"),
            Self::Timeout => f.write_str("request timed out"),
            Self::Tls => f.write_str("TLS error"),
            Self::Status(code) => write!(f, "status {code}"),
            Self::Redirect => f.write_str("unexpected redirect"),
            Self::TooLarge => f.write_str("payload too large"),
            Self::Protocol => f.write_str("protocol error"),
            Self::Auth => f.write_str("credentials refused"),
            Self::NotEncrypted => f.write_str("password not sent without encryption"),
        }
    }
}

/// Errors returned when validating channel configuration.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    /// A URL field used a scheme other than `http` or `https`.
    #[error("invalid URL scheme for `{field}`: must be http or https")]
    InvalidUrlScheme {
        /// Name of the invalid configuration field.
        field: &'static str,
    },
    /// A URL field contained user info (a username or password).
    #[error("URL in `{field}` must not contain user info")]
    UrlHasUserInfo {
        /// Name of the invalid configuration field.
        field: &'static str,
    },
    /// A header name in `headers` was empty or not a valid HTTP token.
    #[error("invalid header name in `headers`")]
    InvalidHeaderName,
    /// A header name in `headers` is reserved by the channel.
    #[error("forbidden header name in `headers`")]
    ForbiddenHeaderName,
    /// A header value or token contained a control character or invalid header byte.
    #[error("invalid header value in `{field}`")]
    InvalidHeaderValue {
        /// Name of the invalid configuration field.
        field: &'static str,
    },
    /// A secret field (`signing_secret` or `token`) was empty.
    #[error("`{field}` must not be empty")]
    EmptySecret {
        /// Name of the empty secret field.
        field: &'static str,
    },
    /// The ntfy `topic` was outside the allowed length or character set.
    #[error("invalid `topic`: must be 1..=64 ASCII letters, digits, '-' or '_'")]
    InvalidTopic,
    /// A Pushover application token or user key was longer than 128 bytes or contained whitespace, control or non-ASCII characters.
    #[error(
        "invalid `{field}`: must be 1..=128 printable ASCII characters without whitespace or control characters"
    )]
    InvalidPushoverCredential {
        /// Name of the invalid credential field.
        field: &'static str,
    },
    /// The Pushover `device` was outside the allowed length or character set.
    #[error("invalid `device`: must be 1..=25 ASCII letters, digits, '-' or '_'")]
    InvalidDevice,
    /// The Pushover `priority` was outside `-2..=2`.
    #[error("invalid `priority`: must be between -2 and 2")]
    InvalidPriority,
    /// The server `host` was empty, over 253 bytes, non-ASCII, contained white space or control characters, or was not a valid DNS name or IP address.
    #[error(
        "invalid `host`: must be a 1..=253 ASCII DNS name or IP address without white space or control characters"
    )]
    InvalidHost,
    /// The server `port` was 0.
    #[error("invalid `port`: must not be 0")]
    InvalidPort,
    /// The MQTT `client_id` was outside the allowed length or character set.
    #[error("invalid `client_id`: must be 1..=64 ASCII letters, digits, '-' or '_'")]
    InvalidClientId,
    /// The server `username` was empty, longer than 256 bytes, or contained a control character.
    #[error("invalid `username`: must be 1..=256 bytes without control characters")]
    InvalidUsername,
    /// The server `password` was empty or longer than 256 bytes.
    #[error("invalid `password`: must be 1..=256 bytes")]
    InvalidPassword,
    /// An MQTT `password` was configured without a `username`.
    #[error("`password` requires `username`")]
    PasswordWithoutUsername,
    /// An MQTT `password` was configured with `tls` disabled for an address outside the home network.
    #[error("`password` requires `tls` outside a private network")]
    PasswordWithoutTls,
    /// An MQTT topic (`topic` or `image_topic`) broke the MQTT topic rules.
    #[error("invalid MQTT topic in `{field}`")]
    InvalidMqttTopic {
        /// Name of the invalid topic field.
        field: &'static str,
    },
    /// The MQTT `image_topic` was the same as `topic`.
    #[error("`image_topic` must differ from `topic`")]
    DuplicateImageTopic,
    /// The platform TLS root certificate store could not be read or was empty.
    #[error("failed to load platform TLS root certificates")]
    TlsRoots,
    /// Building the TLS client configuration failed.
    #[error("failed to initialize TLS client configuration")]
    TlsConfig,
    /// Building the underlying HTTP client failed.
    #[error("failed to initialize HTTP client")]
    HttpClient,
    /// Only one of `username` or `password` was provided for an email channel.
    #[error("`username` and `password` must be set together or not at all")]
    IncompleteCredentials,
    /// Credentials were provided with `EmailSecurity::None`.
    #[error("credentials are not allowed when `security` is `None`")]
    CredentialsWithoutTls,
    /// An email address in `from` or `to` was malformed, non-ASCII, contained a control character, or (in `to`) was not a bare address.
    #[error("invalid email address in `{field}`")]
    InvalidEmailAddress {
        /// Name of the invalid configuration field.
        field: &'static str,
    },
    /// The display name in `from` was over 100 characters or contained a control character.
    #[error(
        "invalid display name in `from`: must be at most 100 characters without control characters"
    )]
    InvalidDisplayName,
    /// The recipient list `to` was empty or had more than 16 entries.
    #[error("invalid `to`: must contain 1..=16 recipients")]
    InvalidRecipients,
    /// The recipient list `to` contained the same address more than once.
    #[error("duplicate recipient address in `to`")]
    DuplicateRecipient,
}

/// Placeholder printed in `Debug` output in place of secret values.
pub(crate) const REDACTED: &str = "<redacted>";

/// Formats a URL showing only scheme, host, and optional explicit port.
/// User info, path, query, and fragment are omitted.
pub(crate) fn redacted_url(url: &Url) -> String {
    match (url.host_str(), url.port()) {
        (Some(host), Some(port)) => format!("{}://{host}:{port}", url.scheme()),
        (Some(host), None) => format!("{}://{host}", url.scheme()),
        (None, _) => format!("{}:", url.scheme()),
    }
}

/// Checks the common limits on a [`Notification`] before any network use.
pub(crate) fn validate_notification(notification: &Notification) -> Result<(), SendError> {
    if notification.id.is_empty()
        || notification.id.len() > MAX_ID_LEN
        || !notification.id.is_ascii()
    {
        return Err(SendError::Invalid("id"));
    }

    let title_chars = notification.title.chars().count();
    if title_chars == 0 || title_chars > MAX_TITLE_CHARS {
        return Err(SendError::Invalid("title"));
    }

    if notification.body.chars().count() > MAX_BODY_CHARS {
        return Err(SendError::Invalid("body"));
    }

    if notification.tags.len() > MAX_TAGS {
        return Err(SendError::Invalid("tags"));
    }
    for tag in &notification.tags {
        let len = tag.chars().count();
        if len == 0 || len > MAX_TAG_CHARS {
            return Err(SendError::Invalid("tags"));
        }
    }

    Ok(())
}

/// Validates that a configuration URL is `http` or `https` and has no user info.
pub(crate) fn validate_http_url(url: &Url, field: &'static str) -> Result<(), ConfigError> {
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err(ConfigError::InvalidUrlScheme { field });
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ConfigError::UrlHasUserInfo { field });
    }
    Ok(())
}

/// Returns true if `name` is a valid HTTP token (RFC 9110 section 5.6.2).
pub(crate) fn is_http_token(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

/// Returns true if `name` is one of the header names reserved by the channel.
pub(crate) fn is_forbidden_header_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("host")
        || name.eq_ignore_ascii_case("content-length")
        || name.eq_ignore_ascii_case("content-type")
        || name.eq_ignore_ascii_case("user-agent")
        || name.eq_ignore_ascii_case("x-signature-256")
}

/// Validates and parses an extra webhook header name.
pub(crate) fn parse_extra_header_name(name: &str) -> Result<HeaderName, ConfigError> {
    if !is_http_token(name) {
        return Err(ConfigError::InvalidHeaderName);
    }
    if is_forbidden_header_name(name) {
        return Err(ConfigError::ForbiddenHeaderName);
    }
    HeaderName::from_bytes(name.as_bytes()).map_err(|_| ConfigError::InvalidHeaderName)
}

/// Validates that a header value contains no control characters and parses it.
pub(crate) fn parse_header_value(
    value: &str,
    field: &'static str,
) -> Result<HeaderValue, ConfigError> {
    if value.chars().any(char::is_control) {
        return Err(ConfigError::InvalidHeaderValue { field });
    }
    HeaderValue::from_str(value).map_err(|_| ConfigError::InvalidHeaderValue { field })
}

/// Validates an ntfy topic name: 1..=64 ASCII letters, digits, '-' or '_'.
pub(crate) fn validate_topic(topic: &str) -> Result<(), ConfigError> {
    if topic.is_empty()
        || topic.len() > MAX_TOPIC_LEN
        || !topic
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(ConfigError::InvalidTopic);
    }
    Ok(())
}
