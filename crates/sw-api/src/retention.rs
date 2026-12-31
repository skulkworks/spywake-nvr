//! The retention estimate (capability `retention.preview`): what a change that may shorten retention would make the
//! server's clean-up delete, estimated before the change is made, and the apply that then makes exactly that change.
use crate::*;
use serde::{Deserialize, Serialize};

/// POST /retention-previews: a proposed change, as the write it stands for takes it. Nothing is written: the change is
/// made by POST /retention-previews/{id}/apply.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RetentionChange {
    /// PUT /defaults with `If-Match` of `version`.
    Defaults {
        /// The version the change was made against (the PUT's `If-Match`); absent when the defaults were never
        /// written, as the PUT's `If-None-Match: *`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<Version>,
        /// The PUT's body.
        #[cfg_attr(feature = "schema", schemars(with = "PutProfiles<Vec<Setting>>"))]
        value: serde_json::Value,
    },
    /// PUT /templates/{id} (a preset) with `If-Match` of `version`.
    Preset {
        /// The preset.
        id: Id,
        /// The version the change was made against.
        version: Version,
        /// The PUT's body.
        #[cfg_attr(feature = "schema", schemars(with = "PutTemplate"))]
        value: serde_json::Value,
    },
    /// PUT /cameras/{id} with `If-Match` of `version`: a camera's own values, the preset it follows, or Use Defaults.
    Camera {
        /// The camera.
        id: Id,
        /// The version the change was made against.
        version: Version,
        /// The PUT's body.
        #[cfg_attr(feature = "schema", schemars(with = "PutCamera"))]
        value: serde_json::Value,
    },
    /// POST /settings/copy.
    Copy {
        /// The copy's body, with the source's and every target's version.
        value: CopySettings,
    },
}

/// The answer of POST /retention-previews: the estimate, kept by the server for its apply until `expires_us`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RetentionPreview {
    /// The preview, for POST /retention-previews/{id}/apply.
    pub id: Id,
    /// Until when the apply takes it, by the server's clock: after that, or once the server has restarted, the apply
    /// answers 404 and the change is estimated again.
    pub expires_us: TimeUs,
    /// What the change would delete.
    pub estimate: RetentionEstimate,
}

/// What a change would make the server's clean-up delete, estimated from the footage and events as they are now: what
/// the clean-up deletes with the change, less what it deletes anyway with the settings as they are. The clean-up's
/// next passes delete it once the change is made.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RetentionEstimate {
    /// When the server estimated, by its clock.
    pub at_us: TimeUs,
    /// The footage locations whose footage could not be counted now. While any is listed the estimate is incomplete:
    /// footage there is not counted, and no camera's events can be counted. Empty when the estimate is complete.
    pub incomplete: Vec<RetentionLocation>,
    /// Each camera whose retention the change alters, by ID, with what goes. A camera with nothing to go
    /// is listed too, with zeros.
    pub cameras: Vec<RetentionCamera>,
}

/// A footage location whose footage the estimate could not count.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RetentionLocation {
    /// The location.
    pub location_id: Id,
    /// Its name.
    pub name: String,
    /// Why.
    pub reason: RetentionGap,
}

/// Why a location's footage could not be counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RetentionGap {
    /// Its drive isn't connected, or the location couldn't be opened.
    Away,
    /// Its footage is being checked, or its index couldn't be read just now.
    Checking,
}

/// What goes of one camera.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RetentionCamera {
    /// The camera.
    pub camera_id: Id,
    /// Each stream whose retention the change alters, main before sub, with the footage that goes.
    pub streams: Vec<RetentionStream>,
    /// The camera's events that go, with their pictures: an event goes when the camera's footage before it has gone
    /// from both streams. Null when they can't be counted now: the estimate is incomplete, or the camera would keep
    /// no footage, or the events couldn't be read.
    pub events: Option<Uint>,
}

/// The footage of one stream of a camera that goes, over every footage location.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RetentionStream {
    /// The stream.
    pub stream: Profile,
    /// Its recorded time that goes, in microseconds, gaps not counted.
    pub recorded_us: Uint,
    /// Its bytes.
    pub bytes: Uint,
    /// The start of the oldest footage that goes; null when nothing goes.
    pub first_us: Option<TimeUs>,
    /// The end of the newest footage that goes; null when nothing goes.
    pub last_us: Option<TimeUs>,
}
