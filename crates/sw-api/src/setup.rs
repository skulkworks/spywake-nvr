use crate::*;
use serde::{Deserialize, Serialize};

/// LAN discovery mechanism.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum DiscoveryMethod {
    /// ONVIF WS-Discovery.
    Onvif,
    /// DNS service discovery.
    Bonjour,
    /// Scan the configured local subnet.
    Subnet,
}

/// Start one discovery run.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Discover {
    /// Distinct mechanisms to use.
    pub methods: Vec<DiscoveryMethod>,
}

/// Asynchronous job state.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    /// Accepted.
    Pending,
    /// In progress.
    Running,
    /// Finished.
    Complete,
    /// Could not complete.
    Failed,
}

/// Deduplicated discovered device.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Candidate {
    /// Candidate identity within this scan.
    pub id: Id,
    /// Displayable host or address available before authentication.
    pub address: String,
    /// Discovered management endpoint.
    pub management: Option<Management>,
    /// Mechanisms which found this device.
    pub methods: Vec<DiscoveryMethod>,
    /// Manufacturer if known.
    pub make: Option<String>,
    /// Camera model if known.
    pub model: Option<String>,
    /// Proposed credential-free RTSP endpoints.
    pub endpoints: Profiles<Option<String>>,
    /// Probe or setup warnings.
    pub warnings: Vec<String>,
    /// The configured camera this device already is, as of this poll: the camera an earlier add created for the same
    /// duplicate key, else a camera whose main, sub or management host is one of the device's addresses (the first by
    /// name when several are). Absent when the device is no camera yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_id: Option<Id>,
    /// The name of the camera in `camera_id`, given with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_name: Option<String>,
    /// How `camera_id` was found, given with it: `key` is certain, `address` is likely (another device may answer
    /// from that address), and the device may still be added as a new camera.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_match: Option<CameraMatch>,
}

/// How a discovery candidate was matched to a configured camera.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CameraMatch {
    /// An earlier add created the camera for the candidate's own duplicate key: the same device.
    Key,
    /// Only an address matched: one of the camera's hosts is an address the device answered from.
    Address,
}

/// Discovery results as of this poll.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Discovery {
    /// Scan progress.
    pub state: JobState,
    /// Result expiry.
    pub expires_us: TimeUs,
    /// Deduplicated results so far.
    pub candidates: Vec<Candidate>,
}

/// Selected candidates from a discovery.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AddCandidates {
    /// Nonempty selection.
    pub candidates: Vec<Id>,
    /// Use a particular vault credential when present. Not with `login`.
    pub credential_id: Option<Id>,
    /// A login entered for the one selected candidate: tried there and nowhere else, with no saved login tried
    /// instead, and saved as a new credential only once the camera accepts it. Only with exactly one candidate, and
    /// not with `credential_id`; both are invalid_value with field `login`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<EnteredLogin>,
    /// The owner's approval of RTSP ports other than 554, each for one selected candidate's own address. Optional;
    /// an approval for a candidate outside the selection is invalid_value.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rtsp_ports: Vec<RtspApproval>,
}

/// A login entered for one discovered camera. Debug formatting redacts both parts.
#[derive(Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct EnteredLogin {
    /// Camera username, 1–256 bytes, no control characters.
    pub username: String,
    /// Camera password, 1–1024 bytes.
    pub password: Secret,
}
impl std::fmt::Debug for EnteredLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EnteredLogin([redacted])")
    }
}

/// Approval of one RTSP port for one selected candidate, at that candidate's own address only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RtspApproval {
    /// Selected candidate.
    pub candidate_id: Id,
    /// TCP port, 1–65535.
    pub port: u16,
}

/// Outcome for one selected candidate.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AddedCamera {
    /// Candidate requested.
    pub candidate_id: Id,
    /// Created or existing camera on success.
    pub camera_id: Option<Id>,
    /// The name of the camera in `camera_id`, given with it, so a client can say what the device was added as without
    /// reading the job again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_name: Option<String>,
    /// Reason on failure.
    pub error: Option<ApiError>,
    /// With unsupported_feature: the RTSP port the camera streams on, neither 554 nor approved. Approve it in
    /// rtsp_ports and repeat the add.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rtsp_port: Option<u16>,
}

/// Preview a multi-camera video settings change.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlanVideo {
    /// Selected cameras and config versions.
    pub targets: Vec<Target>,
    /// Profile to change.
    pub stream: Profile,
    /// When set, reviews the camera's configured profiles together for burned-in text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "VideoPlanScope"))]
    pub scope: Option<VideoPlanScope>,
    /// Desired video leaves only.
    pub settings: Vec<ReadSetting>,
}

/// Outcome on one camera.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PlanState {
    /// Safe to apply.
    Ready,
    /// Unsupported setting.
    Unsupported,
    /// Configuration has changed.
    Stale,
    /// Pushing and probing.
    Applying,
    /// Confirmed from stream and read-back.
    Verified,
    /// Failed before hardware change.
    Failed,
    /// Failed verification and restored previous settings.
    Restored,
    /// Could not restore original settings.
    RollbackFailed,
}

