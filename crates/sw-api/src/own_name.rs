//! A spywake.me name of the owner's choice, beside the automatic one. Part of Spywake+.
use crate::*;
use serde::{Deserialize, Serialize};

/// The chosen name of this server's subscription, for the settings page (administrators, capability server.own_name.v1).
/// The automatic address goes on working beside it, whatever is said here.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct OwnName {
    /// Whether names can be chosen at all. False until our service offers them.
    pub offered: bool,
    /// Version to send in If-Match. Writes also return it in X-Resource-Version.
    pub version: Version,
    /// The part before `.spywake.me`. Missing while none is chosen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub name: Option<String>,
    /// The address with that name and the port it needs, from the moment it works.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub url: Option<String>,
    /// How far the name is. Missing without a name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "OwnNameState"))]
    pub state: Option<OwnNameState>,
    /// When the name stops, once the subscription has ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "TimeUs"))]
    pub stops_us: Option<TimeUs>,
    /// Until when a stopped name is kept for this subscription.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "TimeUs"))]
    pub kept_until_us: Option<TimeUs>,
    /// From when a name can be chosen again, but for the first day (`correct_until_us`). Missing when there is nothing to
    /// wait for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "TimeUs"))]
    pub change_from_us: Option<TimeUs>,
    /// The end of the first day after choosing, in which a typing mistake can be put right. Missing when that is over.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "TimeUs"))]
    pub correct_until_us: Option<TimeUs>,
    /// The names this subscription had before, which nobody else can have yet.
    pub kept: Vec<KeptName>,
    /// Our service couldn't be asked the last time. What was known stays.
    pub unreachable: bool,
}

/// A name the subscription had before and can take back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct KeptName {
    /// The part before `.spywake.me`.
    pub name: String,
    /// From then on anybody can have it.
    pub until_us: TimeUs,
}

/// How far a chosen name is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum OwnNameState {
    /// The name is being entered in the DNS.
    Dns,
    /// That didn't work. It is tried again by itself.
    DnsFailed,
    /// The certificate is on its way.
    Certificate,
    /// That was refused, or went wrong. It is tried again by itself.
    CertificateFailed,
    /// Too many certificates were given out for spywake.me this week. It is tried again by itself.
    CertificateLimit,
    /// The address works.
    Ready,
    /// The subscription is over. The name is kept until `kept_until_us`.
    Stopped,
}

/// A name to look up, or to take. Capitals are lowered.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PutOwnName {
    /// The part before `.spywake.me`.
    pub name: String,
}

/// Whether a name can be had.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct OwnNameCheck {
    /// The name as it would be, in lower case.
    pub name: String,
    /// Who can have it.
    pub result: OwnNameResult,
    /// With `not_allowed`: why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "OwnNameReason"))]
    pub reason: Option<OwnNameReason>,
}

/// Who can have a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum OwnNameResult {
    /// Nobody has it.
    Free,
    /// It is this subscription's name already.
    Yours,
    /// This subscription had it before, and can take it back.
    Kept,
    /// Somebody else has it, or had it not long ago.
    Taken,
    /// Nobody can have it.
    NotAllowed,
}

/// Why nobody can have a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum OwnNameReason {
    /// Fewer than 3 characters.
    TooShort,
    /// More than 30 characters.
    TooLong,
    /// Something other than a to z, 0 to 9 and hyphens.
    Characters,
    /// It doesn't begin with a letter.
    Start,
    /// It ends with a hyphen.
    End,
    /// Two hyphens in a row.
    Hyphens,
    /// It looks like an automatic name: ten letters a to z and digits 2 to 7.
    Automatic,
    /// Kept for our own services.
    Ours,
    /// A company's name.
    Brand,
    /// Offensive.
    Offensive,
    /// Something this version doesn't know.
    #[serde(other)]
    Other,
}
