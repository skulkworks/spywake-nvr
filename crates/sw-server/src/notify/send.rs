//! The `sw-notify` channel a stored channel's settings describe, and the notification text the queue keeps.
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use sw_api::{ChannelSettings, ChannelType, TimeFormat};
use sw_control::notifications::{EmailReceiver, QueuedImage, email_receiver, mqtt_receiver};
use sw_notify::{
    AccountEmail, Channel, Delivered, Email, EmailService, Image, ImageType, Mqtt, Notification,
    Ntfy, NtfyConfig, Priority, Pushover, PushoverConfig, SendError, Webhook, WebhookConfig,
};

/// One attempt's future.
pub type SendFuture = Pin<Box<dyn Future<Output = Result<Delivered, SendError>> + Send>>;
/// What goes out through a channel.
pub enum Message {
    /// A camera's event or a channel's test.
    Notification(Notification),
    /// An email about somebody's account, which only an email channel sends.
    Account {
        /// Tells repeats apart, as a notification's does.
        id: String,
        /// When it is sent.
        time_us: i64,
        /// What it is about.
        email: AccountEmail,
    },
}

impl From<Notification> for Message {
    fn from(notification: Notification) -> Self {
        Self::Notification(notification)
    }
}

/// Sends messages through one channel.
pub type Sender = Arc<dyn Fn(Message) -> SendFuture + Send + Sync>;
/// Makes a channel's sender from its type, the text of its settings file and how its messages write a time of day. The
/// error is a delivery error code, never a setting.
pub type Connect =
    Arc<dyn Fn(ChannelType, &str, TimeFormat) -> Result<Sender, &'static str> + Send + Sync>;

/// Makes the configured delivery channel, whose emails write their times in `zone`, the server's time zone, and name it
/// `server`. HTTP requests use a generic User-Agent and send directly to the receiver.
pub fn connect(zone: jiff::tz::TimeZone, server: Option<String>) -> Connect {
    connector(zone, server, None)
}

/// What emails call the server: its computer's name, as `GET /v0/info` gives it to the apps and the web, or the name in
/// its address. An address that is only a number is no name.
pub fn server_name(computer: Option<String>, origin: &url::Url) -> Option<String> {
    computer.or_else(|| match origin.host() {
        Some(url::Host::Domain(name)) if name != "localhost" => Some(name.to_owned()),
        _ => None,
    })
}

/// [`connect`] for a test, whose SMTP channels also trust `root`, the certificate of a loopback SMTP server.
#[cfg(test)]
pub fn connect_trusting(
    zone: jiff::tz::TimeZone,
    server: Option<String>,
    root: Vec<u8>,
) -> Connect {
    connector(zone, server, Some(root))
}

/// An SMTP channel, one that trusts `root` as well when a test gave one.
fn smtp(
    config: sw_notify::EmailConfig,
    root: &Option<Vec<u8>>,
) -> Result<Email, sw_notify::ConfigError> {
    #[cfg(test)]
    if let Some(root) = root {
        return Email::with_test_root(config, root.clone());
    }
    let _ = root;
    Email::new(config)
}

fn connector(zone: jiff::tz::TimeZone, server: Option<String>, root: Option<Vec<u8>>) -> Connect {
    let fixture_api = if sw_serve::TEST_HOOKS {
        std::env::var_os("SW_TEST_EMAIL_API")
    } else {
        None
    };
    Arc::new(move |channel_type, text, time_format| {
        let twelve_hour = time_format == TimeFormat::H12;
        let settings: ChannelSettings =
            serde_json::from_str(text).map_err(|_| "channel_invalid")?;
        let channel: Arc<dyn Channel> = match channel_type {
            ChannelType::Email => {
                match email_receiver(settings.email.as_ref().ok_or("channel_invalid")?)
                    .map_err(|_| "channel_invalid")?
                {
                    EmailReceiver::Smtp(config) => Arc::new(
                        smtp(config, &root)
                            .map_err(|_| "channel_invalid")?
                            .with_inline_image()
                            .with_time_zone(zone.clone())
                            .with_server_name(server.clone())
                            .with_twelve_hour_time(twelve_hour),
                    ),
                    EmailReceiver::Service(config) => {
                        let sender = match &fixture_api {
                            Some(address) if sw_serve::TEST_HOOKS => {
                                let base = address
                                    .to_str()
                                    .and_then(|s| s.parse().ok())
                                    .ok_or("channel_invalid")?;
                                EmailService::with_test_base_url(config, base)
                            }
                            _ => EmailService::new(config),
                        };
                        Arc::new(
                            sender
                                .map_err(|_| "channel_invalid")?
                                .with_time_zone(zone.clone())
                                .with_server_name(server.clone())
                                .with_twelve_hour_time(twelve_hour),
                        )
                    }
                }
            }
            ChannelType::Webhook => {
                let url = settings.url.ok_or("channel_invalid")?;
                Arc::new(
                    Webhook::new(WebhookConfig {
                        url: url::Url::parse(url.expose()).map_err(|_| "channel_invalid")?,
                        headers: settings
                            .headers
                            .unwrap_or_default()
                            .into_iter()
                            .map(|h| (h.name, h.value.expose().to_owned()))
                            .collect(),
                        signing_secret: settings.signing_secret.map(|s| s.expose().to_owned()),
                    })
                    .map_err(|_| "channel_invalid")?,
                )
            }
            ChannelType::Ntfy => {
                let server = settings.server.ok_or("channel_invalid")?;
                Arc::new(
                    Ntfy::new(NtfyConfig {
                        server: url::Url::parse(server.expose()).map_err(|_| "channel_invalid")?,
                        topic: settings.topic.ok_or("channel_invalid")?.expose().to_owned(),
                        token: settings.token.map(|t| t.expose().to_owned()),
                    })
                    .map_err(|_| "channel_invalid")?,
                )
            }
            ChannelType::Pushover => {
                let application_token = settings.application_token.ok_or("channel_invalid")?;
                let user_key = settings.user_key.ok_or("channel_invalid")?;
                Arc::new(
                    Pushover::new(PushoverConfig {
                        application_token: application_token.expose().to_owned(),
                        user_key: user_key.expose().to_owned(),
                        device: settings.device.map(|d| d.expose().to_owned()),
                        priority: settings.priority.unwrap_or(0),
                    })
                    .map_err(|_| "channel_invalid")?,
                )
            }
            ChannelType::Mqtt => Arc::new(
                Mqtt::new(mqtt_receiver(
                    settings.mqtt.as_ref().ok_or("channel_invalid")?,
                ))
                .map_err(|_| "channel_invalid")?,
            ),
        };
        let as_png = channel_type == ChannelType::Mqtt
            && settings.mqtt.is_some_and(|m| m.picture_topic.is_some());
        Ok(Arc::new(move |message: Message| -> SendFuture {
            let channel = channel.clone();
            Box::pin(async move {
                match message {
                    Message::Notification(mut n) => {
                        if as_png {
                            picture_as_png(&mut n);
                        }
                        channel.send(&n).await
                    }
                    Message::Account { id, time_us, email } => {
                        channel.send_account(&id, time_us, &email).await
                    }
                }
            })
        }) as Sender)
    })
}

