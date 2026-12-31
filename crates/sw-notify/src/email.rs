use std::collections::HashSet;
use std::fmt::{self, Write as _};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jiff::tz::TimeZone;
use lettre::Address;
use lettre::address::Envelope;
use lettre::message::header::{
    self, ContentTransferEncoding, ContentType, HeaderName, HeaderValue,
};
use lettre::message::{Attachment, Body, Mailbox, Message, MessageBuilder, MultiPart, SinglePart};
use sha2::{Digest, Sha256};
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use url::Url;

use crate::http::{DEFAULT_CONNECT_TIMEOUT, DEFAULT_REQUEST_TIMEOUT};
use crate::letter::{AccountEmail, SENDER, Writer, Written, pictures};
use crate::multipart::File;
use crate::smtp::{SmtpCredentials, SmtpRequest, SmtpSecurity, send_over_tcp};
use crate::tls::{TlsState, build_tls_connector, parse_host};
use crate::types::{
    Channel, ConfigError, Delivered, Notification, Priority, REDACTED, Reason, SendError,
    validate_notification,
};

/// Maximum image attachment size accepted by the email channel (10 MiB).
const MAX_EMAIL_IMAGE_BYTES: usize = 10 * 1024 * 1024;
/// Upper bound (exclusive) in seconds for RFC 5322 dates formatted via `httpdate` (before year 10000).
const MAX_HTTPDATE_SECS: i64 = 253_402_300_800;
/// Maximum byte length of an SMTP username or password.
const MAX_CREDENTIAL_BYTES: usize = 256;
/// Maximum length of a sender display name in Unicode scalar values.
const MAX_DISPLAY_NAME_CHARS: usize = 100;
/// Maximum number of recipients in [`EmailConfig::to`].
const MAX_RECIPIENTS: usize = 16;

/// Settings for the [`Email`] channel.
#[derive(Clone, PartialEq, Eq)]
pub struct EmailConfig {
    /// SMTP server host: a DNS name or an IP address. 1..=253 ASCII characters, no white space or control characters.
    pub host: String,
    /// SMTP server port. Not 0.
    pub port: u16,
    /// Transport security mode for the SMTP connection.
    pub security: EmailSecurity,
    /// 1..=256 bytes, no control characters. Set together with `password` or not at all.
    pub username: Option<String>,
    /// A secret. 1..=256 bytes, no NUL bytes.
    pub password: Option<String>,
    /// The sender: one address, which is shown as "Spywake", or a display name and an address
    /// (`Front door <nvr@example.net>`).
    pub from: String,
    /// 1..=16 recipient addresses, each a bare address.
    pub to: Vec<String>,
}

impl fmt::Debug for EmailConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_to = vec![REDACTED; self.to.len()];
        f.debug_struct("EmailConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("security", &self.security)
            .field("username", &self.username.as_ref().map(|_| REDACTED))
            .field("password", &self.password.as_ref().map(|_| REDACTED))
            .field("from", &REDACTED)
            .field("to_count", &self.to.len())
            .field("to", &redacted_to)
            .finish()
    }
}

struct CheckedEmail {
    server_name: ServerName<'static>,
    credentials: Option<SmtpCredentials>,
    from: Mailbox,
    to: Vec<Address>,
}

impl EmailConfig {
    /// Checks the SMTP settings without creating a TLS client or opening a connection.
    pub fn validate(&self) -> Result<(), ConfigError> {
        self.checked().map(drop)
    }

    fn checked(&self) -> Result<CheckedEmail, ConfigError> {
        let server_name = parse_host(&self.host)?;
        if self.port == 0 {
            return Err(ConfigError::InvalidPort);
        }
        let credentials =
            validate_credentials(self.username.clone(), self.password.clone(), self.security)?;
        let from = parse_from(&self.from)?;
        let to = parse_recipients(&self.to)?;
        Ok(CheckedEmail {
            server_name,
            credentials,
            from,
            to,
        })
    }
}

