//! Notification delivery channels for sending finished notifications over HTTP.
//!
//! This crate defines the common [`Notification`] value, the [`Channel`] trait, and
//! delivery channels. It does not decide what to send, retry failed sends, or persist state.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod clock;
mod email;
mod email_service;
mod http;
mod letter;
mod mqtt;
mod multipart;
mod ntfy;
mod pushover;
mod smtp;
mod tls;
mod types;
mod webhook;

#[cfg(test)]
mod email_tests;
#[cfg(test)]
mod mqtt_tests;
#[cfg(test)]
mod pushover_tests;
#[cfg(test)]
mod smtp_tests;
#[cfg(test)]
mod tests;

pub use email::{Email, EmailConfig, EmailSecurity, valid_recipient};
pub use email_service::{EmailProvider, EmailService, EmailServiceConfig, MailgunRegion};
pub use letter::AccountEmail;
pub use mqtt::{Mqtt, MqttConfig};
pub use ntfy::{Ntfy, NtfyConfig};
pub use pushover::{Pushover, PushoverConfig};
pub use types::{
    Channel, ConfigError, Delivered, Image, ImageType, Notification, Priority, Reason, SendError,
};
pub use webhook::{Webhook, WebhookConfig};
