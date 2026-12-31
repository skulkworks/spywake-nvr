use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use jiff::tz::TimeZone;
use reqwest::Client;
use reqwest::header::{CONTENT_TYPE, HeaderValue};
use serde_json::json;
use url::Url;

use crate::email::{parse_recipients, validate_email};
use crate::http::{
    DEFAULT_CONNECT_TIMEOUT, DEFAULT_REQUEST_TIMEOUT, build_client, execute_request,
};
use crate::letter::{AccountEmail, SENDER, Writer, Written, pictures};
use crate::multipart::{File, form_data};
use crate::tls::parse_host;
use crate::{Channel, ConfigError, Delivered, Notification, Reason, SendError};

/// Which region handles a Mailgun sending domain.
#[derive(Clone, Copy)]
pub enum MailgunRegion {
    /// United States.
    Us,
    /// European Union.
    Eu,
}

/// The service that sends the email.
pub enum EmailProvider {
    /// Resend.
    Resend,
    /// Postmark.
    Postmark,
    /// Mailgun.
    Mailgun {
        /// The configured Mailgun sending domain.
        domain: String,
        /// The region that hosts the domain.
        region: MailgunRegion,
    },
}

/// Settings for an email service sender.
pub struct EmailServiceConfig {
    /// The sending service and any service-specific settings.
    pub provider: EmailProvider,
    /// A secret credential allowed to send messages.
    pub api_key: String,
    /// A bare sender address on a verified domain, which is shown as "Spywake".
    pub from: String,
    /// A bare recipient address.
    pub to: String,
}

impl fmt::Debug for EmailServiceConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("EmailServiceConfig([redacted])")
    }
}

impl EmailServiceConfig {
    /// Validates the credential, addresses and any Mailgun domain without opening a connection.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.api_key.is_empty() {
            return Err(ConfigError::EmptySecret { field: "api_key" });
        }
        if self.api_key.len() > 4096 || !self.api_key.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
            return Err(ConfigError::InvalidHeaderValue { field: "api_key" });
        }
        parse_recipients(std::slice::from_ref(&self.from))
            .map_err(|_| ConfigError::InvalidEmailAddress { field: "from" })?;
        parse_recipients(std::slice::from_ref(&self.to))?;
        if let EmailProvider::Mailgun { domain, .. } = &self.provider {
            if !domain
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
            {
                return Err(ConfigError::InvalidHost);
            }
            parse_host(domain)?;
        }
        Ok(())
    }
}

/// Sends email with Resend, Postmark or Mailgun's HTTPS API.
pub struct EmailService {
    client: Client,
    endpoint: Url,
    config: EmailServiceConfig,
    writer: Writer,
}

impl fmt::Debug for EmailService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("EmailService([redacted])")
    }
}

impl EmailService {
    /// Builds a sender for the provider's fixed API endpoint.
    pub fn new(config: EmailServiceConfig) -> Result<Self, ConfigError> {
        let base = match config.provider {
            EmailProvider::Resend => "https://api.resend.com",
            EmailProvider::Postmark => "https://api.postmarkapp.com",
            EmailProvider::Mailgun {
                region: MailgunRegion::Us,
                ..
            } => "https://api.mailgun.net",
            EmailProvider::Mailgun {
                region: MailgunRegion::Eu,
                ..
            } => "https://api.eu.mailgun.net",
        };
        Self::build(
            config,
            Url::parse(base).map_err(|_| ConfigError::HttpClient)?,
        )
    }

    /// Test fixture: sends requests for the selected API to a loopback receiver.
    pub fn with_test_base_url(config: EmailServiceConfig, base: Url) -> Result<Self, ConfigError> {
        if base.host_str() != Some("127.0.0.1") || base.scheme() != "http" {
            return Err(ConfigError::InvalidHost);
        }
        Self::build(config, base)
    }

    fn build(config: EmailServiceConfig, mut endpoint: Url) -> Result<Self, ConfigError> {
        config.validate()?;
        {
            let mut path = endpoint
                .path_segments_mut()
                .map_err(|_| ConfigError::HttpClient)?;
            path.pop_if_empty();
            match &config.provider {
                EmailProvider::Resend => path.push("emails"),
                EmailProvider::Postmark => path.push("email"),
                EmailProvider::Mailgun { domain, .. } => path.extend(["v3", domain, "messages"]),
            };
        }
        let client = build_client(DEFAULT_CONNECT_TIMEOUT, DEFAULT_REQUEST_TIMEOUT)?;
        Ok(Self {
            client,
            endpoint,
            config,
            writer: Writer::default(),
        })
    }

