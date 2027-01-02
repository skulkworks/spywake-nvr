use crate::*;
use serde::{Deserialize, Serialize};

/// How the server uses a camera's own ONVIF events (capability `incidents.camera_events`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CameraEventsMode {
    /// Do not subscribe to the camera's events (default).
    #[default]
    Off,
    /// Subscribe and count received topics and item states in diagnostics without creating incidents or sending cadence hints.
    Observe,
    /// Subscribe and record mapped events as `camera` incidents.
    Incidents,
    /// Subscribe, record mapped events as `camera` incidents, and pass each event to analysis cadence as a wake hint.
    Hint,
}

impl CameraEventsMode {
    /// Wire and storage representation of this mode.
    pub fn as_str(&self) -> &'static str {
        match self {
            CameraEventsMode::Off => "off",
            CameraEventsMode::Observe => "observe",
            CameraEventsMode::Incidents => "incidents",
            CameraEventsMode::Hint => "hint",
        }
    }

    /// Parses the wire representation of a mode.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "off" => Some(CameraEventsMode::Off),
            "observe" => Some(CameraEventsMode::Observe),
            "incidents" => Some(CameraEventsMode::Incidents),
            "hint" => Some(CameraEventsMode::Hint),
            _ => None,
        }
    }
}

/// Current state of a camera's ONVIF PullPoint event subscription (capability `incidents.camera_events`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CameraEventsHealthState {
    /// Subscription is disabled (`camera_events` is `off` or the camera is disabled).
    #[default]
    Off,
    /// Subscription is active and pulling events.
    Ok,
    /// Camera does not offer an ONVIF PullPoint event service (or has no management endpoint).
    NotSupported,
    /// Camera refused the configured login; the server will not retry until the login or setting changes.
    AuthFailed,
    /// Last attempt failed with a transient error; retrying with backoff.
    Retrying,
}

/// Published ONVIF event subscription health for one camera (capability `incidents.camera_events`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CameraEventsHealth {
    /// Subscription state.
    pub state: CameraEventsHealthState,
    /// Short machine-readable kind of the last error, when any; never contains an address or login.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// A camera's own detection (capability `analysis.camera_detection`): whether it offers any, and how it goes while the
/// camera's `detected_by` is `camera`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CameraDetectionHealth {
    /// Whether the camera lists a metadata stream; null while that isn't known: with `detected_by` on
    /// `spywake` the camera isn't asked, and only what the recorded streams were told counts.
    pub offered: Option<bool>,
    /// `off`, not used; `no_video`, waiting for the camera's video; `connecting`; `connected` (cameras are silent while
    /// nothing happens, so whether it detects anything is told by `last_detection_us` alone); `not_offered`; `refused`, it turned the connection down; `login_refused`; or `lost`, the
    /// connection broke and is tried again. A client takes any other as `connecting`.
    pub state: String,
    /// When the camera last sent something it had detected that the server has a class for; null when it never has. Many
    /// cameras offer a metadata stream and send only events or movement on it, so until this is set nothing says that the
    /// camera detects anything. Known only of a camera that was set to detect by itself.
    #[serde(default)]
    pub last_detection_us: Option<TimeUs>,
    /// How many things the camera has seen that the server has no class for, and left out, since the camera was connected
    /// to first.
    pub unknown: Uint,
}

/// What is taken of a camera's sound (capability `media.sound`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SoundMode {
    /// Nothing: the camera isn't asked for it.
    Off,
    /// Heard live by those who may, and never stored (default).
    #[default]
    Live,
    /// Heard live and recorded with the pictures (capability `media.sound.recorded`). A camera added now starts with it.
    Recorded,
}

impl SoundMode {
    /// Wire and storage representation.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Live => "live",
            Self::Recorded => "recorded",
        }
    }

    /// Parses the wire representation.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "off" => Some(Self::Off),
            "live" => Some(Self::Live),
            "recorded" => Some(Self::Recorded),
            _ => None,
        }
    }
}

/// A stream's sound (capability `media.sound`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct StreamSound {
    /// What became of it, an open string: `off` (not wanted, so not taken), `waiting` (taken, nothing received yet),
    /// `ok` (arriving), `none` (the camera offers none), `unsupported` (in a format that isn't taken), `refused` (the
    /// camera refused it, or its video broke with it, and the stream goes on without) or `unknown` (the camera hasn't
    /// been reached).
    pub state: String,
    /// The format the camera offers, by a name to show (`AAC`, `G.711`, `Opus`, `G.726`, ...), also while it isn't
    /// taken; null when it offers none or hasn't been reached.
    pub offered: Option<String>,
    /// Samples a second.
    pub rate: Option<u32>,
    /// Channels.
    pub channels: Option<u8>,
}

/// A camera's own sound settings, each from 0 to 100 (capability `cameras.sound_levels`). The camera holds them: GET
/// /cameras/{id}/sound-levels reads them from it, without those it doesn't have. A PUT names exactly one, and is
/// answered with that one as the camera has it then, which may differ from what was asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SoundLevels {
    /// How loud its microphone is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(range(max = 100)))]
    pub microphone: Option<u8>,
    /// How much noise it takes out of its microphone's sound; 0 is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(range(max = 100)))]
    pub noise_reduction: Option<u8>,
    /// How loud its speaker is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(range(max = 100)))]
    pub speaker: Option<u8>,
}

