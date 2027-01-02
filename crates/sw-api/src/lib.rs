//! Transport-independent v0 control, subscription and event data.
//! The optional `schema` feature is for generating contract artifacts.
#![deny(missing_docs)]

mod auth;
mod backup;
mod camera;
mod clip_links;
mod down_watch;
mod events;
mod import;
mod modes;
mod notify;
mod own_name;
mod playback;
mod plus;
mod policy;
mod reruns;
mod retention;
mod scalar;
mod session;
mod setup;
mod states;
mod talk;
mod text_overlays;
mod trials;
mod viewing;

pub use auth::*;
pub use backup::*;
pub use camera::*;
pub use clip_links::*;
pub use down_watch::*;
pub use events::*;
pub use import::*;
pub use modes::*;
pub use notify::*;
pub use own_name::*;
pub use playback::*;
pub use plus::*;
pub use policy::*;
pub use reruns::*;
pub use retention::*;
pub use scalar::*;
pub use session::*;
pub use setup::*;
pub use states::*;
pub use talk::*;
pub use text_overlays::*;
pub use trials::*;
pub use viewing::*;

/// Server capability strings advertised in `/info.capabilities`.
pub mod capabilities {
    /// Analysis v1 resources and aligned track streams on media lanes.
    pub const ANALYSIS_V1: &str = "analysis.v1";
    /// Operation 6, still, on recorded lanes whose subscription sets `still` (parked replay): a recorded track drawn
    /// as not moving exactly where the server's tracker said so.
    pub const ANALYSIS_STILL: &str = "analysis.still";
    /// Camera states (active, hidden, disabled), PUT /cameras/{id}/state, the removal count and action, and the
    /// `removal` mirror kind.
    pub const CAMERA_STATES: &str = "camera.states";
    /// GET and PUT /viewing, the `viewing` mirror kind, and the `[viewing]` table of backup schema 2.
    pub const VIEWING_V1: &str = "viewing.v1";
    /// Camera text style, formats and per-camera overlay lists.
    pub const VIEWING_TEXT_OVERLAYS: &str = "viewing.text_overlays";
    /// GET and PUT /camera-order, the projected `camera_order` mirror kind, and the order list of backup schema 2.
    pub const CAMERA_ORDER: &str = "camera.order";
    /// POST /config/import-preview: a settings file checked against the configuration with nothing written.
    pub const CONFIG_IMPORT_PREVIEW: &str = "config.import_preview";
    /// The stills cadence (`preview_every_us` in the camera analysis values) and the stills space cap
    /// (`preview_max_bytes` in `/analysis`), written with `?fields=preview`, and both in backup schema 2.
    pub const ANALYSIS_PREVIEW: &str = "analysis.preview";
    /// POST /trials and GET /trials/{id}: what a zone, a mask, a higher confidence or an alert rule would have done to a day
    /// that has been, worked out from the stored tracks with nothing saved.
    pub const ANALYSIS_TRIALS: &str = "analysis.trials.v1";
    /// Copies of events on another disk or a network drive: GET and PUT /backup, /backup-places, `backup` in /status, the
    /// `backup` and `backup_place` mirror kinds for admins, and `[backup]` and `[backup_places]` in backup schema 2.
    pub const BACKUP_V1: &str = "backup.v1";
    /// Copies in the owner's own online storage: places of kind `s3`, POST /backup-places/{id}/test, POST /backup-key and
    /// POST /backup-key/confirm.
    pub const BACKUP_ONLINE_V1: &str = "backup.online.v1";
    /// A trial that looks at the day's video again (`video` in POST /trials): for what the stored tracks can't tell, a lower
    /// confidence, a smaller mask and another model; its progress, PUT /trials/{id}/paused and DELETE /trials/{id}.
    pub const ANALYSIS_CHECKS: &str = "analysis.checks.v1";
    /// GET and POST /reruns: today's detector over video that is already kept; what it finds is added to the events, which
    /// say so (`found_later`), and can be taken away again.
    pub const ANALYSIS_RERUNS: &str = "analysis.reruns.v1";
    /// Which recognised things start a recording (`record_classes` in the camera analysis values), written with
    /// `?fields=record_classes`, and in backup schema 2.
    pub const ANALYSIS_RECORD_CLASSES: &str = "analysis.record_classes";
    /// The server finds out itself what the detector runs on and says so in each camera's health, in `analysis.detector`.
    /// `detector.compute` is kept and changes nothing here, so a client shows that in place of the choice.
    pub const ANALYSIS_DETECTOR_PLACE: &str = "analysis.detector_place";
    /// GET /server-settings, and in /status each location's volume ID, retained bytes and 24-hour written bytes, the
    /// images location's bytes, the data directory's images and each camera's retained footage.
    pub const SERVER_SETTINGS: &str = "server.settings";
    /// Administrator settings for the optional spywake.me name.
    pub const REMOTE_ACCESS: &str = "remote.access";
    /// Authenticated connection descriptor at GET /connection.
    pub const CONNECTION_V1: &str = "connection.v1";
    /// Watching from away in the apps, through a tunnel and with no open port: the `peer` part of GET /connection, PUT
    /// /connection/peer, /remote-access/peer, `full_quality` on a media lane and the lane's close reason `relayed`.
    pub const CONNECTION_PEER_V1: &str = "connection.peer.v1";
    /// The Spywake+ key of this server: /plus (administrators), and the refusals `needs_plus`.
    pub const SERVER_PLUS_V1: &str = "server.plus.v1";
    /// A chosen spywake.me name beside the automatic one: /own-name (administrators).
    pub const SERVER_OWN_NAME_V1: &str = "server.own_name.v1";
    /// An email from our service when this server is down: /down-watch (administrators).
    pub const SERVER_DOWN_WATCH_V1: &str = "server.down_watch.v1";
    /// A clip sent with a link: /clip-links, and `may_send_links` in a user and in GET /session. Listed only while our
    /// service offers it to this server and the server has Spywake+.
    pub const SERVER_CLIP_LINKS_V1: &str = "server.clip_links.v1";
    /// The clips sent can be listed and ended: GET and DELETE of /clip-links. Listed with server.clip_links.v1, and
    /// without it for as long as links are out, as they work on after Spywake+ has ended.
    pub const SERVER_CLIP_LINKS_LIST_V1: &str = "server.clip_links.list.v1";
    /// POST /sign-in/browser-ticket: an admin's app opens the web client in a browser already signed in.
    pub const SIGN_IN_BROWSER_TICKET: &str = "sign_in.browser_ticket.v1";
    /// POST /retention-previews and POST /retention-previews/{id}/apply: what a change that may shorten retention
    /// would delete, estimated first, and the change made only as estimated; and the retention impact in POST
    /// /config/import-preview.
    pub const RETENTION_PREVIEW: &str = "retention.preview";
    /// A refused zone, mask or storage location carries the check's `reason` in its 422 `invalid_value`, and each
    /// location that is not there carries a `fault` in /status.
    pub const REFUSAL_REASONS_V1: &str = "refusal_reasons.v1";
    /// The server saves a verified video plan's values as the camera's own values itself, and says how in each
    /// verified target's `own_save`; a client sends no own-value write of its own after an apply.
    pub const VIDEO_SAVE_OWN: &str = "video.save_own";
    /// A stream that has sent nothing for 10 s while a reconnect has failed is `offline` in health, with its
    /// `offline_reason`, and `stalled` is only a shorter gap. Without it a server reports a dead source as `stalled`
    /// for as long as it is dead.
    pub const HEALTH_OFFLINE: &str = "health.offline";
    /// GET /cameras/{id}/frame: a picture decoded from the newest key picture of the camera's own video, while the
    /// stream has sent a picture within the last 5 s (the key picture's own age is not limited), or 409 `no_frame`.
    pub const CAMERAS_FRAME: &str = "cameras.frame";
    /// GET /cameras/{id}/enhanced: a part of a recorded picture, enlarged by a model on the server. Listed only by a server
    /// that can run the model, which is one on a Mac.
    pub const CAMERAS_ENHANCE: &str = "cameras.enhance";
    /// POST /cameras/{id}/enhanced: the same for a part of a live picture, which the client sends.
    pub const CAMERAS_ENHANCE_SENT: &str = "cameras.enhance_sent";
    /// GET /snapshots/{id} with a `width` above 640 makes the snapshot's main-stream rendition (up to 1920 wide, from
    /// the main stream's ring or recorded footage at the snapshot's time) the first time it is asked for and stores
    /// it as a third width; `X-Snapshot-Rendition` says whether the answer is it (`main`) or why not (`pending`,
    /// `footage_gone`, `none`).
    pub const SNAPSHOTS_MAIN: &str = "snapshots.main";
    /// GET /cameras/{id}/tracks takes `still=true`: each sample then carries a seventh element, 1 when its track was
    /// not moving at that sample (the bit operation 6 follows) and 0 when it was.
    pub const TRACKS_STILL_SAMPLES: &str = "tracks.still_samples";
    /// Camera-reported ONVIF PullPoint events: per-camera `camera_events` (`off`, `incidents`, `hint`), `camera`
    /// incidents with `camera_kind`, `topic` and `related` IDs, `camera_events` in `/status` per camera, the
    /// `camera_events` settings copy section, and `[camera_events.topics]` in schema 2 backups.
    pub const INCIDENTS_CAMERA_EVENTS: &str = "incidents.camera_events";
    /// Who detects on a camera (`detected_by` in the analysis values): this server or the camera itself, by its ONVIF
    /// metadata stream; and `camera_detection` in each camera's health.
    pub const ANALYSIS_CAMERA_DETECTION: &str = "analysis.camera_detection";
    /// Left-object detection on watched zones (`Zone.left_objects`), producing `left_object` and `object_removed`
    /// incidents with `region` and `with_person`.
    pub const INCIDENTS_LEFT_OBJECTS: &str = "incidents.left_objects";
    /// GET /incidents/search: events found by words (`q`) or by another event's pictures (`similar_to`), best match first.
    /// Listed while the server has a search model and search is on; `search` in /status says what it is doing when not.
    pub const INCIDENTS_SEARCH: &str = "incidents.search";
    /// `area` on GET /incidents, /incidents/search, /activity and /activity/days, `area_us` on their incidents, and GET
    /// /movement: what reached an outline drawn on a camera's picture, and when.
    pub const INCIDENTS_AREA: &str = "incidents.area";
    /// Full-size timed stills from a camera's main stream (`timed_stills` recording setting, `timed_stills_max_bytes`
    /// in `/analysis` written with `?fields=timed_stills`, `GET /cameras/{id}/stills`,
    /// `GET /cameras/{id}/stills/{time_us}`, `GET /cameras/{id}/stills/nearest`, and per-camera `timed_stills` in
    /// `/status`).
    pub const STILLS_TIMED: &str = "stills.timed";
    /// Hearing a camera live: `sound` on a camera (live unless its own write turns it off), in grants, in the catalog and in
    /// each stream's health, `sound` on a live media lane, and media records of kind 4.
    pub const MEDIA_SOUND: &str = "media.sound";
    /// A camera's sound recorded with its pictures: `recorded` as a camera's `sound`, `sound` on a recorded media lane, in
    /// an export, a clip link and the backup settings, GET /cameras/{id}/sound/coverage and POST
    /// /cameras/{id}/sound/delete.
    pub const MEDIA_SOUND_RECORDED: &str = "media.sound.recorded";
    /// GET and PUT /cameras/{id}/sound-levels: a camera's own microphone volume, noise reduction and speaker volume.
    pub const CAMERAS_SOUND_LEVELS: &str = "cameras.sound_levels";
    /// One instance may spread its live cameras over several media connections: `connection` on the upgrade.
    pub const MEDIA_CONNECTIONS: &str = "media.connections";
}
pub use capabilities::*;

