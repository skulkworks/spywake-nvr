use crate::*;
use serde::{Deserialize, Serialize};

/// Media source for one lane.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case", tag = "kind", deny_unknown_fields)]
pub enum Source {
    /// Current camera stream.
    Live {},
    /// Half-open playback interval.
    Recorded {
        /// Requested archive interval.
        range: PutRange,
        /// Explicit historical run; requires analysis.runs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        analysis_run_id: Option<Id>,
        /// Follow recording: a play that reaches the newest picture waits for the next one instead of ending, and
        /// pictures sent while newest carry `live_edge`. Requires `playback.follow` and an `end_us` later than the
        /// server's time; not with `analysis_run_id`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        follow: bool,
    },
}

/// Fixed purpose of an authenticated media upgrade.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum MediaPurpose {
    /// Live pictures and clock alignment.
    Live,
    /// Recorded playback.
    Archive,
}

/// Required scalar upgrade query parameters alongside the initial set.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct MediaConnection {
    /// Client-chosen UUID unique to this active tab or app window.
    pub instance: Id,
    /// Purpose stays fixed even when the set is empty.
    pub purpose: MediaPurpose,
    /// Which of the instance's live connections this is, 1 to 4 (capability `media.connections`). Left out it is the
    /// first, and the only one an archive connection may name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(range(min = 1, max = 4)))]
    pub connection: Option<u8>,
}

impl MediaConnection {
    /// Live connections one instance may hold.
    pub const LIVE: u8 = 4;
    /// The connection's number within its instance and purpose, or None for one that doesn't exist.
    pub fn number(&self) -> Option<u8> {
        let most = match self.purpose {
            MediaPurpose::Live => Self::LIVE,
            MediaPurpose::Archive => 1,
        };
        Some(self.connection.unwrap_or(1)).filter(|n| (1..=most).contains(n))
    }
    /// Check a desired set against the purpose fixed at upgrade.
    pub fn validate_set(&self, set: &Subscriptions) -> Result<(), SubscriptionError> {
        set.validate()?;
        if set.lanes.iter().any(|lane| {
            matches!(lane.source, Source::Live {}) != (self.purpose == MediaPurpose::Live)
        }) {
            return Err(SubscriptionError::Mixed);
        }
        Ok(())
    }
}

/// One immutable media subscription.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Lane {
    /// Nonzero connection-local lane number.
    pub lane: u16,
    /// Camera to view.
    pub camera_id: Id,
    /// Main or sub profile.
    pub stream: Profile,
    /// Live or recorded.
    pub source: Source,
    /// Accept reordered video only when the server advertises media.b_frames.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_reorder: bool,
    /// Decodable picture codecs, in preference order.
    pub codecs: Vec<Codec>,
    /// Accept tentative measured boxes when negotiated.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tentative: bool,
    /// Accept operation 6, still, after a recorded sample whose track was not moving (analysis.still; requires tracks).
    /// Live lanes never carry it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub still: bool,
    /// Request aligned overlays when advertised.
    pub tracks: bool,
    /// The viewer asked for this camera's main stream even over the relay, where only small streams are sent otherwise
    /// (connection.peer.v1). It changes nothing on any other connection.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub full_quality: bool,
    /// Send the camera's sound beside its pictures, in records of kind 4 (media.sound; on a recorded lane
    /// media.sound.recorded, and there only while it plays at 1×). The one member
    /// that may change on a lane that stays: its pictures go on untouched.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sound: bool,
}

/// Atomic desired subscription set. Used in the upgrade and subsequent text commands.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Subscriptions {
    /// Strictly increasing request number.
    pub request: Uint,
    /// At most 32 lanes.
    pub lanes: Vec<Lane>,
}