/// Preview or result for one camera.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct VideoOutcome {
    /// Hardware channels in a camera-text review and their individual progress.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channels: Vec<VideoTextChannel>,
    /// Per-field read-back, requested value and driver support.
    #[serde(default)]
    pub fields: Vec<FieldPreview>,
    /// Target identity.
    pub camera_id: Id,
    /// Current progress.
    pub state: PlanState,
    /// Estimated current bytes per day.
    pub before_daily_bytes: Option<Uint>,
    /// Estimated bytes per day after the change.
    pub after_daily_bytes: Option<Uint>,
    /// Machine-readable advice.
    pub warnings: Vec<String>,
    /// Observations after apply or rollback.
    pub probe: Option<Probe>,
    /// Capability video.save_own: what the server did with a verified target's values as the camera's own values.
    /// Present once the target is `verified`, absent otherwise and from an older server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_save: Option<OwnSave>,
}

/// One hardware channel in a camera-text plan.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct VideoTextChannel {
    /// Camera's channel number, starting at one.
    pub channel: Uint,
    /// Configured streams that share these switches.
    pub streams: Vec<Profile>,
    /// Both switches, including unsupported and already-off switches.
    pub fields: Vec<FieldPreview>,
    /// A verified channel in a pending plan was already off.
    pub state: PlanState,
}

/// Optional restriction for a video plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum VideoPlanScope {
    /// Turn off writable clock and title switches on the configured streams of one camera.
    CameraText,
}

/// What the server did, as it verified a target, with the values it applied (capability video.save_own): it saves them
/// as the camera's own values (its policy) on the plan's stream, the time server on both streams, only for the camera
/// they were verified on and never over a change made since the preview.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum OwnSave {
    /// Saved: the values are the camera's own.
    Saved {
        /// The camera's configuration version the save wrote.
        version: Version,
    },
    /// The camera's management address or a stream address changed since the preview, so the values were verified on
    /// other hardware: nothing is saved.
    AddressChanged,
    /// A leaf the save would write changed since the preview (an edit of the camera's own values): nothing is saved.
    /// The person may review it and save it with POST /video-plans/{id}/save-own.
    ChangedSince {
        /// The leaves that changed, by stream and key.
        leaves: Vec<OwnLeaf>,
    },
    /// A reviewed save was refused because a newer apply verified on the camera after this one: its values are the
    /// ones that count, and nothing is saved.
    Superseded,
    /// The save was refused for another reason: a configuration check, or the server could not write it.
    NotSaved {
        /// The registry code a camera write would answer.
        code: String,
        /// The check's reason code, when the check has one (as in Refusal reasons).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// The offending field, when there is one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        field: Option<String>,
        /// What failed, for a person, when the check says.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
}

/// One policy leaf of a camera's own values.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct OwnLeaf {
    /// Its stream.
    pub stream: Profile,
    /// Its key.
    pub key: String,
}

/// A reviewable video configuration plan.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct VideoPlan {
    /// Pending preview, running apply, complete terminal result or failure.
    pub state: JobState,
    /// Latest time to start applying the plan.
    pub expires_us: TimeUs,
    /// Reviewed inputs and versions.
    pub request: PlanVideo,
    /// Individual results.
    pub outcomes: Vec<VideoOutcome>,
}

/// Structured topic mapping entry naming both target kind and optional on/off property name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CameraEventTopicRule {
    /// Target kind (`motion`, `person`, `vehicle`, `line_crossing`, `intrusion`, or `ignore`).
    pub kind: String,
    /// Optional `SimpleItem` attribute `Name` that carries the active/inactive boolean.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
}

/// One topic mapping entry in `[camera_events.topics]` (capability `incidents.camera_events`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
pub enum CameraEventTopicMapping {
    /// Maps the topic directly to a kind (`motion`, `person`, `vehicle`, `line_crossing`, `intrusion`, or `ignore`).
    Kind(String),
    /// Maps the topic to a kind while also naming the `SimpleItem` property that carries the on/off state.
    Rule(CameraEventTopicRule),
}

/// Optional camera-events topic overrides in a schema 2 backup (capability `incidents.camera_events`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CameraEventsConfig {
    /// Additional or overridden ONVIF topic mappings, keyed by topic name (with or without namespace prefix).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub topics: std::collections::BTreeMap<String, CameraEventTopicMapping>,
}

/// Strict structured topic mapping input in a schema 2 backup import.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PutCameraEventTopicRule {
    /// Target kind (`motion`, `person`, `vehicle`, `line_crossing`, `intrusion`, or `ignore`).
    pub kind: String,
    /// Optional `SimpleItem` attribute `Name` that carries the active/inactive boolean.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
}

