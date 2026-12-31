//! Notification rules, notification channels and the delivery queue.
//!
//! Rules and channels are versioned items like the other resources (kinds `notification_rule` and
//! `notification_channel`, admin only, mirrored to admins), kept out of the configuration backup. A channel's settings
//! are written to a private file before the transaction. The item holds the readable details, with the file's
//! reference in `control_vault` as a camera login's is.
//!
//! Deliveries are rows of `control_deliveries`: pending ones are the queue the server's delivery works through, kept
//! across restarts; finished ones are the record `GET /notification-deliveries` reads, bounded in count and age.
use super::*;
use rusqlite::OptionalExtension;
use serde_json::Value;
use std::collections::BTreeSet;
use sw_api::{
    ChannelSettings, ChannelType, Deleted, DeliveriesQuery, DeliveryState, EmailSettings,
    EmailView, Item, MqttSettings, MqttView, NotificationChannel, NotificationDeliveries,
    NotificationDelivery, NotificationRule, Secret,
};

/// Most pending deliveries per channel. The maximum backlog is this limit times the number of channels.
pub const MAX_CHANNEL_PENDING: i64 = 200;
/// Most finished deliveries kept.
pub const MAX_FINISHED: i64 = 1_000;
/// How long a finished delivery is kept: seven days.
pub const FINISHED_KEPT_US: i64 = 7 * 86_400_000_000;

/// Longest rule or channel name, in characters.
const MAX_NAME_CHARS: usize = 64;
/// Most extra webhook headers.
const MAX_HEADERS: usize = 16;
/// Longest setting value accepted, in bytes.
const MAX_SETTING_BYTES: usize = 4096;

fn invalid<T>() -> Result<T> {
    Err(Error::Rule("invalid_value"))
}

/// A trimmed name of 1 to 64 characters without control characters.
fn name(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    let chars = trimmed.chars().count();
    if chars == 0 || chars > MAX_NAME_CHARS || trimmed.chars().any(char::is_control) {
        return invalid();
    }
    Ok(trimmed.to_owned())
}

fn no_repeats<T: PartialEq>(items: &[T]) -> bool {
    items
        .iter()
        .enumerate()
        .all(|(n, item)| !items[..n].contains(item))
}

/// The `sw-schedule` form of a rule's schedule (the same fields and names).
pub fn schedule(schedule: &sw_api::NotificationSchedule) -> Result<sw_schedule::Schedule> {
    serde_json::from_value(serde_json::to_value(schedule)?)
        .map_err(|_| Error::Rule("invalid_value"))
}

/// A URL with a host, at most 4096 bytes. `sw-notify` checks the rest (http or https, no user name or password).
fn http_url(raw: &str) -> Result<url::Url> {
    if raw.len() > MAX_SETTING_BYTES {
        return invalid();
    }
    let url = url::Url::parse(raw).map_err(|_| Error::Rule("invalid_value"))?;
    if url.host().is_none() {
        return invalid();
    }
    Ok(url)
}

/// A secret that may go into an HTTP header: 1 to 4096 bytes. `sw-notify` checks its characters.
fn header_value(value: &str) -> Result<()> {
    if value.is_empty() || value.len() > MAX_SETTING_BYTES {
        return invalid();
    }
    Ok(())
}

/// The sender's own verdict on a configuration: anything `sw-notify` would refuse to send with is refused here.
fn sender_accepts(checked: std::result::Result<(), sw_notify::ConfigError>) -> Result<()> {
    checked.map_err(|_| Error::Rule("invalid_value"))
}

/// An HTTP token (RFC 9110 section 5.6.2).
fn http_token(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 256
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// Header names the webhook channel sets itself.
const RESERVED_HEADERS: [&str; 5] = [
    "host",
    "content-length",
    "content-type",
    "user-agent",
    "x-signature-256",
];

/// What a channel's item shows of its settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelView {
    /// The extra webhook header names.
    pub header_names: Vec<String>,
    /// A webhook signing secret is set.
    pub signing_secret_set: bool,
    /// An ntfy token is set.
    pub token_set: bool,
    /// The readable settings of an email receiver.
    pub email: Option<EmailView>,
    /// The readable settings of an MQTT receiver.
    pub mqtt: Option<MqttView>,
}

