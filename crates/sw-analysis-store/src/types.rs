use sw_geom::{CellMask, Rect, Us};
use uuid::Uuid;

/// Database primary key for a row in `runs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RunId(pub i64);

/// Parameters for creating or reusing an analysis run.
#[derive(Clone, Debug, PartialEq)]
pub struct NewRun {
    /// Whether the run is live or a replay.
    pub kind: RunKind,
    /// Model identifier (`name@version`).
    pub model: String,
    /// Package SHA-256 hex digest from the model manifest.
    pub model_sha256: String,
    /// Compute backend (`gpu`, `ane` or `all`).
    pub compute: String,
    /// Optional replay label supplied on the command line.
    pub label: Option<String>,
    /// Start timestamp in microseconds.
    pub started_us: Us,
}

/// Kind of an analysis run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunKind {
    /// Continuous live detection run.
    Live,
    /// Offline replay run over recorded footage.
    Replay,
}

/// A stored row from the `runs` table.
#[derive(Clone, Debug, PartialEq)]
pub struct RunRow {
    /// Database row identifier.
    pub id: RunId,
    /// Stable UUID identifying the run.
    pub uuid: Uuid,
    /// Run configuration and start time.
    pub run: NewRun,
    /// End timestamp in microseconds, or `None` while open.
    pub ended_us: Option<Us>,
}

/// A stored row from the `runs` table together with its recorded replay options, if any.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredRun {
    /// The run's metadata row.
    pub row: RunRow,
    /// Replay options JSON recorded on the run row (`None` for live runs and pre-schema-7 runs).
    pub options: Option<String>,
}

/// One stored sample, in the wire's 16-bit fractions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SampleRow {
    /// Sample timestamp in microseconds.
    pub at_us: Us,
    /// Quantised left edge in `0..=65534`.
    pub x: u16,
    /// Quantised top edge in `0..=65534`.
    pub y: u16,
    /// Quantised width in `1..=65535`.
    pub w: u16,
    /// Quantised height in `1..=65535`.
    pub h: u16,
    /// Quantised confidence in `0..=65535`.
    pub confidence: u16,
    /// `true` when measured by the detector, `false` when predicted.
    pub measured: bool,
    /// `true` when the track was still at this sample (its `stationary_since_us` was set; parked replay). Clear on
    /// every sample stored before schema 6.
    pub still: bool,
}

impl SampleRow {
    /// `[x, y, w, h]` from `sw_geom::Rect::quantised` (so `w, h >= 1` and `x + w, y + h <= 65535`, as the
    /// wire's `BoxSample` requires) and `confidence` from `sw_geom::quantise`.
    pub fn from_box(
        at_us: Us,
        rect: sw_geom::Rect,
        confidence: f32,
        measured: bool,
        still: bool,
    ) -> SampleRow {
        let [x, y, w, h] = rect.quantised();
        SampleRow {
            at_us,
            x,
            y,
            w,
            h,
            confidence: sw_geom::quantise(confidence),
            measured,
            still,
        }
    }
}

/// A stored row from the `tracks` table.
#[derive(Clone, Debug, PartialEq)]
pub struct TrackRow {
    /// Stable UUID identifying the track.
    pub uuid: Uuid,
    /// Analysis run that produced this track.
    pub run: RunId,
    /// Camera identifier.
    pub camera: String,
    /// Object class code.
    pub class: u16,
    /// Timestamp of the first sent sample in microseconds.
    pub start_us: Us,
    /// Timestamp of the newest sent sample in microseconds.
    pub last_us: Us,
    /// End timestamp in microseconds (equal to `last_us` once ended), or `None` while open.
    pub end_us: Option<Us>,
    /// Reason the track ended, or `None` while open.
    pub end_reason: Option<String>,
    /// Timestamp when the track was confirmed, or `None` if unconfirmed.
    pub confirmed_us: Option<Us>,
    /// Timestamp when the track first moved, or `None` if stationary.
    pub moved_us: Option<Us>,
    /// Timestamp of the detector run at which the track was first both confirmed and moved, or `None` if it never was
    /// or the row is from before schema 11.
    pub counted_us: Option<Us>,
    /// Timestamp when the track became stationary, or `None` if moving.
    pub stationary_since_us: Option<Us>,
    /// Maximum quantised confidence seen for the track (`0..=65535`).
    pub max_confidence: u16,
    /// Number of samples the store holds for the track.
    ///
    /// Owned by the store: [`WriteOp::Track`] ignores this field on every write (new rows start at
    /// `0`), and [`WriteOp::Samples`] updates it to match the sum of `count` across the track's
    /// chunks. Rows read back from the store carry the stored count.
    pub samples: u32,
}