/// Strict topic mapping input in a schema 2 backup import (capability `incidents.camera_events`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
pub enum PutCameraEventTopicMapping {
    /// Maps the topic directly to a kind (`motion`, `person`, `vehicle`, `line_crossing`, `intrusion`, or `ignore`).
    Kind(String),
    /// Maps the topic to a kind while also naming the `SimpleItem` property that carries the on/off state.
    Rule(PutCameraEventTopicRule),
}

/// Strict optional camera-events topic overrides in a schema 2 backup import (capability `incidents.camera_events`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PutCameraEventsConfig {
    /// Additional or overridden ONVIF topic overrides, keyed by topic name (with or without namespace prefix).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub topics: std::collections::BTreeMap<String, PutCameraEventTopicMapping>,
}

/// Portable schema-versioned TOML configuration document.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Backup {
    /// Format version: 0, or 1 when asked for with GET /configuration?schema=1 (capability camera.states), which adds
    /// `state` to each camera entry, or 2 with GET /configuration?schema=2 (capabilities viewing.v1 and camera.order),
    /// which is schema 1 with `viewing` and `camera_order`.
    pub schema_version: u8,
    /// Complete policy.
    pub defaults: Profiles<Vec<ReadSetting>>,
    /// Camera configuration by ID.
    pub cameras: std::collections::BTreeMap<Id, Camera>,
    /// Templates by ID.
    pub templates: std::collections::BTreeMap<Id, Template>,
    /// Locations by ID.
    pub storage: std::collections::BTreeMap<Id, Storage>,
    /// Public vault metadata by ID.
    pub credentials: std::collections::BTreeMap<Id, Credential>,
    /// Analysis zones by ID.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub zones: std::collections::BTreeMap<Id, PutZone>,
    /// Analysis masks by ID.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub masks: std::collections::BTreeMap<Id, PutMask>,
    /// Installation analysis settings when configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis: Option<PutAnalysisSettings>,
    /// Sparse per-camera analysis overrides by camera ID.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub camera_analysis: std::collections::BTreeMap<Id, PutCameraAnalysis>,
    /// Schema 2 only: how events and boxes are shown. Left out, an import keeps the server's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewing: Option<Viewing>,
    /// Schema 2 only: every camera's ID, first to last. Left out, an import keeps the server's order; given, it is
    /// made canonical as PUT /camera-order does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_order: Option<Vec<Id>>,
    /// Schema 2 only: optional camera-events topic overrides (`[camera_events.topics]`, capability
    /// `incidents.camera_events`). Left out, an import keeps the server's overrides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_events: Option<CameraEventsConfig>,
}

/// Strict inputs for a hardware change plan.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PutPlanVideo {
    /// Selected cameras and config versions.
    pub targets: Vec<PutTarget>,
    /// Profile to change.
    pub stream: Profile,
    /// Camera-text plans use main here and review every configured stream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "VideoPlanScope"))]
    pub scope: Option<VideoPlanScope>,
    /// Desired video leaves only.
    pub settings: Vec<Setting>,
}

/// The target of a plan whose verified values are saved as its camera's own after a review
/// (POST /video-plans/{id}/save-own).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SaveOwnVideo {
    /// The target camera, whose `own_save` is `changed_since`.
    pub camera_id: Id,
}

/// Strict configuration import document.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PutBackup {
    /// Format version: 0, or 1 (capability camera.states), whose camera entries may carry `state` (active, hidden or
    /// disabled) beside `enabled`, or 2 (capabilities viewing.v1 and camera.order), which is schema 1 with the
    /// optional `viewing` and `camera_order`.
    pub schema_version: u8,
    /// Complete policy.
    pub defaults: PutProfiles<Vec<Setting>>,
    /// Camera configuration by ID.
    pub cameras: std::collections::BTreeMap<Id, PutCamera>,
    /// Templates by ID.
    pub templates: std::collections::BTreeMap<Id, PutTemplate>,
    /// Locations by ID.
    pub storage: std::collections::BTreeMap<Id, PutStorage>,
    /// Public vault metadata by ID.
    pub credentials: std::collections::BTreeMap<Id, BackupCredential>,
    /// Analysis zones by ID.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub zones: std::collections::BTreeMap<Id, PutZone>,
    /// Analysis masks by ID.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub masks: std::collections::BTreeMap<Id, PutMask>,
    /// Installation analysis settings when configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis: Option<PutAnalysisSettings>,
    /// Sparse per-camera analysis overrides by camera ID.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub camera_analysis: std::collections::BTreeMap<Id, PutCameraAnalysis>,
    /// Schema 2 only: how events and boxes are shown. Left out, an import keeps the server's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewing: Option<PutViewing>,
    /// Schema 2 only: every camera's ID, first to last. Left out, an import keeps the server's order; given, it is
    /// made canonical as PUT /camera-order does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_order: Option<Vec<Id>>,
    /// Schema 2 only: optional camera-events topic overrides (`[camera_events.topics]`, capability
    /// `incidents.camera_events`). Left out, an import keeps the server's overrides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_events: Option<PutCameraEventsConfig>,
    /// Schema 2 only: which events are copied elsewhere (capability backup.v1). Left out, an import keeps the server's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<BackupSettings>,
    /// Schema 2 only: the places copies go to, by ID (capability backup.v1). Left out, an import keeps the server's; given,
    /// it is the whole list. Their folders are looked at once copying starts, not by the import.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_places: Option<std::collections::BTreeMap<Id, BackupPlace>>,
}