/// Checks a channel's settings for its type with the server's own limits and then `sw-notify`'s validation
/// (`WebhookConfig::validate`, `NtfyConfig::validate`, `PushoverConfig::validate`, `MqttConfig::validate`, the checks
/// `Webhook::new`, `Ntfy::new`, `Pushover::new` and `Mqtt::new` make), so a write is refused rather than a delivery failing, and returns what the
/// channel's item shows of them. No setting is ever part of an error.
pub fn channel_view(channel_type: ChannelType, settings: &ChannelSettings) -> Result<ChannelView> {
    if channel_type != ChannelType::Email && settings.email.is_some()
        || channel_type != ChannelType::Mqtt && settings.mqtt.is_some()
    {
        return invalid();
    }
    match channel_type {
        ChannelType::Mqtt => {
            // None of the other types' fields: with its own taken out, nothing may be left.
            let mut rest = settings.clone();
            let mqtt = rest.mqtt.take().ok_or(Error::Rule("invalid_value"))?;
            if serde_json::to_value(&rest)? != serde_json::json!({}) {
                return invalid();
            }
            sender_accepts(mqtt_receiver(&mqtt).validate())?;
            Ok(ChannelView {
                header_names: vec![],
                signing_secret_set: false,
                token_set: false,
                email: None,
                mqtt: Some(MqttView {
                    host: mqtt.host,
                    port: mqtt.port,
                    tls: mqtt.tls,
                    username: mqtt.username,
                    password_set: mqtt.password.is_some(),
                    topic: mqtt.topic,
                    picture_topic: mqtt.picture_topic,
                    keep_picture: mqtt.keep_picture,
                }),
            })
        }
        ChannelType::Email => {
            if settings.url.is_some()
                || settings.headers.is_some()
                || settings.signing_secret.is_some()
                || settings.server.is_some()
                || settings.topic.is_some()
                || settings.token.is_some()
                || settings.application_token.is_some()
                || settings.user_key.is_some()
                || settings.device.is_some()
                || settings.priority.is_some()
            {
                return invalid();
            }
            let email = settings
                .email
                .as_ref()
                .ok_or(Error::Rule("invalid_value"))?;
            match email_receiver(email)? {
                EmailReceiver::Smtp(config) => sender_accepts(config.validate())?,
                EmailReceiver::Service(config) => sender_accepts(config.validate())?,
            }
            Ok(ChannelView {
                header_names: vec![],
                signing_secret_set: false,
                token_set: false,
                email: Some(email_view(email)),
                mqtt: None,
            })
        }
        ChannelType::Webhook => {
            if settings.server.is_some()
                || settings.topic.is_some()
                || settings.token.is_some()
                || settings.application_token.is_some()
                || settings.user_key.is_some()
                || settings.device.is_some()
                || settings.priority.is_some()
            {
                return invalid();
            }
            let url = http_url(
                settings
                    .url
                    .as_ref()
                    .ok_or(Error::Rule("invalid_value"))?
                    .expose(),
            )?;
            let headers = settings.headers.as_deref().unwrap_or(&[]);
            if headers.len() > MAX_HEADERS {
                return invalid();
            }
            let mut names = Vec::new();
            let mut seen = BTreeSet::new();
            for header in headers {
                let lower = header.name.to_ascii_lowercase();
                if !http_token(&header.name)
                    || RESERVED_HEADERS.contains(&lower.as_str())
                    || !seen.insert(lower)
                {
                    return invalid();
                }
                header_value(header.value.expose())?;
                names.push(header.name.clone());
            }
            if let Some(secret) = &settings.signing_secret
                && (secret.expose().is_empty() || secret.expose().len() > MAX_SETTING_BYTES)
            {
                return invalid();
            }
            sender_accepts(
                sw_notify::WebhookConfig {
                    url,
                    headers: headers
                        .iter()
                        .map(|h| (h.name.clone(), h.value.expose().to_owned()))
                        .collect(),
                    signing_secret: settings
                        .signing_secret
                        .as_ref()
                        .map(|s| s.expose().to_owned()),
                }
                .validate(),
            )?;
            Ok(ChannelView {
                header_names: names,
                signing_secret_set: settings.signing_secret.is_some(),
                token_set: false,
                email: None,
                mqtt: None,
            })
        }
        ChannelType::Ntfy => {
            if settings.url.is_some()
                || settings.headers.is_some()
                || settings.signing_secret.is_some()
                || settings.application_token.is_some()
                || settings.user_key.is_some()
                || settings.device.is_some()
                || settings.priority.is_some()
            {
                return invalid();
            }
            let server = http_url(
                settings
                    .server
                    .as_ref()
                    .ok_or(Error::Rule("invalid_value"))?
                    .expose(),
            )?;
            let topic = settings
                .topic
                .as_ref()
                .ok_or(Error::Rule("invalid_value"))?
                .expose();
            if let Some(token) = &settings.token {
                header_value(token.expose())?;
            }
            sender_accepts(
                sw_notify::NtfyConfig {
                    server,
                    topic: topic.to_owned(),
                    token: settings.token.as_ref().map(|t| t.expose().to_owned()),
                }
                .validate(),
            )?;
            Ok(ChannelView {
                header_names: vec![],
                signing_secret_set: false,
                token_set: settings.token.is_some(),
                email: None,
                mqtt: None,
            })
        }
        ChannelType::Pushover => {
            if settings.url.is_some()
                || settings.headers.is_some()
                || settings.signing_secret.is_some()
                || settings.server.is_some()
                || settings.topic.is_some()
                || settings.token.is_some()
            {
                return invalid();
            }
            let application_token = settings
                .application_token
                .as_ref()
                .ok_or(Error::Rule("invalid_value"))?
                .expose();
            let user_key = settings
                .user_key
                .as_ref()
                .ok_or(Error::Rule("invalid_value"))?
                .expose();
            header_value(application_token)?;
            header_value(user_key)?;
            if let Some(device) = &settings.device {
                header_value(device.expose())?;
            }
            sender_accepts(
                sw_notify::PushoverConfig {
                    application_token: application_token.to_owned(),
                    user_key: user_key.to_owned(),
                    device: settings.device.as_ref().map(|d| d.expose().to_owned()),
                    priority: settings.priority.unwrap_or(0),
                }
                .validate(),
            )?;
            Ok(ChannelView {
                header_names: vec![],
                signing_secret_set: false,
                token_set: false,
                email: None,
                mqtt: None,
            })
        }
    }
}

/// The MQTT sender's configuration, shared by settings validation and delivery. The client identifier is a random one
/// for each sender, so Send Test and a delivery at the same moment don't push each other off the broker.
pub fn mqtt_receiver(settings: &MqttSettings) -> sw_notify::MqttConfig {
    sw_notify::MqttConfig {
        host: settings.host.clone(),
        port: settings.port,
        tls: settings.tls,
        client_id: format!("nvr-{}", uuid::Uuid::new_v4().simple()),
        username: settings.username.clone(),
        password: settings.password.as_ref().map(|p| p.expose().to_owned()),
        topic: settings.topic.clone(),
        image_topic: settings.picture_topic.clone(),
        retain_image: settings.keep_picture,
    }
}

/// Keep an omitted MQTT password for the same login: the same broker and user name, and TLS not turned off.
pub fn keep_mqtt_password(new: &mut MqttSettings, old: &MqttSettings) {
    if new.password.is_none()
        && new.host == old.host
        && new.port == old.port
        && new.username == old.username
        && (new.tls || !old.tls)
    {
        new.password.clone_from(&old.password);
    }
}

/// Email sender configuration shared by settings validation and delivery.
pub enum EmailReceiver {
    /// An account using its SMTP server.
    Smtp(sw_notify::EmailConfig),
    /// A sending service using its HTTP API.
    Service(sw_notify::EmailServiceConfig),
}

