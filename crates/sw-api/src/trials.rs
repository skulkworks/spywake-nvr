//! Trying a change on a day that has been (capability `analysis.trials.v1`): what a zone, a mask, a confidence or an alert
//! rule would have done to it, worked out from the stored tracks before anything is saved.
use crate::*;
use serde::{Deserialize, Serialize};

/// Body of POST /trials: a day and one change.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct NewTrial {
    /// The day, `YYYY-MM-DD` in the server's time zone; one that is over.
    pub day: String,
    /// What to try.
    pub change: TrialChange,
    /// Look at the day's video where the stored tracks can't tell (capability `analysis.checks.v1`). The answer then has
    /// `check`, and goes on changing until that is finished. Needed for a lower confidence and for another model; a zone or a
    /// rule never needs it (422).
    #[serde(default)]
    pub video: bool,
}

/// The change a trial tries: exactly one of its fields.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TrialChange {
    /// A zone, new or in place of the saved one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<TrialZone>,
    /// A mask, new or in place of the saved one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask: Option<TrialMask>,
    /// Higher confidences for a camera.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<TrialConfidence>,
    /// An alert rule, new or in place of the saved one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<TrialRule>,
    /// Another detector model for a camera, with `video`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<TrialModel>,
}

/// A detector model to try on a camera.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TrialModel {
    /// The camera.
    pub camera_id: Id,
    /// The installed model, `name@version`.
    pub model: String,
}

/// A zone to try.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TrialZone {
    /// The saved zone it would replace, or null for a new one.
    pub id: Option<Id>,
    /// The zone as it would be saved. Its name is not checked.
    pub value: PutZone,
}

/// A mask to try.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TrialMask {
    /// The saved mask it would replace, or null for a new one.
    pub id: Option<Id>,
    /// The mask as it would be saved. Its name is not checked.
    pub value: PutMask,
}

/// Confidences to try on a camera. Without `video` neither may be lower than the saved one, or than one in force during the
/// day: what a lower one would have found can't be told from the tracks (422 with reason `needs_video`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TrialConfidence {
    /// The camera.
    pub camera_id: Id,
    /// The minimum confidence, or absent to keep the camera's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_confidence: Option<f64>,
    /// The confidence to start a box, or absent to keep the camera's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strong_confidence: Option<f64>,
}

/// An alert rule to try.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TrialRule {
    /// The saved rule it would replace, or null for a new one.
    pub id: Option<Id>,
    /// The rule as it would be saved. Its name and receivers are not checked, and it is tried as if it were on.
    pub value: NotificationRule,
}

/// What a trial counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TrialCounts {
    /// Events with something recognised; for a zone, those in it.
    Events,
    /// Events with only motion.
    Motion,
    /// Alerts.
    Alerts,
}

/// The answer of POST /trials and GET /trials/{id}. Nothing has changed, and none of it is in any other answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Trial {
    /// The trial's ID, for its events.
    pub id: Id,
    /// The day, in the server's time zone.
    pub day: String,
    /// When the day began.
    pub start_us: TimeUs,
    /// When it ended.
    pub end_us: TimeUs,
    /// The oldest day the cameras still have events of, `YYYY-MM-DD`; null when they have none.
    pub oldest_day: Option<String>,
    /// The cameras it looked at.
    pub camera_ids: Vec<Id>,
    /// What the counts below are of.
    pub counted: TrialCounts,
    /// How many there are with everything as saved, worked out the same way; null when nothing is saved to compare with (a
    /// new zone or rule).
    pub before: Option<Uint>,
    /// How many there are with the change, those that might go included.
    pub after: Uint,
    /// How many are there both ways.
    pub stays: Uint,
    /// How many go.
    pub goes: Uint,
    /// How many are new.
    pub new: Uint,
    /// How many might go: the stored tracks can't tell.
    pub unsure: Uint,
    /// For a mask, what it does to the events it wasn't mainly asked about: those with only motion, or for a mask that hides
    /// only motion those with something recognised.
    pub also: Option<TrialAlso>,
    /// For a saved zone, the rules that name it.
    pub rules: Vec<TrialRuleCount>,
    /// For a zone or a mask, where each of the day's events was on the picture.
    pub dots: Vec<TrialDot>,
    /// When nothing was looked at, so nothing is known: detection turned off, or the server not running. Known only from
    /// when the server began to keep it.
    pub unknown: Vec<TrialGap>,
    /// When what is saved began to be so, if that was during the day or after it: `before` counts the whole day with it all
    /// the same.
    pub changed: Option<TrialChanged>,
    /// For a mask, part of the saved one isn't covered any more. What would be found there can't be told from the tracks.
    pub uncovered: bool,
    /// For a mask, what `stays` might go all the same: a mask hides movement too, so the detector would have looked less
    /// often, and only the video of those events can tell. False once that was looked at.
    pub stays_unsure: bool,
    /// For a rule that works only at Home or only at Away (capability modes.v1), or a zone such a rule names: until when the
    /// server doesn't know which it was, because nobody had switched yet. The rule is taken as working in both until then.
    /// Absent when all of the day is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode_unknown_until_us: Option<TimeUs>,
    /// The look at the day's video, when one was asked for and there is something to look at. Until it is finished the
    /// counts are those so far.
    pub check: Option<TrialCheck>,
}

