use crate::*;
use serde::{Deserialize, Serialize};

/// Stable role of a camera stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    /// Primary high-detail stream.
    Main,
    /// Secondary stream.
    Sub,
}

/// A value for each of the two stream roles.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Profiles<T> {
    /// Primary stream.
    pub main: T,
    /// Secondary stream.
    pub sub: T,
}

/// Per-stream recording mode.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Record available pictures.
    Continuous,
    /// Record around a trigger.
    Incidents,
    /// Disable recording for this profile.
    Off,
}

/// Supported video codecs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Codec {
    /// H.264.
    Avc,
    /// H.265.
    Hevc,
}

/// Camera rate control.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum BitrateMode {
    /// Constant bitrate.
    Cbr,
    /// Variable bitrate.
    Vbr,
}

/// Allowed nonzero cadences for full-size timed stills, in seconds: 10, 30 or 60.
pub const TIMED_STILLS_EVERY_S: [u32; 3] = [10, 30, 60];

/// Full-size periodic stills from a camera's main stream (capability stills.timed).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TimedStills {
    /// Cadence in seconds: 0 for off, or 10, 30 or 60.
    pub every_s: u32,
}

/// One policy leaf. Its discriminator is unique within a profile policy.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(
    rename_all = "snake_case",
    tag = "key",
    content = "value",
    deny_unknown_fields
)]
pub enum Setting {
    /// Recording trigger.
    Mode(Mode),
    /// Requested history preceding an incident.
    PreRollUs(Uint),
    /// Recording tail after an incident.
    PostRollUs(Uint),
    /// Maximum retained age, zero for unlimited.
    MaxAgeUs(Uint),
    /// Maximum retained bytes, zero for unlimited.
    MaxBytes(Uint),
    /// Footage location, null leaves this profile without a recording destination.
    LocationId(Option<Id>),
    /// Periodic full-size stills from the main stream (0 for off, or 10, 30 or 60 seconds).
    TimedStills(TimedStills),
    /// Desired codec, null leaves the camera setting unmanaged.
    Codec(Option<Codec>),
    /// Desired coded width in pixels.
    Width(Option<u16>),
    /// Desired coded height in pixels.
    Height(Option<u16>),
    /// Desired positive frame rate.
    Fps(Option<f64>),
    /// Desired bitrate cap in bits per second.
    BitrateBps(Option<Uint>),
    /// Desired camera rate control.
    BitrateMode(Option<BitrateMode>),
    /// Vendor profile quality level.
    Quality(Option<u16>),
    /// Desired frames between keys.
    KeyIntervalFrames(Option<u32>),
    /// Desired adaptive encoding switch.
    SmartCodec(Option<bool>),
    /// Burn the camera clock into the picture.
    OsdClock(Option<bool>),
    /// Burn the camera title into the picture.
    OsdTitle(Option<bool>),
    /// Desired camera NTP hostname.
    TimeServer(Option<String>),
}

/// Named policy overrides.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Template {
    /// Display name.
    pub name: String,
    /// Sparse override lists by stream role.
    pub settings: Profiles<Vec<ReadSetting>>,
}

/// Layer contributing an effective setting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// Server defaults.
    Server,
    /// Named camera template.
    Template,
    /// Per-camera override.
    Camera,
}

/// Resolved policy leaf with provenance.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct EffectiveSetting {
    /// Resolved key and value.
    pub setting: ReadSetting,
    /// Winning layer.
    pub source: Origin,
    /// Installation, template or camera ID contributing the value.
    pub source_id: Id,
}

/// An optimistic concurrency guard for a camera.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Target {
    /// Camera to modify.
    pub camera_id: Id,
    /// Expected current version.
    pub version: Version,
}

/// Named section in a settings copy.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Section {
    /// Mode and roll durations.
    Recording,
    /// Age, size and location.
    Retention,
    /// Desired camera hardware settings.
    Video,
    /// Camera-reported ONVIF event subscription mode (capability `incidents.camera_events`).
    CameraEvents,
}

/// Atomic copy of effective policy sections.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct CopySettings {
    /// Source camera and version.
    pub source: PutTarget,
    /// Distinct destination cameras and versions.
    pub targets: Vec<PutTarget>,
    /// Sections to copy for both profiles.
    pub sections: Vec<Section>,
}

/// Observed hardware value or returned policy leaf. Unknown keys retain their JSON value.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ReadSetting {
    /// Open property name.
    pub key: String,
    /// Observed or effective value; null means unmanaged or unavailable.
    pub value: Option<serde_json::Value>,
}

/// Closed main and sub input object.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PutProfiles<T> {
    /// Primary stream.
    pub main: T,
    /// Secondary stream.
    pub sub: T,
}

/// Replace a named policy template.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PutTemplate {
    /// Display name.
    pub name: String,
    /// Sparse override lists by stream role.
    pub settings: PutProfiles<Vec<Setting>>,
}

/// Expected camera version for a write.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PutTarget {
    /// Camera to modify.
    pub camera_id: Id,
    /// Expected current version.
    pub version: Version,
}

/// Resolved policy and the versions read at the same consistent cut.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct EffectivePolicy {
    /// Version of the camera overrides.
    pub camera_version: Version,
    /// Version of the applied template, if any.
    pub template_version: Option<Version>,
    /// Version of server defaults.
    pub defaults_version: Version,
    /// The effective values and their individual sources.
    pub values: Profiles<Vec<EffectiveSetting>>,
}