fn email_view(settings: &EmailSettings) -> EmailView {
    match settings {
        EmailSettings::Smtp {
            host,
            port,
            security,
            account,
            app_password,
            to,
        } => EmailView::Smtp {
            host: host.clone(),
            port: *port,
            security: *security,
            account: account.clone(),
            to: to.clone(),
            credential_set: app_password.is_some(),
        },
        EmailSettings::Resend { api_key, from, to } => EmailView::Resend {
            from: from.clone(),
            to: to.clone(),
            credential_set: api_key.is_some(),
        },
        EmailSettings::Postmark { api_key, from, to } => EmailView::Postmark {
            from: from.clone(),
            to: to.clone(),
            credential_set: api_key.is_some(),
        },
        EmailSettings::Mailgun {
            api_key,
            from,
            to,
            domain,
            region,
        } => EmailView::Mailgun {
            from: from.clone(),
            to: to.clone(),
            domain: domain.clone(),
            region: *region,
            credential_set: api_key.is_some(),
        },
    }
}

/// Retain an omitted credential for an unchanged login and report whether the login stays the same.
pub fn keep_email_credential(new: &mut EmailSettings, old: &EmailSettings) -> bool {
    use EmailSettings::*;
    let (new_key, old_key, same_endpoint) = match (new, old) {
        (
            Smtp {
                host,
                port,
                account,
                app_password,
                ..
            },
            Smtp {
                host: old_host,
                port: old_port,
                account: old_account,
                app_password: old_password,
                ..
            },
        ) => (
            app_password,
            old_password,
            host == old_host && port == old_port && account == old_account,
        ),
        (
            Resend { api_key, .. },
            Resend {
                api_key: old_key, ..
            },
        )
        | (
            Postmark { api_key, .. },
            Postmark {
                api_key: old_key, ..
            },
        )
        | (
            Mailgun { api_key, .. },
            Mailgun {
                api_key: old_key, ..
            },
        ) => (api_key, old_key, true),
        _ => return false,
    };
    if same_endpoint && new_key.is_none() {
        new_key.clone_from(old_key);
    }
    same_endpoint && new_key.as_ref().map(Secret::expose) == old_key.as_ref().map(Secret::expose)
}

/// Read stored email settings into the sender configuration. A stored receiver must have a credential.
pub fn email_receiver(settings: &EmailSettings) -> Result<EmailReceiver> {
    use sw_notify::{EmailConfig, EmailProvider, EmailSecurity, EmailServiceConfig, MailgunRegion};
    fn credential(value: &Option<Secret>) -> Result<String> {
        value
            .as_ref()
            .map(|key| key.expose().to_owned())
            .ok_or(Error::Rule("invalid_value"))
    }
    let service = |provider, api_key: &Option<Secret>, from: &str, to: &str| {
        Ok(EmailReceiver::Service(EmailServiceConfig {
            provider,
            api_key: credential(api_key)?,
            from: from.to_owned(),
            to: to.to_owned(),
        }))
    };
    match settings {
        EmailSettings::Smtp {
            host,
            port,
            security,
            account,
            app_password,
            to,
        } => Ok(EmailReceiver::Smtp(EmailConfig {
            host: host.clone(),
            port: *port,
            security: match security {
                sw_api::SmtpSecurity::Tls => EmailSecurity::Tls,
                sw_api::SmtpSecurity::StartTls => EmailSecurity::StartTls,
            },
            username: Some(account.clone()),
            password: Some(credential(app_password)?),
            to: vec![to.clone().unwrap_or_else(|| account.clone())],
            from: account.clone(),
        })),
        EmailSettings::Resend { api_key, from, to } => {
            service(EmailProvider::Resend, api_key, from, to)
        }
        EmailSettings::Postmark { api_key, from, to } => {
            service(EmailProvider::Postmark, api_key, from, to)
        }
        EmailSettings::Mailgun {
            api_key,
            from,
            to,
            domain,
            region,
        } => service(
            EmailProvider::Mailgun {
                domain: domain.clone(),
                region: match region {
                    sw_api::MailgunRegion::Us => MailgunRegion::Us,
                    sw_api::MailgunRegion::Eu => MailgunRegion::Eu,
                },
            },
            api_key,
            from,
            to,
        ),
    }
}

/// What a channel write installs: the shown details and the reference of the settings file the caller wrote.
pub struct ChannelWrite<'a> {
    /// Channel name.
    pub name: &'a str,
    /// Channel type.
    pub channel_type: ChannelType,
    /// New settings: their file's reference and what [`channel_view`] returned for them. `None` keeps the stored ones.
    pub settings: Option<(&'a str, ChannelView)>,
    /// The stored file reference whose email login is unchanged by this write.
    pub same_email_login_as: Option<&'a str>,
}

/// Cancel a channel's waiting deliveries with `reason`.
fn cancel_pending(tx: &rusqlite::Transaction<'_>, channel: &str, reason: &str) -> Result<()> {
    tx.execute(
        "UPDATE control_deliveries SET state='failed',error=?,finished=?,next_at=NULL,image=NULL, \
         picture=CASE picture WHEN 'attached' THEN 'none' ELSE picture END WHERE channel_id=? AND state='pending'",
        params![reason, now_us()?, channel],
    )?;
    // The End of a Start sent to the old receiver can no longer be sent, so the Start is let go. A queue_full record
    // stays until the Ends it covers come: they are refused without a record of their own only while it exists.
    tx.execute(
        "DELETE FROM control_delivery_holds WHERE seq IN (SELECT seq FROM control_deliveries \
         WHERE channel_id=? AND error IS NOT 'queue_full')",
        [channel],
    )?;
    // Those rows are finished now: the record keeps to its bounds.
    prune(tx, now_us()?)?;
    Ok(())
}

