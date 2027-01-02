use crate::*;
use serde::{Deserialize, Serialize};

/// Confidential input or one-time output. Debug formatting always redacts it.
#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Secret(String);

impl Secret {
    /// Borrow the secret for authentication or protected storage.
    pub fn expose(&self) -> &str {
        &self.0
    }
}
impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[redacted]")
    }
}

/// Public vault metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Credential {
    /// Display name.
    pub name: String,
    /// Camera username.
    pub username: String,
}

/// Create or edit a vault entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PutCredential {
    /// Display name.
    pub name: String,
    /// Camera username.
    pub username: String,
    /// Required and non-null on create. Omission or null on edit retains the secret.
    pub password: Option<Secret>,
}

/// Owner-only control socket reply for a one-time browser sign-in.
#[derive(Serialize, Deserialize)]
pub struct LocalSignInLink {
    /// Configured HTTPS origin.
    pub origin: String,
    /// One-time browser ticket.
    pub ticket: Secret,
    /// Account that will sign in.
    pub user_id: Id,
    /// True for the setup account, false for the oldest remaining administrator.
    pub setup_owner: bool,
}

/// A one-time ticket that signs a browser in as the person whose app asked for it.
#[derive(Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BrowserTicket {
    /// Goes in the fragment of the sign-in address, and works once at the origin it was asked for at.
    pub ticket: Secret,
    /// Expiry on server clock.
    pub expires_us: TimeUs,
}

/// Exchange a local sign-in ticket for a browser device.
#[derive(Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RedeemLocalTicket {
    /// Ticket returned by the owner control socket or by POST /sign-in/browser-ticket.
    pub ticket: Secret,
    /// Name shown for this browser in device settings.
    pub name: String,
}

/// Account role.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Full control.
    Admin,
    /// Explicitly granted camera access.
    Viewer,
}

/// Independent permissions on one camera.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Grant {
    /// Protected camera.
    pub camera_id: Id,
    /// View live pictures.
    pub live: bool,
    /// Read coverage, archive and export.
    pub playback: bool,
    /// Hear the camera (capability `media.sound`). Seeing it doesn't include this; missing means no.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sound: bool,
    /// Talk through the camera's speaker (capability `camera.talk`). Neither seeing nor hearing it includes this; missing
    /// means no. An integration key never has it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub talk: bool,
}

/// Named account and its camera permissions.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct User {
    /// Display name.
    pub name: String,
    /// Sign-in email, absent until the person has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// Account-wide role.
    pub role: Role,
    /// Explicit per-camera rights for viewers.
    pub grants: Vec<Grant>,
    /// May switch between Home and Away (capability modes.v1). Administrators may whatever this says. Absent means no.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_switch_mode: bool,
    /// May send a clip with a link (capability server.clip_links.v1), of cameras the person may play back. Administrators
    /// may whatever this says. Absent means no.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub may_send_links: bool,
}

/// Admin authorizes a device invitation.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct IssuePairing {
    /// Account the new device will use.
    pub user_id: Id,
}

/// Single-use invitation to pair a device.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Invitation {
    /// Encode this object as compact UTF-8 JSON in the pairing QR.
    pub payload: PairingPayload,
    /// Expiry on server clock.
    pub expires_us: TimeUs,
    /// The address to open in a browser on the new device, where that isn't the payload's origin: the chosen name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub address: Option<String>,
}

/// Requested credential delivery channel.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    /// Return token in the response.
    Bearer,
    /// Set same-origin session cookie.
    Cookie,
}

/// Exchange an invitation for device credentials.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Redeem {
    /// Invitation code.
    pub code: Secret,
    /// Device display name.
    pub name: String,
    /// Token delivery mechanism.
    pub delivery: Delivery,
}

/// Begin a visit to a demo server.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct StartVisit {
    /// Token delivery mechanism.
    pub delivery: Delivery,
}

/// Public metadata for a paired device or integration key.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PrincipalToken {
    /// Owning account.
    pub user_id: Id,
    /// Display name.
    pub name: String,
    /// Issuance time.
    pub created_us: TimeUs,
    /// Optional expiry.
    pub expires_us: Option<TimeUs>,
    /// Key scope; null for a device inheriting account rights.
    pub grants: Option<Vec<Grant>>,
    /// The device whose app opened this browser session. It ends with that device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<Id>,
}

