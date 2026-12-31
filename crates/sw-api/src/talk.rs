//! Talking through a camera's speaker (capability `camera.talk`): whether a camera has one, the setting, who is talking
//! now, the log, and the messages of the socket `GET /cameras/{id}/talk`.
use crate::*;
use serde::{Deserialize, Serialize};

/// Capability for `speaker` in a camera and in its health, `talk` in the catalog and in a grant, the `talking` mirror kind,
/// GET /cameras/{id}/talk, GET /cameras/{id}/talks and POST /cameras/{id}/speaker/check.
pub const CAMERA_TALK: &str = "camera.talk";
/// The WebSocket subprotocol of GET /cameras/{id}/talk.
pub const TALK_PROTOCOL: &str = "sw.talk.v0";
/// Samples a second of what a talker sends: 16-bit little-endian PCM in one channel.
pub const TALK_RATE: u32 = 16_000;
/// Samples in one block, as a client should send them: 20 ms.
pub const TALK_BLOCK_SAMPLES: u32 = 320;
/// The fewest and the most samples one block may have: 5 and 100 ms.
pub const TALK_BLOCK_LIMITS: std::ops::RangeInclusive<usize> = 80..=1_600;
/// The longest one talk lasts, from `ready`.
pub const TALK_LONGEST_US: i64 = 60_000_000;
/// How long a talk is kept in the log: 90 days.
pub const TALKS_KEPT_US: i64 = 90 * 86_400_000_000;

/// Whether a camera may be talked through, where it has a speaker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SpeakerMode {
    /// Nobody talks through it.
    Off,
    /// Those whose grant says `talk` may, and administrators (default).
    #[default]
    On,
}

impl SpeakerMode {
    /// Wire and storage representation.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
        }
    }

    /// Parses the wire representation.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "off" => Some(Self::Off),
            "on" => Some(Self::On),
            _ => None,
        }
    }
}

/// What the server knows of a camera's speaker, in its health.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SpeakerHealth {
    /// An open string: `yes` (it has one that can be talked through), `no`, `unsupported` (it has one, but this server
    /// can't talk through it: `reason` says why), `refused` (it wouldn't answer the question) or `unknown` (not asked yet,
    /// or not reached).
    pub state: String,
    /// The formats the camera takes, by names to show (`AAC`, `G.711`, `G.726`, `L16`); empty when it offers no way to talk.
    #[serde(default)]
    pub offered: Vec<String>,
    /// Why it is `unsupported` or `refused`, an open string: `format` (none of `offered` can be made by this server),
    /// `no_track` (it says it has a speaker, but offers no way to talk to it: some cameras offer it only while their
    /// microphone is on in their own settings) or `login` (it refused the login). Null otherwise.
    #[serde(default)]
    pub reason: Option<String>,
    /// Why the server itself turned the camera's `speaker` off, an open string: `recording_broke` (its recording broke
    /// off twice as somebody began to talk). Null once a person has set `speaker`, and otherwise.
    #[serde(default)]
    pub turned_off: Option<String>,
}

/// Somebody is talking through a camera: the `talking` mirror kind, with the camera's ID. For those who may see the camera
/// live. It is removed when they stop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Talking {
    /// The camera.
    pub camera_id: Id,
    /// The person's name.
    pub name: String,
    /// Since when.
    pub since_us: TimeUs,
}

/// One talk, in GET /cameras/{id}/talks (administrators), newest first. Never what was said.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Talk {
    /// When it began.
    pub at_us: TimeUs,
    /// How long it lasted. Null while it goes on, and when the server stopped before it ended.
    pub duration_us: Option<Uint>,
    /// The person's name then.
    pub by_name: String,
    /// The name of the device they talked from.
    pub by_device: Option<String>,
}

/// One text message from the client on the socket `sw.talk.v0`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum TalkCommand {
    /// The button is held: open the way to the camera.
    Start {
        /// The client's number for this talk, greater than the one before on this socket. The answers carry it.
        talk: u32,
    },
    /// The button was let go.
    Stop {
        /// The talk to end. One that is over already is no mistake, and gets no answer.
        talk: u32,
    },
}

/// One text message from the server on the socket `sw.talk.v0`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TalkReply {
    /// The camera listens, and has played its tone: speak now.
    Ready {
        /// The talk.
        talk: u32,
        /// Samples a second to send.
        rate: u32,
        /// Samples a block should have.
        block_samples: u32,
        /// How long this talk may last from now, for a countdown.
        longest_us: Uint,
    },
    /// The talk didn't begin.
    Refused {
        /// The talk.
        talk: u32,
        /// Why, an open string: `busy`, `forbidden`, `off`, `no_speaker`, `camera` or `unavailable`.
        reason: String,
        /// With `busy`, the name of whoever is talking.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// The talk is over. The socket stays open for the next.
    Ended {
        /// The talk.
        talk: u32,
        /// Why, an open string: `stopped`, `longest`, `silence`, `camera`, `forbidden` or `off`.
        reason: String,
    },
}
