//! Camera onboarding, measurements and verified changes for a local recorder.
#![warn(missing_docs)]
mod rtsp;
mod trace;
mod transport;
pub mod vault;
pub use transport::Login;

/// Failures safe to return through an administrative API.
#[derive(Debug, thiserror::Error, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Input violates an endpoint, duration or field constraint.
    #[error("invalid input")]
    Invalid,
    /// A service requires a WS-Security token after an anonymous request.
    #[error("authentication required")]
    AuthenticationRequired,
    /// The selected service offers only cleartext Basic authentication.
    #[error("basic_only")]
    BasicOnly,
    /// Endpoint rejected. Carries only the proposed port when same-IP RTSP needs approval.
    #[error("unsupported endpoint{suffix}", suffix = .0.map(|port| format!(": RTSP port {port}")).unwrap_or_default())]
    UnsupportedEndpoint(Option<u16>),
    /// RTSP refused another media session (for example a viewer limit).
    #[error("stream session refused")]
    SessionRefused,
    /// No eligible saved credential was available for this scan.
    #[error("no eligible credential")]
    NoCredential,
    /// The outcome of authentication is inconclusive.
    #[error("unknown login outcome")]
    LoginUnknown,
    /// Verification found different settings or stream behavior.
    #[error("verification mismatch")]
    VerificationMismatch,
    /// The device rejected the supplied pair.
    #[error("credential refused")]
    Refused,
    /// The device indicated that authentication should stop.
    #[error("account locked or throttled")]
    Locked,
    /// A connection, request or read exceeded the transport limits.
    #[error("device unavailable")]
    Offline,
    /// Device response did not have the expected structure.
    #[error("invalid device response")]
    Protocol,
    /// A service or requested field is unavailable.
    #[error("unsupported operation")]
    Unsupported,
    /// The camera answered with a temporary failure (such as 5xx, a non-authentication SOAP fault,
    /// or repeated `stale=true` Digest challenges) without accepting or refusing the login.
    #[error("temporary camera error")]
    Temporary,
    /// The camera's event topic tree exceeded depth, count or path-length limits.
    #[error("topics_too_large")]
    TopicsTooLarge,
    /// The camera only challenged on PullMessages without confirming the login on a short request first.
    #[error("the camera can't confirm the login first")]
    PullAuthUnproven,
    /// The reviewed hardware plan expired.
    #[error("plan expired")]
    Expired,
    /// Camera or server configuration changed.
    #[error("reviewed inputs changed")]
    Stale,
    /// Local storage unavailable or unsafe.
    #[error("vault unavailable")]
    Storage,
}
/// Result with a credential-free error.
pub type Result<T> = std::result::Result<T, Error>;
pub mod detections;
pub mod device;
pub mod discover;
pub mod events;
pub mod measure;
mod onvif;
pub mod settings;
pub mod sound;
pub mod talk;
mod vendor;
pub use onvif::Profile;
pub mod plan;