/// Editable camera configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Camera {
    /// Whether this camera uses the Viewing text defaults. Present on servers that support this setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_overlays_follow_defaults: Option<bool>,
    /// This camera's own ordered text overlays, including an empty list to hide text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_overlays: Option<Vec<TextOverlay>>,
    /// Display name.
    pub name: String,
    /// Enable ingest. Always equals `state != disabled` on a server with capability camera.states.
    pub enabled: bool,
    /// Active, hidden or disabled (capability camera.states). Present in every camera read from a server with the
    /// capability, and in a schema 1 configuration backup; absent from a schema 0 backup and from older servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<CameraState>,
    /// How the server uses this camera's ONVIF events (capability `incidents.camera_events`): `off`, `observe`,
    /// `incidents` or `hint`. Present in camera reads from a server with the capability and in schema 2 backups; absent
    /// from schema 0 and 1 backups and from older servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_events: Option<CameraEventsMode>,
    /// What is taken of the camera's sound (capability `media.sound`), an open string: `live` or `off`.
    /// Always present in a camera read from a server with the capability; absent from older servers, which take none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound: Option<String>,
    /// Whether the camera may be talked through where it has a speaker (capability `camera.talk`), an open string: `on` or
    /// `off`. Always present in a camera read from a server with the capability.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
    /// Optional policy template.
    pub template_id: Option<Id>,
    /// Optional vault credential.
    pub credential_id: Option<Id>,
    /// Device management endpoint when configured.
    pub management: Option<Management>,
    /// Credential-free RTSP endpoint per profile.
    pub endpoints: Profiles<Option<String>>,
    /// Sparse per-profile overrides.
    pub settings: Profiles<Vec<ReadSetting>>,
}

/// Camera fields visible to a permitted viewer.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Catalog {
    /// Effective ordered camera text overlays, including an empty list to hide text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_overlays: Option<Vec<TextOverlay>>,
    /// Display name.
    pub name: String,
    /// Kept for older clients: true only for a camera removed under the rule before capability camera.states, until
    /// that server's first start with the capability removes it.
    #[serde(default)]
    pub retired: bool,
    /// Whether ingest is enabled: `state != disabled`.
    pub enabled: bool,
    /// Active, hidden or disabled (capability camera.states); an older server sends none, read as active.
    #[serde(default)]
    pub state: CameraState,
    /// What is taken of the camera's sound, to be heard live by those whose grant says `sound` (capability
    /// `media.sound`), an open string as in the camera itself. Whether the camera has any is in its health.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound: Option<String>,
    /// Whether the camera can be talked through now, by those whose grant says `talk` (capability `camera.talk`): it has a
    /// speaker, and its `speaker` is on. Absent from older servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub talk: Option<bool>,
}

/// Current supervisor state.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum StreamState {
    /// Disabled in configuration.
    Disabled,
    /// Opening a stream.
    Connecting,
    /// Receiving usable pictures.
    Live,
    /// No recent picture: a brief gap (with capability health.offline, under 10 s or with no failed reconnect yet).
    Stalled,
    /// Camera refused a session.
    Refused,
    /// Credential rejected.
    AuthFailed,
    /// Unsupported codec or frame order.
    Unsupported,
    /// Disconnected: with capability health.offline, no picture for 10 s or more while a reconnect has failed, kept
    /// through the attempts after it until a picture arrives; `offline_reason` says why the last attempt failed.
    Offline,
}

/// Values observed from the bitstream.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Probe {
    /// Observed codec name, including names this client cannot decode.
    pub codec: Option<String>,
    /// Coded width in pixels.
    pub width: Option<u16>,
    /// Coded height in pixels.
    pub height: Option<u16>,
    /// Observed frames per second.
    pub fps: Option<f64>,
    /// Observed bits per second.
    pub bitrate_bps: Option<Uint>,
    /// Median interval between keys.
    pub median_key_interval_us: Option<Uint>,
    /// Longest observed interval.
    pub longest_key_interval_us: Option<Uint>,
    /// Largest observed key picture.
    pub largest_key_bytes: Option<Uint>,
}

/// Current stream state and observations.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct StreamHealth {
    /// Supervisor state.
    pub state: StreamState,
    /// Whether this profile is currently recording.
    #[serde(default)]
    pub recording: bool,
    /// Beginning of current state.
    pub since_us: TimeUs,
    /// Last observed presentation time.
    pub last_picture_us: Option<TimeUs>,
    /// Reconnect attempts since server start.
    pub reconnects: Uint,
    /// Age of newest key.
    pub key_age_us: Option<Uint>,
    /// Measurements from this source.
    pub probe: Probe,
    /// Read-back of supported video settings.
    pub current_video: Vec<ReadSetting>,
    /// Encoder resolutions offered for this profile.
    #[serde(default)]
    pub offered_sizes: Vec<Size>,
    /// Detected camera clock or title rectangles for motion masks.
    #[serde(default)]
    pub osd_rects: Vec<OsdRect>,
    /// Observed response to a keyframe request, null when untested.
    pub accepts_key_request: Option<bool>,
    /// Machine-readable warnings.
    pub warnings: Vec<String>,
    /// Capability health.offline: while `state` is offline, why the last attempt to reach the stream failed, as an
    /// open string: `unreachable` (no route, or the name did not resolve), `refused` (the address answered but refused
    /// the connection), `timed_out` (no answer, or no picture, within the deadline) or `dropped` (the camera closed the
    /// connection after it was made). Null in every other state, when not known, and from older servers.
    #[serde(default)]
    pub offline_reason: Option<String>,
    /// The stream's sound (capability `media.sound`); absent from older servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound: Option<StreamSound>,
}

/// The detector can't keep up with every camera, so each is looked at less often until it can.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SlowedDetection {
    /// When it began.
    pub since_us: TimeUs,
    /// Detector runs a second the cameras would have between them at their full rate.
    pub wanted_per_s: f64,
    /// How many of those they get, always fewer.
    pub managed_per_s: f64,
}

/// What the object detector runs on, or why nothing is detected (capability `analysis.detector_place`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DetectorPlace {
    /// `card`, a graphics card; `processor`; `camera`, the camera itself (its `detected_by` is `camera`); or `none`:
    /// nothing is being detected.
    pub on: String,
    /// The card's or the processor's name, such as `AMD Radeon RX 6500 XT`; null with `none` and `camera`.
    pub name: Option<String>,
    /// In English sentences to show as they are: why it isn't on a graphics card, or why nothing is detected; null with
    /// `card`, and with `camera` while that works.
    pub reason: Option<String>,
}