/// Transport security mode for an [`Email`] channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmailSecurity {
    /// TLS from the first byte (usually port 465).
    Tls,
    /// Plain connection upgraded with STARTTLS before anything else is sent (usually port 587). Never falls back to plain.
    StartTls,
    /// No encryption, for a relay on the same machine. Refused together with credentials.
    None,
}

struct EmailInner {
    host: String,
    port: u16,
    security: EmailSecurity,
    credentials: Option<SmtpCredentials>,
    from: Mailbox,
    from_addr: String,
    ehlo_domain: String,
    to: Vec<Address>,
    to_addrs: Vec<String>,
    tls: Option<TlsState>,
    connect_timeout: Duration,
    send_timeout: Duration,
}

/// Delivers one email per notification over SMTP.
#[derive(Clone)]
pub struct Email {
    inner: Arc<EmailInner>,
    inline_image: bool,
    writer: Writer,
}

impl fmt::Debug for Email {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_to = vec![REDACTED; self.inner.to.len()];
        f.debug_struct("Email")
            .field("host", &self.inner.host)
            .field("port", &self.inner.port)
            .field("security", &self.inner.security)
            .field(
                "username",
                &self.inner.credentials.as_ref().map(|_| REDACTED),
            )
            .field(
                "password",
                &self.inner.credentials.as_ref().map(|_| REDACTED),
            )
            .field("from", &REDACTED)
            .field("to_count", &self.inner.to.len())
            .field("to", &redacted_to)
            .finish()
    }
}

impl Email {
    /// Creates a new email channel after validating `config`.
    pub fn new(config: EmailConfig) -> Result<Self, ConfigError> {
        Self::new_with_options(
            config,
            DEFAULT_CONNECT_TIMEOUT,
            DEFAULT_REQUEST_TIMEOUT,
            Vec::new(),
        )
    }

    /// Test fixture: trusts the supplied certificate in addition to system roots for a loopback SMTP server.
    #[cfg(feature = "test-fixtures")]
    pub fn with_test_root(config: EmailConfig, root: Vec<u8>) -> Result<Self, ConfigError> {
        if config.host != "127.0.0.1" {
            return Err(ConfigError::InvalidHost);
        }
        Self::new_with_options(
            config,
            DEFAULT_CONNECT_TIMEOUT,
            DEFAULT_REQUEST_TIMEOUT,
            vec![root],
        )
    }

    /// Sends the designed message, HTML beside plain text, with its pictures inline.
    pub fn with_inline_image(mut self) -> Self {
        self.inline_image = true;
        self
    }

    /// Names the server in the message, as the apps and the web name it.
    pub fn with_server_name(mut self, name: Option<String>) -> Self {
        self.writer.server = name;
        self
    }

    /// Writes the time in the message's text on the 12-hour clock ("3:04:05 PM") instead of the 24-hour one.
    pub fn with_twelve_hour_time(mut self, on: bool) -> Self {
        self.writer.twelve_hour = on;
        self
    }

    /// Writes the time in the message's text in `zone`, with the zone's abbreviation beside it, instead of in UTC.
    pub fn with_time_zone(mut self, zone: TimeZone) -> Self {
        self.writer.zone = zone;
        self
    }

    /// Creates an email channel with explicit timeouts and extra DER-encoded root certificates (for crate-internal tests).
    pub(crate) fn new_with_options(
        config: EmailConfig,
        connect_timeout: Duration,
        send_timeout: Duration,
        extra_roots_der: Vec<Vec<u8>>,
    ) -> Result<Self, ConfigError> {
        let CheckedEmail {
            server_name,
            credentials,
            mut from,
            to,
        } = config.checked()?;
        from.name.get_or_insert_with(|| SENDER.to_owned());

        let tls = match config.security {
            EmailSecurity::None => None,
            EmailSecurity::Tls | EmailSecurity::StartTls => {
                let extra_roots: Vec<CertificateDer<'static>> = extra_roots_der
                    .into_iter()
                    .map(CertificateDer::from)
                    .collect();
                let connector = build_tls_connector(&extra_roots)?;
                Some(TlsState {
                    connector,
                    server_name,
                })
            }
        };

        let from_addr: &str = from.email.as_ref();
        let from_addr = from_addr.to_owned();
        let ehlo_domain = from.email.domain().to_owned();
        let to_addrs: Vec<String> = to
            .iter()
            .map(|addr| {
                let s: &str = addr.as_ref();
                s.to_owned()
            })
            .collect();

        Ok(Self {
            inner: Arc::new(EmailInner {
                host: config.host,
                port: config.port,
                security: config.security,
                credentials,
                from,
                from_addr,
                ehlo_domain,
                to,
                to_addrs,
                tls,
                connect_timeout,
                send_timeout,
            }),
            inline_image: false,
            writer: Writer::default(),
        })
    }