/// Query parameters for GET /zones and GET /masks.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CameraItemsQuery {
    /// Optional camera ID to filter results to one camera.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_id: Option<Id>,
    /// Items requested per page, 1 to 200, default 50.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(range(min = 1, max = 200)))]
    pub limit: Option<u16>,
    /// Opaque continuation of the same request, including its authorization view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// One vertex of a zone or mask polygon, in fractions in [0, 1] of the displayed picture with top-left origin.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Point {
    /// Horizontal fraction in [0, 1] from the left edge of the displayed picture.
    #[cfg_attr(feature = "schema", schemars(range(min = 0.0, max = 1.0)))]
    pub x: f64,
    /// Vertical fraction in [0, 1] from the top edge of the displayed picture.
    #[cfg_attr(feature = "schema", schemars(range(min = 0.0, max = 1.0)))]
    pub y: f64,
}

/// Named camera polygon that labels tracks and incidents.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Zone {
    /// Camera this zone belongs to.
    pub camera_id: Id,
    /// Zone name, 1 to 64 characters, unique per camera.
    #[cfg_attr(feature = "schema", schemars(length(min = 1, max = 64)))]
    pub name: String,
    /// Polygon vertices: 3 to 64 points {x, y} once a closing point equal to the first and consecutive repeats are dropped, as the server stores it, fractions in [0, 1] of the displayed picture, top-left origin, no self-intersection, area at least 0.0001.
    #[cfg_attr(feature = "schema", schemars(length(min = 3, max = 64)))]
    pub polygon: Vec<Point>,
    /// Top-level class codes the zone labels, with their kinds (vehicle covers riders too); empty means all.
    #[serde(default)]
    pub classes: Vec<u16>,
    /// Whether this zone is watched for left objects and removed objects (capability incidents.left_objects). Default: false.
    #[serde(default)]
    pub left_objects: bool,
}

/// Analysis stages excluded by a mask polygon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum MaskAppliesTo {
    /// Exclude masked pixels from motion detection only.
    Motion,
    /// Exclude masked pixels from both motion detection and object detection.
    MotionAndDetection,
}

/// Named camera polygon that excludes pixels from analysis.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Mask {
    /// Camera this mask belongs to.
    pub camera_id: Id,
    /// Mask name, 1 to 64 characters, unique per camera.
    #[cfg_attr(feature = "schema", schemars(length(min = 1, max = 64)))]
    pub name: String,
    /// Polygon vertices: 3 to 64 points {x, y} once a closing point equal to the first and consecutive repeats are dropped, as the server stores it, fractions in [0, 1] of the displayed picture, top-left origin, no self-intersection, area at least 0.0001.
    #[cfg_attr(feature = "schema", schemars(length(min = 3, max = 64)))]
    pub polygon: Vec<Point>,
    /// Stages to which this mask applies: motion or motion_and_detection.
    pub applies_to: MaskAppliesTo,
}

/// Where the object detector runs. A Linux server keeps the value and finds out itself (`analysis.detector_place`). A machine without a Neural Engine runs it on the GPU whatever this says, and so does
/// any for a model that has no Neural Engine package.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Compute {
    /// The GPU, by choice.
    Gpu,
    /// The Neural Engine: the default. `all`, which let Core ML choose, is still read as this and never sent.
    #[serde(alias = "all")]
    Ane,
}

/// Written out because the schema has one value more than the type: older servers send `all`, so a client made from the
/// schema must be able to read it.
#[cfg(feature = "schema")]
impl schemars::JsonSchema for Compute {
    fn schema_name() -> String {
        "Compute".to_owned()
    }

    fn json_schema(_gen: &mut schemars::r#gen::SchemaGenerator) -> schemars::schema::Schema {
        let mut schema = schemars::schema::SchemaObject {
            instance_type: Some(schemars::schema::InstanceType::String.into()),
            enum_values: Some(vec!["gpu".into(), "ane".into(), "all".into()]),
            ..Default::default()
        };
        schema.metadata().description = Some(
            "Where the object detector runs: gpu, or ane, the Neural Engine and the default. all, which let Core ML choose, comes only from older servers; read it as ane. A server takes it as ane and never sends it. A machine without a Neural Engine runs the detector on the GPU whatever this says, and so does any for a model that has no Neural Engine package.".to_owned(),
        );
        schema.into()
    }
}

