use crate::*;
use serde::{Deserialize, Serialize};

/// Durable lifecycle state of one track.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Track {
    /// Camera producing the track.
    pub camera_id: Id,
    /// Analysis run for historical queries.
    pub analysis_run_id: Option<Id>,
    /// Identifier of the model that generated this track.
    pub model_version: Option<String>,
    /// Class code. Changes at most once, from person (1) to cyclist (101) or motorcyclist (102).
    pub class: u16,
    /// First presentation time.
    pub start_us: TimeUs,
    /// Last sample time.
    pub last_us: TimeUs,
    /// Terminal timestamp, or null while live.
    pub end_us: Option<TimeUs>,
    /// Terminal reason (open string; v1 values lost, expired, source_reset, stalled, settings_changed, analysis_failed, server_restart).
    pub end_reason: Option<String>,
    /// Confirmation timestamp, or null for a track that was shown but never confirmed.
    pub confirmed_us: Option<TimeUs>,
    /// First time the track moved.
    pub moved_us: Option<TimeUs>,
    /// Time since which the track has been stationary, if stationary.
    pub stationary_since_us: Option<TimeUs>,
    /// Zones intersected by the trajectory.
    #[serde(default)]
    pub zone_ids: Vec<Id>,
    /// Maximum observed confidence in 16-bit fractions of 65535.
    pub max_confidence: u16,
    /// Track continued by this identity, null in v1.
    pub predecessor_id: Option<Id>,
    /// Next identity after handover, null in v1.
    pub successor_id: Option<Id>,
    /// Model-produced name/value labels, empty in v1.
    #[serde(default)]
    pub attributes: std::collections::BTreeMap<String, String>,
}

/// One measured track sample as `[t_us, x, y, width, height, confidence]` in 16-bit fractions of 65535.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TrackSample(pub TimeUs, pub u16, pub u16, pub u16, pub u16, pub u16);

/// One sample of a camera's track (`GET /cameras/{id}/tracks`) as `[t_us, x, y, width, height, confidence]` in 16-bit
/// fractions of 65535, with a seventh element, `still`, only in an answer that asked for it (`still=true`, capability
/// `tracks.still_samples`): 1 when the track was not moving at this sample, by the rule operation 6 follows, else 0.
/// `GET /tracks/{id}` keeps [`TrackSample`], always six elements.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CameraTrackSample(
    pub TimeUs,
    pub u16,
    pub u16,
    pub u16,
    pub u16,
    pub u16,
    pub Option<bool>,
);

#[cfg(feature = "schema")]
const CAMERA_TRACK_SAMPLE_DOC: &str = "One sample of a camera's track as `[t_us, x, y, width, height, confidence]` in \
16-bit fractions of 65535, with a seventh element, `still` (1 when the track was not moving at this sample, else 0), only in \
an answer that asked for it (`GET /cameras/{id}/tracks?still=true`, capability `tracks.still_samples`).";

impl Serialize for CameraTrackSample {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeTuple;
        let mut tuple = serializer.serialize_tuple(if self.6.is_some() { 7 } else { 6 })?;
        tuple.serialize_element(&self.0)?;
        for value in [self.1, self.2, self.3, self.4, self.5] {
            tuple.serialize_element(&value)?;
        }
        if let Some(still) = self.6 {
            tuple.serialize_element(&u8::from(still))?;
        }
        tuple.end()
    }
}