/// Current analysis health for a camera.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AnalysisHealth {
    /// Analysis state: starting, running, behind (the newest analysed picture is more than 2 s old while video arrives), waiting (no video), paused (analysis disabled for this camera by setting) or failed.
    pub state: String,
    /// Beginning of the current state.
    pub since_us: TimeUs,
    /// Estimated p95 analysis delay in microseconds, or null when unavailable.
    pub delay_p95_us: Option<Uint>,
    /// Observed detector runs per second.
    pub runs_per_s: f64,
    /// Active detector model name and version, or null when none is loaded.
    pub model: Option<String>,
    /// Number of this camera's analysis writes (a batch of a track's samples, or an update to a track, its zone entries or an incident) lost before reaching the database since the server started, under load or after a write fault; 0 means nothing was lost, and a value that grows between updates means analysis data is being lost now.
    pub dropped_writes: Uint,
    /// Set while the detector can't keep up and this camera, like every other, is looked at less often; null otherwise
    /// and from older servers. The figures are from when it was last published.
    #[serde(default)]
    pub slowed: Option<SlowedDetection>,
    /// A package of the same model (name and version) that the server would run instead of `model` but could not load,
    /// such as a newer version; it stays on `model`. Null otherwise and from older servers.
    #[serde(default)]
    pub failed_update: Option<String>,
    /// What the detector runs on, or why nothing is detected, from a server that finds that out itself (capability
    /// `analysis.detector_place`). The same on every camera whose detector is this
    /// server's; one that detects by itself says so here from any server. Left out before a detector was first loaded, and by servers
    /// without the capability.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detector: Option<DetectorPlace>,
}

/// Published health for a camera.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Health {
    /// Camera time minus server time in signed microseconds.
    pub clock_offset_us: Option<ClockOffset>,
    /// Detected ONVIF and driver capabilities.
    pub capabilities: Vec<String>,
    /// Health by profile.
    pub streams: Profiles<StreamHealth>,
    /// Analysis health for this camera, or null when the camera is not analysed.
    #[serde(default)]
    pub analysis: Option<AnalysisHealth>,
    /// Camera-reported ONVIF event subscription health (capability `incidents.camera_events`). Absent from older
    /// servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_events: Option<CameraEventsHealth>,
    /// The camera's own detection (capability `analysis.camera_detection`). Absent from older servers, and for a camera
    /// that isn't being reached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_detection: Option<CameraDetectionHealth>,
    /// The camera's speaker (capability `camera.talk`). Absent from older servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<SpeakerHealth>,
}

/// Stored preview picture timestamps returned by GET /cameras/{id}/pictures.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Pictures {
    /// Times of stored preview pictures in the requested range, ascending.
    pub times_us: Vec<TimeUs>,
}

/// One stored full-size timed still entry returned by GET /cameras/{id}/stills (capability stills.timed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TimedStill {
    /// Server timeline timestamp when the key picture arrived, in Unix microseconds.
    pub time_us: TimeUs,
    /// Image width in pixels.
    pub width: u16,
    /// Image height in pixels.
    pub height: u16,
}

/// Recorded footage of a camera, kept current in the mirror so a timeline needs no polling. A run is a maximal
/// playable interval; an epoch or format change with no missing time does not end one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Footage {
    /// Main stream; null when it has nothing retained and is not recording.
    pub main: Option<StreamFootage>,
    /// Sub stream; null when it has nothing retained and is not recording.
    pub sub: Option<StreamFootage>,
}

/// Recorded footage of one stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct StreamFootage {
    /// Start of the run being recorded now; null when the stream is not recording.
    pub recording_since_us: Option<TimeUs>,
    /// Exclusive end of the newest run that has ended; null if none has.
    pub last_end_us: Option<TimeUs>,
    /// Start of the oldest retained footage. Footage before it is gone; footage up to 15 minutes after it may also be gone.
    pub earliest_us: TimeUs,
    /// Increases when footage already reported changed anywhere other than at its newest or oldest end.
    pub rewrites: Uint,
}

/// What lives at a storage location.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum StoragePurpose {
    /// Recorded camera bytes.
    Footage,
    /// Recording index.
    Index,
    /// Analysis stills: preview pictures and incident snapshots.
    Images,
}

/// Editable storage configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Storage {
    /// Display name.
    pub name: String,
    /// Absolute server path.
    pub directory: String,
    /// Data held at this location.
    pub purpose: StoragePurpose,
    /// Free space to preserve.
    pub reserve_bytes: Uint,
}

/// Measured storage utilization.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Space {
    /// Storage location.
    pub id: Id,
    /// Whether the device is available.
    pub mounted: bool,
    /// Filesystem used bytes.
    pub used_bytes: Option<Uint>,
    /// Filesystem available bytes.
    pub free_bytes: Option<Uint>,
    /// Bytes belonging to footage.
    pub footage_bytes: Option<Uint>,
    /// Measured aggregate write rate.
    pub write_bytes_per_second: Option<f64>,
    /// Estimated retention at this rate.
    pub estimated_days: Option<f64>,
    /// Capability server.settings: the drive (filesystem) this location is on, as an opaque ID that is the same for
    /// every location and data directory on that drive and is not a path: a keyed digest of the drive's identity, which
    /// holds across restarts for a volume with a UUID and otherwise only while the filesystem stays mounted. Read with
    /// the used and free bytes; null while those are unknown, or when the drive has no identity. Absent from older
    /// servers.
    #[serde(default)]
    pub volume_id: Option<String>,
    /// Capability server.settings: footage_bytes may be short of what this footage location holds, or is null for it:
    /// the location isn't connected or couldn't be opened, or its footage check hasn't finished, until which the index
    /// may lack older footage. False for the images location, which holds no footage. Absent from older servers.
    #[serde(default)]
    pub footage_partial: bool,
    /// Capability server.settings: bytes written to this footage location over the last 24 hours, sampled every
    /// second against minute samples of its write counter (so over 24 hours and up to a minute more). Null until that
    /// window is complete: for the first 24 hours after the location was opened, at the server's start, or when it was
    /// added or opened again; and while a gap in the minute samples leaves no sample inside that window. Null for the
    /// images location. Absent from older servers.
    #[serde(default)]
    pub written_24h_bytes: Option<Uint>,
    /// Capability server.settings, the images location only: bytes of the stills and event pictures kept, from the
    /// image store's rows, counted every 10 seconds; null until first counted, and for footage locations. Absent from
    /// older servers.
    #[serde(default)]
    pub images_bytes: Option<Uint>,
    /// Capability refusal_reasons.v1: why this location is not there, while it is not (the reason the storage
    /// component is `degraded` for it); null while it is. Absent from older servers.
    #[serde(default)]
    pub fault: Option<StorageFault>,
}