/// Read-only metadata for one detector model installed on the server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct InstalledModel {
    /// Model name.
    pub name: String,
    /// Model version.
    pub version: String,
    /// Detector architecture family.
    pub family: String,
    /// Square input edge length in pixels.
    pub input: Uint,
    /// Model licence identifier.
    pub licence: String,
    /// SHA-256 hash of the installed model package.
    pub package_sha256: String,
    /// The model this is a package of, such as `rf-detr-medium` for both `rf-detr-medium` and `rf-detr-medium-ane`. A
    /// client offers one entry for each: the packages of one model differ in what they run on or in version, and the
    /// server runs the right one for `detector.compute` whichever `detector.model` names. Null from older servers.
    #[serde(default)]
    pub model: Option<String>,
}

/// Selected detector model and compute backend.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DetectorSetting {
    /// Selected detector model as `name@version`, or null when unset. Any installed package of a model selects the model.
    pub model: Option<String>,
    /// Where it runs: ane (the Neural Engine, the default) or gpu; all is taken as ane.
    pub compute: Compute,
}

/// Every per-camera analysis value, with its default.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CameraAnalysisValues {
    /// Whether analysis is enabled for this camera. Default: true.
    pub enabled: bool,
    /// Stream analysed: `sub` or `main`. Default: `sub`.
    pub source: String,
    /// Detector schedule name: one of `gate`, `gate-floor-1`, `steady-1`, `steady-2`, `steady-1-gate`, `steady-2-gate`, or `always-10`. Default: `steady-1`.
    pub schedule: String,
    /// Displayed picture aspect ratio as `W:H` with both integers in 1..=64, or null for `16:9`. Default: null (`16:9`).
    pub display_aspect: Option<String>,
    /// Whether to mask burned-in camera overlays before analysis. Default: true.
    pub mask_overlays: bool,
    /// Overlay coordinate view mapping across streams: `same` or `separate`. Default: `same`.
    pub overlay_view: String,
    /// Whether motion-only incidents trigger incident recording. Default: false.
    pub motion_records: bool,
    /// Which recognised things start a recording on streams that record around events: null for anything recognised,
    /// or a list of class codes from `/info.classes` (top-level classes and species, never 0), a top-level class
    /// covering its species, with no repeats and at most 32 codes; an empty list for nothing recognised. It may also
    /// hold `parent × 100` for a class with species (100, 200 and 300; 300 is Other animals): that class with no species of its own, a
    /// detection labelled plain animal and none of the species. A top-level class listed beside one of its species or
    /// its `parent × 100` is stored with those dropped (`[3, 302]` is stored `[3]`). Plain motion
    /// follows `motion_records` whatever it says. Default: null. Read with capability analysis.record_classes, where
    /// a value stored before it is null; written only by a PUT with `?fields=record_classes`, and kept by any other.
    #[serde(default)]
    #[cfg_attr(feature = "schema", schemars(length(max = 32)))]
    pub record_classes: Option<Vec<u16>>,
    /// Whether motion-only incidents trigger notifications. Default: false.
    pub motion_notifies: bool,
    /// IoU threshold in [0.5, 1] for suppressing duplicate boxes of the same parent class. Default: 0.7.
    #[cfg_attr(feature = "schema", schemars(range(min = 0.5, max = 1.0)))]
    pub duplicate_iou: f64,
    /// Containment fraction threshold in [0.5, 1] for suppressing nested duplicate boxes. Default: 0.9.
    #[cfg_attr(feature = "schema", schemars(range(min = 0.5, max = 1.0)))]
    pub duplicate_contained: f64,
    /// Lowest detector score in [0.1, 0.9] a detection needs to be used at all; detections scoring below it are
    /// ignored. The detector's own floor is 0.1, so a lower value would change nothing. Must not exceed
    /// `strong_confidence`. Default: 0.15. A value stored before it existed reads as the default, and a PUT /analysis
    /// or import that leaves it out of the defaults keeps the server's.
    #[serde(default = "default_min_confidence")]
    #[cfg_attr(feature = "schema", schemars(range(min = 0.1, max = 0.9)))]
    pub min_confidence: f64,
    /// Detector score in [0.15, 0.95] at which a detection counts as a strong hit; a box starts only after three
    /// strong hits. Must be at least `min_confidence`. Default: 0.35. A value stored before it existed reads as the
    /// default, and a PUT /analysis or import that leaves it out of the defaults keeps the server's.
    #[serde(default = "default_strong_confidence")]
    #[cfg_attr(feature = "schema", schemars(range(min = 0.15, max = 0.95)))]
    pub strong_confidence: f64,
    /// Close-up looks at the main stream in each detector run, 0 to 4, besides the whole picture: each is a 640×640 part
    /// of the picture at full resolution, for small and distant things the scaled picture is too coarse for. Above 0 the
    /// main stream is analysed whatever `source` says (a camera without one is analysed on its sub stream, with no
    /// close-up looks). Each is one more detector run, so 4 makes a camera cost up to five times the detector work, and
    /// the main stream is decoded instead of the sub stream; when the detector falls behind they are left out first.
    /// Default: 0. A value stored before it existed reads as the default, and a PUT /analysis or import that leaves it
    /// out of the defaults keeps the server's.
    #[serde(default)]
    #[cfg_attr(feature = "schema", schemars(range(max = 4)))]
    pub detail_tiles: u8,
    /// Who detects people, animals and vehicles on this camera (capability `analysis.camera_detection`): `spywake`, this
    /// server's own detector, or `camera`, the camera itself, whose boxes are taken from its ONVIF metadata stream in the
    /// detector's place. Everything after that is the same: masks, zones, events, alerts and pictures. With `camera`,
    /// `schedule` and `detail_tiles` mean nothing, the detector is never used in the camera's place, and `camera_detection`
    /// in its health says how it goes. Default: `spywake`. A value stored before it existed reads as the default, and a PUT
    /// /analysis or import that leaves it out of the defaults keeps the server's.
    #[serde(default = "default_detected_by")]
    pub detected_by: String,
    /// Whether preview pictures (stills) are stored for this camera; off stores none at all. Default: true.
    pub preview: bool,
    /// Microseconds between stills while the camera is quiet: 5, 10, 30 or 60 seconds (while something happens it is
    /// every 2 seconds, fixed). Default: 10 seconds. Read with capability analysis.preview; written only by a PUT with
    /// `?fields=preview`, and kept by any other.
    #[serde(default = "default_preview_every_us")]
    pub preview_every_us: Uint,
}

