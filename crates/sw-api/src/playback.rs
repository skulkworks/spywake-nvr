//! Media control following the WebSocket upgrade.
use crate::{ApiError, Subscriptions, TimeUs, Uint};
use serde::{Deserialize, Serialize};

/// Forward or backward in presentation order.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// Next displayed picture.
    Forward,
    /// Previous displayed picture.
    Backward,
}

/// A recorded lane position or delivery change.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Playback {
    /// Begin playback at the given presentation time.
    Play {
        /// Start position.
        at_us: TimeUs,
        /// Stream all prerequisites even beyond the interactive decode budget (up to 4×).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        exact_start: bool,
        /// Select this displayed sequence at at_us when resuming an exact start.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sequence: Option<Uint>,
        /// Speed in quarter multiples, 1 through 64.
        #[cfg_attr(feature = "schema", schemars(range(min = 1, max = 64)))]
        rate_quarters: u8,
    },
    /// Stop delivery, cancel outstanding credit and retain the lane.
    Pause,
    /// Decode through one target picture then pause.
    Seek {
        /// Requested presentation time.
        at_us: TimeUs,
    },
    /// Display the closest key to this position.
    Scrub {
        /// Requested preview time.
        at_us: TimeUs,
    },
    /// Display one adjacent picture then pause.
    Step {
        /// Presentation time of the displayed picture.
        from_us: TimeUs,
        /// Source sequence distinguishes pictures with the same timestamp.
        sequence: Uint,
        /// Direction from the displayed picture.
        direction: Direction,
    },
    /// Permit more pictures for the specified playback command.
    Credit {
        /// Request which selected the current playback position.
        for_request: Uint,
        /// Additional picture slots within the advertised per-lane window.
        #[cfg_attr(feature = "schema", schemars(range(min = 1, max = 256)))]
        pictures: u16,
    },
}

impl Playback {
    /// Validate numeric parameters independent of archive and connection state.
    pub fn validate(&self) -> Result<(), ApiError> {
        let valid = match self {
            Self::Play {
                rate_quarters,
                exact_start,
                sequence,
                ..
            } => {
                (1..=64).contains(rate_quarters)
                    && (!exact_start || *rate_quarters <= 16)
                    && (sequence.is_none() || *exact_start)
            }
            Self::Credit { pictures, .. } => (1..=256).contains(pictures),
            _ => true,
        };
        if valid {
            Ok(())
        } else {
            Err(ApiError {
                code: "invalid_value".into(),
                message: "Playback parameter outside its permitted range".into(),
                field: None,
                current_version: None,
                reason: None,
            })
        }
    }
}

/// Client text messages on a media connection.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum MediaCommand {
    /// Replace the active subscription set.
    Subscribe(Subscriptions),
    /// Sample server time on this connection.
    Clock {
        /// Probe correlation ID, independent of command sequence.
        id: Uint,
        /// Originating client clock in microseconds.
        client_us: TimeUs,
    },
    /// Control one recorded lane.
    Playback {
        /// Connection-wide request number.
        request: Uint,
        /// Active recorded lane.
        #[cfg_attr(feature = "schema", schemars(range(min = 1, max = 65535)))]
        lane: std::num::NonZeroU16,
        /// Action and its parameters.
        action: Playback,
    },
}

/// Indexed prerequisites for displaying one archive picture exactly.
#[derive(Debug, Clone, Copy)]
pub struct DecodeCost {
    /// Number of access units, including the requested sample and dependencies.
    pub pictures: u64,
    /// Decode span in microseconds.
    pub span_us: u64,
    /// Total compressed bytes required by the decoder.
    pub bytes: u64,
}

impl DecodeCost {
    /// Whether an exact seek/step is admissible before reading any media.
    pub fn permits_exact(self) -> bool {
        (1..=128).contains(&self.pictures)
            && self.span_us <= 8_000_000
            && self.bytes <= 32 * 1024 * 1024
    }
}