impl Authorized<'_> {
    fn live(&self, kind: &str, id: &str) -> Result<bool> {
        Ok(self.tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM control_items WHERE kind=? AND id=? AND value IS NOT NULL)",
            params![kind, id],
            |r| r.get(0),
        )?)
    }

    /// Whether the server has ever had an item of this kind and ID, removed or not.
    pub(crate) fn known(&self, kind: &str, id: &str) -> Result<bool> {
        Ok(self.tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM control_items WHERE kind=? AND id=?)",
            params![kind, id],
            |r| r.get(0),
        )?)
    }

    fn live_count(&self, kind: &str, except: &Id) -> Result<usize> {
        let n: i64 = self.tx.query_row(
            "SELECT count(*) FROM control_items WHERE kind=? AND id<>? AND value IS NOT NULL",
            params![kind, except.as_str()],
            |r| r.get(0),
        )?;
        Ok(usize::try_from(n).unwrap_or(usize::MAX))
    }

    /// Checks what a rule matches, as saving it does: its cameras, classes, zones, kinds, schedule and wait. Not its name,
    /// its receivers or whether it is on.
    pub fn check_rule(&self, rule: &NotificationRule) -> Result<()> {
        if rule.cameras.len() > 64
            || rule.classes.len() > 32
            || rule.zones.len() > 64
            || !no_repeats(&rule.cameras)
            || !no_repeats(&rule.classes)
            || !no_repeats(&rule.zones)
            || !no_repeats(&rule.kinds)
            || !no_repeats(rule.modes.as_deref().unwrap_or_default())
            || rule.classes.iter().any(|c| !sw_api::valid_class_code(*c))
            || rule.kinds.iter().any(|k| k != "object" && k != "motion")
            || u64::from(rule.cooldown_us) > sw_api::MAX_COOLDOWN_US
        {
            return invalid();
        }
        for camera in &rule.cameras {
            if !self.known("camera", camera.as_str())? {
                return invalid();
            }
        }
        for zone in &rule.zones {
            if !self.known("zone", zone.as_str())? {
                return invalid();
            }
        }
        if let Some(s) = &rule.schedule {
            sw_schedule::CompiledSchedule::new(&schedule(s)?)
                .map_err(|_| Error::Rule("invalid_value"))?;
        }
        Ok(())
    }

    /// Create or replace a notification rule, admin only. Every reference and limit is checked; the rule's ID is its
    /// item ID, so no two rules share one.
    pub fn put_rule(
        &mut self,
        id: &Id,
        condition: Condition,
        mut rule: NotificationRule,
    ) -> Result<Item<Value>> {
        self.admin()?;
        let version = self.check(ResourceKind::NotificationRule.name(), id, condition)?;
        rule.name = name(&rule.name)?;
        if rule.apple_devices.is_none() {
            rule.apple_devices =
                super::items::value::<NotificationRule>(self.tx, "notification_rule", id.as_str())?
                    .and_then(|old| old.apple_devices);
        }
        let accounts = rule
            .apple_devices
            .as_ref()
            .map_or(&[][..], |apple| apple.account_ids.as_slice());
        if (rule.channel_ids.is_empty() && accounts.is_empty())
            || accounts.len() > 64
            || !no_repeats(accounts)
            || !no_repeats(&rule.channel_ids)
        {
            return invalid();
        }
        self.check_rule(&rule)?;
        for account in accounts {
            if !self.known("user", account.as_str())? {
                return invalid();
            }
        }
        for channel in &rule.channel_ids {
            if !self.live(ResourceKind::NotificationChannel.name(), channel.as_str())? {
                return invalid();
            }
        }
        // A rule naming only removed cameras matches nothing; turned on, it needs cameras chosen (camera states 2.1).
        if rule.enabled && super::removal::only_removed_cameras(self.tx, &rule.cameras)? {
            return Err(Error::Detail {
                code: "invalid_value",
                message:
                    "Every camera of this rule was removed: choose cameras before turning it on."
                        .into(),
                field: Some("cameras".into()),
            });
        }
        if self.live_count(ResourceKind::NotificationRule.name(), id)?
            >= sw_api::MAX_NOTIFICATION_RULES
        {
            return invalid();
        }
        // Kept beside the rule, never in it: an older server refuses a rule with a field it doesn't know. An update
        // without them leaves them as they are.
        if let Some(modes) = rule.modes.take() {
            self.save_rule_modes(id, &modes)?;
        }
        let value = serde_json::to_value(&rule)?;
        self.save(ResourceKind::NotificationRule.name(), id, version, value)?;
        self.resource(ResourceKind::NotificationRule, id)
    }

    /// Delete a notification rule, admin only.
    pub fn delete_rule(&mut self, id: &Id, condition: Condition) -> Result<Deleted> {
        self.admin()?;
        if matches!(condition, Condition::Create) {
            return Err(Error::Rule("malformed"));
        }
        let version = self.check(ResourceKind::NotificationRule.name(), id, condition)?;
        let deleted = self.erase(ResourceKind::NotificationRule.name(), id, version)?;
        // The matcher forgets a removed rule's open incidents, so none of its Ends will come: its Starts are let go.
        self.tx.execute(
            "DELETE FROM control_delivery_holds WHERE rule_id=?",
            [id.as_str()],
        )?;
        prune(self.tx, now_us()?)?;
        Ok(deleted)
    }

    /// Check an edit's precondition and read the file reference for preparing the new settings. A full sign-in only, as
    /// for [`Authorized::put_channel`].
    pub fn channel_write_reference(&self, id: &Id, condition: Condition) -> Result<Option<String>> {
        self.full_sign_in()?;
        self.check(ResourceKind::NotificationChannel.name(), id, condition)?;
        self.vault_ref(ResourceKind::NotificationChannel, id)
    }

    /// Create or replace a notification channel. An admin with a full sign-in only: a channel goes on sending, pictures
    /// included, after the session that set it up has ended. Returns the item and the settings file reference it
    /// replaced, which the caller removes after commit.
    pub fn put_channel(
        &mut self,
        id: &Id,
        condition: Condition,
        write: ChannelWrite<'_>,
    ) -> Result<(Item<Value>, Option<String>)> {
        self.full_sign_in()?;
        let kind = ResourceKind::NotificationChannel.name();
        let version = self.check(kind, id, condition)?;
        let name = name(write.name)?;
        let current = self.vault_ref(ResourceKind::NotificationChannel, id)?;
        let previous_type = match self.raw_item(ResourceKind::NotificationChannel, id)? {
            Some(item) => {
                Some(serde_json::from_value::<NotificationChannel>(item.value)?.channel_type)
            }
            None => None,
        };
        let ChannelView {
            header_names,
            signing_secret_set,
            token_set,
            email,
            mqtt,
        } = match write.settings {
            Some((_, ref view)) => view.clone(),
            None => {
                let stored: NotificationChannel =
                    match self.raw_item(ResourceKind::NotificationChannel, id)? {
                        Some(item) => serde_json::from_value(item.value)?,
                        None => return invalid(),
                    };
                if stored.channel_type != write.channel_type || current.is_none() {
                    return invalid();
                }
                ChannelView {
                    header_names: stored.header_names,
                    signing_secret_set: stored.signing_secret_set,
                    token_set: stored.token_set,
                    email: stored.email,
                    mqtt: stored.mqtt,
                }
            }
        };
        if self.live_count(kind, id)? >= sw_api::MAX_NOTIFICATION_CHANNELS {
            return invalid();
        }
        let shown = NotificationChannel {
            name,
            channel_type: write.channel_type,
            header_names,
            signing_secret_set,
            token_set,
            email,
            mqtt,
        };
        self.save(kind, id, version, serde_json::to_value(&shown)?)?;
        let mut replaced = None;
        if let Some((reference, _)) = write.settings {
            self.tx.execute(
                "INSERT INTO control_vault VALUES('notification_channel',?,?) ON CONFLICT(kind,id) DO UPDATE SET ref=excluded.ref",
                params![id.as_str(), reference],
            )?;
            replaced = current.clone().filter(|c| c != reference);
            let same =
                previous_type == Some(write.channel_type) && current.as_deref() == Some(reference);
            if !same {
                // A new receiver cancels queued work. Keep a login refusal if the email login stayed the same.
                let keep_refusal = previous_type == Some(ChannelType::Email)
                    && write.channel_type == ChannelType::Email
                    && current.is_some()
                    && write.same_email_login_as == current.as_deref();
                self.tx.execute(
                    "INSERT INTO control_receivers(channel_id,generation) VALUES(?1,1) ON CONFLICT(channel_id) DO UPDATE SET \
                     generation=generation+1, login_generation=CASE WHEN ?2 THEN login_generation ELSE generation+1 END, \
                     auth_refused=CASE WHEN ?2 THEN auth_refused ELSE 0 END",
                    params![id.as_str(), keep_refusal],
                )?;
                cancel_pending(self.tx, id.as_str(), "receiver_changed")?;
            }
        }
        Ok((
            self.resource(ResourceKind::NotificationChannel, id)?,
            replaced,
        ))
    }

    /// Delete a notification channel no rule sends to, admin only. Returns its settings file reference for removal after
    /// commit. Its pending deliveries then fail as `channel_removed`.
    pub fn delete_channel(
        &mut self,
        id: &Id,
        condition: Condition,
    ) -> Result<(Deleted, Option<String>)> {
        self.channel_change(id)?;
        if matches!(condition, Condition::Create) {
            return Err(Error::Rule("malformed"));
        }
        let kind = ResourceKind::NotificationChannel.name();
        let version = self.check(kind, id, condition)?;
        let used: bool = self.tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM control_items i, json_each(i.value,'$.channel_ids') c \
             WHERE i.kind='notification_rule' AND c.value=?)",
            [id.as_str()],
            |r| r.get(0),
        )?;
        if used {
            return Err(Error::Rule("in_use"));
        }
        let reference = self.vault_ref(ResourceKind::NotificationChannel, id)?;
        self.tx.execute(
            "DELETE FROM control_vault WHERE kind='notification_channel' AND id=?",
            [id.as_str()],
        )?;
        self.tx.execute(
            "DELETE FROM control_receivers WHERE channel_id=?",
            [id.as_str()],
        )?;
        cancel_pending(self.tx, id.as_str(), "channel_removed")?;
        let deleted = self.erase(kind, id, version)?;
        Ok((deleted, reference))
    }

    /// Whether a live notification channel has this ID, admin only.
    pub fn channel_exists(&self, id: &Id) -> Result<bool> {
        self.admin()?;
        self.live(ResourceKind::NotificationChannel.name(), id.as_str())
    }

    /// Recent deliveries, newest first, admin only: never a finished one older than [`FINISHED_KEPT_US`] at `now_us`,
    /// even before the next prune removes it.
    pub fn deliveries(
        &self,
        query: &DeliveriesQuery,
        now_us: i64,
    ) -> Result<NotificationDeliveries> {
        self.admin()?;
        let limit = query.limit.unwrap_or(50);
        if !(1..=500).contains(&limit) {
            return invalid();
        }
        let mut q = self.tx.prepare(
            "SELECT seq,rule_id,channel_id,incident_id,phase,created,state,attempts,next_at,finished,status,error,picture \
             FROM control_deliveries WHERE (?1 IS NULL OR channel_id=?1) AND (?2 IS NULL OR rule_id=?2) \
             AND (finished IS NULL OR finished>=?4) ORDER BY seq DESC LIMIT ?3",
        )?;
        let mut rows = q.query(params![
            query.channel_id.as_ref().map(Id::as_str),
            query.rule_id.as_ref().map(Id::as_str),
            i64::from(limit),
            now_us - FINISHED_KEPT_US
        ])?;
        let mut items = Vec::new();
        while let Some(r) = rows.next()? {
            let state = match r.get::<_, String>(6)?.as_str() {
                "pending" => DeliveryState::Pending,
                "delivered" => DeliveryState::Delivered,
                _ => DeliveryState::Failed,
            };
            items.push(NotificationDelivery {
                sequence: (r.get::<_, i64>(0)? as u64).try_into()?,
                rule_id: r.get::<_, String>(1)?.try_into()?,
                channel_id: r.get::<_, String>(2)?.try_into()?,
                incident_id: r.get::<_, String>(3)?.try_into()?,
                phase: r.get(4)?,
                created_us: r.get::<_, i64>(5)?.try_into()?,
                state,
                attempts: r.get(7)?,
                next_attempt_us: if state == DeliveryState::Pending {
                    r.get::<_, Option<i64>>(8)?
                        .map(TryInto::try_into)
                        .transpose()?
                } else {
                    None
                },
                finished_us: r
                    .get::<_, Option<i64>>(9)?
                    .map(TryInto::try_into)
                    .transpose()?,
                status: r.get(10)?,
                error: r.get(11)?,
                picture: r.get(12)?,
            });
        }
        Ok(NotificationDeliveries { items })
    }
}