/// The stills cadences a camera may have (`preview_every_us`), in microseconds: every 5, 10, 30 or 60 seconds.
pub const PREVIEW_EVERY_US: [u64; 4] = [5_000_000, 10_000_000, 30_000_000, 60_000_000];
/// The most class codes `record_classes` may list.
pub const MAX_RECORD_CLASSES: usize = 32;
/// The stills cadence of a server that has not been given one: every 10 seconds, as before it could be set.
pub const DEFAULT_PREVIEW_EVERY_US: Uint = Uint::exact(10_000_000);
/// The space preview packs may use of a server that has not been given a cap: 20 GB, as before it could be set.
pub const DEFAULT_PREVIEW_MAX_BYTES: Uint = Uint::exact(20_000_000_000);
/// The least `preview_max_bytes` may be: 1 GB.
pub const MIN_PREVIEW_MAX_BYTES: u64 = 1_000_000_000;
/// The space timed stills packs may use of a server that has not been given a cap: 100 GB.
pub const DEFAULT_TIMED_STILLS_MAX_BYTES: Uint = Uint::exact(100_000_000_000);
/// The least `timed_stills_max_bytes` may be: 10 GB.
pub const MIN_TIMED_STILLS_MAX_BYTES: u64 = 10_000_000_000;

/// The least `min_confidence` may be: the detector's own floor.
pub const MIN_MIN_CONFIDENCE: f64 = 0.1;
/// The most `min_confidence` may be.
pub const MAX_MIN_CONFIDENCE: f64 = 0.9;
/// The least `strong_confidence` may be.
pub const MIN_STRONG_CONFIDENCE: f64 = 0.15;
/// The most `strong_confidence` may be.
pub const MAX_STRONG_CONFIDENCE: f64 = 0.95;
/// The `min_confidence` of a camera that has not been given one (the tracker's own default, which the server checks).
pub const DEFAULT_MIN_CONFIDENCE: f64 = 0.15;
/// The `strong_confidence` of a camera that has not been given one (the tracker's own default, which the server checks).
pub const DEFAULT_STRONG_CONFIDENCE: f64 = 0.35;

/// The most `detail_tiles` may be.
pub const MAX_DETAIL_TILES: u8 = 4;

/// `detected_by`: this server's own detector.
pub const BY_SPYWAKE: &str = "spywake";
/// `detected_by`: the camera itself.
pub const BY_CAMERA: &str = "camera";
/// What `detected_by` may be.
pub const DETECTED_BY: [&str; 2] = [BY_SPYWAKE, BY_CAMERA];

fn default_detected_by() -> String {
    BY_SPYWAKE.into()
}

fn default_min_confidence() -> f64 {
    DEFAULT_MIN_CONFIDENCE
}

fn default_strong_confidence() -> f64 {
    DEFAULT_STRONG_CONFIDENCE
}

fn default_preview_every_us() -> Uint {
    DEFAULT_PREVIEW_EVERY_US
}

fn default_preview_max_bytes() -> Uint {
    DEFAULT_PREVIEW_MAX_BYTES
}

fn default_timed_stills_max_bytes() -> Uint {
    DEFAULT_TIMED_STILLS_MAX_BYTES
}