/// A stored row from the `incidents` table together with its linked tracks, classes and zones.
#[derive(Clone, Debug, PartialEq)]
pub struct IncidentRow {
    /// Stable UUID identifying the incident.
    pub uuid: Uuid,
    /// Analysis run that produced this incident.
    pub run: RunId,
    /// Camera identifier.
    pub camera: String,
    /// Incident kind (for example `"object"` or `"motion"`).
    pub kind: String,
    /// Incident start timestamp including pre-roll, in microseconds.
    pub start_us: Us,
    /// Incident end timestamp including post-roll, or `None` while open.
    pub end_us: Option<Us>,
    /// Start of observed activity in microseconds.
    pub activity_start_us: Us,
    /// End of observed activity in microseconds.
    pub activity_end_us: Us,
    /// UUID of the newest snapshot, if any.
    pub snapshot: Option<Uuid>,
    /// Peak motion score for motion incidents, if any.
    pub motion_peak: Option<f32>,
    /// Packed motion cell grid for motion incidents, if any.
    pub motion_grid: Option<Vec<u8>>,
    /// Whether a detector looked at the incident's pictures: `Some(true)` for every object incident and for a motion
    /// incident a detector run looked at, `Some(false)` for a motion incident published while the detector was not
    /// running, `None` for a row written before schema 5 or for `camera` incidents.
    pub detector_ran: Option<bool>,
    /// Mapped camera event kind (`motion`, `person`, `vehicle`, `line_crossing`, `intrusion`) for `camera` incidents;
    /// `None` for other kinds.
    pub camera_kind: Option<String>,
    /// Raw ONVIF event topic as sent by the camera for `camera` incidents; `None` for other kinds.
    pub topic: Option<String>,
    /// Reason the incident ended, or `None` while open.
    pub end_reason: Option<String>,
    /// UUIDs of tracks linked to this incident.
    pub tracks: Vec<Uuid>,
    /// `(class, parent)` pairs linked to this incident.
    pub classes: Vec<(u16, u16)>,
    /// Zone names linked to this incident.
    pub zones: Vec<String>,
    /// Subject region in picture fractions for `left_object` and `object_removed` incidents.
    pub region: Option<Rect>,
    /// Whether a person track was in the zone in the 2 minutes before appearance (`left_object` and `object_removed`).
    pub with_person: Option<bool>,
}