/// Removes the finished deliveries past their age or beyond the count, keeping any row held for an End still to come
/// (`control_delivery_holds`) or a Start a pending End waits behind (those are outside the count).
fn prune(db: &rusqlite::Connection, now_us: i64) -> Result<usize> {
    Ok(db.execute(
        "DELETE FROM control_deliveries WHERE state<>'pending' AND seq NOT IN (SELECT seq FROM control_delivery_holds) \
         AND (finished<? OR seq NOT IN (SELECT seq FROM control_deliveries WHERE state<>'pending' \
         AND seq NOT IN (SELECT seq FROM control_delivery_holds) ORDER BY seq DESC LIMIT ?)) \
         AND seq NOT IN (SELECT start_seq FROM control_deliveries WHERE state='pending' AND start_seq IS NOT NULL)",
        params![now_us - FINISHED_KEPT_US, MAX_FINISHED],
    )?)
}

/// The End of `incident_id` is decided for `rule_id`: its Starts are held no longer, and the record is pruned.
fn let_starts_go(
    db: &rusqlite::Connection,
    rule_id: &str,
    incident_id: &str,
    now_us: i64,
) -> Result<()> {
    db.execute(
        "DELETE FROM control_delivery_holds WHERE rule_id=? AND incident_id=?",
        [rule_id, incident_id],
    )?;
    prune(db, now_us)?;
    Ok(())
}

