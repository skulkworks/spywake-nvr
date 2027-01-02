//! A clip sent with a link, which anyone who has it opens in a browser. Part of Spywake+.
use crate::*;
use serde::{Deserialize, Serialize};

/// The longest clip a link is made for, in microseconds.
pub const CLIP_LINK_MAX_DURATION_US: u64 = 600_000_000;
/// For how many days a link can work.
pub const CLIP_LINK_DAYS: [u8; 3] = [1, 7, 30];

/// Make a link for a stretch of a camera's recording.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct NewClipLink {
    /// The camera, which the caller may play back.
    pub camera_id: Id,
    /// Start of the clip.
    pub start_us: TimeUs,
    /// Its exclusive end, at most 10 minutes later. Time without a recording is left out.
    pub end_us: TimeUs,
    /// How many days the link works: 1, 7 or 30.
    pub days: u8,
    /// Send the recorded sound too, which needs the right to hear the camera (capability `media.sound.recorded`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sound: bool,
}

/// The caller's own links, or everybody's for an administrator, newest first. A link that has stopped isn't in it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ClipLinks {
    /// The links, those still being made among them.
    pub links: Vec<ClipLink>,
}

/// A clip that is being sent, or was, and its link.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ClipLink {
    /// This server's own ID for it, which is no part of the link.
    pub id: Id,
    /// The camera.
    pub camera_id: Id,
    /// What the camera was called when the link was made; the page says the same.
    pub camera_name: String,
    /// Start of the clip: as asked for, and from `uploading` on that of its first picture.
    pub start_us: TimeUs,
    /// End of the clip: as asked for, and from `uploading` on that of its last picture.
    pub end_us: TimeUs,
    /// When the link was asked for.
    pub made_at_us: TimeUs,
    /// How many days it works.
    pub days: u8,
    /// When it stops. Missing while the clip is being prepared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "TimeUs"))]
    pub stops_at_us: Option<TimeUs>,
    /// The name of the person who made it. Missing once that person is gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub made_by: Option<String>,
    /// Whether the caller made it.
    pub mine: bool,
    /// How far it is.
    pub state: ClipLinkState,
    /// Bytes sent so far, of both versions.
    pub sent_bytes: Uint,
    /// Bytes to send, of both versions. 0 while the clip is being prepared.
    pub total_bytes: Uint,
    /// The link, which is a password: whoever has it can watch. There from `ready` on. Missing for somebody who may no
    /// longer play this camera back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Secret"))]
    pub link: Option<Secret>,
    /// Whether the recording as the camera made it is there too, or is what plays. It follows after `ready`.
    pub original_ready: bool,
    /// Whether every browser plays it. False where this server can't make such a version: only the original is sent then.
    pub plays_everywhere: bool,
    /// Whether the clip has the camera's sound.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sound: bool,
    /// How often it was opened.
    pub opened: Uint,
    /// When it was last opened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "TimeUs"))]
    pub last_opened_at_us: Option<TimeUs>,
    /// Why it failed; before that, what holds it up while it is tried again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "ClipLinkProblem"))]
    pub problem: Option<ClipLinkProblem>,
}

/// How far a clip is on its way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum ClipLinkState {
    /// It waits for its turn, or is being read, made ready for every browser and locked.
    Preparing,
    /// It is being sent to our service.
    Uploading,
    /// The link works. The original may still be on its way (`original_ready`).
    Ready,
    /// There is no link, and `problem` says why.
    Failed,
}

/// What is wrong, in words for the person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ClipLinkProblem {
    /// A stable code, an open string: `unreachable` and `no_drive` while it is tried again; `needs_plus`, `not_offered`,
    /// `share_limit`, `footage_gone`, `no_space`, `not_allowed`, `restarted`, `too_late`, `stopped` and `failed` for good.
    pub code: String,
    /// What to show.
    pub message: String,
}
