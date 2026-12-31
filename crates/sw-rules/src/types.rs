//! Core data types and errors for incident notices and notification rules.

use sw_geom::{ClassCode, Us};
use uuid::Uuid;

/// Lifecycle phase of an [`IncidentNotice`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticePhase {
    /// The incident opened (once its first snapshot is stored, or 2 s after opening without one).
    Start,
    /// Somebody or something reached a zone after the start was sent. Only rules with a zone match it.
    Reached,
    /// An animal turned out to be of a species after the start was sent, or one of that species to be in a zone. Only
    /// rules for a species match it.
    Named,
    /// A vehicle the start told of turned out to be an animal: [`NoticePhase::Named`], and rules for animals match it too.
    Turned,
    /// The incident closed.
    End,
}

/// Emitted by the runtime for an incident's start (once its first snapshot is stored, or 2 s
/// after it opened without one) and for its end. Carries no secret.
#[derive(Clone, Debug, PartialEq)]
pub struct IncidentNotice {
    /// Whether this notice announces the start or end of the incident.
    pub phase: NoticePhase,
    /// Unique identifier of the incident.
    pub incident: Uuid,
    /// Incident kind, such as `"object"` or `"motion"`.
    pub kind: String,
    /// Stable camera identifier.
    pub camera_id: String,
    /// Human-readable camera name.
    pub camera_name: String,
    /// Detected class codes in the incident's order.
    pub classes: Vec<ClassCode>,
    /// Class names in the same order as `classes`, from `/info.classes`.
    pub class_names: Vec<String>,
    /// Matched zone identifiers.
    pub zone_ids: Vec<String>,
    /// Matched zone names.
    pub zone_names: Vec<String>,
    /// Which class entered which zone identifier: at the start everything so far, at [`NoticePhase::Reached`] only what
    /// is new since the last notice, at [`NoticePhase::Named`] and [`NoticePhase::Turned`] what those animals
    /// did.
    pub entered: Vec<(ClassCode, String)>,
    /// When the zone was reached or the name was sure, in microseconds since the Unix epoch (`Some` for
    /// [`NoticePhase::Reached`], [`NoticePhase::Named`] and [`NoticePhase::Turned`]).
    pub reached_us: Option<Us>,
    /// Incident start timestamp in microseconds since the Unix epoch.
    pub start_us: Us,
    /// Activity start timestamp in microseconds since the Unix epoch.
    pub activity_start_us: Us,
    /// Incident end timestamp in microseconds since the Unix epoch (`Some` for [`NoticePhase::End`]).
    pub end_us: Option<Us>,
    /// Optional encoded snapshot attached to the notice.
    pub snapshot: Option<NoticeImage>,
    /// Whether a person track was in the zone in the 2 minutes before appearance (`left_object` and `object_removed`).
    pub with_person: Option<bool>,
}

impl IncidentNotice {
    /// The moment the notice is about, which a rule's schedule and its wait between alerts are held against: when the
    /// zone was reached or the animal named, or when the incident's activity began.
    pub fn moment_us(&self) -> Us {
        self.reached_us.unwrap_or(self.activity_start_us)
    }
}

/// Encoded snapshot image carried on an [`IncidentNotice`].
#[derive(Clone, Debug, PartialEq)]
pub struct NoticeImage {
    /// The stored snapshot these bytes came from.
    pub snapshot: Uuid,
    /// Whether they are its subject crop rather than its full still.
    pub subject: bool,
    /// Encoded image bytes.
    pub bytes: bytes::Bytes,
    /// MIME media type string: `"image/jpeg"`, `"image/png"` or `"image/webp"` (others are left out of a notification).
    pub media_type: String,
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
}

/// Whether anybody was in, as somebody said by switching between Home and Away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HouseMode {
    /// Somebody is in.
    Home,
    /// The house is empty.
    Away,
}

/// The fields of a notification rule that decide whether a notice matches.
#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    /// Stable rule identifier.
    pub id: String,
    /// Whether the rule is active for matching new incident starts.
    pub enabled: bool,
    /// Camera IDs this rule applies to; empty matches every camera.
    pub cameras: Vec<String>,
    /// Class codes this rule applies to; empty matches any class, and a top-level code matches its species.
    pub classes: Vec<ClassCode>,
    /// Zone IDs this rule applies to; empty matches any zones, including none. With zones, the rule matches when
    /// something of its classes has entered one of them, at the start or later, once per incident.
    pub zones: Vec<String>,
    /// Incident kinds this rule applies to; empty defaults to `["object"]`.
    pub kinds: Vec<String>,
    /// Whether this rule also matches `left_object` and `object_removed` incidents.
    pub left_objects: bool,
    /// The modes this rule works in, held against the mode at [`IncidentNotice::moment_us`]; empty works in both. The schedule
    /// has to hold too.
    pub modes: Vec<HouseMode>,
    /// Optional weekly schedule evaluated at [`IncidentNotice::moment_us`]; `None` means always active.
    pub schedule: Option<sw_schedule::Schedule>,
    /// Minimum time in microseconds between matched starts for the same rule and camera; `0` disables cooldown.
    pub cooldown_us: Us,
}

/// Reason a [`Rule`] failed validation when compiling a [`crate::Matcher`].
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum RuleError {
    /// The rule's schedule could not be compiled.
    #[error("rule {rule}: {error}")]
    Schedule {
        /// Identifier of the offending rule.
        rule: String,
        /// Underlying schedule compilation error.
        error: sw_schedule::ScheduleError,
    },
    /// The rule's `cooldown_us` was negative.
    #[error("rule {0}: negative cooldown")]
    Cooldown(String),
}
