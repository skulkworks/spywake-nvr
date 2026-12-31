//! Notification rules, the channels they send to, and the record of each delivery.
use crate::*;
use serde::{Deserialize, Serialize};

/// Most notification rules an installation keeps.
pub const MAX_NOTIFICATION_RULES: usize = 100;
/// Most notification channels an installation keeps.
pub const MAX_NOTIFICATION_CHANNELS: usize = 32;
/// Longest cooldown a rule may set: one day.
pub const MAX_COOLDOWN_US: u64 = 86_400_000_000;

/// Day of the week of a [`WeeklyInterval`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum Weekday {
    /// Monday.
    Mon,
    /// Tuesday.
    Tue,
    /// Wednesday.
    Wed,
    /// Thursday.
    Thu,
    /// Friday.
    Fri,
    /// Saturday.
    Sat,
    /// Sunday.
    Sun,
}

/// One stretch of local time on one day of the week.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct WeeklyInterval {
    /// Day of the week the stretch starts on.
    pub day: Weekday,
    /// Start, in minutes after local midnight, 0 to 1439.
    #[cfg_attr(feature = "schema", schemars(range(max = 1439)))]
    pub start_minute: u16,
    /// End, in minutes after local midnight, 1 to 1440 and after the start; 1440 is the end of the day.
    #[cfg_attr(feature = "schema", schemars(range(min = 1, max = 1440)))]
    pub end_minute: u16,
}

/// A weekly schedule in a named time zone: when a rule may notify.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct NotificationSchedule {
    /// IANA time zone name, for example `America/Boise`.
    pub zone: String,
    /// The stretches of the local week inside the schedule, in any order; overlapping ones mean their union. At most 336.
    #[cfg_attr(feature = "schema", schemars(length(max = 336)))]
    pub intervals: Vec<WeeklyInterval>,
}

/// A notification rule: which incidents notify, and the channels the notification goes to. Also the PUT body.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct NotificationRule {
    /// Rule name, 1 to 64 characters.
    #[cfg_attr(feature = "schema", schemars(length(min = 1, max = 64)))]
    pub name: String,
    /// A disabled rule never matches.
    pub enabled: bool,
    /// Existing notification channels. At least one receiver across channels and Apple devices.
    pub channel_ids: Vec<Id>,
    /// Also notify the channels when the incident ends. Default: false. Apple devices have their own `send_end`.
    #[serde(default)]
    pub send_end: bool,
    /// Apple device recipients, when the client uses the notifications.apple.v1 capability.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apple_devices: Option<AppleDevices>,
    /// Cameras the rule watches; empty means every camera. At most 64, no repeats.
    #[serde(default)]
    #[cfg_attr(feature = "schema", schemars(length(max = 64)))]
    pub cameras: Vec<Id>,
    /// Class codes; empty means any. A top-level code also matches its species. At most 32, no repeats.
    #[serde(default)]
    #[cfg_attr(feature = "schema", schemars(length(max = 32)))]
    pub classes: Vec<u16>,
    /// Zones; empty means any, including none. At most 64, no repeats.
    #[serde(default)]
    #[cfg_attr(feature = "schema", schemars(length(max = 64)))]
    pub zones: Vec<Id>,
    /// Incident kinds, `object` or `motion`; empty means object only. No repeats.
    #[serde(default)]
    #[cfg_attr(feature = "schema", schemars(length(max = 2)))]
    pub kinds: Vec<String>,
    /// Whether this rule also matches `left_object` and `object_removed` incidents (capability incidents.left_objects).
    /// Default: false.
    #[serde(default)]
    pub left_objects: bool,
    /// The modes the rule works in (capability modes.v1), judged at the moment `schedule` is; both have to hold. Empty means
    /// always, and so does its absence in an answer. An update without it keeps the rule's choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(length(max = 2)))]
    pub modes: Option<Vec<HouseMode>>,
    /// When the rule may notify, judged at the incident's activity start; null means always.
    #[serde(default)]
    pub schedule: Option<NotificationSchedule>,
    /// After a notification for a camera, how long the rule stays quiet for that camera, 0 to 86,400,000,000 (one day).
    pub cooldown_us: Uint,
}

/// Native recipients of a notification rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AppleDevices {
    /// Accounts whose Apple devices receive an alert, at most 64. An empty list clears this receiver.
    #[cfg_attr(feature = "schema", schemars(length(max = 64)))]
    pub account_ids: Vec<Id>,
    /// Also send an alert when the incident ends, once the start was accepted.
    #[serde(default)]
    pub send_end: bool,
}