/// A look at a day's video again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TrialCheck {
    /// How it is doing.
    pub state: TrialCheckState,
    /// All of the day's video is looked at, twice: `before` and `after` both come from it and not from what was found
    /// live. False when only the events the tracks can't tell about are looked at.
    pub whole_day: bool,
    /// Where there was video of the day when it began, in time order; stretches less than 10 s apart are one.
    pub kept: Vec<TrialSpan>,
    /// Where it has looked so far, in the same way.
    pub looked: Vec<TrialSpan>,
    /// The video there is of the day, in microseconds.
    pub kept_us: Uint,
    /// The video to look at: all of that, or what is around the events.
    pub total_us: Uint,
    /// How much of it is done, what couldn't be read included.
    pub done_us: Uint,
    /// How much of it couldn't be read, or was deleted meanwhile.
    pub unread_us: Uint,
    /// About how many seconds are left, going by how it went so far, pauses included; null while that can't be told.
    pub left_s: Option<Uint>,
    /// Events that still might go because there is no video of them.
    pub no_video: Uint,
    /// Events that still might go because the look with everything as saved didn't find them either.
    pub not_found: Uint,
    /// The camera also takes close-up looks, which this doesn't.
    pub no_close_up: bool,
}

/// How a look at the video is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TrialCheckState {
    /// Another one is before it.
    Queued,
    /// Under way.
    Running,
    /// Stopped for now, because the cameras need the detector. It goes on by itself.
    Waiting,
    /// Paused by PUT /trials/{id}/paused.
    Paused,
    /// Done.
    Finished,
    /// The model or the video failed. What was found until then stays.
    Failed,
    /// It was paused for ten minutes, which ends it. What was found until then stays.
    Stopped,
}

/// A stretch of time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TrialSpan {
    /// When it begins.
    pub start_us: TimeUs,
    /// When it ends.
    pub end_us: TimeUs,
}

/// A mask's effect on the other sort of events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TrialAlso {
    /// What these are.
    pub counted: TrialCounts,
    /// How many there are as saved.
    pub before: Uint,
    /// How many go.
    pub goes: Uint,
    /// How many might go.
    pub unsure: Uint,
    /// How many are new, which only a look at the video can tell.
    pub new: Uint,
}

/// A rule's alerts from a trial's camera, as saved and with the change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TrialRuleCount {
    /// The rule.
    pub id: Id,
    /// Its name.
    pub name: String,
    /// Alerts with everything as saved.
    pub before: Uint,
    /// Alerts with the change.
    pub after: Uint,
}

/// An event on the picture.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TrialDot {
    /// Where the thing stood, the middle of its box's lower edge, as a fraction of the picture's width.
    pub x: f64,
    /// The same down the picture, from the top.
    pub y: f64,
    /// Whether the change takes hold of it: it is in the zone, or it goes under the mask. Null when it might go.
    pub held: Option<bool>,
}

/// Time about which nothing is known.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TrialGap {
    /// The camera.
    pub camera_id: Id,
    /// When it began.
    pub start_us: TimeUs,
    /// When it ended.
    pub end_us: TimeUs,
    /// Why.
    pub reason: TrialGapReason,
}

/// Why nothing was looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TrialGapReason {
    /// Detection was off for the camera.
    DetectionOff,
    /// The server wasn't running.
    ServerOff,
}

/// Since when what is saved has been so.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TrialChanged {
    /// When.
    pub at_us: TimeUs,
    /// It was made then, rather than changed.
    pub made: bool,
}

/// What a change does to one event or alert.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TrialVerdict {
    /// There as saved and with the change.
    Stays,
    /// Only there as saved.
    Goes,
    /// Only there with the change.
    New,
    /// It might go.
    Unsure,
}

/// Query of GET /trials/{id}/events.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TrialEventsQuery {
    /// Only these.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<TrialVerdict>,
    /// Where the last page ended (its `next`), 0 for the first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<u32>,
    /// Items requested per page, 1 to 200, default 50.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(range(min = 1, max = 200)))]
    pub limit: Option<u16>,
}

/// One event or alert of a trial.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TrialEvent {
    /// What the change does to it.
    pub verdict: TrialVerdict,
    /// When: the event's start, or the moment the alert is about.
    pub at_us: TimeUs,
    /// When the event ended; for an alert the same moment.
    pub end_us: TimeUs,
    /// The camera.
    pub camera_id: Id,
    /// The class codes recognised in it.
    pub classes: Vec<u16>,
    /// The stored event it is, with its picture; null once that has gone, and for one that only a look at the video found.
    pub incident: Option<IncidentItem>,
    /// For one that only a look at the video found, its picture: GET /trials/{id}/pictures/{picture}. Null
    /// when none was kept.
    pub picture: Option<Id>,
}

/// A page of a trial's events, in time order.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TrialEvents {
    /// The events.
    pub items: Vec<TrialEvent>,
    /// Where the next page starts; null on the last.
    pub next: Option<u32>,
}
