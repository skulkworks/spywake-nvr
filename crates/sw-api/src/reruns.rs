//! Look again (capability `analysis.reruns.v1`): the detector the cameras run on now goes over video that is already kept,
//! and what it finds that isn't there is added to the events ([`Incident::found_later`]).
use crate::*;
use serde::{Deserialize, Serialize};

/// Body of POST /reruns: which cameras' kept video to look at again, and of what time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct NewRerun {
    /// The cameras.
    pub camera_ids: Vec<Id>,
    /// From when. Whole days of the server's time zone are looked at, the one this is in included.
    pub start_us: TimeUs,
    /// Until when; the last minutes before now are left out.
    pub end_us: TimeUs,
}

/// How a look again stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RerunState {
    /// Behind another one.
    Queued,
    /// Looking.
    Running,
    /// The cameras need the detector, or a check somebody waits for has it: it goes on by itself.
    Waiting,
    /// Paused by someone.
    Paused,
    /// Everything there was video of has been looked at.
    Finished,
    /// Ended by someone; what it had added stays.
    Stopped,
    /// It can't go on; what it had added stays.
    Failed,
    /// What it added is being taken away.
    TakingAway,
}

/// A look again at kept video. It goes on after the server starts again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Rerun {
    /// Its ID.
    pub id: Id,
    /// How it stands.
    pub state: RerunState,
    /// Why it waits or failed, when that needs saying: `cameras`, `check`, `disk` or `no_model`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The cameras.
    pub camera_ids: Vec<Id>,
    /// The start of the first day.
    pub start_us: TimeUs,
    /// The end of the last.
    pub end_us: TimeUs,
    /// When it was asked for.
    pub made_us: TimeUs,
    /// When it ended, or null.
    pub ended_us: Option<TimeUs>,
    /// The model it looks with (`name@version`), once it has begun.
    pub model: Option<String>,
    /// The kept video there is to look at, in microseconds.
    pub total_us: Uint,
    /// How much of it is done.
    pub done_us: Uint,
    /// About how many seconds are left, once that can be told.
    pub left_s: Option<Uint>,
    /// The events it has added.
    pub added: Uint,
    /// How many days of a camera couldn't be read, though there was video.
    pub unread_days: Uint,
}

/// A look again worth offering: the cameras run on a model they didn't run on before.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RerunOffer {
    /// The model (`name@version`).
    pub model: String,
    /// Since when they do: only video from before is worth looking at.
    pub since_us: TimeUs,
}

/// Answer of GET /reruns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Reruns {
    /// Every look again the server still knows of, the newest first.
    pub items: Vec<Rerun>,
    /// One to offer, or null. It is made once for each model: not after it was turned down or a look again was made with it.
    pub offer: Option<RerunOffer>,
}

/// Query of GET /reruns/video.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RerunVideoQuery {
    /// One camera's video alone; every camera's without it.
    #[serde(default)]
    pub camera_id: Option<Id>,
}

/// A day with kept video.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RerunDay {
    /// The day, `YYYY-MM-DD` in the server's time zone.
    pub day: String,
    /// Its start.
    pub start_us: TimeUs,
    /// Its end, or for today some minutes ago.
    pub end_us: TimeUs,
    /// How much video there is of it, of all the cameras asked about together, in microseconds.
    pub video_us: Uint,
    /// About how many seconds a look at it takes while the cameras leave room.
    pub takes_s: Uint,
}

/// Answer of GET /reruns/video.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RerunVideo {
    /// The days that have some, the newest first.
    pub days: Vec<RerunDay>,
}