    /// Names the server in the message, as the apps and the web name it.
    pub fn with_server_name(mut self, name: Option<String>) -> Self {
        self.writer.server = name;
        self
    }

    /// Writes the time in the message's text in `zone`, with the zone's abbreviation beside it, instead of in UTC.
    pub fn with_time_zone(mut self, zone: TimeZone) -> Self {
        self.writer.zone = zone;
        self
    }

    /// Writes the time in the message's text on the 12-hour clock ("3:04:05 PM") instead of the 24-hour one.
    pub fn with_twelve_hour_time(mut self, on: bool) -> Self {
        self.writer.twelve_hour = on;
        self
    }
}

#[async_trait::async_trait]
impl Channel for EmailService {
    async fn send(&self, notification: &Notification) -> Result<Delivered, SendError> {
        let date = validate_email(notification)?;
        let written = self.writer.notification(notification, date);
        self.deliver(&written, &pictures(notification.image.as_ref()))
            .await
    }

    async fn send_account(
        &self,
        _id: &str,
        _time_us: i64,
        email: &AccountEmail,
    ) -> Result<Delivered, SendError> {
        self.deliver(&self.writer.account(email)?, &pictures(None))
            .await
    }
}

impl EmailService {
    /// Asks for no tracking where a message can: that adds a remote picture, and sends each link, a password link's
    /// token with it, through another address. Resend has it for a whole domain only, off unless its owner turns it on.
    async fn deliver(
        &self,
        written: &Written,
        pictures: &[File<'_>],
    ) -> Result<Delivered, SendError> {
        let EmailServiceConfig {
            provider,
            from,
            to,
            api_key,
        } = &self.config;
        let from = &format!("{SENDER} <{from}>");
        let Written {
            subject,
            text,
            html,
        } = written;
        let request = self.client.post(self.endpoint.clone());

        let request = match provider {
            EmailProvider::Resend => {
                let attachments: Vec<_> = pictures
                    .iter()
                    .map(|picture| {
                        json!({
                            "filename": picture.name,
                            "content_type": picture.media_type,
                            "content_id": picture.name,
                            "content": STANDARD.encode(picture.bytes),
                        })
                    })
                    .collect();
                let body = json!({ "from": from, "to": [to], "subject": subject, "text": text, "html": html, "attachments": attachments });
                request
                    .bearer_auth(api_key)
                    .header(CONTENT_TYPE, "application/json")
                    .body(body.to_string())
            }
            EmailProvider::Postmark => {
                let attachments: Vec<_> = pictures
                    .iter()
                    .map(|picture| {
                        json!({
                            "Name": picture.name,
                            "ContentType": picture.media_type,
                            "ContentID": format!("cid:{}", picture.name),
                            "Content": STANDARD.encode(picture.bytes),
                        })
                    })
                    .collect();
                let body = json!({
                    "From": from, "To": to, "Subject": subject, "TextBody": text, "HtmlBody": html,
                    "TrackOpens": false, "TrackLinks": "None", "Attachments": attachments,
                });
                let mut token =
                    HeaderValue::from_str(api_key).map_err(|_| SendError::Permanent {
                        reason: Reason::Auth,
                    })?;
                token.set_sensitive(true);
                request
                    .header("X-Postmark-Server-Token", token)
                    .header(CONTENT_TYPE, "application/json")
                    .body(body.to_string())
            }
            EmailProvider::Mailgun { .. } => {
                let (content_type, body) = form_data(
                    &[
                        ("from", from),
                        ("to", to),
                        ("subject", subject),
                        ("text", text),
                        ("html", html),
                        ("o:tracking-opens", "no"),
                        ("o:tracking-clicks", "no"),
                    ],
                    "inline",
                    pictures,
                );
                request
                    .basic_auth("api", Some(api_key))
                    .header(CONTENT_TYPE, content_type)
                    .body(body)
            }
        };
        execute_request(request, self.endpoint.scheme() == "https")
            .await
            .result
    }
}

#[cfg(test)]
#[path = "email_service_tests.rs"]
mod tests;