/// A single mutation applied atomically inside [`crate::AnalysisStore::apply`].
#[derive(Clone, Debug, PartialEq)]
pub enum WriteOp {
    /// Upsert the track row by uuid: `INSERT ... ON CONFLICT(uuid) DO UPDATE SET` every other
    /// column except `samples`, which the store owns (`TrackRow::samples` is ignored on write; new
    /// rows start at `0` and [`WriteOp::Samples`] updates the column to match the sum of chunk
    /// counts). Never `INSERT OR REPLACE`: with foreign keys on it deletes the row first, which
    /// cascades to `track_zones` and `sample_chunks` and fails the `incident_tracks` reference.
    ///
    /// Ending a track is final: a `Track` op with `end_us: None` for a uuid whose stored row
    /// already has `end_us` set fails with [`crate::StoreError::UnknownTrack`]. Updating an
    /// already-ended track with `end_us: Some(..)` is still allowed.
    Track(TrackRow),
    /// Record that a track entered a named zone at `entered_us`.
    /// Duplicate `(track, zone)` pairs keep the earliest recorded `entered_us`.
    TrackZone {
        /// UUID of the track.
        track: Uuid,
        /// Zone identifier.
        zone: String,
        /// Entry timestamp in microseconds.
        entered_us: Us,
    },
    /// Appended to the track's open chunk; a chunk closes at 256 samples or when a sample is
    /// more than 300 s after its first; the open chunk is closed when its track row has `end_us`.
    Samples {
        /// UUID of the open track.
        track: Uuid,
        /// Ordered samples to append.
        samples: Vec<SampleRow>,
    },
    /// Upsert the incident row by uuid (`ON CONFLICT(uuid) DO UPDATE`, never `INSERT OR REPLACE`, which
    /// would cascade to its snapshots), then replace its `incident_tracks`, `incident_classes` and
    /// `incident_zones` rows with `DELETE ... WHERE incident = ?` and `INSERT`.
    ///
    /// Repeated tracks or zones are deduplicated. Repeated classes are stored once, and when a
    /// class is given twice with different parents the last parent wins.
    Incident(IncidentRow),
    /// The store fills `camera_settings.sha256` with the hex SHA-256 of `settings`.
    CameraSettings {
        /// Camera identifier.
        camera: String,
        /// Analysis run identifier.
        run: RunId,
        /// Timestamp in microseconds from which these settings took effect.
        from_us: Us,
        /// Serialised effective settings document.
        settings: String,
    },
    /// Adds the squares that moved at `at_us` to that second of the camera's record of movement
    /// ([`crate::movement`]), beside those already in it.
    Movement {
        /// Camera identifier.
        camera: String,
        /// Any time in the second, in microseconds.
        at_us: Us,
        /// The 20×12 grid of the squares that moved.
        squares: CellMask,
    },
    /// Replaces all persisted left-object watched-zone states for `camera`.
    LeftZoneStates {
        /// Camera identifier.
        camera: String,
        /// Current watched-zone states to keep (any absent zone for `camera` is deleted).
        states: Vec<LeftZoneStateRow>,
    },
}

/// Persisted state row for one watched zone (`left_object_zones` table, schema 8).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeftZoneStateRow {
    /// Zone identifier (canonical UUID string).
    pub zone: String,
    /// SHA-256 of the zone polygon and the camera's masks.
    pub config_hash: [u8; 32],
    /// Timestamp in microseconds when this state was saved.
    pub updated_us: Us,
    /// Opaque encoded zone reference and remembered objects (never pending cells).
    pub state: Vec<u8>,
}

/// Tracks and incidents closed by [`crate::AnalysisStore::recover`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Recovered {
    /// Tracks that were open and have been closed with reason `"server_restart"`.
    pub tracks: Vec<TrackRow>,
    /// Incidents that were open and have been closed with reason `"server_restart"`.
    pub incidents: Vec<IncidentRow>,
}

/// What clients were already told about an incident the restart's recovery finds open, from the mirror: recovery never
/// contradicts it ([`crate::AnalysisStore::recover_published`]).
#[derive(Clone, Debug, PartialEq)]
pub enum Published {
    /// Its mirror entry is still active, having reported activity through `activity_end_us`: the row's activity end
    /// is at least that, and its end that plus the post-roll.
    Active {
        /// The activity end last published.
        activity_end_us: Us,
    },
    /// Its end is published (its mirror entry is gone, while the writer's close never committed): the row closes as
    /// that end says.
    Ended {
        /// The snapshot the end names.
        snapshot: Option<Uuid>,
        /// The end's activity end.
        activity_end_us: Us,
        /// The end's end.
        end_us: Us,
    },
}
