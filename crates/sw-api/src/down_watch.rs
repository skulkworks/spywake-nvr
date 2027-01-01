//! An email when this server is down, sent by our service. Part of Spywake+.
use crate::*;
use serde::{Deserialize, Serialize};

/// Whom our service writes to when this server is down, for the settings page (administrators, capability
/// server.down_watch.v1).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DownWatch {
    /// Whether to show any of this. False until our service can send these emails.
    pub offered: bool,
    /// Version to send in If-Match. Writes also return it in X-Resource-Version.
    pub version: Version,
    /// Whether it is switched on.
    pub enabled: bool,
    /// The addresses, at most three. When our service no longer had them (`switched_off`), they are the ones it was on for.
    pub addresses: Vec<DownWatchAddress>,
    /// What is wrong, if something is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "DownWatchProblem"))]
    pub problem: Option<DownWatchProblem>,
}

/// An address and how far it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DownWatchAddress {
    /// The email address.
    pub address: String,
    /// Missing while our service hasn't said, and while it is switched off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "DownWatchState"))]
    pub state: Option<DownWatchState>,
}

/// How far an address is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum DownWatchState {
    /// It gets the emails.
    Confirmed,
    /// The link in the email sent to it hasn't been opened yet.
    Waiting,
    /// That email couldn't be sent, or its link has run out. It can be sent again.
    NotSent,
}

/// Why nobody would be told now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum DownWatchProblem {
    /// This server has no Spywake+.
    NeedsPlus,
    /// Our service couldn't be reached the last time. It is tried again by itself.
    Unreachable,
    /// Our service no longer had it, so it is off: each address stopped the emails, or Spywake+ had ended.
    SwitchedOff,
}

/// Switch it on or off, or change the addresses.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PutDownWatch {
    /// On takes one to three addresses. Off deletes them, here and at our service.
    pub enabled: bool,
    /// All the addresses there are to be. A new one gets an email with a link to confirm it.
    #[serde(default)]
    pub addresses: Vec<String>,
    /// One of the addresses, to send that email to once more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub again: Option<String>,
}