/// What is wrong with a storage location that is not there (capability refusal_reasons.v1), from the server's last
/// sample.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct StorageFault {
    /// Open string: `not_mounted` (its drive isn't connected, or its folder isn't marked as the location's),
    /// `not_answering` (its drive doesn't answer), `checking` (no look at its drive has answered yet), `full` (it
    /// couldn't be opened: its drive is full), `not_writable` and `io_error` (it couldn't be opened, or a look at it
    /// while open failed: the server may not open or write to it, `not_writable`, or another error, `io_error`), or
    /// `index_not_mounted` (a footage location whose index location's drive isn't connected).
    pub code: String,
    /// When the server first saw this fault, without a break, since it started.
    pub since_us: TimeUs,
}

/// The stills and event pictures kept in the data directory, where they are while no images location is configured
/// (capability server.settings). Counted here, never under a footage location on the same drive.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DataImages {
    /// The data directory holds the image store's marker, as the server's last look found it: it looks every 10
    /// seconds and not before its first look answers.
    pub mounted: bool,
    /// The drive the data directory is on (as [`Space::volume_id`]); null while it isn't mounted.
    pub volume_id: Option<String>,
    /// Filesystem used bytes, measured with the free bytes; null while it isn't mounted.
    pub used_bytes: Option<Uint>,
    /// Filesystem available bytes; null while it isn't mounted.
    pub free_bytes: Option<Uint>,
    /// Bytes of the stills and event pictures kept, from the image store's rows, counted every 10 seconds; null until
    /// first counted.
    pub images_bytes: Option<Uint>,
}

/// Footage one camera keeps, over every footage location (capability server.settings).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RetainedFootage {
    /// Camera.
    pub camera_id: Id,
    /// Bytes of its main stream's footage, from each location's index as committed (read about every second; the
    /// server commits its index about every ten seconds, so this may trail `footage_bytes` by that much).
    pub main_bytes: Uint,
    /// Bytes of its sub stream's footage, likewise.
    pub sub_bytes: Uint,
    /// The figures may be short: a footage location isn't connected or couldn't be opened, or its footage check
    /// hasn't finished (as [`Space::footage_partial`]), or its index's counters haven't been read in the last 3
    /// seconds. A
    /// location that isn't connected is still counted from its index.
    pub partial: bool,
}

/// Timed full-size stills figures for one camera (capability stills.timed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TimedStillsStatus {
    /// Camera.
    pub camera_id: Id,
    /// Number of stored timed stills for this camera, from the image store's rows.
    pub count: Uint,
    /// Bytes of this camera's stored timed stills packs, from the image store's rows.
    pub bytes: Uint,
    /// Timestamp of the newest stored timed still for this camera, in Unix microseconds; null when none.
    pub newest_us: Option<TimeUs>,
    /// Ticks skipped for this camera since server start (no main key picture arrived before the next tick, or the
    /// previous still was still being made).
    pub skipped: Uint,
}

/// Settings only the server's Mac changes, with the CLI or the server's start (capability server.settings): read-only,
/// admin only.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ServerSettings {
    /// The address and port the server is listening on, as bound at its start (`spywake run --listen`, or the stored
    /// listen address).
    pub listen: String,
    /// The HTTPS origin devices use (`spywake run --origin`, or the one made from the listen address).
    pub origin: String,
    /// The direct origin's leaf certificate SHA-256 fingerprint, in uppercase colon-separated hex.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate_sha256: Option<String>,
    /// The data directory, absolute (`spywake --data-dir`).
    pub data_directory: String,
    /// The segment length recording uses, read at the server's start: a change takes effect when it starts again.
    pub segment_us: Uint,
    /// The footage cap (`spywake storage quota`), read from the current configuration at each request, since the CLI
    /// changes it while the server runs; null for none.
    pub quota_bytes: Option<Uint>,
    /// The footage location the cap applies to: the configured footage location whose directory is the default footage
    /// directory; null when there is none.
    pub quota_location_id: Option<Id>,
    /// Email receiver selected for account emails.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_email_channel_id: Option<Id>,
    /// How times of day are written, as in Viewing, where it is changed (PUT /viewing).
    #[serde(default)]
    pub time_format: TimeFormat,
}

/// Remote access name status, available to administrators when remote.access is advertised.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RemoteAccess {
    /// Whether the server uses a spywake.me name.
    pub enabled: bool,
    /// Version of the switch to send in If-Match. GET carries it in the body and PUT also returns X-Resource-Version.
    pub version: Version,
    /// Named HTTPS URL when enabled and registered.
    pub url: Option<String>,
    /// Current certificate state.
    pub certificate: RemoteCertificate,
    /// Certificate expiry in Unix microseconds, when known.
    pub expires_us: Option<TimeUs>,
    /// Whether the name points to the listener’s LAN address. Null while being checked or using outside access.
    pub lan_addresses_reported: Option<bool>,
    /// Why the name currently cannot be enabled, if a prerequisite is missing.
    #[serde(default)]
    pub unavailable_reason: Option<String>,
    /// Whether the server still needs to remove its DNS records after being turned off.
    pub cleanup_pending: bool,
    /// Whether this server has an initial recovery code waiting to be shown once.
    #[serde(default)]
    pub recovery_code_pending: bool,
    /// Whether this server can claim an existing name.
    #[serde(default)]
    pub can_rebind: bool,
    /// Health while the name is enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_health: Option<NameHealth>,
    /// Direct internet access, when supported by this server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outside: Option<OutsideAccess>,
}