impl<'de> Deserialize<'de> for CameraTrackSample {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visit;
        impl<'de> serde::de::Visitor<'de> for Visit {
            type Value = CameraTrackSample;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an array of 6 numbers, or 7 with a still bit of 0 or 1")
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<CameraTrackSample, A::Error> {
                use serde::de::Error;
                let at: TimeUs = seq
                    .next_element()?
                    .ok_or_else(|| A::Error::invalid_length(0, &self))?;
                let mut values = [0u16; 5];
                for (i, value) in values.iter_mut().enumerate() {
                    *value = seq
                        .next_element()?
                        .ok_or_else(|| A::Error::invalid_length(i + 1, &self))?;
                }
                let still = match seq.next_element::<u8>()? {
                    None => None,
                    Some(0) => Some(false),
                    Some(1) => Some(true),
                    Some(other) => {
                        return Err(A::Error::invalid_value(
                            serde::de::Unexpected::Unsigned(u64::from(other)),
                            &"a still bit of 0 or 1",
                        ));
                    }
                };
                if seq.next_element::<serde::de::IgnoredAny>()?.is_some() {
                    return Err(A::Error::invalid_length(8, &self));
                }
                let [x, y, w, h, c] = values;
                Ok(CameraTrackSample(at, x, y, w, h, c, still))
            }
        }
        deserializer.deserialize_seq(Visit)
    }
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for CameraTrackSample {
    fn schema_name() -> String {
        "CameraTrackSample".into()
    }

    fn json_schema(generator: &mut schemars::r#gen::SchemaGenerator) -> schemars::schema::Schema {
        use schemars::schema::{
            ArrayValidation, InstanceType, Metadata, Schema, SchemaObject, SingleOrVec,
        };
        let fraction = generator.subschema_for::<u16>();
        let still = Schema::Object(SchemaObject {
            instance_type: Some(InstanceType::Integer.into()),
            enum_values: Some(vec![0.into(), 1.into()]),
            ..Default::default()
        });
        let mut items = vec![generator.subschema_for::<TimeUs>()];
        items.extend(std::iter::repeat_n(fraction, 5));
        items.push(still);
        Schema::Object(SchemaObject {
            metadata: Some(Box::new(Metadata {
                description: Some(CAMERA_TRACK_SAMPLE_DOC.into()),
                ..Default::default()
            })),
            instance_type: Some(InstanceType::Array.into()),
            array: Some(Box::new(ArrayValidation {
                items: Some(SingleOrVec::Vec(items)),
                min_items: Some(6),
                max_items: Some(7),
                ..Default::default()
            })),
            ..Default::default()
        })
    }
}

/// One track returned by GET /tracks/{id}, optionally with its samples.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TrackDetail {
    /// Persistent track ID.
    pub id: Id,
    /// Track fields.
    #[serde(flatten)]
    pub track: Track,
    /// Samples as `[t_us, x, y, width, height, confidence]` arrays in 16-bit fractions when requested.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub samples: Option<Vec<TrackSample>>,
}

/// One track of a camera returned by GET /cameras/{id}/tracks, optionally with its samples, which carry the still bit
/// when that was asked for too.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CameraTrack {
    /// Persistent track ID.
    pub id: Id,
    /// Track fields.
    #[serde(flatten)]
    pub track: Track,
    /// Samples as `[t_us, x, y, width, height, confidence]` arrays in 16-bit fractions when requested, with the still
    /// bit as a seventh element when `still=true` was asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub samples: Option<Vec<CameraTrackSample>>,
}

/// Tracks of one camera in a time range returned by GET /cameras/{id}/tracks.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CameraTracks {
    /// Camera producing the tracks.
    pub camera_id: Id,
    /// Inclusive lower bound of the queried range.
    pub start_us: TimeUs,
    /// Inclusive upper bound of the queried range.
    pub end_us: TimeUs,
    /// Every track of the camera's live runs with a sample in the range, unconfirmed ones included.
    pub tracks: Vec<CameraTrack>,
}

/// Reference to an immutable incident snapshot image and its stored widths.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SnapshotRef {
    /// Snapshot ID for GET /snapshots/{id}.
    pub id: Id,
    /// Picture presentation time of the snapshot.
    pub at_us: TimeUs,
    /// Stored image widths in pixels, ascending: 320 and 640, and with capability snapshots.main the main-stream
    /// rendition's once it is made.
    pub widths: Vec<Uint>,
    /// The subject crop, or null when the snapshot has none (motion incidents, snapshots stored before crops, and
    /// objects too large for one); a client then shows the whole picture.
    #[serde(default)]
    pub subject: Option<SubjectCrop>,
}

/// A snapshot's subject crop: the part of its picture around the incident's objects, stored as an image of its own and
/// served by GET /snapshots/{id}?crop=subject.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SubjectCrop {
    /// The part of the snapshot's picture the crop shows, so a client can also cut it from a wider stored width.
    pub region: Region,
    /// Stored image widths of the crop in pixels (one in v1, at most 320).
    pub widths: Vec<Uint>,
}

