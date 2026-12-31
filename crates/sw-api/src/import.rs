//! The import preview (capability `config.import_preview`): what a settings file would change, checked by the server
//! against its configuration with nothing written.
use crate::*;
use serde::{Deserialize, Serialize};

/// The answer of POST /config/import-preview. Nothing has changed: the import itself is PUT /configuration with
/// `If-Match` of `configuration_version`, which answers 412 when the configuration moved since.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ImportPreview {
    /// The configuration ETag the file was compared with (the request's `If-Match`).
    pub configuration_version: Version,
    /// The file's `schema_version`: 0, 1 or 2.
    pub schema_version: u8,
    /// Why the file can't be imported as it is, in the order the import checks. While any is listed, PUT
    /// /configuration refuses the file with the first one's code; the rest are listed to fix in the same pass: further
    /// 409s, then the 422s the import would meet after them.
    pub blockers: Vec<ImportBlocker>,
    /// What the import would leave out or can't check yet. None of them stops it.
    pub warnings: Vec<ImportWarning>,
    /// What would change, per section.
    pub changes: ImportChanges,
    /// The logins whose passwords must be entered after the import (PUT /credentials/{id}), since a settings file never
    /// carries a password.
    pub passwords: Vec<ImportPassword>,
    /// What the import would make the server's clean-up delete (capability `retention.preview`), estimated as POST
    /// /retention-previews does. Absent from a server without the capability.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention: Option<RetentionEstimate>,
}

/// The code PUT /configuration answers for a blocker: with 409, or with 422 for `invalid_value`, which is listed only
/// after a 409 (a file whose first refusal is a 422 or a 400 gets that error from the preview too).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ImportBlockerCode {
    /// The file leaves out a camera the server has. An import never removes a camera: remove it first with
    /// POST /cameras/{id}/remove.
    UseRemoveAction,
    /// The file uses the ID of something removed from this server, which is never used again.
    RetiredId,
    /// The file adds, moves or removes the images location, which only the offline move on the server's Mac does.
    ImagesOffline,
    /// A new camera's ID equals, letter case aside, another camera's ID or footage folder.
    Conflict,
    /// A camera on the server has no archive mapping (a configuration from before archive names), so its footage
    /// can't be located: no import can be committed until its mapping is repaired.
    ArchiveUnmapped,
    /// The file drops a footage location that still holds footage of a camera being removed.
    RemovalInProgress,
    /// 422: a zone or mask moved to another camera, a polygon that can't be stored, or a location directory that
    /// isn't a plain absolute path outside the system's folders.
    InvalidValue,
}

/// What a blocker or a change is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ImportItemKind {
    /// A camera (`cameras`).
    Camera,
    /// A preset (`templates`).
    Preset,
    /// A storage location (`storage`).
    Location,
    /// A camera login (`credentials`).
    Login,
    /// A zone (`zones`).
    Zone,
    /// A mask (`masks`).
    Mask,
}

/// One reason the file can't be imported as it is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ImportBlocker {
    /// What PUT /configuration would answer.
    pub code: ImportBlockerCode,
    /// What it is about.
    pub kind: ImportItemKind,
    /// Its ID.
    pub id: Id,
    /// Its name on the server, or in the file when the server has none.
    pub name: String,
    /// For a person: what is wrong and what to do.
    pub message: String,
}

/// The kind of a warning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ImportWarningCode {
    /// A field the server reserves but doesn't use yet: schema 2's stills cadence and stills space, left out. Sent
    /// only by a server without capability `analysis.preview`, which a server with it never sends.
    IgnoredField,
    /// A location the import registers again: new, or with any member changed, its path the same or not. The preview
    /// never opens a drive, so whether its directory is there and answers, what sentinels it holds and whether it
    /// can be written are checked when the file is imported, which refuses it if the directory can't be used. Also a
    /// footage location the file drops while a camera is being removed, when the server can't yet say whether it
    /// still holds that camera's footage: the import checks again.
    CheckedWhenImported,
}

/// One thing the import leaves out or can't check yet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ImportWarning {
    /// What kind of warning.
    pub code: ImportWarningCode,
    /// Where in the file, as a dotted path of TOML keys, for example `analysis.preview_max_bytes` or
    /// `storage.{id}.directory`.
    pub field: String,
    /// For a person.
    pub message: String,
}