/// Health of the spywake.me name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum NameHealth {
    /// First DNS publication or certificate issuance is pending.
    SettingUp,
    /// The address was published and the certificate is current.
    Working,
    /// Renewal is in progress or the certificate will expire within fourteen days.
    RenewingCertificate,
    /// The most recent attempt to publish the address failed.
    NameServiceUnreachable,
    /// Registering the name failed and will be retried.
    RetryingRegistration,
    /// A certificate request failed and will be retried.
    RetryingCertificate,
    /// The certificate has expired.
    CertificateExpired,
}

/// State of the spywake.me certificate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum RemoteCertificate {
    /// Remote access is off.
    Disabled,
    /// Registration or certificate issuance is in progress.
    Pending,
    /// A valid certificate is served.
    Ready,
    /// A renewal attempt failed and the previous certificate is still served.
    RenewalFailed,
    /// The last certificate expired.
    Expired,
    /// No usable certificate was obtained. The server will retry.
    Failed,
}

/// Direct internet access settings and current status.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct OutsideAccess {
    /// Whether direct internet access is enabled.
    pub enabled: bool,
    /// Requested external TCP port.
    pub external_port: u16,
    /// Effective external port, including a different port assigned by the router.
    pub mapped_port: Option<u16>,
    /// Mapping method and current state.
    pub mapping: OutsideMapping,
    /// LAN address and listening port for a manual TCP forward.
    pub forward_to: Option<String>,
    /// Public IPv4 address with the last two octets masked.
    pub public_address: Option<String>,
    /// Router cleanup that is still pending or requires the owner's help.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup_warning: Option<String>,
    /// Most recent public address test for the current address and port.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_test: Option<LastRemoteAccessTest>,
    /// Public HTTPS address using the effective external port, after DNS publication.
    pub url: Option<String>,
}

/// Result of testing the public address from the server.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RemoteAccessTest {
    /// Outcome of the connection and identity check.
    pub result: RemoteAccessTestResult,
    /// A short description without network or certificate details.
    pub detail: String,
}

/// The last automatic or manual public address test.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LastRemoteAccessTest {
    /// Outcome of the connection and identity check.
    pub result: RemoteAccessTestResult,
    /// When the check completed, in Unix microseconds.
    pub at_us: TimeUs,
}

/// What happened when the server tried its public address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum RemoteAccessTestResult {
    /// This process answered and proved its identity.
    Ok,
    /// The connection was refused or the network was unreachable.
    Refused,
    /// The connection or response exceeded the time limit.
    TimedOut,
    /// The TLS certificate could not be verified.
    Certificate,
    /// The peer did not return this process's proof.
    OtherServer,
}

/// Authentication tag for the public address test's nonce.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RemoteAccessEcho {
    /// Base64url HMAC-SHA256 tag without padding.
    pub proof: String,
}

/// Router mapping state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum OutsideMapping {
    /// Outside access is off.
    Disabled,
    /// The server is looking for a router mapping.
    Pending,
    /// A NAT-PMP lease is active.
    NatPmp,
    /// A UPnP lease is active.
    Upnp,
    /// Automatic mapping is unavailable. Forward the port manually.
    Manual,
}

/// Update the name or direct internet access settings. Omitted values keep their current settings.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PutRemoteAccess {
    /// Whether to use the name.
    pub enabled: Option<bool>,
    /// Whether to reach the server directly from the internet.
    pub outside_enabled: Option<bool>,
    /// Requested external TCP port, between 1 and 65535.
    pub external_port: Option<u16>,
}

/// Claim the initial recovery code or replace it with a new one.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RequestRemoteRecoveryCode {
    /// Replace the current code. If false, take the pending code exactly once.
    pub replace: bool,
}

/// Move a name to this server with its one-time recovery code.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RebindRemoteName {
    /// The ten-character ID or its full home HTTPS URL.
    pub name: String,
    /// The code saved on the previous server.
    pub code: String,
}

/// A recovery code delivered once in an uncached write response.
#[derive(Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RemoteRecoveryCode {
    /// Save this code to move the name later.
    pub code: String,
}

/// The new name status and its replacement recovery code.
#[derive(Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ReboundRemoteAccess {
    /// The name is enabled and its certificate is requested in the background.
    pub status: RemoteAccess,
    /// Save this code to move the name again.
    pub code: String,
}

fn read_successor_pins<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<SpkiSha256>, D::Error> {
    let pins = Vec::<SpkiSha256>::deserialize(deserializer)?;
    if pins.len() > 4
        || pins
            .iter()
            .enumerate()
            .any(|(i, pin)| pins[..i].contains(pin))
    {
        return Err(serde::de::Error::custom(
            "expected up to four distinct successor pins",
        ));
    }
    Ok(pins)
}

/// Authenticated server identity and protocol discovery.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Info {
    /// Leaf SPKI hashes staged for the next key change at this origin.
    #[serde(default, deserialize_with = "read_successor_pins")]
    #[cfg_attr(
        feature = "schema",
        schemars(with = "Vec<SpkiSha256>", length(max = 4))
    )]
    pub next_spki_sha256: Vec<SpkiSha256>,
    /// Archive and export bounds.
    pub limits: ServerLimits,
    /// Stable class codes and labels.
    pub classes: Vec<TrackClass>,
    /// Installation ID.
    pub id: Id,
    /// What the computer the server runs on is called, for a client to name the server by until a person does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub name: Option<String>,
    /// Whether the caller is on a visit to a demo server (POST /visits). Missing for everybody else.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub demo: bool,
    /// Supported HTTP majors.
    pub versions: Vec<String>,
    /// Optional protocol features.
    pub capabilities: Vec<String>,
    /// IANA time zone.
    pub timezone: String,
    /// Current server time.
    pub now_us: TimeUs,
    /// Server build identifier.
    pub build: String,
}