/// A rectangle in fractions in [0, 1] of a picture, top-left origin.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Region {
    /// Left edge, a fraction of the picture's width.
    #[cfg_attr(feature = "schema", schemars(range(min = 0.0, max = 1.0)))]
    pub x: f64,
    /// Top edge, a fraction of the picture's height.
    #[cfg_attr(feature = "schema", schemars(range(min = 0.0, max = 1.0)))]
    pub y: f64,
    /// Width, a fraction of the picture's width.
    #[cfg_attr(feature = "schema", schemars(range(min = 0.0, max = 1.0)))]
    pub width: f64,
    /// Height, a fraction of the picture's height.
    #[cfg_attr(feature = "schema", schemars(range(min = 0.0, max = 1.0)))]
    pub height: f64,
}

/// Server-grouped incident summary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Incident {
    /// Owning camera.
    pub camera_id: Id,
    /// Incident kind, an open string: object, motion, left_object, object_removed; later camera, doorbell, audio.
    pub kind: String,
    /// Incident start time including the camera's configured pre-roll, so a client opens an incident here without padding.
    pub start_us: TimeUs,
    /// Incident end time including the camera's configured post-roll, or null while open.
    pub end_us: Option<TimeUs>,
    /// First moment of the activity itself.
    pub activity_start_us: TimeUs,
    /// Last moment of the activity itself.
    pub activity_end_us: TimeUs,
    /// Contributing tracks.
    pub track_ids: Vec<Id>,
    /// Observed class codes.
    pub classes: Vec<u16>,
    /// Intersected zones.
    pub zone_ids: Vec<Id>,
    /// Best snapshot reference, or null when none is stored.
    pub snapshot: Option<SnapshotRef>,
    /// Peak motion score for motion incidents, or null.
    pub motion_peak: Option<f64>,
    /// Whether a detector looked at the incident's pictures. True for every object incident, and for a motion incident
    /// a detector looked at without recognising anything; false for a motion incident published while the detector
    /// was not running (its model missing, failing to load or to run, or its runs dropped under load), so nothing in
    /// it could have been recognised; null for an incident stored before the server recorded this. Absent in a message
    /// from an older server, read as null.
    #[serde(default)]
    pub detector_ran: Option<bool>,
    /// Mapped kind for a `camera` incident (capability `incidents.camera_events`): `motion`, `person`, `vehicle`,
    /// `line_crossing` or `intrusion`. Absent for other incident kinds and from older servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_kind: Option<String>,
    /// Canonical topic label from the server's topic map for a `camera` incident (capability `incidents.camera_events`;
    /// never raw camera text). Absent for other incident kinds and from older servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    /// IDs of overlapping same-camera incidents (capability `incidents.camera_events`): overlapping `object` and
    /// `motion` incidents on a `camera` incident, and overlapping `camera` incidents on an `object` or `motion`
    /// incident. Omitted when empty and from older servers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related: Vec<Id>,
    /// Subject region in picture fractions for `left_object` and `object_removed` incidents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<Region>,
    /// Whether a person track was in the zone in the 2 minutes before appearance (`left_object` and `object_removed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub with_person: Option<bool>,
    /// Set on an event that wasn't found live but by a look again at the kept video (capability `analysis.reruns.v1`), after
    /// the fact: it is no news, and no alert was sent for it. Absent for every other.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub found_later: Option<FoundLater>,
}

/// When and by what an event was found later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FoundLater {
    /// When it was added.
    pub at_us: TimeUs,
    /// The detector model that found it (`name@version`).
    pub model: String,
}

/// One incident returned by GET /incidents/{id} or in a GET /incidents page.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IncidentItem {
    /// Persistent incident ID.
    pub id: Id,
    /// Incident fields.
    #[serde(flatten)]
    pub incident: Incident,
    /// With `area` in the query (capability `incidents.area`): the first moment something reached the area, never before
    /// `start_us`, for a client to open the incident at. Absent without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_us: Option<TimeUs>,
}