/// Capability for Apple device notification registration and targeting.
pub const NOTIFICATIONS_APPLE: &str = "notifications.apple.v1";
/// Capability for the ticket in an Apple notification that fetches its picture.
pub const NOTIFICATIONS_APPLE_PICTURES: &str = "notifications.apple.pictures.v1";

/// Capability for the `mqtt` channel type.
pub const NOTIFICATIONS_MQTT: &str = "notifications.mqtt.v1";

/// How a notification channel delivers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ChannelType {
    /// An email through an SMTP account or a sending service.
    Email,
    /// A JSON POST to a URL.
    Webhook,
    /// A message to an ntfy server's topic, which ntfy apps on phones subscribe to.
    Ntfy,
    /// A message through Pushover to the Pushover app on phones.
    Pushover,
    /// A message to an MQTT broker, as home automation servers read them (capability notifications.mqtt.v1).
    Mqtt,
}

/// A notification channel as the API shows it, with email settings and indicators for write-only values.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct NotificationChannel {
    /// Channel name, 1 to 64 characters.
    pub name: String,
    /// How it delivers.
    #[serde(rename = "type")]
    pub channel_type: ChannelType,
    /// The names of the extra webhook headers; their values are never shown.
    pub header_names: Vec<String>,
    /// A webhook signing secret is set.
    pub signing_secret_set: bool,
    /// An ntfy access token is set.
    pub token_set: bool,
    /// Settings shown for an email receiver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<EmailView>,
    /// Settings shown for an MQTT receiver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mqtt: Option<MqttView>,
}

/// One extra webhook request header. Its value is a secret. Debug output shows neither its name nor its value.
#[derive(Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ChannelHeader {
    /// Header name, an HTTP token; not Host, Content-Length, Content-Type, User-Agent or X-Signature-256.
    pub name: String,
    /// Header value, write-only.
    pub value: Secret,
}

/// Encryption for the SMTP connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SmtpSecurity {
    /// TLS from the first byte.
    Tls,
    /// Require STARTTLS before authenticating.
    StartTls,
}

/// The region that serves the Mailgun domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum MailgunRegion {
    /// United States.
    Us,
    /// European Union.
    Eu,
}

/// Email settings submitted for the chosen method. The credential is write-only.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "method", rename_all = "snake_case", deny_unknown_fields)]
pub enum EmailSettings {
    /// Send through the account's SMTP server.
    Smtp {
        /// SMTP server hostname or IP address.
        host: String,
        /// SMTP server port.
        port: u16,
        /// Encryption for the SMTP connection.
        security: SmtpSecurity,
        /// The sender address and SMTP username.
        account: String,
        /// The account's app password. Omitted or null keeps it if host, port and account are unchanged.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        app_password: Option<Secret>,
        /// Recipient address. Defaults to the account address.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to: Option<String>,
    },
    /// Send through Resend.
    Resend {
        /// The service API key. Omitted or null keeps the stored key for the same method.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        api_key: Option<Secret>,
        /// Sender address on a verified domain.
        from: String,
        /// Recipient address.
        to: String,
    },
    /// Send through Postmark.
    Postmark {
        /// The service API key. Omitted or null keeps the stored key for the same method.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        api_key: Option<Secret>,
        /// Sender address on a verified domain.
        from: String,
        /// Recipient address.
        to: String,
    },
    /// Send through Mailgun.
    Mailgun {
        /// The service API key. Omitted or null keeps the stored key for the same method.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        api_key: Option<Secret>,
        /// Sender address on a verified domain.
        from: String,
        /// Recipient address.
        to: String,
        /// The service's sending domain.
        domain: String,
        /// The region hosting the domain.
        region: MailgunRegion,
    },
}

/// Email settings returned by the API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "method", rename_all = "snake_case", deny_unknown_fields)]
pub enum EmailView {
    /// Send through the account's SMTP server.
    Smtp {
        /// SMTP server hostname or IP address.
        host: String,
        /// SMTP server port.
        port: u16,
        /// Encryption for the SMTP connection.
        security: SmtpSecurity,
        /// The sender address and SMTP username.
        account: String,
        /// The credential is saved.
        credential_set: bool,
        /// Recipient address. Defaults to the account address.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to: Option<String>,
    },
    /// Send through Resend.
    Resend {
        /// The credential is saved.
        credential_set: bool,
        /// Sender address on a verified domain.
        from: String,
        /// Recipient address.
        to: String,
    },
    /// Send through Postmark.
    Postmark {
        /// The credential is saved.
        credential_set: bool,
        /// Sender address on a verified domain.
        from: String,
        /// Recipient address.
        to: String,
    },
    /// Send through Mailgun.
    Mailgun {
        /// The credential is saved.
        credential_set: bool,
        /// Sender address on a verified domain.
        from: String,
        /// Recipient address.
        to: String,
        /// The service's sending domain.
        domain: String,
        /// The region hosting the domain.
        region: MailgunRegion,
    },
}