    /// Validates `notification` and builds the formatted RFC 5322 / MIME email message.
    pub(crate) fn build_message(&self, notification: &Notification) -> Result<Message, SendError> {
        let date = validate_email(notification)?;
        let image = notification.image.as_ref();
        if self.inline_image {
            let written = self.writer.notification(notification, date);
            let headers = self.headers(
                &notification.id,
                date,
                notification.priority,
                &written.subject,
            )?;
            return designed(headers, written, &pictures(image));
        }

        let builder = self.headers(
            &notification.id,
            date,
            notification.priority,
            &notification.title,
        )?;
        let text = compose_text_body(&notification.body, notification.link.as_ref());
        match image {
            None => builder
                .header(header::MIME_VERSION_1_0)
                .header(ContentType::TEXT_PLAIN)
                .body(text),
            Some(image) => builder.multipart(
                MultiPart::mixed()
                    .singlepart(SinglePart::plain(text))
                    .singlepart(image_part(&File::from(image), false)?),
            ),
        }
        .map_err(|_| message_error())
    }

    fn headers(
        &self,
        id: &str,
        date: SystemTime,
        priority: Priority,
        subject: &str,
    ) -> Result<MessageBuilder, SendError> {
        let message_id = make_message_id(id, &self.inner.ehlo_domain);
        let envelope = Envelope::new(Some(self.inner.from.email.clone()), self.inner.to.clone())
            .map_err(|_| message_error())?;

        let mut builder = Message::builder()
            .envelope(envelope)
            .from(self.inner.from.clone())
            .subject(subject)
            .date(date)
            .message_id(Some(message_id))
            .raw_header(ascii_raw_header("Auto-Submitted", "auto-generated"));

        let to_raw = self.inner.to_addrs.join(", ");
        let to_folded = self.inner.to_addrs.join(",\r\n ");
        builder = builder.raw_header(HeaderValue::dangerous_new_pre_encoded(
            HeaderName::new_from_ascii_str("To"),
            to_raw,
            to_folded,
        ));

        match priority {
            Priority::High => {
                builder = builder
                    .raw_header(ascii_raw_header("X-Priority", "1"))
                    .raw_header(ascii_raw_header("Importance", "high"));
            }
            Priority::Low => {
                builder = builder
                    .raw_header(ascii_raw_header("X-Priority", "5"))
                    .raw_header(ascii_raw_header("Importance", "low"));
            }
            Priority::Normal => {}
        }

        Ok(builder)
    }

    async fn deliver(&self, message: Message) -> Result<Delivered, SendError> {
        let raw_email = message.formatted();

        let security = match (&self.inner.security, &self.inner.tls) {
            (EmailSecurity::None, _) => SmtpSecurity::None,
            (EmailSecurity::Tls, Some(tls)) => SmtpSecurity::Tls(tls),
            (EmailSecurity::StartTls, Some(tls)) => SmtpSecurity::StartTls(tls),
            (_, None) => {
                return Err(SendError::Permanent {
                    reason: Reason::Tls,
                });
            }
        };

        let req = SmtpRequest {
            ehlo_domain: &self.inner.ehlo_domain,
            from: &self.inner.from_addr,
            to: &self.inner.to_addrs,
            credentials: self.inner.credentials.as_ref(),
            message: &raw_email,
        };

        send_over_tcp(
            &self.inner.host,
            self.inner.port,
            security,
            self.inner.connect_timeout,
            self.inner.send_timeout,
            &req,
        )
        .await
    }
}