/// One page of incidents returned by GET /incidents.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IncidentPage {
    /// Ordered incident items.
    pub items: Vec<IncidentItem>,
    /// Position cursor `(start_us, id)` in the chosen order, or null at the end.
    pub next_cursor: Option<String>,
}

/// One page of the events GET /incidents/search found.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IncidentSearchPage {
    /// The events as GET /incidents gives them, best match first.
    pub items: Vec<IncidentItem>,
    /// How many events came close enough when the search was made, 1,000 at most.
    pub total: Uint,
    /// Opaque cursor of the next page, good for five minutes, or null at the end.
    pub next_cursor: Option<String>,
    /// Events that start before this time may be missing, because their pictures are still to be gone through. Null when
    /// none are.
    pub searched_from_us: Option<TimeUs>,
}

/// Activity counts and durations for one time bucket of one camera.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ActivityBucket {
    /// Incidents overlapping this bucket.
    pub count: Uint,
    /// Incident count per top-level class, keyed by class code as a decimal string. An incident counts once under each
    /// top-level class it has; one with a rider (cyclist or motorcyclist) counts under person and under vehicle.
    pub by_class: std::collections::BTreeMap<String, Uint>,
    /// Incident count per class code the incidents hold (car 201, truck 205, cyclist 101), keyed as `by_class`. An
    /// incident counts once under each of its codes, so these can add up to more than `by_class`. Absent from servers
    /// that don't give it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by_type: Option<std::collections::BTreeMap<String, Uint>>,
    /// Time covered by the activity of object incidents in this bucket, overlapping incidents counted once.
    pub active_us: Uint,
    /// Time covered by the activity of motion incidents in this bucket, overlapping incidents counted once.
    pub motion_us: Uint,
}

/// Activity buckets for one camera in GET /activity.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CameraActivity {
    /// Camera ID.
    pub camera_id: Id,
    /// Buckets starting at `start_us` at `resolution_us` intervals.
    pub buckets: Vec<ActivityBucket>,
}

/// Bucketed incident activity across cameras returned by GET /activity.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Activity {
    /// Start instant of the first bucket.
    pub start_us: TimeUs,
    /// Bucket duration in microseconds.
    pub resolution_us: Uint,
    /// Activity per camera in request order.
    pub cameras: Vec<CameraActivity>,
}

/// Incident counts for one local calendar day in GET /activity/days.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ActivityDay {
    /// Local calendar date in `YYYY-MM-DD` form.
    pub date: String,
    /// Instant of local midnight starting this day.
    pub start_us: TimeUs,
    /// Instant of local midnight ending this day, honouring daylight-saving changes.
    pub end_us: TimeUs,
    /// Incidents starting on this local day.
    pub count: Uint,
    /// Incident count per top-level class, keyed by class code as a decimal string. An incident counts once under each
    /// top-level class it has; one with a rider (cyclist or motorcyclist) counts under person and under vehicle.
    pub by_class: std::collections::BTreeMap<String, Uint>,
    /// Incident count per class code the incidents hold (car 201, truck 205, cyclist 101), keyed as `by_class`. An
    /// incident counts once under each of its codes, so these can add up to more than `by_class`. Absent from servers
    /// that don't give it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by_type: Option<std::collections::BTreeMap<String, Uint>>,
    /// Incident count per camera, keyed by camera ID.
    pub by_camera: std::collections::BTreeMap<String, Uint>,
}

/// Daily incident counts returned by GET /activity/days.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ActivityDays {
    /// IANA time zone name used to compute local midnights.
    pub tz: String,
    /// One entry per local day in the requested range.
    pub days: Vec<ActivityDay>,
}

/// Sort direction for incident listings in GET /incidents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum IncidentOrder {
    /// Newest first (default).
    Desc,
    /// Oldest first.
    Asc,
}

