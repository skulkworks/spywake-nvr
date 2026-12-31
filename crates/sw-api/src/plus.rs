//! Spywake+: the subscription for alerts in the apps and for watching from away.
use crate::*;
use serde::{Deserialize, Serialize};

/// Spywake+ on this server, for the settings page (administrators, capability server.plus.v1). Of the key it has the last
/// four characters and no more.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlusAccess {
    /// Whether to show any of this. False until our service can take keys.
    pub offered: bool,
    /// Whether alerts in the apps and watching from away need it. False while it can be entered but nothing is refused.
    pub required: bool,
    /// Whether this server has it now.
    pub active: bool,
    /// Version of the key to send in If-Match. Writes also return it in X-Resource-Version.
    pub version: Version,
    /// The last four characters of the key, to tell two subscriptions apart. Missing without a key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub key_ending: Option<String>,
    /// What the shop last said about the key. Missing until it has, and once the key is used by another server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "PlusStatus"))]
    pub status: Option<PlusStatus>,
    /// The end of the paid year. Missing for a key without an end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "TimeUs"))]
    pub until_us: Option<TimeUs>,
    /// When alerts and watching from away stop, unless something changes. While the key is active each daily check moves
    /// it on, so show it only once the key has ended or can't be checked. Missing for a key that is suspended or revoked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "TimeUs"))]
    pub works_until_us: Option<TimeUs>,
    /// What came of the last check, if it wasn't an ordinary answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "PlusProblem"))]
    pub problem: Option<PlusProblem>,
    /// With `another_server`: that server's address, when it is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub server: Option<String>,
}

/// How a key stands at the shop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum PlusStatus {
    /// Paid for.
    Active,
    /// The paid year is over. Things go on for a few days, until `works_until_us`.
    Expired,
    /// Stopped by the shop for now.
    Suspended,
    /// Taken back, after a refund for example.
    Revoked,
}

/// Why the last check gave no ordinary answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum PlusProblem {
    /// The key is in use on another server.
    AnotherServer,
    /// The shop no longer knows the key.
    UnknownKey,
    /// Our service or the shop couldn't be asked. What was known stays.
    Unreachable,
}

/// Enter a key, or ask about the one this server has.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PutPlus {
    /// The key, in any spacing and case. Left out: the key this server has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Secret"))]
    pub key: Option<Secret>,
    /// Take the key from the server that uses it.
    #[serde(default, rename = "move")]
    pub take: bool,
}