/// MQTT settings submitted for a write. The password is write-only.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct MqttSettings {
    /// The broker's hostname or IP address.
    pub host: String,
    /// The broker's port: usually 1883, or 8883 with `tls`.
    pub port: u16,
    /// Connect with TLS and check the broker's certificate.
    pub tls: bool,
    /// User name, when the broker asks for a login.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// Password; needs `username`. Omitted or null keeps it if host, port and username are unchanged and `tls` isn't
    /// turned off. Without `tls` it is only sent to an address on the home network.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<Secret>,
    /// Topic each notification's JSON is published to, 1 to 255 bytes, without wildcards or empty levels.
    pub topic: String,
    /// Topic the picture is published to, just before its JSON; not the same as `topic`. Without one no picture is sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture_topic: Option<String>,
    /// Ask the broker to keep the last picture for whoever connects later. Default: false.
    #[serde(default)]
    pub keep_picture: bool,
}

/// MQTT settings returned by the API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct MqttView {
    /// The broker's hostname or IP address.
    pub host: String,
    /// The broker's port.
    pub port: u16,
    /// Connects with TLS.
    pub tls: bool,
    /// User name, when the broker asks for a login.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// A password is saved.
    pub password_set: bool,
    /// Topic each notification's JSON is published to.
    pub topic: String,
    /// Topic the picture is published to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture_topic: Option<String>,
    /// The broker is asked to keep the last picture.
    pub keep_picture: bool,
}

/// A channel's settings for a write. A webhook takes `url` and optionally `headers` and `signing_secret`; ntfy takes
/// `server` and `topic` and optionally `token`; Pushover takes `application_token` and `user_key` and optionally
/// `device` and `priority` (`-2` to `2`, default `0`). A field of another type gives 422 invalid_value. Debug output
/// says only which fields are set. Email takes the nested settings for its sending method, and MQTT its own.
#[derive(Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ChannelSettings {
    /// Email: settings for the chosen method. A new method needs a credential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<EmailSettings>,
    /// MQTT: the broker, its login and the topics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mqtt: Option<MqttSettings>,
    /// Webhook: the http or https URL to POST to, without a user name or password. It may hold a token, so it is secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<Secret>,
    /// Webhook: extra request headers, at most 16.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(length(max = 16)))]
    pub headers: Option<Vec<ChannelHeader>>,
    /// Webhook: when set, each request carries an HMAC-SHA256 signature of its body made with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing_secret: Option<Secret>,
    /// ntfy: the server's http or https base URL, without a user name or password. Secret like the webhook URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<Secret>,
    /// ntfy: the topic, 1 to 64 ASCII letters, digits, `-` or `_`. Anyone who knows a topic on a public server can read
    /// it, so it is secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<Secret>,
    /// ntfy: an access token, sent as a bearer token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<Secret>,
    /// Pushover: the application API token, write-only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub application_token: Option<Secret>,
    /// Pushover: the user or group key, write-only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_key: Option<Secret>,
    /// Pushover: optional device name, 1 to 25 ASCII letters, digits, `-` or `_`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<Secret>,
    /// Pushover: optional priority from `-2` (lowest) to `2` (emergency), default `0` (normal).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(range(min = -2, max = 2)))]
    pub priority: Option<i8>,
}

impl std::fmt::Debug for ChannelHeader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ChannelHeader([redacted])")
    }
}

impl std::fmt::Debug for ChannelSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let set = |present: bool| if present { "[redacted]" } else { "none" };
        f.debug_struct("ChannelSettings")
            .field("email", &set(self.email.is_some()))
            .field("mqtt", &set(self.mqtt.is_some()))
            .field("url", &set(self.url.is_some()))
            .field("headers", &self.headers.as_ref().map_or(0, Vec::len))
            .field("signing_secret", &set(self.signing_secret.is_some()))
            .field("server", &set(self.server.is_some()))
            .field("topic", &set(self.topic.is_some()))
            .field("token", &set(self.token.is_some()))
            .field("application_token", &set(self.application_token.is_some()))
            .field("user_key", &set(self.user_key.is_some()))
            .field("device", &set(self.device.is_some()))
            .field("priority", &set(self.priority.is_some()))
            .finish()
    }
}