/// Query parameters for GET /incidents.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IncidentsQuery {
    /// Comma-separated camera IDs, each needing the playback grant; all permitted cameras when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cameras: Option<String>,
    /// Comma-separated class codes; a top-level class matches its kinds, and vehicle matches riders too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classes: Option<String>,
    /// Comma-separated zone IDs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zones: Option<String>,
    /// Comma-separated incident kinds; `object` and `motion` when absent (not `left_object` or `object_removed` unless asked).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kinds: Option<String>,
    /// An outline on the one camera in `cameras` (capability `incidents.area`): `x1,y1,x2,y2,x3,y3` and so on, 3 to 64
    /// points in fractions of the picture. Only incidents in which something reached it, of `classes` when given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area: Option<String>,
    /// Inclusive lower bound; an incident matches when its range overlaps `[start_us, end_us)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_us: Option<TimeUs>,
    /// Exclusive upper bound; an incident matches when its range overlaps `[start_us, end_us)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_us: Option<TimeUs>,
    /// Sort order by `(start_us, id)`: `desc` (default) or `asc`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<IncidentOrder>,
    /// Items requested per page, 1 to 500, default 50.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(range(min = 1, max = 500)))]
    pub limit: Option<u16>,
    /// Opaque position cursor `(start_us, id)` returned by the previous page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// Query parameters for GET /incidents/search: exactly one of `q` and `similar_to`, and the filters of GET /incidents.
#[derive(Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IncidentSearchQuery {
    /// What to look for, in words: 1 to 200 characters once spaces at both ends are taken off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(length(min = 1, max = 200)))]
    pub q: Option<String>,
    /// The ID of an event to find others like, on a camera the caller may play back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub similar_to: Option<Id>,
    /// Comma-separated camera IDs, each needing the playback grant; all permitted cameras when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cameras: Option<String>,
    /// Comma-separated class codes; a top-level class matches its kinds, and vehicle matches riders too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classes: Option<String>,
    /// Comma-separated zone IDs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zones: Option<String>,
    /// Comma-separated incident kinds; `object` and `motion` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kinds: Option<String>,
    /// An outline on the one camera in `cameras` (capability `incidents.area`): `x1,y1,x2,y2,x3,y3` and so on, 3 to 64
    /// points in fractions of the picture. Only incidents in which something reached it, of `classes` when given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area: Option<String>,
    /// Inclusive lower bound; an incident matches when its range overlaps `[start_us, end_us)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_us: Option<TimeUs>,
    /// Exclusive upper bound; an incident matches when its range overlaps `[start_us, end_us)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_us: Option<TimeUs>,
    /// Items requested per page, 1 to 200, default 50.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(range(min = 1, max = 200)))]
    pub limit: Option<u16>,
    /// The previous page's `next_cursor`, with the same other parameters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// Without the words: what someone looks for is written nowhere.
impl std::fmt::Debug for IncidentSearchQuery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IncidentSearchQuery")
            .finish_non_exhaustive()
    }
}

/// Query parameters for GET /tracks/{id}.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TrackQuery {
    /// Include track samples when true (default false); at most 10,000 samples are returned in one answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub samples: Option<bool>,
    /// Inclusive lower bound for returned samples when `samples=true`; defaults to the track's start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_us: Option<TimeUs>,
}

/// Query parameters for GET /cameras/{id}/tracks.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CameraTracksQuery {
    /// Inclusive lower bound of the queried range.
    pub start_us: TimeUs,
    /// Inclusive upper bound of the queried range; `end_us - start_us` is positive and at most one hour.
    pub end_us: TimeUs,
    /// Include samples in the range for each track (default true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub samples: Option<bool>,
    /// Give each sample a seventh element, 1 when its track was still at it and 0 when not (default false;
    /// capability `tracks.still_samples`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub still: Option<bool>,
}

/// Query parameters for GET /activity.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ActivityQuery {
    /// Comma-separated camera IDs, each needing the playback grant; all permitted cameras when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cameras: Option<String>,
    /// Comma-separated class codes; a top-level class matches its kinds, and vehicle matches riders too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classes: Option<String>,
    /// Comma-separated zone IDs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zones: Option<String>,
    /// Comma-separated incident kinds; `object` and `motion` when absent (not `left_object` or `object_removed` unless asked).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kinds: Option<String>,
    /// An outline on the one camera in `cameras` (capability `incidents.area`): `x1,y1,x2,y2,x3,y3` and so on, 3 to 64
    /// points in fractions of the picture. Only incidents in which something reached it, of `classes` when given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area: Option<String>,
    /// Inclusive lower bound of the queried range.
    pub start_us: TimeUs,
    /// Exclusive upper bound of the queried range.
    pub end_us: TimeUs,
    /// Bucket duration in microseconds: at least 60,000,000 and at least `(end_us - start_us) / 2,000`.
    pub resolution_us: Uint,
}