/// Authenticated TLS identities for connecting to this installation.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ConnectionDescriptor {
    /// Configured HTTPS origin.
    pub direct_origin: String,
    /// The current direct leaf pin followed by staged successor pins.
    pub direct_spki_sha256: Vec<SpkiSha256>,
    /// Published name with its current HTTPS port and certificate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "NamedConnection"))]
    pub named: Option<NamedConnection>,
    /// The way in from away without an open port, for an app (capability connection.peer.v1). Missing while watching
    /// from away is off, and for browsers and integration keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "PeerConnection"))]
    pub peer: Option<PeerConnection>,
}

/// What an app needs to reach this server through the tunnel. Keys and passes are base64url without padding.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PeerConnection {
    /// The server's public tunnel key. A new one means that watching from away was reset.
    pub server_key: String,
    /// Our relays. A pass is good at all of them. Empty until the server has its first passes.
    pub relays: Vec<PeerRelay>,
    /// What the server knows of this app's own key. Null until the app has sent it.
    pub app: Option<PeerKey>,
    /// The same for its notification extension.
    pub notifications: Option<PeerKey>,
}

/// A relay to meet the server at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PeerRelay {
    /// Its HTTPS address.
    pub url: String,
    /// The UDP port that tells a caller its own address.
    pub discovery_port: u16,
}

/// A tunnel key the server lets in, with its relay pass.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PeerKey {
    /// The public key.
    pub key: String,
    /// The relay pass for it, as text to hand to the relay. Null while the server is still getting one.
    pub pass: Option<String>,
    /// When the pass runs out.
    pub pass_expires_us: Option<TimeUs>,
}

/// The calling app's public tunnel keys. Both are replaced.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PutPeerKeys {
    /// The app's own, 32 bytes in base64url without padding.
    pub app: String,
    /// Its notification extension's. A key of its own, because a relay delivers only to the newest connection of a key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notifications: Option<String>,
}

/// Watching from away in the apps, for the settings page (administrators, capability connection.peer.v1).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PeerAccess {
    /// Whether to show the switch at all. False until we run a relay that this server could use; always true while the
    /// switch is on.
    pub offered: bool,
    /// The switch.
    pub enabled: bool,
    /// Version of the switch to send in If-Match. Writes also return it in X-Resource-Version.
    pub version: Version,
    /// How things stand.
    pub state: PeerState,
    /// What is in the way while `state` is unreachable, or `another_server` while it is off for that reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "PeerProblem"))]
    pub problem: Option<PeerProblem>,
    /// Every app signed in to this server, on or off.
    pub devices: Vec<PeerDevice>,
}

/// State of watching from away.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum PeerState {
    /// The switch is off.
    Off,
    /// Just turned on or started: not at the relay yet, and nothing has gone wrong.
    Starting,
    /// Apps can reach this server from away.
    Ready,
    /// They can't. Watching at home still works.
    Unreachable,
}

/// Why apps can't reach the server from away.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum PeerProblem {
    /// The relay didn't answer, or this server has no internet connection.
    Relay,
    /// The names service didn't give the server its relay passes.
    NameService,
    /// The relay turned the server's pass away. A new one is being asked for.
    Pass,
    /// Another copy of this server has taken over, so this one turned watching from away off.
    AnotherServer,
    /// The names service gives passes only to a server with Spywake+ (capability server.plus.v1).
    NeedsPlus,
}

/// An app signed in to this server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PeerDevice {
    /// Its device ID.
    pub id: Id,
    /// Its name.
    pub name: String,
    /// Whether the server has its key. If not, open the app at home once.
    pub set_up: bool,
}

/// Turn watching from away on or off.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PutPeerAccess {
    /// The switch.
    pub enabled: bool,
}

/// What came of a connection from this server to itself through the relay.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PeerTest {
    /// The outcome.
    pub result: PeerTestResult,
}

/// Outcome of the test.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum PeerTestResult {
    /// This server answered through the relay, with its own certificate.
    Ok,
    /// The names service gave no pass for the test.
    NameService,
    /// The relay didn't answer or turned the test away.
    Relay,
    /// The relay answered, this server didn't.
    NoAnswer,
}

/// The named HTTPS route, which also requires system certificate trust.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct NamedConnection {
    /// Published DNS host.
    pub host: String,
    /// Current HTTPS port.
    pub port: u16,
    /// Current named leaf pin.
    pub spki_sha256: SpkiSha256,
}

/// Progress of the background index check.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Recovery {
    /// idle, scanning or blocked.
    pub state: String,
    /// Files checked.
    pub checked: Uint,
    /// Total when known.
    pub total: Option<Uint>,
}

/// Administrator status at one sampling time.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Status {
    /// Measurement time.
    pub at_us: TimeUs,
    /// Process uptime.
    pub uptime_us: Uint,
    /// CPU utilization relative to one core.
    pub cpu_percent: f64,
    /// Resident memory.
    pub memory_bytes: Uint,
    /// Current index size.
    pub index_bytes: Uint,
    /// Recovery progress.
    pub recovery: Recovery,
    /// Component name to state.
    pub components: std::collections::BTreeMap<String, String>,
    /// Most recent incident.
    pub last_incident_us: Option<TimeUs>,
    /// Sampled health by camera ID.
    pub cameras: Vec<Item<Health>>,
    /// Sampled space by location.
    pub storage: Vec<Space>,
    /// Capability server.settings: the stills and event pictures kept in the data directory; null while an images
    /// location is configured (it has its own row in storage), or before the analysis has started. Absent from older
    /// servers.
    #[serde(default)]
    pub data_images: Option<DataImages>,
    /// Capability server.settings: the footage each configured camera keeps, by stream. Absent from older servers.
    #[serde(default)]
    pub retained: Vec<RetainedFootage>,
    /// Capability stills.timed: per-camera timed-still figures (count, bytes, newest still's time and skipped ticks
    /// since start). Absent from older servers.
    #[serde(default)]
    pub timed_stills: Vec<TimedStillsStatus>,
    /// What search in words is doing. Null on a server that can't search at all (Linux, for now) and from older ones: a
    /// client then shows no setting for it.
    #[serde(default)]
    pub search: Option<SearchStatus>,
    /// Capability backup.v1: how copying events elsewhere is doing. Null in the first moments after a start, and from
    /// older servers.
    #[serde(default)]
    pub backup: Option<BackupStatus>,
}