/// Create or replace a notification channel.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PutNotificationChannel {
    /// Channel name, 1 to 64 characters.
    #[cfg_attr(feature = "schema", schemars(length(min = 1, max = 64)))]
    pub name: String,
    /// How it delivers.
    #[serde(rename = "type")]
    pub channel_type: ChannelType,
    /// Required on create and when the type changes. Omitted or null on edit keeps the stored settings whole.
    #[serde(default)]
    pub settings: Option<ChannelSettings>,
}

/// Where a delivery stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    /// Waiting for its first attempt or its next one.
    Pending,
    /// The receiver accepted it.
    Delivered,
    /// Given up: a refusal that retrying would not change, too many attempts, too old, or no channel.
    Failed,
}

/// One notification for one rule through its channel.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct NotificationDelivery {
    /// Increasing number of the delivery, newest highest.
    pub sequence: Uint,
    /// The rule that matched.
    pub rule_id: Id,
    /// The channel it goes through.
    pub channel_id: Id,
    /// The incident it is about.
    pub incident_id: Id,
    /// `start` or `end`.
    pub phase: String,
    /// When it was queued.
    pub created_us: TimeUs,
    /// Where it stands.
    pub state: DeliveryState,
    /// Attempts made so far.
    pub attempts: u32,
    /// When the next attempt is due, while pending.
    pub next_attempt_us: Option<TimeUs>,
    /// When it was delivered or given up.
    pub finished_us: Option<TimeUs>,
    /// The receiver's HTTP status or SMTP reply code at the last attempt, when it answered.
    pub status: Option<u16>,
    /// Why the last attempt failed: connect, timeout, tls, status, redirect, too_large, protocol, auth, invalid,
    /// not_encrypted, expired, channel_removed or channel_invalid. Null after a success.
    pub error: Option<String>,
    /// The picture: `none` (the notification has none), `attached` (pending, to be sent with it), `sent`, or `dropped`
    /// (the channel refused it as too large and the notification went without it).
    pub picture: String,
}

/// Recent deliveries, newest first. The server keeps the last 1,000 finished ones for at most seven days.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct NotificationDeliveries {
    /// Newest first.
    pub items: Vec<NotificationDelivery>,
}

/// Filters for `GET /notification-deliveries`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DeliveriesQuery {
    /// Only this channel's deliveries.
    pub channel_id: Option<Id>,
    /// Only this rule's deliveries.
    pub rule_id: Option<Id>,
    /// Most items, 1 to 500, default 50.
    #[cfg_attr(feature = "schema", schemars(range(min = 1, max = 500)))]
    pub limit: Option<u16>,
}

/// Body of `POST /notification-channels/{id}/test`: empty.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ChannelTest {}

/// What a channel test answered: one attempt, never retried and never recorded as a delivery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ChannelTestResult {
    /// The receiver accepted the test notification.
    pub delivered: bool,
    /// The receiver's reply code, when it answered.
    pub status: Option<u16>,
    /// Why it failed, as in [`NotificationDelivery::error`]; null when delivered.
    pub error: Option<String>,
}

/// A single APNs build environment.
#[derive(Clone, Copy, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ApplePushEnvironment {
    /// Development APNs.
    Development,
    /// Production APNs.
    Production,
}

impl ApplePushEnvironment {
    /// Stable environment spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Development => "development",
            Self::Production => "production",
        }
    }
}

/// Registration PUT body, containing write-only routing credentials.
#[derive(Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RegisterApplePush {
    /// Hex APNs token.
    pub token: crate::Secret,
    /// The APNs topic allowed by the relay.
    pub topic: String,
    /// Opaque identifier for the recipient key.
    pub key_id: Id,
    /// Base64 of the 32-byte X25519 public key.
    pub public_key: String,
}

/// Registration response, including the authenticated key to pin.
#[derive(Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ApplePushRegistration {
    /// The current registration generation.
    pub generation: Id,
    /// Standard base64 of the installation's X25519 public sender key.
    pub sender_key: String,
    /// Whether alerts can reach this app: the server has a registered name and signing credentials for the relay, and
    /// Spywake+ where the relay asks for it. The registration is kept either way.
    #[serde(default)]
    pub relay_ready: bool,
    /// The server recovered its push credentials after a restore.
    #[serde(default)]
    pub sender_recovered: bool,
}

/// Incident routing returned exclusively to the intended device.
#[derive(Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ApplePushTap {
    /// The camera to authorize.
    pub camera_id: Id,
    /// The incident to open.
    pub incident_id: Id,
}