/// Query parameters for GET /activity/days.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ActivityDaysQuery {
    /// Comma-separated camera IDs, each needing the playback grant; all permitted cameras when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cameras: Option<String>,
    /// Comma-separated class codes; a top-level class matches its kinds, and vehicle matches riders too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classes: Option<String>,
    /// Comma-separated zone IDs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zones: Option<String>,
    /// Comma-separated incident kinds; `object` and `motion` when absent (not `left_object` or `object_removed` unless asked).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kinds: Option<String>,
    /// An outline on the one camera in `cameras` (capability `incidents.area`): `x1,y1,x2,y2,x3,y3` and so on, 3 to 64
    /// points in fractions of the picture. Only incidents in which something reached it, of `classes` when given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area: Option<String>,
    /// First local calendar date in `YYYY-MM-DD` form, inclusive.
    pub from: String,
    /// Last local calendar date in `YYYY-MM-DD` form, inclusive; at most 62 days, both included.
    pub to: String,
    /// IANA time zone name; the server's time zone when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tz: Option<String>,
}

/// Query parameters for GET /movement.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct MovementQuery {
    /// The camera, which needs the playback grant.
    pub camera: Id,
    /// The outline on its picture, as in GET /incidents.
    pub area: String,
    /// Inclusive lower bound; a second of movement counts when it starts in `[start_us, end_us)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_us: Option<TimeUs>,
    /// Exclusive upper bound; a second of movement counts when it starts in `[start_us, end_us)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_us: Option<TimeUs>,
    /// Items requested per page, 1 to 500, default 50.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(range(min = 1, max = 500)))]
    pub limit: Option<u16>,
    /// Opaque position cursor returned by the previous page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// A stretch of time in which something moved in an area.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct MovementStretch {
    /// The start of its first second with movement.
    pub start_us: TimeUs,
    /// The end of its last second with movement.
    pub end_us: TimeUs,
    /// Whether an object or motion incident that reached the area was going on, its pre-roll and post-roll included: GET
    /// /incidents with the same `area` lists it. A stretch ends where such incidents begin or end, so this holds for all
    /// of it.
    pub in_event: bool,
}

/// One page of the movement in an area, returned by GET /movement.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct MovementPage {
    /// The stretches, newest first.
    pub items: Vec<MovementStretch>,
    /// From when the camera's movement is on record, or null while none is. Before it nothing is known; after it, no
    /// stretch means that nothing moved there or that the camera wasn't watched.
    pub recorded_from_us: Option<TimeUs>,
    /// Position cursor, or null at the end.
    pub next_cursor: Option<String>,
}

/// Query parameters for GET /snapshots/{id}.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SnapshotImageQuery {
    /// Requested minimum image width in pixels (positive integer); returns the smallest stored width at or above it, or the largest stored width. With capability snapshots.main, a width above 640 asks for the snapshot's main-stream rendition, made on the first ask (see `X-Snapshot-Rendition`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<Uint>,
    /// `subject` for the snapshot's subject crop (404 not_found when it has none); the whole picture when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crop: Option<SnapshotCrop>,
}

/// Which part of a snapshot GET /snapshots/{id} returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SnapshotCrop {
    /// The subject crop (`snapshot.subject`).
    Subject,
}

/// Query parameters for GET /cameras/{id}/picture.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PictureQuery {
    /// Target timestamp in microseconds; returns the stored preview picture nearest this time (earlier on ties).
    pub at_us: TimeUs,
    /// Requested minimum image width in pixels (positive integer); a width above the stored width returns the stored picture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<Uint>,
    /// Maximum distance in microseconds from `at_us`, 0 to 300,000,000, default 15,000,000.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tolerance_us: Option<Uint>,
}