/// A picture queued with a notification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedImage {
    /// Encoded bytes.
    pub bytes: Vec<u8>,
    /// `image/jpeg`, `image/png` or `image/webp`.
    pub media_type: String,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

/// A notification to queue for one rule through one channel.
pub struct NewDelivery<'a> {
    /// The rule that matched.
    pub rule_id: &'a str,
    /// The channel it goes through.
    pub channel_id: &'a str,
    /// The incident it is about.
    pub incident_id: &'a str,
    /// `start` or `end`.
    pub phase: &'a str,
    /// When it is queued, server time.
    pub created_us: i64,
    /// The notification, as text the delivery reads back (no picture, no secret).
    pub notification: &'a str,
    /// Its picture.
    pub image: Option<&'a QueuedImage>,
}

/// What became of a notification offered to the queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    /// Queued with this sequence number.
    Queued(i64),
    /// Not queued, for this reason (recorded as a failed delivery when the reason says so).
    Refused(&'static str),
}

/// [`Control::queue_delivery`] in its transaction.
fn admit(tx: &rusqlite::Transaction<'_>, d: &NewDelivery<'_>) -> Result<Admission> {
    // A notice for a removed camera is never queued after the removal's commit.
    let camera: Option<String> = serde_json::from_str::<Value>(d.notification)
        .ok()
        .and_then(|n| n["event"]["camera_id"].as_str().map(str::to_owned));
    if let Some(camera) = camera
        && super::removal::tombstone(tx, &camera)?
    {
        return Ok(Admission::Refused("camera_removed"));
    }
    let generation: Option<i64> = tx
        .query_row(
            "SELECT generation FROM control_receivers WHERE channel_id=?",
            [d.channel_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(generation) = generation else {
        return Ok(Admission::Refused("channel_removed"));
    };
    let mut start_seq = None;
    if d.phase == "end" {
        let start: Option<(i64, i64, String)> = tx
            .query_row(
                "SELECT d.seq,d.generation,CASE WHEN d.error='queue_full' THEN 'queue_full' ELSE d.state END \
                 FROM control_delivery_holds h JOIN control_deliveries d ON d.seq=h.seq \
                 WHERE h.rule_id=? AND h.incident_id=? AND d.channel_id=? ORDER BY d.seq DESC LIMIT 1",
                [d.rule_id, d.incident_id, d.channel_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        match start {
            // The Start was refused as the queue was full: that is already recorded.
            Some((_, _, state)) if state == "queue_full" => {
                return Ok(Admission::Refused("queue_full"));
            }
            Some((seq, start_generation, state))
                if start_generation == generation && state != "failed" =>
            {
                start_seq = Some(seq);
            }
            _ => {
                record_refused(tx, d, generation, "start_not_delivered")?;
                return Ok(Admission::Refused("start_not_delivered"));
            }
        }
    }
    let pending: i64 = tx.query_row(
        "SELECT count(*) FROM control_deliveries WHERE channel_id=? AND state='pending'",
        [d.channel_id],
        |r| r.get(0),
    )?;
    if pending >= MAX_CHANNEL_PENDING {
        // The refusal is about the channel: recorded once per channel and incident, whichever rules match.
        if !queue_full_recorded(tx, d)? {
            record_refused(tx, d, generation, "queue_full")?;
        } else if d.phase == "start" {
            // The record stands for this rule's Start too, so it is kept until this rule's End is decided.
            tx.execute(
                "INSERT OR IGNORE INTO control_delivery_holds(rule_id,incident_id,seq) SELECT ?,?,seq FROM control_deliveries \
                 WHERE channel_id=? AND incident_id=? AND error='queue_full'",
                [d.rule_id, d.incident_id, d.channel_id, d.incident_id],
            )?;
        }
        return Ok(Admission::Refused("queue_full"));
    }
    tx.execute(
        "INSERT INTO control_deliveries(rule_id,channel_id,incident_id,phase,created,state,attempts,next_at,picture,notification,image,image_type,image_width,image_height,generation,start_seq) \
         VALUES(?,?,?,?,?,'pending',0,?,?,?,?,?,?,?,?,?)",
        params![
            d.rule_id,
            d.channel_id,
            d.incident_id,
            d.phase,
            d.created_us,
            d.created_us,
            if d.image.is_some() { "attached" } else { "none" },
            d.notification,
            d.image.map(|i| i.bytes.as_slice()),
            d.image.map(|i| i.media_type.as_str()),
            d.image.map(|i| i.width),
            d.image.map(|i| i.height),
            generation,
            start_seq,
        ],
    )?;
    let seq = tx.last_insert_rowid();
    hold_start(tx, d, seq)?;
    Ok(Admission::Queued(seq))
}

/// Whether the channel's refusal of `d`'s incident as `queue_full` is already recorded.
fn queue_full_recorded(tx: &rusqlite::Transaction<'_>, d: &NewDelivery<'_>) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM control_deliveries WHERE channel_id=? AND incident_id=? AND error='queue_full')",
        [d.channel_id, d.incident_id],
        |r| r.get(0),
    )?)
}

