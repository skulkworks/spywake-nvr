//! Scalars shared by HTTP and WebSocket JSON.
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Largest integer exactly represented throughout the contract.
pub const MAX_EXACT: i64 = (1_i64 << 53) - 1;

/// Scalar is outside the portable integer domain or is not a canonical UUID.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ScalarError {
    /// Outside the common browser/native integer domain.
    #[error("integer outside the permitted range")]
    Range,
    /// Noncanonical padded base64 encoding of a SHA-256 digest.
    #[error("expected a base64-encoded SHA-256 digest")]
    Digest,
    /// Invalid resource identifier.
    #[error("expected a lowercase hyphenated UUID")]
    Id,
}

/// Canonical UUID, including its hyphens. Compare by value.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(with = "String"))]
pub struct Id(String);

impl TryFrom<String> for Id {
    type Error = ScalarError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        let valid = value.len() == 36
            && value.bytes().enumerate().all(|(i, b)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    b == b'-'
                } else {
                    b.is_ascii_digit() || (b'a'..=b'f').contains(&b)
                }
            });
        valid.then_some(Self(value)).ok_or(ScalarError::Id)
    }
}
impl From<Id> for String {
    fn from(value: Id) -> Self {
        value.0
    }
}
impl Id {
    /// Borrow the canonical spelling.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Canonical standard padded base64 digest of a certificate leaf's DER SPKI.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(with = "String"))]
pub struct SpkiSha256(String);

impl TryFrom<String> for SpkiSha256 {
    type Error = ScalarError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        // 32 bytes encode as 42 full sextets, four remaining bits and one pad.
        let bytes = value.as_bytes();
        let valid = bytes.len() == 44
            && bytes[..42]
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
            && b"AEIMQUYcgkosw048".contains(&bytes[42])
            && bytes[43] == b'=';
        valid.then_some(Self(value)).ok_or(ScalarError::Digest)
    }
}
impl From<SpkiSha256> for String {
    fn from(value: SpkiSha256) -> Self {
        value.0
    }
}

/// Server-clock microseconds since the Unix epoch.
#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "i64", into = "i64")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TimeUs(i64);
impl TryFrom<i64> for TimeUs {
    type Error = ScalarError;
    fn try_from(v: i64) -> Result<Self, Self::Error> {
        ((-MAX_EXACT..=MAX_EXACT).contains(&v))
            .then_some(Self(v))
            .ok_or(ScalarError::Range)
    }
}
impl From<TimeUs> for i64 {
    fn from(v: TimeUs) -> Self {
        v.0
    }
}

/// Exact nonnegative count, duration, size or revision.
#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "u64", into = "u64")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Uint(u64);
impl TryFrom<u64> for Uint {
    type Error = ScalarError;
    fn try_from(v: u64) -> Result<Self, Self::Error> {
        (v <= MAX_EXACT as u64)
            .then_some(Self(v))
            .ok_or(ScalarError::Range)
    }
}
impl From<Uint> for u64 {
    fn from(v: Uint) -> Self {
        v.0
    }
}
impl Uint {
    /// `v` as a [`Uint`] in a constant: a value outside the exact range fails the build there (and panics anywhere
    /// else, so use [`Uint::try_from`] for values that are not constants).
    pub const fn exact(v: u64) -> Uint {
        assert!(v <= MAX_EXACT as u64, "outside the exact integer range");
        Uint(v)
    }
}

/// Signed camera-minus-server clock offset in microseconds.
#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "i64", into = "i64")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ClockOffset(i64);
impl TryFrom<i64> for ClockOffset {
    type Error = ScalarError;
    fn try_from(v: i64) -> Result<Self, Self::Error> {
        ((-MAX_EXACT..=MAX_EXACT).contains(&v))
            .then_some(Self(v))
            .ok_or(ScalarError::Range)
    }
}
impl From<ClockOffset> for i64 {
    fn from(v: ClockOffset) -> Self {
        v.0
    }
}

/// Positive resource version in the exact browser integer domain.
#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "u64", into = "u64")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Version(u64);
impl TryFrom<u64> for Version {
    type Error = ScalarError;
    fn try_from(v: u64) -> Result<Self, Self::Error> {
        ((1..=MAX_EXACT as u64).contains(&v))
            .then_some(Self(v))
            .ok_or(ScalarError::Range)
    }
}
impl From<Version> for u64 {
    fn from(v: Version) -> Self {
        v.0
    }
}