/// Query parameters for GET /cameras/{id}/pictures.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PicturesQuery {
    /// Inclusive lower bound of the queried range.
    pub start_us: TimeUs,
    /// Inclusive upper bound of the queried range; must be greater than `start_us`.
    pub end_us: TimeUs,
    /// Maximum number of timestamps to return, 1 to 500, default 500.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(range(min = 1, max = 500)))]
    pub limit: Option<u16>,
}

/// Query parameters for GET and POST /cameras/{id}/enhanced (capabilities cameras.enhance and cameras.enhance_sent).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct EnhancedQuery {
    /// The moment, in Unix microseconds: the recorded picture nearest it is used, the main stream's where it was recorded. With
    /// POST, the time of the picture sent.
    pub at_us: TimeUs,
    /// The part's left edge, as a fraction of the picture's width.
    #[cfg_attr(feature = "schema", schemars(range(min = 0.0, max = 1.0)))]
    pub x: f64,
    /// The part's top edge, as a fraction of the picture's height.
    #[cfg_attr(feature = "schema", schemars(range(min = 0.0, max = 1.0)))]
    pub y: f64,
    /// The part's width, as a fraction of the picture's; at most 1920 of the recorded picture's pixels.
    #[cfg_attr(feature = "schema", schemars(range(min = 0.0, max = 1.0)))]
    pub w: f64,
    /// The part's height, as a fraction of the picture's; at most 1920 of the recorded picture's pixels.
    #[cfg_attr(feature = "schema", schemars(range(min = 0.0, max = 1.0)))]
    pub h: f64,
    /// How many pixels wide the client shows the part. An answer that is wider is made that wide, but no narrower than 1280.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shown_width: Option<u32>,
}

/// Query parameters for GET /cameras/{id}/stills (capability stills.timed).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TimedStillsQuery {
    /// Inclusive lower bound of the queried range, in Unix microseconds.
    pub from: TimeUs,
    /// Exclusive upper bound of the queried range, in Unix microseconds; must be greater than `from`.
    pub to: TimeUs,
    /// Maximum number of stills to return, 1 to 500, default 50.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(range(min = 1, max = 500)))]
    pub limit: Option<u16>,
    /// Opaque continuation token from the previous page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// Query parameters for GET /cameras/{id}/stills/nearest (capability stills.timed).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TimedStillNearestQuery {
    /// Target timestamp in Unix microseconds; returns the timed still nearest `t` within one cadence step (earlier on ties).
    pub t: TimeUs,
}