/// Record a notification that is not sent as a failed delivery with `reason`.
fn record_refused(
    tx: &rusqlite::Transaction<'_>,
    d: &NewDelivery<'_>,
    generation: i64,
    reason: &str,
) -> Result<()> {
    tx.execute(
        "INSERT INTO control_deliveries(rule_id,channel_id,incident_id,phase,created,state,attempts,finished,error,picture,notification,generation) \
         VALUES(?,?,?,?,?,'failed',0,?,?,'none',?,?)",
        params![
            d.rule_id,
            d.channel_id,
            d.incident_id,
            d.phase,
            d.created_us,
            d.created_us,
            reason,
            d.notification,
            generation,
        ],
    )?;
    hold_start(tx, d, tx.last_insert_rowid())
}

/// Keeps the row `seq` of a Start until its End is decided.
fn hold_start(tx: &rusqlite::Transaction<'_>, d: &NewDelivery<'_>, seq: i64) -> Result<()> {
    if d.phase == "start" {
        tx.execute(
            "INSERT OR IGNORE INTO control_delivery_holds(rule_id,incident_id,seq) VALUES(?,?,?)",
            params![d.rule_id, d.incident_id, seq],
        )?;
    }
    Ok(())
}

/// A live notification channel as delivery reads it.
#[derive(Clone, Debug)]
pub struct StoredChannel {
    /// Its item version.
    pub version: u64,
    /// What it shows.
    pub channel: NotificationChannel,
    /// Its settings file reference.
    pub reference: Option<String>,
    /// Its receiver generation.
    pub generation: i64,
}

/// A pending delivery.
#[derive(Clone, Debug)]
pub struct Queued {
    /// Its sequence number.
    pub sequence: i64,
    /// The rule that matched.
    pub rule_id: String,
    /// The channel it goes through.
    pub channel_id: String,
    /// When it was queued.
    pub created_us: i64,
    /// Attempts so far.
    pub attempts: u32,
    /// When the next attempt is due.
    pub next_at_us: i64,
    /// The notification text it was queued with.
    pub notification: String,
    /// Its picture, unless a channel refused it.
    pub image: Option<QueuedImage>,
    /// A channel refused its picture as too large: it goes without one.
    pub picture_dropped: bool,
    /// The channel's receiver generation it was queued for.
    pub generation: i64,
    /// For an End, its Start's state: `pending`, `delivered`, `failed`, or `missing` (pruned or never queued).
    pub start_state: Option<String>,
    /// The receiver permanently refused authentication for this generation.
    pub auth_refused: bool,
}

/// The outcome of an attempt, as the delivery records it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The receiver accepted it; `picture` is `none`, `sent` or `dropped`.
    Delivered {
        /// The receiver's reply code.
        status: u16,
        /// What happened to the picture.
        picture: &'static str,
    },
    /// Tried again at `at_us`; `drop_image` when the channel refused the picture.
    Retry {
        /// When the next attempt is due.
        at_us: i64,
        /// The receiver's reply code, when it answered.
        status: Option<u16>,
        /// Why it failed.
        error: String,
        /// The picture is not sent again.
        drop_image: bool,
    },
    /// Given up.
    Failed {
        /// The receiver's reply code, when it answered.
        status: Option<u16>,
        /// Why it failed.
        error: String,
    },
}

