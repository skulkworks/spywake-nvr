//! Camera states and camera removal (capability `camera.states`).
use crate::*;
use serde::{Deserialize, Serialize};

/// A camera's stored state, one server-wide setting for every person and client.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CameraState {
    /// Shown in the live grid; records, is analysed and notifies.
    #[default]
    Active,
    /// Left out of the live grid on every device; otherwise exactly as active.
    Hidden,
    /// Ingest off: nothing is recorded, analysed or notified, and its video is refused (`camera_disabled`). Its
    /// events, snapshots and coverage stay readable.
    Disabled,
}

impl CameraState {
    /// The wire name: `active`, `hidden` or `disabled`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Hidden => "hidden",
            Self::Disabled => "disabled",
        }
    }
    /// The state named by its wire name.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "active" => Some(Self::Active),
            "hidden" => Some(Self::Hidden),
            "disabled" => Some(Self::Disabled),
            _ => None,
        }
    }
}

/// Request body of PUT /cameras/{id}/state.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PutCameraState {
    /// The state to set.
    pub state: CameraState,
}

/// Query parameters of GET /catalog and GET /cameras.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CameraListQuery {
    /// Comma-separated states (active, hidden, disabled); every state when absent. Capability camera.states. Bound
    /// into the page cursor with the other parameters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Items requested per page, 1 to 200, default 50.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(range(min = 1, max = 200)))]
    pub limit: Option<u16>,
    /// Opaque continuation of the same request, including its authorization view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// What removing a camera would delete, counted when asked: GET /cameras/{id}/removal.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RemovalCount {
    /// Footage on every storage location.
    pub footage: FootageCount,
    /// Incidents of both kinds.
    pub events: EventCount,
    /// Stored preview and snapshot pictures.
    pub pictures: PictureCount,
    /// Notification rules the removal changes.
    pub rules: RuleChanges,
}

/// Footage a removal would delete, over every location.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FootageCount {
    /// Recorded time: the union of the camera's main and sub runs on every location, so an hour recorded on both counts
    /// once, on one location or on two.
    pub recorded_us: Uint,
    /// Bytes of its segments.
    pub bytes: Uint,
    /// Start of its oldest footage, or null with none.
    pub first_us: Option<TimeUs>,
    /// End of its newest footage, or null with none.
    pub last_us: Option<TimeUs>,
    /// Damaged files kept in quarantine; the server does not delete them.
    pub quarantined: Uint,
    /// True when any location's figures are a lower bound.
    pub at_least: bool,
    /// One entry per footage location.
    pub locations: Vec<LocationCount>,
}

/// Footage a removal would delete on one storage location.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LocationCount {
    /// Storage location.
    pub location_id: Id,
    /// The location's display name.
    pub name: String,
    /// Recorded time there, main and sub joined.
    pub recorded_us: Uint,
    /// Bytes of its segments there.
    pub bytes: Uint,
    /// Start of its oldest footage there, or null.
    pub first_us: Option<TimeUs>,
    /// End of its newest footage there, or null.
    pub last_us: Option<TimeUs>,
    /// Damaged files kept in quarantine there.
    pub quarantined: Uint,
    /// True when these figures are a lower bound.
    pub at_least: bool,
    /// Why the figures are a lower bound (open string): `away` (the location is not open, nothing counted) or
    /// `checking` (its index is being rebuilt or checked, what it holds so far); null when they are exact.
    pub reason: Option<String>,
}

/// Incidents a removal would delete.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct EventCount {
    /// Incidents of both kinds, or null when the analysis store could not be read.
    pub count: Option<Uint>,
    /// Start of the oldest, or null.
    pub first_us: Option<TimeUs>,
    /// Start of the newest, or null.
    pub last_us: Option<TimeUs>,
    /// True when the analysis store could not be read; then there are no figures.
    pub at_least: bool,
}

/// Pictures a removal would delete.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PictureCount {
    /// Bytes of the camera's preview and snapshot packs, or null when the analysis store could not be read.
    pub bytes: Option<Uint>,
}

/// Notification rules a removal changes.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RuleChanges {
    /// Rules naming the camera with others: they lose it.
    pub changed: Vec<RuleName>,
    /// Rules naming only the camera: they keep its ID, match nothing and are turned off.
    pub turned_off: Vec<RuleName>,
}

/// A notification rule by ID and name.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RuleName {
    /// Rule ID.
    pub id: Id,
    /// Rule name.
    pub name: String,
}

/// Receipt of POST /cameras/{id}/remove.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Removed {
    /// The removed camera.
    pub camera_id: Id,
    /// The camera tombstone's version.
    pub version: Version,
    /// The `removal` mirror entry's value at the commit.
    pub removal: Removal,
}

/// Progress of a camera's removal: the `removal` mirror kind (admin only), ID the camera ID. Updated from the real
/// state as the server samples it and removed when the removal is complete.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Removal {
    /// The removed camera's last name.
    pub name: String,
    /// When it was removed.
    pub started_us: TimeUs,
    /// Footage left to delete.
    pub footage: RemovalFootage,
    /// Its pictures (open string): `deleting`, `waiting` (their folder cannot be reached) or `done`.
    pub pictures: String,
}

/// Footage of a removed camera left to delete.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RemovalFootage {
    /// Segments left, over every location.
    pub segments_left: Uint,
    /// Bytes left, over every location.
    pub bytes_left: Uint,
    /// True when a location is away or being checked, so more may be left than counted.
    pub at_least: bool,
    /// Damaged files kept in quarantine, which the server does not delete.
    pub quarantined: Uint,
    /// One entry per footage location.
    pub locations: Vec<RemovalLocation>,
}

/// Footage of a removed camera left to delete on one location.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RemovalLocation {
    /// Storage location.
    pub location_id: Id,
    /// The location's display name.
    pub name: String,
    /// Segments left there.
    pub segments_left: Uint,
    /// Bytes left there.
    pub bytes_left: Uint,
    /// Open string: `deleting`, `away` (deleted when the drive is back), `checking` (waiting for its check) or `done`.
    pub state: String,
}

/// Query parameters of GET /configuration.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ConfigurationQuery {
    /// Backup format: 0 when absent, 1 (capability camera.states), which carries `state` in each camera entry, or 2
    /// (capabilities viewing.v1 and camera.order), which is schema 1 with `[viewing]` and `camera_order`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<u8>,
}