/// A mirrored object. Unknown kinds may be skipped while consuming its revision.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum Resource {
    /// Catalog state.
    Catalog {
        /// Full public value.
        data: Catalog,
    },
    /// Camera state.
    Camera {
        /// Full public value.
        data: Box<Camera>,
    },
    /// Health state.
    Health {
        /// Full public value.
        data: Box<Health>,
    },
    /// Recorded footage of a camera, visible with its playback grant.
    Footage {
        /// Full public value.
        data: Footage,
    },
    /// Defaults state.
    Defaults {
        /// Full public value.
        data: Profiles<Vec<ReadSetting>>,
    },
    /// Template state.
    Template {
        /// Full public value.
        data: Template,
    },
    /// Storage state.
    Storage {
        /// Full public value.
        data: Storage,
    },
    /// Credential state.
    Credential {
        /// Full public value.
        data: Credential,
    },
    /// User state.
    User {
        /// Full public value.
        data: User,
    },
    /// Device state.
    Device {
        /// Full public value.
        data: PrincipalToken,
    },
    /// Key state.
    Key {
        /// Full public value.
        data: PrincipalToken,
    },
    /// Analysis zone state.
    Zone {
        /// Full public value.
        data: Zone,
    },
    /// Analysis mask state.
    Mask {
        /// Full public value.
        data: Mask,
    },
    /// Installation analysis settings (admin only).
    Analysis {
        /// Full public value.
        data: AnalysisSettings,
    },
    /// Sparse per-camera analysis overrides (admin only).
    CameraAnalysis {
        /// Full public value.
        data: CameraAnalysis,
    },
    /// Incident state.
    Incident {
        /// Full public value.
        data: Incident,
    },
    /// Track state.
    Track {
        /// Full public value.
        data: Track,
    },
    /// Notification rule (admin only).
    NotificationRule {
        /// Full public value.
        data: NotificationRule,
    },
    /// Notification channel without its settings (admin only).
    NotificationChannel {
        /// Full public value.
        data: NotificationChannel,
    },
    /// Progress of a camera's removal (admin only, capability camera.states); ID the camera ID.
    Removal {
        /// Full public value.
        data: Removal,
    },
    /// How events and boxes are shown on every device (capability viewing.v1); ID the installation ID.
    Viewing {
        /// Full public value.
        data: Viewing,
    },
    /// The camera order as this principal may see it (capability camera.order); ID the installation ID. Its version
    /// is a hash of the list sent, so it is not ordered: apply each upsert as it comes.
    CameraOrder {
        /// Full public value.
        data: CameraOrder,
    },
    /// Which events are copied elsewhere (admin only, capability backup.v1); ID the installation ID.
    Backup {
        /// Full public value.
        data: BackupSettings,
    },
    /// A place copies of events go to (admin only, capability backup.v1).
    BackupPlace {
        /// Full public value.
        data: BackupPlace,
    },
    /// Home or Away (capability modes.v1), for everybody signed in; ID the installation ID. Always the mode as it is when
    /// it is sent.
    Mode {
        /// Full public value.
        data: ModeState,
    },
    /// Somebody is talking through a camera (capability `camera.talk`), for those who may see it live; ID the camera ID.
    Talking {
        /// Full public value.
        data: Talking,
    },
    /// Future resource kind; ignored by this client.
    #[serde(other)]
    Unknown,
}

/// One complete resource in a mirror.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Entry {
    /// Resource identity.
    pub id: Id,
    /// Version for this kind and ID.
    pub version: Version,
    /// Public payload.
    pub resource: Resource,
}

/// One page at a fixed consistent cut.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Snapshot {
    /// Authorization and installation history generation.
    pub generation: Id,
    /// Commit at the snapshot cut.
    pub revision: Uint,
    /// Authorized records.
    pub items: Vec<Entry>,
    /// Continuation within this cut.
    pub next_cursor: Option<String>,
}

/// A single ordered change in a mirror transaction.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "op", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum Change {
    /// Insert or replace a complete record.
    Upsert {
        /// New state.
        entry: Entry,
    },
    /// Remove the specified mirror record.
    Remove {
        /// Resource kind.
        kind: String,
        /// Persistent ID.
        id: Id,
    },
}

/// One text message on the resumable event socket.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// Atomic set of authorized changes.
    Transaction {
        /// Scope of this cursor.
        generation: Id,
        /// Cursor which must already be applied.
        previous: Uint,
        /// New committed cursor.
        revision: Uint,
        /// Changes in commit order.
        changes: Vec<Change>,
    },
    /// Discard this mirror and request a new snapshot.
    Reset {
        /// Machine-readable reason.
        reason: String,
    },
}

/// Persisted cursor sent on an event socket upgrade.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Resume {
    /// Installation and authorization history identifier.
    pub generation: Id,
    /// Last fully applied revision.
    pub after: Uint,
}

/// Decision before applying an event to the local mirror.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Replay {
    /// Apply the entire transaction and advance the cursor in the same local commit.
    Apply,
    /// Already applied within this generation.
    Duplicate,
    /// Discard the mirror and obtain a new snapshot.
    Resnapshot,
}

impl Resume {
    /// Classify continuity without mutating a cursor ahead of the local transaction.
    pub fn classify(&self, event: &Event) -> Replay {
        match event {
            Event::Transaction {
                generation,
                previous,
                revision,
                ..
            } if generation == &self.generation && previous < revision => {
                if revision <= &self.after {
                    Replay::Duplicate
                } else if previous == &self.after {
                    Replay::Apply
                } else {
                    Replay::Resnapshot
                }
            }
            _ => Replay::Resnapshot,
        }
    }
}