#[async_trait::async_trait]
impl Channel for Email {
    async fn send(&self, notification: &Notification) -> Result<Delivered, SendError> {
        self.deliver(self.build_message(notification)?).await
    }

    async fn send_account(
        &self,
        id: &str,
        time_us: i64,
        email: &AccountEmail,
    ) -> Result<Delivered, SendError> {
        let written = self.writer.account(email)?;
        let headers = self.headers(id, unix_time(time_us)?, Priority::Normal, &written.subject)?;
        self.deliver(designed(headers, written, &pictures(None))?)
            .await
    }
}

/// The designed message: plain text, or HTML with its pictures.
fn designed(
    headers: MessageBuilder,
    written: Written,
    pictures: &[File<'_>],
) -> Result<Message, SendError> {
    let mut related = MultiPart::related().singlepart(SinglePart::html(written.html));
    for picture in pictures {
        related = related.singlepart(image_part(picture, true)?);
    }
    let message = MultiPart::alternative()
        .singlepart(SinglePart::plain(written.text))
        .multipart(related);
    headers.multipart(message).map_err(|_| message_error())
}

fn message_error() -> SendError {
    SendError::Permanent {
        reason: Reason::Protocol,
    }
}

fn image_part(image: &File<'_>, inline: bool) -> Result<SinglePart, SendError> {
    let content_type = ContentType::parse(image.media_type).map_err(|_| message_error())?;
    let body = Body::new_with_encoding(image.bytes.to_vec(), ContentTransferEncoding::Base64)
        .map_err(|_| message_error())?;
    let filename = image.name.to_owned();
    let attachment = if inline {
        Attachment::new_inline_with_name(filename.clone(), filename)
    } else {
        Attachment::new(filename)
    };
    Ok(attachment.body(body, content_type))
}

pub(crate) fn validate_email(notification: &Notification) -> Result<SystemTime, SendError> {
    validate_notification(notification)?;
    if notification
        .image
        .as_ref()
        .is_some_and(|image| image.bytes.len() > MAX_EMAIL_IMAGE_BYTES)
    {
        return Err(SendError::Permanent {
            reason: Reason::TooLarge,
        });
    }
    unix_time(notification.time_us)
}

fn ascii_raw_header(name: &'static str, value: &'static str) -> HeaderValue {
    HeaderValue::dangerous_new_pre_encoded(
        HeaderName::new_from_ascii_str(name),
        value.to_owned(),
        value.to_owned(),
    )
}

/// A time in microseconds since the Unix epoch, when an email's `Date` can hold it.
pub(crate) fn unix_time(time_us: i64) -> Result<SystemTime, SendError> {
    if time_us < 0 {
        return Err(SendError::Invalid("time_us"));
    }
    let secs = time_us / 1_000_000;
    if secs >= MAX_HTTPDATE_SECS {
        return Err(SendError::Invalid("time_us"));
    }
    Ok(UNIX_EPOCH + Duration::from_secs(secs as u64))
}

fn make_message_id(id: &str, domain: &str) -> String {
    let digest = Sha256::digest(id.as_bytes());
    let mut out = String::with_capacity(1 + 32 + 1 + domain.len() + 1);
    out.push('<');
    for byte in digest.iter().take(16) {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out.push('@');
    out.push_str(domain);
    out.push('>');
    out
}

fn compose_text_body(body: &str, link: Option<&Url>) -> String {
    match (body.is_empty(), link) {
        (false, Some(url)) => format!("{body}\n\n{}", url.as_str()),
        (false, None) => body.to_owned(),
        (true, Some(url)) => url.as_str().to_owned(),
        (true, None) => String::new(),
    }
}

fn validate_credentials(
    username: Option<String>,
    password: Option<String>,
    security: EmailSecurity,
) -> Result<Option<SmtpCredentials>, ConfigError> {
    match (username, password) {
        (None, None) => Ok(None),
        (Some(_), None) | (None, Some(_)) => Err(ConfigError::IncompleteCredentials),
        (Some(user), Some(pass)) => {
            if security == EmailSecurity::None {
                return Err(ConfigError::CredentialsWithoutTls);
            }
            if user.is_empty()
                || user.len() > MAX_CREDENTIAL_BYTES
                || user.chars().any(char::is_control)
            {
                return Err(ConfigError::InvalidUsername);
            }
            if pass.is_empty() || pass.len() > MAX_CREDENTIAL_BYTES || pass.contains('\0') {
                return Err(ConfigError::InvalidPassword);
            }
            Ok(Some(SmtpCredentials {
                username: user,
                password: pass,
            }))
        }
    }
}

fn parse_from(raw: &str) -> Result<Mailbox, ConfigError> {
    if let Some((raw_name, raw_addr)) = raw.rsplit_once('<')
        && raw_addr.ends_with('>')
    {
        if raw_name.chars().any(char::is_control) {
            return Err(ConfigError::InvalidDisplayName);
        }
        if raw_addr.chars().any(char::is_control) {
            return Err(ConfigError::InvalidEmailAddress { field: "from" });
        }
    } else if raw.chars().any(char::is_control) {
        return Err(ConfigError::InvalidEmailAddress { field: "from" });
    }

    let mailbox: Mailbox = raw
        .parse()
        .map_err(|_| ConfigError::InvalidEmailAddress { field: "from" })?;

    let email_str: &str = mailbox.email.as_ref();
    if !email_str.is_ascii() || email_str.chars().any(char::is_control) {
        return Err(ConfigError::InvalidEmailAddress { field: "from" });
    }

    if let Some(ref name) = mailbox.name
        && (name.chars().count() > MAX_DISPLAY_NAME_CHARS || name.chars().any(char::is_control))
    {
        return Err(ConfigError::InvalidDisplayName);
    }

    Ok(mailbox)
}

/// Whether a bare address is accepted as a single email recipient.
pub fn valid_recipient(raw: &str) -> bool {
    parse_recipients(&[raw.to_owned()]).is_ok()
}

pub(crate) fn parse_recipients(raw_list: &[String]) -> Result<Vec<Address>, ConfigError> {
    if raw_list.is_empty() || raw_list.len() > MAX_RECIPIENTS {
        return Err(ConfigError::InvalidRecipients);
    }

    let mut addresses = Vec::with_capacity(raw_list.len());
    let mut seen = HashSet::with_capacity(raw_list.len());

    for raw in raw_list {
        if raw.is_empty()
            || !raw.is_ascii()
            || raw.chars().any(char::is_control)
            || raw.bytes().any(|b| b.is_ascii_whitespace())
            || raw.contains(['<', '>'])
        {
            return Err(ConfigError::InvalidEmailAddress { field: "to" });
        }

        let addr: Address = raw
            .parse()
            .map_err(|_| ConfigError::InvalidEmailAddress { field: "to" })?;

        let addr_str: &str = addr.as_ref();
        if !addr_str.is_ascii() {
            return Err(ConfigError::InvalidEmailAddress { field: "to" });
        }

        if !seen.insert(addr_str.to_ascii_lowercase()) {
            return Err(ConfigError::DuplicateRecipient);
        }

        addresses.push(addr);
    }

    Ok(addresses)
}

/// A whole message from a made-up sender, as a mail program gets it.
#[cfg(test)]
pub(crate) fn sample_message(written: Written, image: Option<&crate::Image>) -> Vec<u8> {
    let config = EmailConfig {
        host: "127.0.0.1".into(),
        port: 25,
        security: EmailSecurity::None,
        username: None,
        password: None,
        from: "sender@example.invalid".into(),
        to: vec!["owner@example.invalid".into()],
    };
    let email = Email::new(config).unwrap();
    let headers = email
        .headers("sample", UNIX_EPOCH, Priority::Normal, &written.subject)
        .unwrap();
    designed(headers, written, &pictures(image))
        .unwrap()
        .formatted()
}