/// True for valid class codes: 0 (unknown), top-level classes 1 to 99, and species or subtypes
/// `parent * 100 + n` with parent and `n` each in 1 to 99.
pub fn valid_class_code(code: u16) -> bool {
    code <= 99 || (code <= 9_999 && !code.is_multiple_of(100))
}

use serde::{Deserialize, Serialize};

/// One versioned resource in an HTTP response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Item<T> {
    /// Persistent resource identity.
    pub id: Id,
    /// Strong entity-tag value.
    pub version: Version,
    /// Public resource fields.
    pub value: T,
}

/// A stable page, with an opaque continuation token.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Page<T> {
    /// Ordered results.
    pub items: Vec<T>,
    /// Null at the end.
    pub next_cursor: Option<String>,
}

/// Successful deletion receipt.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Deleted {
    /// Identity of deleted resource.
    pub id: Id,
    /// Final version.
    pub version: Version,
}

/// Error returned by a failed HTTP request or media command.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ApiError {
    /// Stable machine-readable code.
    pub code: String,
    /// Human-readable description without secret data.
    pub message: String,
    /// Optional offending field path.
    pub field: Option<String>,
    /// Resource version on an edit conflict, when visible.
    pub current_version: Option<Version>,
    /// Capability refusal_reasons.v1: why a 422 `invalid_value` refused a zone, a mask, a storage location or a camera,
    /// one stable code per check the server makes (an open string: `crossing_edges`, `name_taken`, `folder_not_empty`,
    /// `stream_query`, ...). A discovery add's per-candidate error carries one too: the camera check that refused
    /// the camera it was saving, or why no login was sent or accepted (`no_credential`, `credential_refused`,
    /// `basic_only`). Absent when the check has no reason, and from older servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Stable collection pagination parameters.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PageQuery {
    /// Items requested per page, default 50.
    #[cfg_attr(feature = "schema", schemars(range(min = 1, max = 200)))]
    pub limit: Option<u16>,
    /// Opaque continuation of the same request, including its authorization view.
    pub cursor: Option<String>,
}