/// Search in words and Find similar on this server (capability incidents.search).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SearchSetting {
    /// Whether events' pictures are gone through so that they can be searched. Default: true, but false on a Mac without a
    /// Neural Engine. While it is false nothing new is gone through and nothing can be searched; what was done is kept.
    pub enabled: bool,
}

impl Default for SearchSetting {
    fn default() -> Self {
        Self { enabled: true }
    }
}

impl Default for CameraAnalysisValues {
    fn default() -> Self {
        Self {
            enabled: true,
            source: "sub".into(),
            schedule: "steady-1".into(),
            display_aspect: None,
            mask_overlays: true,
            overlay_view: "same".into(),
            motion_records: false,
            record_classes: None,
            motion_notifies: false,
            duplicate_iou: 0.7,
            duplicate_contained: 0.9,
            min_confidence: DEFAULT_MIN_CONFIDENCE,
            strong_confidence: DEFAULT_STRONG_CONFIDENCE,
            detail_tiles: 0,
            detected_by: default_detected_by(),
            preview: true,
            preview_every_us: DEFAULT_PREVIEW_EVERY_US,
        }
    }
}

/// Installation analysis settings, installed models and default per-camera settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AnalysisSettings {
    /// Selected detector model and compute backend.
    pub detector: DetectorSetting,
    /// Installed models with licence and package hash (read-only).
    #[serde(default)]
    pub models: Vec<InstalledModel>,
    /// Default camera analysis settings.
    pub defaults: CameraAnalysisValues,
    /// The most space preview packs (stills) may use over every camera, in bytes: at least 1,000,000,000. Default:
    /// 20,000,000,000. A new value takes effect at the next upkeep pass; open packs may exceed it briefly. Read with
    /// capability analysis.preview; written only by a PUT with `?fields=preview`, and kept by any other.
    #[serde(default = "default_preview_max_bytes")]
    pub preview_max_bytes: Uint,
    /// The most space full-size timed stills may use over every camera, in bytes: at least 10,000,000,000. Default:
    /// 100,000,000,000. A new value takes effect at the next upkeep pass; open packs may exceed it briefly. Read with
    /// capability stills.timed; written only by a PUT with `?fields=timed_stills`, and kept by any other.
    #[serde(default = "default_timed_stills_max_bytes")]
    pub timed_stills_max_bytes: Uint,
    /// Search in words and Find similar. Written only by a PUT with `?fields=search`, and kept by any other. A server that
    /// can't search has the setting too: `search` in /status says whether it means anything there.
    #[serde(default)]
    pub search: SearchSetting,
}

/// Sparse per-camera overrides of the camera analysis settings, keyed by field name. The camera is
/// the item's id (the mirror entry's `id`, the backup map's key), so the value carries no
/// `camera_id`; the same flat map is stored, mirrored, backed up and returned by
/// GET /cameras/{id}/analysis.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CameraAnalysis(pub std::collections::BTreeMap<String, serde_json::Value>);

#[cfg(feature = "schema")]
impl schemars::JsonSchema for CameraAnalysis {
    fn schema_name() -> String {
        "CameraAnalysis".to_owned()
    }

    fn json_schema(_gen: &mut schemars::r#gen::SchemaGenerator) -> schemars::schema::Schema {
        let mut object = schemars::schema::SchemaObject {
            instance_type: Some(schemars::schema::InstanceType::Object.into()),
            ..Default::default()
        };
        object.metadata().description = Some(
            "Sparse per-camera overrides of the camera analysis settings, keyed by field name. The camera is the item's id (the mirror entry's `id`, the backup map's key), so the value carries no `camera_id`; the same flat map is stored, mirrored, backed up and returned by GET /cameras/{id}/analysis.".to_owned(),
        );
        object.object().additional_properties =
            Some(Box::new(schemars::schema::Schema::Bool(true)));
        schemars::schema::Schema::Object(object)
    }
}

/// Resolved per-camera analysis settings with each field's provenance (`server` or `camera`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct EffectiveAnalysis {
    /// Camera whose settings were resolved.
    pub camera_id: Id,
    /// Effective per-camera analysis values.
    pub values: CameraAnalysisValues,
    /// Source of each field by name: `server` or `camera`.
    pub sources: std::collections::BTreeMap<String, String>,
    /// Version of the `/analysis` item the server's values came from, for If-Match on PUT /analysis.
    pub analysis_version: Version,
    /// Version of the camera's analysis item the camera's own values came from, for If-Match on PUT
    /// /cameras/{id}/analysis.
    pub camera_analysis_version: Version,
}