/// The state of search in words and Find similar on this server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SearchStatus {
    /// `off` (the setting), `unavailable` (there is no search model this server can get or run: not published yet, or for a
    /// newer macOS), `downloading` (the model), `filling` (searches work, and older events are still being gone through),
    /// `ready` (every event was gone through), or `failed` (the model could not be downloaded, loaded or run; it is tried
    /// again). While a newer model is fetched and filled in, searches go on with the old one and the state is that one's.
    pub state: String,
    /// The model searches go by (name@version), or null while there is none.
    pub model: Option<String>,
    /// Events whose pictures are still to be gone through.
    pub waiting: Uint,
    /// While `filling`: every event that starts at or after this time can be searched. Null when all can, or none.
    pub searched_from_us: Option<TimeUs>,
    /// While `downloading`: how much of the model has arrived, 0 to 100. Null otherwise.
    pub downloaded_percent: Option<u8>,
}

/// Half-open UTC interval. The end must be strictly later than the start.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Range {
    /// Included first instant.
    pub start_us: TimeUs,
    /// Excluded upper bound.
    pub end_us: TimeUs,
}

/// Admin action on ingest and recording tasks. The control listener stays up.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RecorderAction {
    /// Start configured streams.
    Start,
    /// Drain and stop recording tasks.
    Stop,
    /// Drain and start configured streams again.
    Restart,
}

/// Request from the status app or setup UI.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RecorderCommand {
    /// Requested change.
    pub action: RecorderAction,
}

/// Query parameters shared by coverage and MP4 export.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RangeQuery {
    /// Selected profile.
    pub stream: Profile,
    /// Inclusive lower bound.
    pub start_us: TimeUs,
    /// Exclusive upper bound.
    pub end_us: TimeUs,
}

/// Query parameters of MP4 export.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ExportQuery {
    /// Selected profile.
    pub stream: Profile,
    /// Inclusive lower bound.
    pub start_us: TimeUs,
    /// Exclusive upper bound.
    pub end_us: TimeUs,
    /// `skip` (capability export.skip_gaps): one file of every run in the range with the gaps left out, instead of
    /// refusing a range with a gap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gaps: Option<ExportGaps>,
    /// 1 for the recorded sound beside the pictures (capability `media.sound.recorded`). `X-Sound` in the answer says
    /// whether there is any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(range(min = 0, max = 1)))]
    pub sound: Option<u8>,
}

/// Query of GET /cameras/{id}/sound/coverage: at most seven days.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SoundCoverageQuery {
    /// Selected profile.
    pub stream: Profile,
    /// Inclusive lower bound.
    pub start_us: TimeUs,
    /// Exclusive upper bound.
    pub end_us: TimeUs,
}

/// Where a stream has recorded sound (capability `media.sound.recorded`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SoundCoverage {
    /// In order, inside the range asked for, breaks of under two seconds joined. At most 1,000.
    pub ranges: Vec<SoundRange>,
    /// Whether there are more after the last one.
    pub truncated: bool,
}

/// One stretch with sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SoundRange {
    /// Its start.
    pub start_us: TimeUs,
    /// Its exclusive end.
    pub end_us: TimeUs,
}

/// How an export treats gaps in its range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ExportGaps {
    /// Leave them out: each later run follows the previous run's last picture directly in the file's timeline.
    Skip,
}

/// Query of GET /coverage: several cameras and streams over one interval at a coarse resolution.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CoverageSummaryQuery {
    /// Comma-separated camera IDs, 1 to /info.limits.coverage_max_cameras of them, no repeats.
    pub cameras: String,
    /// main, sub or main,sub; both when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub streams: Option<String>,
    /// Inclusive lower bound.
    pub start_us: TimeUs,
    /// Exclusive upper bound.
    pub end_us: TimeUs,
    /// Gaps shorter than this are joined. At least 1,000,000 and at least (end_us - start_us) divided by
    /// /info.limits.coverage_max_buckets; normally the track's time per pixel.
    pub resolution_us: Uint,
}

/// Reply of GET /coverage, for drawing. Export and playback decisions still use exact coverage or the media session.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CoverageSummary {
    /// The requested lower bound.
    pub start_us: TimeUs,
    /// The requested upper bound.
    pub end_us: TimeUs,
    /// The requested resolution.
    pub resolution_us: Uint,
    /// One item per camera and stream, in the order requested, main before sub.
    pub items: Vec<StreamCoverage>,
}

/// Runs of one camera stream inside the interval.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct StreamCoverage {
    /// Camera.
    pub camera_id: Id,
    /// Stream.
    pub stream: Profile,
    /// Start of the oldest retained footage of this stream, anywhere; null when none is retained.
    pub earliest_us: Option<TimeUs>,
    /// Runs clipped to the interval, oldest first. Every gap left between them is at least resolution_us long.
    pub runs: Vec<SummaryRun>,
}

/// One run, or several joined across gaps shorter than the resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SummaryRun {
    /// Exact start of its first part.
    pub start_us: TimeUs,
    /// Exact end of its last part.
    pub end_us: TimeUs,
    /// Recorded time inside it: the sum of its parts, so a partly recorded stretch can be drawn fainter.
    pub recorded_us: Uint,
}

/// Credential-free device management endpoint.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Management {
    /// Absolute HTTP(S) ONVIF or vendor URL.
    pub url: String,
    /// Selected driver: onvif or dahua.
    pub driver: String,
}

/// Management endpoint input.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PutManagement {
    /// Absolute HTTP(S) ONVIF or vendor URL.
    pub url: String,
    /// Selected driver: onvif or dahua.
    pub driver: String,
}