/// Single delivery of a credential.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssuedToken {
    /// Public metadata.
    pub item: Item<PrincipalToken>,
    /// Bearer secret, null for cookie delivery.
    pub token: Option<Secret>,
}

/// Create a scoped integration key.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct IssueKey {
    /// Owning account.
    pub user_id: Id,
    /// Integration display name.
    pub name: String,
    /// Optional expiry.
    pub expires_us: Option<TimeUs>,
    /// Explicit scope, intersected with current account rights.
    pub grants: Vec<PutGrant>,
}

impl From<String> for Secret {
    fn from(value: String) -> Self {
        Self(value)
    }
}

/// Camera permission input.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PutGrant {
    /// Protected camera.
    pub camera_id: Id,
    /// View live pictures.
    pub live: bool,
    /// Read coverage, archive and export.
    pub playback: bool,
    /// Hear the camera (capability `media.sound`). Seeing it doesn't include this; missing means no.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sound: bool,
    /// Talk through the camera's speaker (capability `camera.talk`). Neither seeing nor hearing it includes this; missing
    /// means no. An integration key never has it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub talk: bool,
}

/// User and grant input.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PutUser {
    /// Display name.
    pub name: String,
    /// Sign-in email. Omit or send null to keep it, or an empty string to clear it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// Account-wide role.
    pub role: Role,
    /// Explicit per-camera rights for viewers.
    pub grants: Vec<PutGrant>,
    /// May switch between Home and Away (capability modes.v1). Omit or send null to keep what is there; no for a new person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_switch_mode: Option<bool>,
    /// May send a clip with a link (capability server.clip_links.v1). Omit or send null to keep what is there; no for a new
    /// person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub may_send_links: Option<bool>,
}

/// Strict vault metadata input for a configuration backup.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BackupCredential {
    /// Display name.
    pub name: String,
    /// Camera username.
    pub username: String,
}

/// Effective rights of the current authenticated caller.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Session {
    /// Paired device or API key ID.
    pub principal_id: Id,
    /// Owning account.
    pub user_id: Id,
    /// Authentication method.
    pub kind: PrincipalKind,
    /// Effective role, viewer for an integration key.
    pub role: Role,
    /// Intersected camera permissions; empty for an unrestricted admin device.
    pub grants: Vec<Grant>,
    /// Whether the caller may send a clip with a link (capability server.clip_links.v1), of the cameras they may play back.
    /// Absent means no.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub may_send_links: bool,
}

/// Kind of authenticated principal.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PrincipalKind {
    /// Paired device or browser.
    Device,
    /// Scoped integration key.
    Key,
}

/// Out-of-band server identity, trust anchor and one-time invitation.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PairingPayload {
    /// Absolute HTTPS origin, including a non-default port.
    pub origin: String,
    /// Expected persistent server ID.
    pub installation_id: Id,
    /// Standard padded base64 of SHA-256 of DER SubjectPublicKeyInfo.
    pub spki_sha256: SpkiSha256,
    /// High-entropy single-use invitation.
    pub code: Secret,
}

/// Set or change the person's password.
#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SetPassword {
    /// New password, at least 10 characters.
    pub password: Secret,
}

/// Start a device sign-in using the person's email and password.
#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PasswordSignIn {
    /// Person's sign-in email.
    pub email: String,
    /// Person's password.
    pub password: Secret,
    /// Device display name.
    pub name: String,
    /// Device token delivery mechanism.
    pub delivery: Delivery,
}

/// An emailed code is required to finish this device sign-in.
#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SignInChallenge {
    /// Opaque challenge ID.
    pub challenge: Id,
}

/// Verify the emailed code to finish signing in to this device.
#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct VerifySignIn {
    /// Challenge from password sign-in.
    pub challenge: Id,
    /// Six-digit code received by email.
    pub code: Secret,
}

/// Request a password reset email, if an account matches.
#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ForgotPassword {
    /// Person's sign-in email.
    pub email: String,
}

/// Consume a setup or reset link, set the password, and sign in.
#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct CompletePassword {
    /// Single-use token from the email link.
    pub token: Secret,
    /// New password, at least 10 characters.
    pub password: Secret,
    /// Device display name.
    pub name: String,
}

/// Select an email receiver for account emails.
#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AccountEmailSender {
    /// An email receiver ID, or null to disable account emails.
    pub channel_id: Option<Id>,
}