/// Whether an item is new, changed or removed by the import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ImportChangeKind {
    /// In the file, not on the server.
    Added,
    /// On both, different.
    Changed,
    /// On the server, not in the file. Never a camera: that is a blocker.
    Removed,
}

/// A part of an item or section that changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ImportPart {
    /// The name (every kind of item).
    Name,
    /// A camera's state, or `enabled` in a schema 0 file.
    State,
    /// A camera's stream addresses or management endpoint.
    Connection,
    /// The login a camera uses.
    Login,
    /// The preset a camera follows.
    Preset,
    /// Recording keys (mode and rolls) of a camera, a preset or the defaults.
    Recording,
    /// Retention keys (age, size and location) of a camera, a preset or the defaults.
    Retention,
    /// Desired camera video keys of a camera, a preset or the defaults.
    Video,
    /// A camera's ordered text overlays.
    TextOverlays,
    /// A camera's own detection values.
    Detection,
    /// A camera's zones (each is also listed under `zones`).
    Zones,
    /// A camera's masks (each is also listed under `masks`).
    Masks,
    /// A location's directory.
    Directory,
    /// A location's purpose.
    Purpose,
    /// A location's reserve.
    Reserve,
    /// A login's username.
    Username,
    /// A zone's or mask's polygon.
    Polygon,
    /// A zone's classes.
    Classes,
    /// Whether a zone watches for left objects (`left_objects`).
    LeftObjects,
    /// What a mask applies to.
    AppliesTo,
    /// The installation's detector model.
    Model,
    /// The installation's compute.
    Compute,
    /// The installation's default per-camera detection values.
    Defaults,
    /// The space the stills may use, `preview_max_bytes` (capability analysis.preview).
    StillsSpace,
    /// Whether events can be searched in words (`search`).
    Search,
}

/// One item the import adds, changes or removes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ImportItemChange {
    /// The item's ID.
    pub id: Id,
    /// Its name in the file, or on the server when it is removed.
    pub name: String,
    /// Added, changed or removed.
    pub change: ImportChangeKind,
    /// What changes in it, in a fixed order; empty for one added or removed.
    pub parts: Vec<ImportPart>,
    /// A zone's or mask's camera; absent for other items.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_id: Option<Id>,
}

/// A section of the server's settings that a settings file can leave out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ImportSection {
    /// Viewing (schema 2's `[viewing]`).
    Viewing,
    /// The camera order (schema 2's `camera_order`).
    CameraOrder,
    /// The installation's detection settings (`[analysis]`).
    Detection,
    /// Notification rules and channels, which no settings file carries.
    Notifications,
    /// People, devices and keys, which no settings file carries.
    People,
}

/// What the import would change, per section. Whatever the file leaves out keeps the server's current value.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ImportChanges {
    /// Cameras added or changed, by ID.
    pub cameras: Vec<ImportItemChange>,
    /// Presets added, changed or removed, by ID.
    pub presets: Vec<ImportItemChange>,
    /// The parts of the defaults that change: recording, retention, video.
    pub defaults: Vec<ImportPart>,
    /// The parts of the installation's detection settings that change: model, compute, defaults.
    pub detection: Vec<ImportPart>,
    /// Whether Viewing changes.
    pub viewing: bool,
    /// Whether the camera order changes.
    pub camera_order: bool,
    /// Storage locations added, changed or removed, by ID.
    pub locations: Vec<ImportItemChange>,
    /// Logins added, changed or removed, by ID.
    pub logins: Vec<ImportItemChange>,
    /// Zones added, changed or removed, by ID.
    pub zones: Vec<ImportItemChange>,
    /// Masks added, changed or removed, by ID.
    pub masks: Vec<ImportItemChange>,
    /// Whether which events are copied elsewhere, or the places they go to, change. Absent when they don't.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub backup: bool,
    /// Sections the file leaves out, which stay as they are on the server.
    pub kept: Vec<ImportSection>,
}

/// A login whose password must be entered after the import.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ImportPassword {
    /// The login's ID, for PUT /credentials/{id}.
    pub credential_id: Id,
    /// Its name in the file.
    pub name: String,
    /// Its username in the file.
    pub username: String,
    /// True when the login is new to this server; false when the server has it without a password.
    pub new: bool,
    /// The cameras in the file that use it. They can't connect until its password is entered.
    pub camera_ids: Vec<Id>,
}