/// Editable camera input.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PutCamera {
    /// True resets to the Viewing defaults and requires omitting the list. False requires a list.
    /// A list selects an own list. Leaving out both fields keeps the current choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_overlays_follow_defaults: Option<bool>,
    /// Up to four ordered overlays, including an empty list to hide text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_overlays: Option<Vec<TextOverlay>>,
    /// Viewing version used when copying its default overlays into an own list. A changed version
    /// refuses the write with stale_version on this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_overlays_viewing_version: Option<Version>,
    /// Display name.
    pub name: String,
    /// Enable ingest. Optional in a request that gives `state`, which it then follows (the server stores and returns
    /// both); when both are given it must agree with `state` (`false` with `disabled`, `true` with the others), else
    /// 400 malformed naming `state`. A request with neither is 400 malformed.
    pub enabled: bool,
    /// Active, hidden or disabled (capability camera.states): optional, so a camera read can be written back as it
    /// is. When given it decides the state, as PUT /cameras/{id}/state would; `removed` is refused (400 malformed:
    /// removal is POST /cameras/{id}/remove). Without it, `enabled: false` makes the camera disabled, and `enabled:
    /// true` makes a disabled camera active and keeps hidden or active otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<CameraState>,
    /// How the server uses this camera's ONVIF events (capability `incidents.camera_events`): `off`, `observe`,
    /// `incidents` or `hint`. Optional on camera writes; omitting it keeps the camera's stored value (default `off` for
    /// a new camera). Allowed in schema 2 backups; refused in schema 0 and 1 backups.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_events: Option<CameraEventsMode>,
    /// What to take of the camera's sound (capability `media.sound`): `off`, `live` or, with capability
    /// `media.sound.recorded`, `recorded`. Optional on camera writes; omitting it keeps the camera's stored value
    /// (recorded for a new camera, live without that capability). Refused in every configuration backup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound: Option<SoundMode>,
    /// Whether the camera may be talked through where it has a speaker (capability `camera.talk`): `on` or `off`. Optional
    /// on camera writes; omitting it keeps the camera's stored value (on for a new camera). Refused in every configuration
    /// backup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<SpeakerMode>,
    /// Optional policy template.
    pub template_id: Option<Id>,
    /// Optional vault credential.
    pub credential_id: Option<Id>,
    /// Device management endpoint when configured.
    pub management: Option<PutManagement>,
    /// Credential-free RTSP endpoint per profile.
    pub endpoints: PutProfiles<Option<String>>,
    /// Sparse per-profile overrides.
    pub settings: PutProfiles<Vec<Setting>>,
}

/// Storage location input.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PutStorage {
    /// Display name.
    pub name: String,
    /// Absolute server path.
    pub directory: String,
    /// Data held at this location.
    pub purpose: StoragePurpose,
    /// Free space to preserve.
    pub reserve_bytes: Uint,
}

/// Requested archive interval.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PutRange {
    /// Included first instant.
    pub start_us: TimeUs,
    /// Excluded upper bound.
    pub end_us: TimeUs,
}

/// Coded video resolution.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Size {
    /// Width in pixels.
    pub width: u16,
    /// Height in pixels.
    pub height: u16,
}

/// Burned-in clock or title rectangle in fractions of the source image.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct OsdRect {
    /// Camera overlay type, clock or title.
    pub kind: String,
    /// Left edge.
    #[cfg_attr(feature = "schema", schemars(range(min = 0.0, max = 1.0)))]
    pub x: f64,
    /// Top edge.
    #[cfg_attr(feature = "schema", schemars(range(min = 0.0, max = 1.0)))]
    pub y: f64,
    /// Positive width.
    #[cfg_attr(feature = "schema", schemars(range(min = 0.0, max = 1.0)))]
    pub width: f64,
    /// Positive height.
    #[cfg_attr(feature = "schema", schemars(range(min = 0.0, max = 1.0)))]
    pub height: f64,
}

/// Limits enforced by this installation.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ServerLimits {
    /// Maximum duration including key-alignment preroll.
    pub export_max_duration_us: Uint,
    /// Maximum complete fMP4 response bytes.
    pub export_max_bytes: Uint,
    /// Maximum outstanding pictures per archive lane, 32 through 256.
    pub playback_credit_max: u16,
    /// Longest interval one recorded lane binds, at most 7 days in v0.
    pub playback_max_duration_us: Uint,
    /// Active media instances one credential may hold; a further instance's upgrade is closed at once with code 4429
    /// and reason `media_instances_per_credential` (an older server answers it HTTP 429). Absent from older servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_instances_per_credential: Option<u16>,
    /// Most cameras in one GET /coverage request. Absent from servers without capability coverage.summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage_max_cameras: Option<u16>,
    /// GET /coverage requires resolution_us of at least (end_us - start_us) divided by this. Absent from servers
    /// without capability coverage.summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage_max_buckets: Option<u16>,
    /// Most gaps a gaps=skip export may leave out; one that would leave out more gets 413 too_large. Absent from
    /// servers without capability export.skip_gaps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export_max_gaps: Option<u16>,
}

/// Longest recorded lane binding a v0 server allows, 7 days.
pub const PLAYBACK_MAX_DURATION_US: u64 = 7 * 86_400_000_000;

/// Semantic class advertised for track and incident clients.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TrackClass {
    /// Stable wire class number.
    pub code: u16,
    /// Machine-readable label.
    pub name: String,
    /// Code of the class this entry belongs to, or null for a top-level class.
    #[serde(default)]
    pub parent: Option<u16>,
}

impl ServerLimits {
    /// Remaining picture slots after a grant, or None when it exceeds the negotiated maximum.
    pub fn grant_credit(&self, outstanding: u16, additional: u16) -> Option<u16> {
        if additional == 0 || !(32..=256).contains(&self.playback_credit_max) {
            return None;
        }
        outstanding
            .checked_add(additional)
            .filter(|n| *n <= self.playback_credit_max)
    }
    /// True when a recorded lane may bind this interval: nonempty and no longer than advertised.
    pub fn allows_binding(&self, range: &PutRange) -> bool {
        let (start, end) = (i64::from(range.start_us), i64::from(range.end_us));
        let max = u64::from(self.playback_max_duration_us).min(PLAYBACK_MAX_DURATION_US);
        start < end && end.abs_diff(start) <= max
    }
}