impl Control {
    /// Every live notification rule with its ID, in ID order, for the server's matching.
    pub fn notification_rules(&self) -> Result<Vec<(Id, NotificationRule)>> {
        let mut q = self.db.prepare(
            "SELECT id,value FROM control_items WHERE kind='notification_rule' AND value IS NOT NULL ORDER BY id",
        )?;
        let mut rows = q.query([])?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            let id: String = r.get(0)?;
            let mut rule = serde_json::from_str(&r.get::<_, String>(1)?)?;
            self.with_modes(&id, &mut rule)?;
            out.push((id.try_into()?, rule));
        }
        Ok(out)
    }

    /// A live notification channel: its version, what it shows, its settings file reference and receiver generation.
    pub fn notification_channel(&self, id: &str) -> Result<Option<StoredChannel>> {
        let row: Option<(i64, String, Option<String>, Option<i64>)> = self
            .db
            .query_row(
                "SELECT i.version,i.value,v.ref,g.generation FROM control_items i \
                 LEFT JOIN control_vault v ON v.kind='notification_channel' AND v.id=i.id \
                 LEFT JOIN control_receivers g ON g.channel_id=i.id \
                 WHERE i.kind='notification_channel' AND i.id=? AND i.value IS NOT NULL",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        row.map(|(version, value, reference, generation)| {
            Ok(StoredChannel {
                version: version as u64,
                channel: serde_json::from_str(&value)?,
                reference,
                generation: generation.unwrap_or(0),
            })
        })
        .transpose()
    }

    /// Offer a notification to the queue. An End is queued only behind a Start of the same rule and incident that was
    /// admitted for the same channel and receiver generation and has not failed; otherwise it is recorded as failed
    /// with `start_not_delivered` and not sent. A notification beyond [`MAX_CHANNEL_PENDING`] for its channel is
    /// refused as `queue_full`, recorded once per channel and incident.
    pub fn queue_delivery(&self, d: &NewDelivery<'_>) -> Result<Admission> {
        self.queue_rule_deliveries(std::slice::from_ref(d))?
            .pop()
            .ok_or(Error::Unavailable)
    }

    /// Offer the channels of one matched rule and notice to the queue together. Returns one outcome per channel,
    /// in the order offered. A refusal for a channel leaves the other admissions independent.
    pub fn queue_rule_deliveries(&self, deliveries: &[NewDelivery<'_>]) -> Result<Vec<Admission>> {
        let Some(notice) = deliveries.first() else {
            return Ok(vec![]);
        };
        // Immediate: a deferred read would fail to become a write if another connection wrote in between.
        let tx = rusqlite::Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        let admissions = deliveries
            .iter()
            .map(|delivery| admit(&tx, delivery))
            .collect::<Result<Vec<_>>>()?;
        if notice.phase == "end" {
            // All channels have decided this End. A queued End keeps its own Start through start_seq until it finishes.
            let_starts_go(&tx, notice.rule_id, notice.incident_id, notice.created_us)?;
        } else if admissions
            .iter()
            .any(|a| matches!(a, Admission::Refused(_)))
        {
            prune(&tx, notice.created_us)?;
        }
        tx.commit()?;
        Ok(admissions)
    }

    /// Lets the Starts of one rule's incident go when it ended and the rule sends its channels no End.
    pub fn release_starts(&mut self, rule_id: &str, incident_id: &str, now_us: i64) -> Result<()> {
        let tx = self.db.transaction()?;
        let_starts_go(&tx, rule_id, incident_id, now_us)?;
        tx.commit()?;
        Ok(())
    }

    /// Lets every Start go whose End has not come yet: at a restart the open incidents are forgotten (an incident
    /// whose Start went out before it gets no End), so none of those Ends will come.
    pub fn release_open_starts(&self) -> Result<()> {
        self.db.execute("DELETE FROM control_delivery_holds", [])?;
        Ok(())
    }

    /// Whether a delivery may still be sent through a sender made from its channel's settings of `generation`: it is
    /// pending, it was queued for that generation, and its channel's receiver is still that generation. A delivery
    /// cancelled by an edit or a removal is not.
    pub fn still_due(&self, sequence: i64, generation: i64) -> Result<bool> {
        Ok(self
            .db
            .query_row(
                "SELECT 1 FROM control_deliveries d JOIN control_receivers r ON r.channel_id=d.channel_id \
                 WHERE d.seq=?1 AND d.state='pending' AND d.generation=?2 AND r.generation=?2",
                params![sequence, generation],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// The oldest pending delivery of a channel.
    pub fn next_delivery(&self, channel_id: &str) -> Result<Option<Queued>> {
        Ok(self
            .db
            .query_row(
                "SELECT d.seq,d.rule_id,d.channel_id,d.created,d.attempts,d.next_at,d.notification,d.image,d.image_type,d.image_width,d.image_height,d.picture,d.generation, \
                 CASE WHEN d.start_seq IS NULL THEN NULL ELSE coalesce(s.state,'missing') END,coalesce(r.auth_refused,0) \
                 FROM control_deliveries d LEFT JOIN control_deliveries s ON s.seq=d.start_seq \
                 LEFT JOIN control_receivers r ON r.channel_id=d.channel_id AND r.generation=d.generation \
                 WHERE d.channel_id=? AND d.state='pending' ORDER BY d.seq LIMIT 1",
                [channel_id],
                |r| {
                    let bytes: Option<Vec<u8>> = r.get(7)?;
                    let image = match (bytes, r.get::<_, Option<String>>(8)?) {
                        (Some(bytes), Some(media_type)) => Some(QueuedImage {
                            bytes,
                            media_type,
                            width: r.get::<_, Option<u32>>(9)?.unwrap_or(0),
                            height: r.get::<_, Option<u32>>(10)?.unwrap_or(0),
                        }),
                        _ => None,
                    };
                    Ok(Queued {
                        sequence: r.get(0)?,
                        rule_id: r.get(1)?,
                        channel_id: r.get(2)?,
                        created_us: r.get(3)?,
                        attempts: r.get(4)?,
                        next_at_us: r.get::<_, Option<i64>>(5)?.unwrap_or(0),
                        notification: r.get(6)?,
                        image,
                        picture_dropped: r.get::<_, String>(11)? == "dropped",
                        generation: r.get(12)?,
                        start_state: r.get(13)?,
                        auth_refused: r.get(14)?,
                    })
                },
            )
            .optional()?)
    }

    /// The channels with pending deliveries.
    pub fn pending_delivery_channels(&self) -> Result<Vec<String>> {
        let mut q = self.db.prepare(
            "SELECT DISTINCT channel_id FROM control_deliveries WHERE state='pending' ORDER BY channel_id",
        )?;
        let rows = q
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// Record an attempt: `attempts` is the count including it. A finished delivery loses its picture's bytes, and the
    /// record is pruned to [`MAX_FINISHED`] finished rows no older than [`FINISHED_KEPT_US`].
    /// A new SMTP refusal carries the channel and attempted generation because the queue row may be gone.
    pub fn record_delivery(
        &mut self,
        sequence: i64,
        attempts: u32,
        now_us: i64,
        outcome: &Outcome,
        refused_login: Option<(&str, i64)>,
    ) -> Result<()> {
        let tx = self.db.transaction()?;
        if let Some((channel, generation)) = refused_login {
            tx.execute(
                "UPDATE control_receivers SET auth_refused=1 WHERE channel_id=?1 AND login_generation<=?2 AND NOT EXISTS( \
                 SELECT 1 FROM control_items WHERE kind='notification_channel' AND id=?1 AND json_extract(value,'$.type')='mqtt')",
                params![channel, generation],
            )?;
        }
        match outcome {
            Outcome::Delivered { status, picture } => {
                tx.execute(
                    "UPDATE control_deliveries SET state='delivered',attempts=?,next_at=NULL,finished=?,status=nullif(?,0),error=NULL,picture=?,image=NULL WHERE seq=? AND state='pending'",
                    params![attempts, now_us, status, picture, sequence],
                )?;
            }
            Outcome::Retry {
                at_us,
                status,
                error,
                drop_image,
            } => {
                tx.execute(
                    "UPDATE control_deliveries SET attempts=?,next_at=?,status=?,error=? WHERE seq=? AND state='pending'",
                    params![attempts, at_us, status, error, sequence],
                )?;
                if *drop_image {
                    tx.execute(
                        "UPDATE control_deliveries SET picture='dropped',image=NULL,image_type=NULL WHERE seq=? AND state='pending'",
                        [sequence],
                    )?;
                }
            }
            Outcome::Failed { status, error } => {
                tx.execute(
                    "UPDATE control_deliveries SET state='failed',attempts=?,next_at=NULL,finished=?,status=?,error=?,image=NULL, \
                     picture=CASE picture WHEN 'attached' THEN 'none' ELSE picture END WHERE seq=? AND state='pending'",
                    params![attempts, now_us, status, error, sequence],
                )?;
            }
        }
        prune(&tx, now_us)?;
        tx.commit()?;
        Ok(())
    }

    /// Removes finished deliveries older than [`FINISHED_KEPT_US`] at `now_us`, and the oldest beyond
    /// [`MAX_FINISHED`]; returns how many went. The delivery service runs it at its start and every hour, so a quiet
    /// server's record does not keep a week-old delivery for want of a new one finishing.
    pub fn prune_deliveries(&mut self, now_us: i64) -> Result<usize> {
        prune(&self.db, now_us)
    }
}