/// Server-to-client media text control.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MediaReply {
    /// Server clock probe reply.
    Clock {
        /// Echoed probe ID.
        id: Uint,
        /// Echoed client send time.
        client_us: TimeUs,
        /// Server receive time.
        server_rx_us: TimeUs,
        /// Server send time.
        server_tx_us: TimeUs,
    },
    /// Ordered barrier before media for a new play, seek, step or scrub.
    Positioned {
        /// Accepted request.
        request: Uint,
        /// Recorded lane.
        #[cfg_attr(feature = "schema", schemars(range(min = 1, max = 65535)))]
        lane: std::num::NonZeroU16,
        /// Precision of this positioning operation.
        precision: PositionPrecision,
        /// Actual target presentation time.
        target_us: TimeUs,
        /// Sequence of the picture to display first.
        sequence: Uint,
        /// Number of compressed prerequisite pictures sent before the target.
        preroll_pictures: Uint,
    },
    /// Ordered notice of missing archive coverage inside the bound interval.
    Gap {
        /// Active play or positioning request.
        request: Uint,
        /// Recorded lane.
        #[cfg_attr(feature = "schema", schemars(range(min = 1, max = 65535)))]
        lane: std::num::NonZeroU16,
        /// Exclusive end of the preceding run, clipped to the binding.
        start_us: TimeUs,
        /// Inclusive start of the next run, clipped to the binding.
        end_us: TimeUs,
    },
    /// The subscription, pause or credit command has taken effect.
    Accepted {
        /// Corresponding request.
        request: Uint,
    },
    /// The command failed without applying its requested change.
    Rejected {
        /// Corresponding request.
        request: Uint,
        /// Error description. On /media, unavailable is a temporary storage or database
        /// failure: the command is refused, the socket and its other lanes continue, and the
        /// client may retry after a pause.
        error: ApiError,
    },
    /// This binding will receive no more records.
    Closed {
        /// Terminal lane.
        #[cfg_attr(feature = "schema", schemars(range(min = 1, max = 65535)))]
        lane: std::num::NonZeroU16,
        /// Reason, an open string. unavailable also ends a recorded lane after a storage or
        /// database failure.
        reason: String,
    },
}

/// Invalid media subscription, detected without opening a transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SubscriptionError {
    /// Mixed live and recorded lanes on one ordered transport.
    #[error("live and recorded lanes require separate connections")]
    Mixed,
    /// Invalid codec or overlay selection.
    #[error("invalid codec or overlay selection")]
    Options,
    /// More lanes than one connection permits.
    #[error("at most 32 active lanes are permitted")]
    TooManyLanes,
    /// A lane is zero or appears twice.
    #[error("lane numbers must be nonzero and unique")]
    Lane,
    /// Empty or reversed recorded interval.
    #[error("recorded range requires start_us < end_us")]
    Range,
}

impl Subscriptions {
    /// Check constraints within a single command. Authorization, request ordering
    /// and lane reuse require connection state at the consumer.
    pub fn validate(&self) -> Result<(), SubscriptionError> {
        if self.lanes.len() > 32 {
            return Err(SubscriptionError::TooManyLanes);
        }
        let mut numbers = std::collections::BTreeSet::new();
        let mut recorded = None;
        for lane in &self.lanes {
            let is_recorded = matches!(lane.source, Source::Recorded { .. });
            if recorded
                .replace(is_recorded)
                .is_some_and(|prior| prior != is_recorded)
            {
                return Err(SubscriptionError::Mixed);
            }
            if lane.codecs.is_empty()
                || lane.codecs.len() > 2
                || (lane.codecs.len() == 2
                    && std::mem::discriminant(&lane.codecs[0])
                        == std::mem::discriminant(&lane.codecs[1]))
                || matches!(
                    lane.source,
                    Source::Recorded {
                        analysis_run_id: Some(_),
                        follow: true,
                        ..
                    }
                )
                || (!lane.tracks
                    && (lane.tentative
                        || lane.still
                        || matches!(
                            lane.source,
                            Source::Recorded {
                                analysis_run_id: Some(_),
                                ..
                            }
                        )))
            {
                return Err(SubscriptionError::Options);
            }
            if lane.lane == 0 || !numbers.insert(lane.lane) {
                return Err(SubscriptionError::Lane);
            }
            if let Source::Recorded { range, .. } = &lane.source
                && range.start_us >= range.end_us
            {
                return Err(SubscriptionError::Range);
            }
        }
        Ok(())
    }
}

/// Why a particular target picture was selected.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PositionPrecision {
    /// Requested sample was reached.
    Exact,
    /// Preview or key-only playback selected an independent key.
    NearestKey,
    /// Nearest playable picture to a requested time inside a gap.
    GapEdge,
    /// Exact decoding would exceed the bounded seek budget.
    DecodeLimit,
}