/// Create or replace an analysis zone.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PutZone {
    /// Camera this zone belongs to.
    pub camera_id: Id,
    /// Zone name, 1 to 64 characters, unique per camera.
    #[cfg_attr(feature = "schema", schemars(length(min = 1, max = 64)))]
    pub name: String,
    /// Polygon vertices: 3 to 64 points {x, y} once a closing point equal to the first and consecutive repeats are dropped, as the server stores it, fractions in [0, 1] of the displayed picture, top-left origin, no self-intersection, area at least 0.0001.
    #[cfg_attr(feature = "schema", schemars(length(min = 3, max = 64)))]
    pub polygon: Vec<Point>,
    /// Top-level class codes the zone labels, with their kinds (vehicle covers riders too); empty means all.
    #[serde(default)]
    pub classes: Vec<u16>,
    /// Whether this zone is watched for left objects and removed objects (capability incidents.left_objects). Default: false.
    #[serde(default)]
    pub left_objects: bool,
}

/// Create or replace an analysis mask.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PutMask {
    /// Camera this mask belongs to.
    pub camera_id: Id,
    /// Mask name, 1 to 64 characters, unique per camera.
    #[cfg_attr(feature = "schema", schemars(length(min = 1, max = 64)))]
    pub name: String,
    /// Polygon vertices: 3 to 64 points {x, y} once a closing point equal to the first and consecutive repeats are dropped, as the server stores it, fractions in [0, 1] of the displayed picture, top-left origin, no self-intersection, area at least 0.0001.
    #[cfg_attr(feature = "schema", schemars(length(min = 3, max = 64)))]
    pub polygon: Vec<Point>,
    /// Stages to which this mask applies: motion or motion_and_detection.
    pub applies_to: MaskAppliesTo,
}

/// Replace installation analysis settings. Installed models are read-only and come from the server.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PutAnalysisSettings {
    /// Selected detector model and compute backend.
    pub detector: DetectorSetting,
    /// Default camera analysis settings. Its `preview_every_us` is written only with `?fields=preview`, which then
    /// requires it; without, it is ignored and kept.
    pub defaults: CameraAnalysisValues,
    /// The stills space cap in bytes (capability analysis.preview): written only with `?fields=preview`, which then
    /// requires it as a number (`null` is malformed); without, it is ignored and kept. In a backup, schema 2 only, and
    /// kept when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Uint"))]
    pub preview_max_bytes: Option<Uint>,
    /// The timed stills space cap in bytes (capability stills.timed): written only with `?fields=timed_stills`, which
    /// then requires it as a number (`null` is malformed); without, it is ignored and kept. In a backup, schema 2 only,
    /// and kept when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Uint"))]
    pub timed_stills_max_bytes: Option<Uint>,
    /// Search in words and Find similar: written only with `?fields=search`, which then requires it (`null` is
    /// malformed); without, it is ignored and kept. In a backup, schema 2 only, and kept when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "SearchSetting"))]
    pub search: Option<SearchSetting>,
}

/// Query parameters of PUT /analysis and PUT /cameras/{id}/analysis.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AnalysisWriteQuery {
    /// The fields a PUT writes that a client must ask for, separated by commas. `preview` (capability analysis.preview)
    /// writes the stills fields: `preview_max_bytes` and the defaults' `preview_every_us` on PUT /analysis, both then
    /// required, and the camera's `preview_every_us` on PUT /cameras/{id}/analysis, where leaving it out removes the
    /// camera's own value. `record_classes` (capability analysis.record_classes) writes `record_classes` likewise: the
    /// defaults' on PUT /analysis, then required (null or a list), and the camera's, where leaving it out removes the
    /// camera's own value. `timed_stills` (capability stills.timed) writes `timed_stills_max_bytes` on PUT /analysis,
    /// then required as a whole number. `search` writes `search` on PUT /analysis, then required. Without them those fields are ignored when sent and keep their values. Any
    /// other value is malformed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<String>,
}

/// Request body of PUT /cameras/{id}/analysis: a flat map of overridden values by field name,
/// replacing the camera's override set. Unknown keys are checked during validation rather than
/// deserialization.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PutCameraAnalysis(pub std::collections::BTreeMap<String, serde_json::Value>);

#[cfg(feature = "schema")]
impl schemars::JsonSchema for PutCameraAnalysis {
    fn schema_name() -> String {
        "PutCameraAnalysis".to_owned()
    }

    fn json_schema(_gen: &mut schemars::r#gen::SchemaGenerator) -> schemars::schema::Schema {
        let mut object = schemars::schema::SchemaObject {
            instance_type: Some(schemars::schema::InstanceType::Object.into()),
            ..Default::default()
        };
        object.metadata().description = Some(
            "Request body of PUT /cameras/{id}/analysis: a flat map of overridden values by field name, replacing the camera's override set. Unknown keys are checked during validation rather than deserialization.".to_owned(),
        );
        object.object().additional_properties =
            Some(Box::new(schemars::schema::Schema::Bool(true)));
        schemars::schema::Schema::Object(object)
    }
}

/// One field in the hardware plan for a camera and profile.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FieldPreview {
    /// Desired key and value.
    pub requested: ReadSetting,
    /// Pre-change read-back if available.
    pub current: Option<ReadSetting>,
    /// Whether the driver can apply this particular value.
    pub supported: bool,
}