/// Makes a WebP picture a PNG: Home Assistant's phone apps show JPEG, PNG and GIF pictures, not WebP. One that can't be
/// read stays as it is, and its media type goes with it either way.
pub(super) fn picture_as_png(n: &mut Notification) {
    if let Some(image) = &mut n.image
        && image.media_type == ImageType::Webp
        && let Some(png) = sw_vision::webp_to_png(&image.bytes)
    {
        image.bytes = png.into();
        image.media_type = ImageType::Png;
    }
}

/// Preserve the receiver's sending settings and replace only the destination.
pub fn account_recipient(settings: &str, address: String) -> Result<String, &'static str> {
    use sw_api::EmailSettings;
    let mut settings: ChannelSettings =
        serde_json::from_str(settings).map_err(|_| "channel_invalid")?;
    let email = settings.email.as_mut().ok_or("channel_invalid")?;
    match email {
        EmailSettings::Smtp { to, .. } => *to = Some(address),
        EmailSettings::Resend { to, .. }
        | EmailSettings::Postmark { to, .. }
        | EmailSettings::Mailgun { to, .. } => *to = address,
    }
    serde_json::to_string(&settings).map_err(|_| "channel_invalid")
}

/// A queued notification without its picture: what `control_deliveries.notification` holds.
#[derive(Serialize, Deserialize)]
struct Stored {
    id: String,
    time_us: i64,
    title: String,
    body: String,
    link: Option<String>,
    tags: Vec<String>,
    event: serde_json::Value,
}

/// The text and picture a notification is queued as. Its priority is always Normal.
pub fn store(n: &Notification) -> (String, Option<QueuedImage>) {
    let image = n.image.as_ref().map(|i| QueuedImage {
        bytes: i.bytes.to_vec(),
        media_type: match i.media_type {
            ImageType::Jpeg => "image/jpeg",
            ImageType::Png => "image/png",
            ImageType::Webp => "image/webp",
        }
        .into(),
        width: i.width,
        height: i.height,
    });
    (store_text(n), image)
}

/// The queued text for a delivery that shares its picture with other notifications.
pub fn store_text(n: &Notification) -> String {
    let stored = Stored {
        id: n.id.clone(),
        time_us: n.time_us,
        title: n.title.clone(),
        body: n.body.clone(),
        link: n.link.as_ref().map(url::Url::to_string),
        tags: n.tags.clone(),
        event: n.event.clone(),
    };
    // A notification is plain strings and numbers, which always serialise.
    serde_json::to_string(&stored).unwrap_or_default()
}

/// The notification a queued text and picture describe; `None` when the text does not read back.
pub fn load(text: &str, image: Option<&QueuedImage>) -> Option<Notification> {
    let s: Stored = serde_json::from_str(text).ok()?;
    let image = match image {
        Some(i) => Some(Image {
            bytes: i.bytes.clone().into(),
            media_type: match i.media_type.as_str() {
                "image/jpeg" => ImageType::Jpeg,
                "image/png" => ImageType::Png,
                "image/webp" => ImageType::Webp,
                _ => return None,
            },
            width: i.width,
            height: i.height,
        }),
        None => None,
    };
    Some(Notification {
        id: s.id,
        time_us: s.time_us,
        title: s.title,
        body: s.body,
        link: s.link.map(|l| url::Url::parse(&l)).transpose().ok()?,
        priority: Priority::Normal,
        tags: s.tags,
        image,
        event: s.event,
    })
}

/// The notification a channel test sends: nothing about the installation, no picture, no link.
pub fn test_notification(now_us: i64) -> Notification {
    Notification {
        id: format!("test-{now_us}"),
        time_us: now_us,
        title: "Test notification".into(),
        body: "Notifications from this server reach this channel.".into(),
        link: None,
        priority: Priority::Normal,
        tags: vec!["test".into()],
        image: None,
        event: serde_json::json!({ "test": true }),
    }
}
