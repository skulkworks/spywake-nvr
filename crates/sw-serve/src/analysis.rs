//! HTTP handlers and store-to-API conversions for the Analysis v1 read endpoints.
//!
//! Undecided-input behaviour chosen to keep API invariants:
//! - Duplicate camera IDs in `cameras=` are deduplicated in first-seen order after checking playback
//!   access on each one, so `GET /activity` emits each camera once in request order.
//! - Empty list parameters (`?cameras=`, `?classes=`, `?zones=`, `?kinds=`) and trailing or empty
//!   list elements (`?cameras=a,`) answer `400 malformed`.
//! - Non-integer `classes` entries answer `400 malformed`; integer entries outside `0..=65535` or
//!   failing [`sw_api::valid_class_code`] answer `422 invalid_value`.
//! - Unknown `kinds` strings are accepted as open strings (matching zero incidents when none exist).
//! - Unknown query parameters are ignored.
//! - `area` answers `400 malformed` without `cameras` naming exactly one camera (repeats of it count once) or when it is
//!   not an even list of numbers, and `422 invalid_value` with a zone outline's reason when the outline is refused.
//! - `GET /activity/days` accepts strict `YYYY-MM-DD` calendar dates (`400 malformed` otherwise),
//!   requires `from <= to`, at most 62 inclusive calendar days (`to - from < 62` days), and local
//!   midnights within the portable [`TimeUs`] range, answering `422 invalid_value` otherwise or
//!   for an unknown IANA `tz`.
//! - `GET /tracks/{id}` with `start_us` after `last_us` returns `"samples": []` when `samples=true`,
//!   and ignores `start_us` after parsing when `samples` is absent or `false`.
//! - When `cameras=` is omitted and the caller has no playback-permitted cameras, list and activity
//!   endpoints return empty results (or zero-count days for `/activity/days`) without widening the
//!   query to all cameras in the store.
//! - When no [`AnalysisRoutes`] is attached to the server (before the server wires it), read routes answer
//!   `503 unavailable` after authentication and any camera-visibility check.
//! - [`track_to_api`] and [`incident_to_api`] accept canonical [`Id`] strings via [`Id::try_from`]
//!   without normalizing non-canonical forms, skip non-UUID zone entries, fall back to the nil UUID
//!   for a non-UUID camera string, clamp timestamps and counts to `[-MAX_EXACT, MAX_EXACT]`, and
//!   map non-finite `motion_peak` to `None`.

use crate::{Shared, http::Proof};
use axum::{
    Json,
    response::{IntoResponse, Response},
};
use jiff::{civil::Date, tz::TimeZone};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use sw_analysis_store::{
    ActivityQuery as StoreActivityQuery, Area, Cursor, IncidentQuery as StoreIncidentQuery,
    IncidentRecord, MAX_ACTIVITY_BUCKETS, SampleRow, StoreError, StoreReader, StoredSubject,
    TimedReader, TrackRecord,
};
use sw_api::{
    Activity, ActivityBucket, ActivityDay, ActivityDays, ActivityDaysQuery, ActivityQuery,
    CameraActivity, CameraTrack, CameraTrackSample, CameraTracks, CameraTracksQuery, Id, Incident,
    IncidentItem, IncidentOrder, IncidentPage, IncidentsQuery, MAX_EXACT, MovementPage,
    MovementQuery, MovementStretch, Region, Role, SnapshotRef, SubjectCrop, TimeUs, Track,
    TrackDetail, TrackQuery, TrackSample, Uint, valid_class_code,
};
use sw_control::{Authorized, Error, Result};
use uuid::Uuid;

const TRACK_SAMPLES_MAX: usize = 10_000;
const ONE_HOUR_US: i128 = 3_600_000_000;
const MIN_ACTIVITY_RESOLUTION_US: u64 = 60_000_000;
const MAX_ACTIVITY_DAYS: i32 = 62;
const DEFAULT_INCIDENTS_LIMIT: u16 = 50;
const MAX_INCIDENTS_LIMIT: u16 = 500;

/// Analysis read route configuration held by the server state.
pub struct AnalysisRoutes {
    /// Opens a read-only connection to `analysis.sqlite`.
    pub reader: Arc<dyn Fn() -> std::result::Result<StoreReader, StoreError> + Send + Sync>,
    /// Opens a read-only connection to `timed-stills.sqlite`, when attached.
    pub timed_reader:
        Option<Arc<dyn Fn() -> std::result::Result<TimedReader, StoreError> + Send + Sync>>,
    /// The server's IANA time zone, used by GET /activity/days when `tz` is absent.
    pub timezone: String,
    /// Whether the image directory held the store's marker at the server's last look: a picture read proceeds only
    /// then, and answers `unavailable` otherwise. Never a look at the directory itself.
    pub images_ready: Arc<dyn Fn() -> bool + Send + Sync>,
}

/// Convert a stored [`TrackRecord`] and optional sample rows into an API [`TrackDetail`] (`GET /tracks/{id}`).
///
/// Stored camera and zone strings are parsed as UUIDs; non-UUID zone entries are omitted and a
/// non-UUID camera string falls back to the nil UUID. Out-of-range timestamps are clamped to
/// `[-MAX_EXACT, MAX_EXACT]`.
pub fn track_to_api(record: &TrackRecord, samples: Option<&[SampleRow]>) -> TrackDetail {
    let row = &record.row;
    TrackDetail {
        id: uuid_to_id(row.uuid),
        track: Track {
            camera_id: stored_camera_id(&row.camera),
            analysis_run_id: Some(uuid_to_id(record.run_uuid)),
            model_version: Some(record.model.clone()),
            class: row.class,
            start_us: time_us_clamped(row.start_us),
            last_us: time_us_clamped(row.last_us),
            end_us: row.end_us.map(time_us_clamped),
            end_reason: row.end_reason.clone(),
            confirmed_us: row.confirmed_us.map(time_us_clamped),
            moved_us: row.moved_us.map(time_us_clamped),
            stationary_since_us: row.stationary_since_us.map(time_us_clamped),
            zone_ids: record
                .zones
                .iter()
                .filter_map(|(zone, _)| parse_stored_id(zone))
                .collect(),
            max_confidence: row.max_confidence,
            predecessor_id: None,
            successor_id: None,
            attributes: BTreeMap::new(),
        },
        samples: samples.map(|rows| {
            rows.iter()
                .map(|s| TrackSample(time_us_clamped(s.at_us), s.x, s.y, s.w, s.h, s.confidence))
                .collect()
        }),
    }
}

/// Convert a stored [`TrackRecord`] and optional sample rows into an API [`CameraTrack`] (`GET /cameras/{id}/tracks`).
/// With `still`, each sample carries its stored still bit as a seventh element (`still=true`).
pub fn camera_track_to_api(
    record: &TrackRecord,
    samples: Option<&[SampleRow]>,
    still: bool,
) -> CameraTrack {
    let TrackDetail { id, track, .. } = track_to_api(record, None);
    CameraTrack {
        id,
        track,
        samples: samples.map(|rows| {
            rows.iter()
                .map(|s| {
                    CameraTrackSample(
                        time_us_clamped(s.at_us),
                        s.x,
                        s.y,
                        s.w,
                        s.h,
                        s.confidence,
                        still.then_some(s.still),
                    )
                })
                .collect()
        }),
    }
}

/// Convert a stored [`IncidentRecord`] into an API [`IncidentItem`].
///
/// Stored camera and zone strings are parsed as UUIDs; non-UUID zone entries are omitted and a
/// non-UUID camera string falls back to the nil UUID. Out-of-range timestamps and widths are clamped
/// to the portable exact integer range, and non-finite `motion_peak` values become `None`.
pub fn incident_to_api(record: &IncidentRecord) -> IncidentItem {
    let row = &record.row;
    let snapshot = match (row.snapshot, record.snapshot_at_us) {
        (Some(id), Some(at_us)) => Some(snapshot_to_api(
            id,
            at_us,
            &record.snapshot_widths,
            record.snapshot_subject,
        )),
        _ => None,
    };
    IncidentItem {
        id: uuid_to_id(row.uuid),
        incident: Incident {
            camera_id: stored_camera_id(&row.camera),
            kind: row.kind.clone(),
            start_us: time_us_clamped(row.start_us),
            end_us: row.end_us.map(time_us_clamped),
            activity_start_us: time_us_clamped(row.activity_start_us),
            activity_end_us: time_us_clamped(row.activity_end_us),
            track_ids: row.tracks.iter().copied().map(uuid_to_id).collect(),
            classes: row.classes.iter().map(|&(class, _)| class).collect(),
            zone_ids: row
                .zones
                .iter()
                .filter_map(|zone| parse_stored_id(zone))
                .collect(),
            snapshot,
            motion_peak: row.motion_peak.filter(|v| v.is_finite()).map(f64::from),
            detector_ran: row.detector_ran,
            camera_kind: row.camera_kind.clone(),
            topic: row.topic.clone(),
            related: record.related.iter().copied().map(uuid_to_id).collect(),
            region: row.region.map(|r| Region {
                x: fraction(r.x),
                y: fraction(r.y),
                width: fraction(r.w),
                height: fraction(r.h),
            }),
            with_person: row.with_person,
            found_later: record.found_later.as_ref().map(|f| sw_api::FoundLater {
                at_us: time_us_clamped(f.at_us),
                model: f.model.clone(),
            }),
        },
        area_us: record.area_us.map(time_us_clamped),
    }
}

/// An incident's snapshot reference, from a stored snapshot's UUID, time, widths and crop (as [`incident_to_api`]
/// gives it, with the same clamping).
pub fn snapshot_to_api(
    id: Uuid,
    at_us: i64,
    widths: &[u16],
    subject: Option<StoredSubject>,
) -> SnapshotRef {
    SnapshotRef {
        id: uuid_to_id(id),
        at_us: time_us_clamped(at_us),
        widths: widths.iter().map(|&w| uint_clamped(u64::from(w))).collect(),
        subject: subject.map(|s| SubjectCrop {
            region: Region {
                x: fraction(s.region.x),
                y: fraction(s.region.y),
                width: fraction(s.region.w),
                height: fraction(s.region.h),
            },
            widths: vec![uint_clamped(u64::from(s.width))],
        }),
    }
}

fn uuid_to_id(uuid: Uuid) -> Id {
    // Uuid::hyphenated always formats 36 lowercase hex characters with hyphens at 8, 13, 18, 23,
    // which satisfies Id::try_from unconditionally.
    Id::try_from(uuid.hyphenated().to_string()).expect("hyphenated Uuid is always a valid Id")
}

fn parse_stored_id(raw: &str) -> Option<Id> {
    Id::try_from(raw.to_owned()).ok()
}

fn stored_camera_id(raw: &str) -> Id {
    parse_stored_id(raw).unwrap_or_else(|| uuid_to_id(Uuid::nil()))
}

pub(crate) fn time_us_clamped(us: i64) -> TimeUs {
    // Clamping to [-MAX_EXACT, MAX_EXACT] guarantees TimeUs::try_from succeeds.
    TimeUs::try_from(us.clamp(-MAX_EXACT, MAX_EXACT))
        .expect("clamped i64 is always within TimeUs range")
}

/// A stored fraction rounded to six decimals (a thousandth of a pixel on a 640×360 picture), so a region cut at whole
/// pixels reads as the fractions it is (0.3, not 0.30000001192092896).
fn fraction(v: f32) -> f64 {
    (f64::from(v) * 1e6).round() / 1e6
}

fn uint_clamped(value: u64) -> Uint {
    // Clamping to [0, MAX_EXACT] guarantees Uint::try_from succeeds.
    Uint::try_from(value.min(MAX_EXACT as u64)).expect("clamped u64 is always within Uint range")
}

pub(crate) fn map_store_error(err: StoreError) -> Error {
    match err {
        StoreError::InvalidInput(_) => Error::Rule("invalid_value"),
        _ => Error::Unavailable,
    }
}

pub(crate) fn get_routes(s: &Shared) -> Result<Arc<AnalysisRoutes>> {
    s.analysis
        .read()
        .map_err(|_| Error::Unavailable)?
        .clone()
        .ok_or(Error::Unavailable)
}

#[derive(Clone, PartialEq)]
pub(crate) enum CallerAccess {
    /// Every camera except those removed, whose rows answer as unknown until the sweep purges them.
    Admin(BTreeSet<String>),
    Viewer(BTreeSet<String>),
}

impl CallerAccess {
    pub(crate) fn from_authorized(a: &Authorized<'_>) -> Result<Self> {
        if matches!(a.session().role, Role::Admin) {
            return Ok(Self::Admin(
                a.removed_cameras()?.into_iter().map(String::from).collect(),
            ));
        }
        Ok(Self::Viewer(
            permitted_playback_cameras(a)?.into_iter().collect(),
        ))
    }

    pub(crate) fn allows_camera_str(&self, camera: &str) -> bool {
        match self {
            Self::Admin(removed) => !removed.contains(camera),
            Self::Viewer(allowed) => allowed.contains(camera),
        }
    }
}

pub(crate) fn require_camera_playback(a: &Authorized<'_>, id: &Id) -> Result<()> {
    a.camera_access(id, false, true)?;
    a.archive_name(id)?;
    Ok(())
}

fn permitted_playback_cameras(a: &Authorized<'_>) -> Result<Vec<String>> {
    if matches!(a.session().role, Role::Admin) {
        return Ok(a
            .footage_cameras()?
            .into_iter()
            .map(|(id, _)| String::from(id))
            .collect());
    }
    let mut allowed = BTreeSet::new();
    for grant in &a.session().grants {
        if grant.playback && a.archive_name(&grant.camera_id).is_ok() {
            allowed.insert(grant.camera_id.as_str().to_owned());
        }
    }
    Ok(allowed.into_iter().collect())
}

#[derive(serde::Deserialize)]
struct CamerasOnly {
    #[serde(default)]
    cameras: Option<String>,
}

/// Authenticate the caller and resolve the `cameras=` filter before inspecting any other query
/// parameter, so a hidden or unknown camera answers 404 `not_found` regardless of the rest of the
/// query.
pub(crate) async fn authorize_cameras(
    s: &Shared,
    proof: Proof,
    query: &str,
) -> Result<Vec<String>> {
    let parsed_param = serde_urlencoded::from_str::<CamerasOnly>(query).ok();
    s.read(move |c| {
        proof.read_only(c, |a| {
            let Some(only) = parsed_param else {
                return Err(Error::Rule("malformed"));
            };
            match only.cameras {
                Some(raw) => {
                    let ids = parse_id_list(&raw)?;
                    let mut seen = BTreeSet::new();
                    let mut out = Vec::with_capacity(ids.len());
                    for id in ids {
                        require_camera_playback(a, &id)?;
                        let text = String::from(id);
                        if seen.insert(text.clone()) {
                            out.push(text);
                        }
                    }
                    Ok(out)
                }
                None => permitted_playback_cameras(a),
            }
        })
    })
    .await
}

pub(crate) fn parse_path_uuid(raw: &str) -> Result<(Id, Uuid)> {
    let id = Id::try_from(raw.to_owned()).map_err(|_| Error::Rule("malformed"))?;
    let uuid = Uuid::parse_str(id.as_str()).map_err(|_| Error::Rule("malformed"))?;
    Ok((id, uuid))
}

fn parse_id_list(raw: &str) -> Result<Vec<Id>> {
    raw.split(',')
        .map(|part| Id::try_from(part.to_owned()).map_err(|_| Error::Rule("malformed")))
        .collect()
}

pub(crate) fn parse_classes(raw: Option<&str>) -> Result<Vec<u16>> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for part in raw.split(',') {
        let value = part.parse::<i64>().map_err(|_| Error::Rule("malformed"))?;
        let code = u16::try_from(value).map_err(|_| Error::Rule("invalid_value"))?;
        if !valid_class_code(code) {
            return Err(Error::Rule("invalid_value"));
        }
        out.push(code);
    }
    Ok(out)
}

pub(crate) fn parse_zones(raw: Option<&str>) -> Result<Vec<String>> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let ids = parse_id_list(raw)?;
    Ok(ids.into_iter().map(String::from).collect())
}

pub(crate) fn parse_kinds(raw: Option<&str>) -> Result<Vec<String>> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for part in raw.split(',') {
        if part.is_empty() {
            return Err(Error::Rule("malformed"));
        }
        out.push(part.to_owned());
    }
    Ok(out)
}

/// The `area` of a query: an outline as `x1,y1,x2,y2,…`, on the one camera of `cameras`. Checked as a zone's outline is.
pub(crate) fn parse_area(
    raw: Option<&str>,
    cameras: &[String],
    named: bool,
) -> Result<Option<Area>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let malformed = || Error::Rule("malformed");
    if !named || cameras.len() != 1 {
        return Err(malformed());
    }
    let numbers: Vec<f64> = raw
        .split(',')
        .map(|n| n.parse().map_err(|_| malformed()))
        .collect::<Result<_>>()?;
    let (points, rest) = numbers.as_chunks::<2>();
    if !rest.is_empty() {
        return Err(malformed());
    }
    let points: Vec<sw_api::Point> = points
        .iter()
        .map(|&[x, y]| sw_api::Point { x, y })
        .collect();
    Ok(Some(Area::new(sw_control::validate_outline(&points)?)))
}

fn parse_date(raw: &str) -> Result<Date> {
    let bytes = raw.as_bytes();
    if bytes.len() != 10
        || bytes.get(4) != Some(&b'-')
        || bytes.get(7) != Some(&b'-')
        || !bytes
            .iter()
            .enumerate()
            .all(|(i, b)| matches!(i, 4 | 7) || b.is_ascii_digit())
    {
        return Err(Error::Rule("malformed"));
    }
    raw.parse::<Date>().map_err(|_| Error::Rule("malformed"))
}

/// When a day begins in `tz`.
pub fn local_midnight_us(date: Date, tz: &TimeZone) -> Result<i64> {
    let zoned = tz
        .to_ambiguous_zoned_datetime(date.at(0, 0, 0, 0))
        .compatible()
        .map_err(|_| Error::Rule("invalid_value"))?;
    Ok(zoned.timestamp().as_microsecond())
}

fn empty_activity_days(from: Date, to: Date, tz: &TimeZone) -> Result<Vec<ActivityDay>> {
    let mut dates = Vec::new();
    let mut boundaries = Vec::new();
    let mut current = from;
    loop {
        dates.push(current);
        boundaries.push(local_midnight_us(current, tz)?);
        if current == to {
            break;
        }
        current = current
            .tomorrow()
            .map_err(|_| Error::Rule("invalid_value"))?;
    }
    let next_after_to = to.tomorrow().map_err(|_| Error::Rule("invalid_value"))?;
    boundaries.push(local_midnight_us(next_after_to, tz)?);

    let mut days = Vec::with_capacity(dates.len());
    for (i, date) in dates.into_iter().enumerate() {
        let start_us = boundaries.get(i).copied().ok_or(Error::Unavailable)?;
        let end_us = boundaries
            .get(i.saturating_add(1))
            .copied()
            .ok_or(Error::Unavailable)?;
        days.push(ActivityDay {
            date: date.to_string(),
            start_us: TimeUs::try_from(start_us).map_err(|_| Error::Rule("invalid_value"))?,
            end_us: TimeUs::try_from(end_us).map_err(|_| Error::Rule("invalid_value"))?,
            count: 0u64.try_into()?,
            by_class: BTreeMap::new(),
            by_type: Some(BTreeMap::new()),
            by_camera: BTreeMap::new(),
        });
    }
    Ok(days)
}

/// Counts per class code as the API writes them, keyed by the code as a decimal string.
fn class_counts(counts: BTreeMap<u16, u32>) -> Result<BTreeMap<String, Uint>> {
    counts
        .into_iter()
        .map(|(class, count)| Ok((class.to_string(), Uint::try_from(u64::from(count))?)))
        .collect()
}

/// `GET /v0/incidents`
pub(crate) async fn incidents(s: Arc<Shared>, proof: Proof, query: &str) -> Result<Response> {
    let cameras = authorize_cameras(&s, proof, query).await?;
    let q: IncidentsQuery =
        serde_urlencoded::from_str(query).map_err(|_| Error::Rule("malformed"))?;
    let classes = parse_classes(q.classes.as_deref())?;
    let zones = parse_zones(q.zones.as_deref())?;
    let kinds = parse_kinds(q.kinds.as_deref())?;
    let area = parse_area(q.area.as_deref(), &cameras, q.cameras.is_some())?;
    let cursor = match q.cursor.as_deref() {
        Some(raw) => Some(Cursor::decode(raw).ok_or(Error::Rule("invalid_cursor"))?),
        None => None,
    };
    let limit = q.limit.unwrap_or(DEFAULT_INCIDENTS_LIMIT);
    if !(1..=MAX_INCIDENTS_LIMIT).contains(&limit) {
        return Err(Error::Rule("invalid_value"));
    }
    let start_us = q.start_us.map(i64::from);
    let end_us = q.end_us.map(i64::from);
    if let (Some(start), Some(end)) = (start_us, end_us)
        && end <= start
    {
        return Err(Error::Rule("invalid_value"));
    }
    let ascending = matches!(q.order, Some(IncidentOrder::Asc));
    let routes = get_routes(&s)?;
    if cameras.is_empty() {
        return Ok(Json(IncidentPage {
            items: Vec::new(),
            next_cursor: None,
        })
        .into_response());
    }
    let store_query = StoreIncidentQuery {
        cameras,
        classes,
        zones,
        kinds,
        start_us,
        end_us,
        ascending,
        limit: u32::from(limit),
        cursor,
        run: None,
        area,
    };
    let page = s
        .run_read(move || -> Result<IncidentPage> {
            let reader = (routes.reader)().map_err(map_store_error)?;
            let (records, next) = reader.incidents(&store_query).map_err(map_store_error)?;
            Ok(IncidentPage {
                items: records.iter().map(incident_to_api).collect(),
                next_cursor: next.map(Cursor::encode),
            })
        })
        .await?;
    Ok(Json(page).into_response())
}

#[derive(serde::Deserialize)]
struct CameraOnly {
    camera: Option<String>,
}

/// `GET /v0/movement`
pub(crate) async fn movement(s: Arc<Shared>, proof: Proof, query: &str) -> Result<Response> {
    let only = serde_urlencoded::from_str::<CameraOnly>(query).ok();
    let camera = s
        .read(move |c| {
            proof.read_only(c, |a| {
                let raw = only
                    .and_then(|o| o.camera)
                    .ok_or(Error::Rule("malformed"))?;
                let id = Id::try_from(raw).map_err(|_| Error::Rule("malformed"))?;
                require_camera_playback(a, &id)?;
                Ok(String::from(id))
            })
        })
        .await?;
    let q: MovementQuery =
        serde_urlencoded::from_str(query).map_err(|_| Error::Rule("malformed"))?;
    let area = parse_area(Some(&q.area), std::slice::from_ref(&camera), true)?
        .ok_or(Error::Rule("malformed"))?;
    let limit = q.limit.unwrap_or(DEFAULT_INCIDENTS_LIMIT);
    let start_us = q.start_us.map_or(i64::MIN, i64::from);
    let mut end_us = q.end_us.map_or(i64::MAX, i64::from);
    if !(1..=MAX_INCIDENTS_LIMIT).contains(&limit) || end_us <= start_us {
        return Err(Error::Rule("invalid_value"));
    }
    if let Some(raw) = q.cursor.as_deref() {
        let after = Cursor::decode(raw).ok_or(Error::Rule("invalid_cursor"))?;
        end_us = end_us.min(after.start_us);
    }
    let routes = get_routes(&s)?;
    let page = s
        .run_read(move || -> Result<MovementPage> {
            let reader = (routes.reader)().map_err(map_store_error)?;
            let (found, more) = reader
                .movement(&camera, &area, start_us, end_us, usize::from(limit))
                .map_err(map_store_error)?;
            let from = reader.movement_from(&camera).map_err(map_store_error)?;
            let next = found.last().filter(|_| more).map(|s| Cursor {
                start_us: s.start_us,
                id: 0,
            });
            Ok(MovementPage {
                items: found
                    .iter()
                    .map(|s| MovementStretch {
                        start_us: time_us_clamped(s.start_us),
                        end_us: time_us_clamped(s.end_us),
                        in_event: s.in_event,
                    })
                    .collect(),
                recorded_from_us: from.map(time_us_clamped),
                next_cursor: next.map(Cursor::encode),
            })
        })
        .await?;
    Ok(Json(page).into_response())
}

/// `GET /v0/incidents/{id}`
pub(crate) async fn incident(s: Arc<Shared>, proof: Proof, raw_id: &str) -> Result<Response> {
    let parsed = parse_path_uuid(raw_id);
    let access = s
        .read(move |c| proof.read_only(c, |a| CallerAccess::from_authorized(a)))
        .await?;
    let (_, uuid) = parsed?;
    let routes = get_routes(&s)?;
    let item = s
        .run_read(move || -> Result<IncidentItem> {
            let reader = (routes.reader)().map_err(map_store_error)?;
            let record = reader
                .incident(uuid)
                .map_err(map_store_error)?
                .ok_or(Error::Rule("not_found"))?;
            if !access.allows_camera_str(&record.row.camera) {
                return Err(Error::Rule("not_found"));
            }
            Ok(incident_to_api(&record))
        })
        .await?;
    Ok(Json(item).into_response())
}

/// `GET /v0/tracks/{id}`
pub(crate) async fn track(
    s: Arc<Shared>,
    proof: Proof,
    raw_id: &str,
    query: &str,
) -> Result<Response> {
    let parsed = parse_path_uuid(raw_id);
    let access = s
        .read(move |c| proof.read_only(c, |a| CallerAccess::from_authorized(a)))
        .await?;
    let (_, uuid) = parsed?;
    let routes = get_routes(&s)?;
    let parsed_query = serde_urlencoded::from_str::<TrackQuery>(query);
    let detail = s
        .run_read(move || -> Result<TrackDetail> {
            let reader = (routes.reader)().map_err(map_store_error)?;
            match parsed_query {
                Ok(q) if q.samples.unwrap_or(false) => {
                    let from_us = q.start_us.map(i64::from).unwrap_or(i64::MIN);
                    let (record, rows) = reader
                        .track_with_samples(uuid, from_us, TRACK_SAMPLES_MAX)
                        .map_err(map_store_error)?
                        .ok_or(Error::Rule("not_found"))?;
                    if !access.allows_camera_str(&record.row.camera) {
                        return Err(Error::Rule("not_found"));
                    }
                    Ok(track_to_api(&record, Some(&rows)))
                }
                Ok(_) => {
                    let record = reader
                        .track(uuid)
                        .map_err(map_store_error)?
                        .ok_or(Error::Rule("not_found"))?;
                    if !access.allows_camera_str(&record.row.camera) {
                        return Err(Error::Rule("not_found"));
                    }
                    Ok(track_to_api(&record, None))
                }
                Err(_) => {
                    let record = reader
                        .track(uuid)
                        .map_err(map_store_error)?
                        .ok_or(Error::Rule("not_found"))?;
                    if !access.allows_camera_str(&record.row.camera) {
                        return Err(Error::Rule("not_found"));
                    }
                    Err(Error::Rule("malformed"))
                }
            }
        })
        .await?;
    Ok(Json(detail).into_response())
}

/// `GET /v0/cameras/{id}/tracks`
pub(crate) async fn camera_tracks(
    s: Arc<Shared>,
    proof: Proof,
    raw_camera: &str,
    query: &str,
) -> Result<Response> {
    let parsed = Id::try_from(raw_camera.to_owned()).ok();
    let camera_for_auth = parsed.clone();
    s.read(move |c| {
        proof.read_only(c, |a| match &camera_for_auth {
            Some(id) => require_camera_playback(a, id),
            None => Ok(()),
        })
    })
    .await?;
    let camera_id = parsed.ok_or(Error::Rule("malformed"))?;
    let q: CameraTracksQuery =
        serde_urlencoded::from_str(query).map_err(|_| Error::Rule("malformed"))?;
    let start_us = i64::from(q.start_us);
    let end_us = i64::from(q.end_us);
    if end_us <= start_us || i128::from(end_us) - i128::from(start_us) > ONE_HOUR_US {
        return Err(Error::Rule("invalid_value"));
    }
    let include_samples = q.samples.unwrap_or(true);
    let still = q.still.unwrap_or(false);
    let routes = get_routes(&s)?;
    let camera_out = camera_id.clone();
    let tracks = s
        .run_read(move || -> Result<Vec<CameraTrack>> {
            let reader = (routes.reader)().map_err(map_store_error)?;
            let rows = reader
                .camera_tracks(camera_id.as_str(), start_us, end_us, include_samples)
                .map_err(map_store_error)?;
            Ok(rows
                .into_iter()
                .map(|(record, samples)| {
                    camera_track_to_api(
                        &record,
                        include_samples.then_some(samples.as_slice()),
                        still,
                    )
                })
                .collect())
        })
        .await?;
    Ok(Json(CameraTracks {
        camera_id: camera_out,
        start_us: q.start_us,
        end_us: q.end_us,
        tracks,
    })
    .into_response())
}

/// `GET /v0/activity`
pub(crate) async fn activity(s: Arc<Shared>, proof: Proof, query: &str) -> Result<Response> {
    let cameras = authorize_cameras(&s, proof, query).await?;
    let q: ActivityQuery =
        serde_urlencoded::from_str(query).map_err(|_| Error::Rule("malformed"))?;
    let classes = parse_classes(q.classes.as_deref())?;
    let zones = parse_zones(q.zones.as_deref())?;
    let kinds = parse_kinds(q.kinds.as_deref())?;
    let area = parse_area(q.area.as_deref(), &cameras, q.cameras.is_some())?;
    let start_us = i64::from(q.start_us);
    let end_us = i64::from(q.end_us);
    let resolution_u64 = u64::from(q.resolution_us);
    if end_us <= start_us || resolution_u64 < MIN_ACTIVITY_RESOLUTION_US {
        return Err(Error::Rule("invalid_value"));
    }
    let span = i128::from(end_us) - i128::from(start_us);
    let res = i128::from(resolution_u64);
    let num_buckets = (span + res - 1) / res;
    if num_buckets > MAX_ACTIVITY_BUCKETS as i128 {
        return Err(Error::Rule("invalid_value"));
    }
    let resolution_i64 = i64::try_from(resolution_u64).map_err(|_| Error::Rule("invalid_value"))?;
    let now_us = sw_control::now_us()?;
    let routes = get_routes(&s)?;
    if cameras.is_empty() {
        return Ok(Json(Activity {
            start_us: q.start_us,
            resolution_us: q.resolution_us,
            cameras: Vec::new(),
        })
        .into_response());
    }
    let store_query = StoreActivityQuery {
        cameras,
        classes,
        zones,
        kinds,
        start_us,
        end_us,
        resolution_us: resolution_i64,
        now_us,
        area,
    };
    let reply = s
        .run_read(move || -> Result<Activity> {
            let reader = (routes.reader)().map_err(map_store_error)?;
            let per_camera = reader.activity(&store_query).map_err(map_store_error)?;
            let mut api_cameras = Vec::with_capacity(per_camera.len());
            for (camera, buckets) in per_camera {
                let camera_id = Id::try_from(camera)?;
                let mut api_buckets = Vec::with_capacity(buckets.len());
                for bucket in buckets {
                    api_buckets.push(ActivityBucket {
                        count: Uint::try_from(u64::from(bucket.count))?,
                        by_class: class_counts(bucket.by_class)?,
                        by_type: Some(class_counts(bucket.by_type)?),
                        active_us: Uint::try_from(bucket.active_us)?,
                        motion_us: Uint::try_from(bucket.motion_us)?,
                    });
                }
                api_cameras.push(CameraActivity {
                    camera_id,
                    buckets: api_buckets,
                });
            }
            Ok(Activity {
                start_us: q.start_us,
                resolution_us: q.resolution_us,
                cameras: api_cameras,
            })
        })
        .await?;
    Ok(Json(reply).into_response())
}

/// `GET /v0/activity/days`
pub(crate) async fn activity_days(s: Arc<Shared>, proof: Proof, query: &str) -> Result<Response> {
    let cameras = authorize_cameras(&s, proof, query).await?;
    let q: ActivityDaysQuery =
        serde_urlencoded::from_str(query).map_err(|_| Error::Rule("malformed"))?;
    let classes = parse_classes(q.classes.as_deref())?;
    let zones = parse_zones(q.zones.as_deref())?;
    let kinds = parse_kinds(q.kinds.as_deref())?;
    let area = parse_area(q.area.as_deref(), &cameras, q.cameras.is_some())?;
    let from = parse_date(&q.from)?;
    let to = parse_date(&q.to)?;
    if from > to {
        return Err(Error::Rule("invalid_value"));
    }
    let span_days = from
        .until(to)
        .map_err(|_| Error::Rule("invalid_value"))?
        .get_days();
    if span_days >= MAX_ACTIVITY_DAYS {
        return Err(Error::Rule("invalid_value"));
    }
    let routes = get_routes(&s)?;
    let tz_raw = q.tz.as_deref().unwrap_or(&routes.timezone);
    let tz = TimeZone::get(tz_raw).map_err(|_| Error::Rule("invalid_value"))?;
    let tz_name = tz.iana_name().unwrap_or(tz_raw).to_owned();
    if cameras.is_empty() {
        let days = empty_activity_days(from, to, &tz)?;
        return Ok(Json(ActivityDays { tz: tz_name, days }).into_response());
    }
    let reply = s
        .run_read(move || -> Result<ActivityDays> {
            let reader = (routes.reader)().map_err(map_store_error)?;
            let rows = reader
                .activity_days(
                    &cameras,
                    &classes,
                    &zones,
                    &kinds,
                    from,
                    to,
                    &tz,
                    area.as_ref(),
                )
                .map_err(map_store_error)?;
            let mut days = Vec::with_capacity(rows.len());
            for day in rows {
                let mut by_camera = BTreeMap::new();
                for (cam, count) in day.by_camera {
                    by_camera.insert(cam, Uint::try_from(u64::from(count))?);
                }
                days.push(ActivityDay {
                    date: day.date.to_string(),
                    start_us: TimeUs::try_from(day.start_us)
                        .map_err(|_| Error::Rule("invalid_value"))?,
                    end_us: TimeUs::try_from(day.end_us)
                        .map_err(|_| Error::Rule("invalid_value"))?,
                    count: Uint::try_from(u64::from(day.count))?,
                    by_class: class_counts(day.by_class)?,
                    by_type: Some(class_counts(day.by_type)?),
                    by_camera,
                });
            }
            Ok(ActivityDays { tz: tz_name, days })
        })
        .await?;
    Ok(Json(reply).into_response())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{Peer, Server};
    use axum::{
        Extension,
        body::{Body, to_bytes},
        http::{Method, Request, header},
    };
    use hyper_util::{
        rt::{TokioIo, TokioTimer},
        service::TowerToHyperService,
    };
    use serde_json::{Value, json};
    use std::{
        net::{IpAddr, Ipv4Addr},
        os::unix::fs::PermissionsExt,
        sync::Mutex,
    };
    use sw_analysis_store::{
        AnalysisStore, Image, IncidentRow, NewRun, NewSnapshot, RunId, RunKind, TrackRow, WriteOp,
    };
    use sw_api::{IssueKey, PutCamera, PutGrant, PutProfiles, PutUser, Role as ApiRole};
    use sw_control::{Condition, Credential, Receipt, ResourceKind};
    use tempfile::TempDir;

    pub(crate) const CAM_A: &str = "00000000-0000-4000-8000-00000000000a";
    pub(crate) const CAM_B: &str = "00000000-0000-4000-8000-00000000000b";
    const ZONE_1: &str = "00000000-0000-4000-8000-000000000010";
    pub(crate) const SEC: i64 = 1_000_000;

    pub(crate) fn id(raw: &str) -> Id {
        Id::try_from(raw.to_owned()).unwrap()
    }

    pub(crate) struct Harness {
        pub(crate) dir: TempDir,
        pub(crate) server: Server,
        pub(crate) store: Arc<Mutex<AnalysisStore>>,
        pub(crate) run_id: RunId,
    }

    impl Harness {
        pub(crate) async fn new(with_analysis: bool) -> Self {
            Self::with_timezone(with_analysis, "Etc/UTC").await
        }

        async fn with_timezone(with_analysis: bool, timezone: &str) -> Self {
            let dir = TempDir::new().unwrap();
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
            let socket = dir.path().join("spywake.sock");
            let server = Server::bind(dir.path(), &socket, "127.0.0.1:0".parse().unwrap(), None)
                .await
                .unwrap();

            let db_path = dir.path().join("analysis.sqlite");
            let image_root = dir.path().join("analysis");
            let mut store = AnalysisStore::open(&db_path, &image_root).unwrap();
            let run_id = store
                .live_run(NewRun {
                    kind: RunKind::Live,
                    model: "rf-detr-nano@1".to_owned(),
                    model_sha256: "test-hash".to_owned(),
                    compute: "ane".to_owned(),
                    label: None,
                    started_us: 0,
                })
                .unwrap()
                .id;
            let store = Arc::new(Mutex::new(store));
            if with_analysis {
                let reader_store = store.clone();
                server.set_analysis(AnalysisRoutes {
                    images_ready: Arc::new(|| true),
                    reader: Arc::new(move || reader_store.lock().unwrap().reader()),
                    timed_reader: None,
                    timezone: timezone.to_owned(),
                });
            }
            let admin_id = id(&Uuid::new_v4().hyphenated().to_string());
            server
                .shared()
                .database(move |c| {
                    c.authorized(Credential::Owner, "unix", |a| {
                        a.put_user(
                            &admin_id,
                            Condition::Create,
                            PutUser {
                                email: None,
                                name: "admin".into(),
                                role: ApiRole::Admin,
                                grants: vec![],
                                can_switch_mode: None,
                                may_send_links: None,
                            },
                        )?;
                        Ok(())
                    })
                })
                .await
                .unwrap();
            Self {
                dir,
                server,
                store,
                run_id,
            }
        }

        pub(crate) async fn add_camera(&self, camera_id: &str, name: &str) {
            let cam_id = id(camera_id);
            let name = name.to_owned();
            self.server
                .shared()
                .database(move |c| {
                    c.authorized(Credential::Owner, "unix", |a| {
                        let put = PutCamera {
                            text_overlays_follow_defaults: None,
                            text_overlays_viewing_version: None,
                            text_overlays: None,
                            name,
                            enabled: true,
                            state: None,
                            camera_events: None,
                            sound: None,
                            speaker: None,
                            template_id: None,
                            credential_id: None,
                            management: None,
                            endpoints: PutProfiles {
                                main: Some("rtsp://127.0.0.1:554/main".into()),
                                sub: Some("rtsp://127.0.0.1:554/sub".into()),
                            },
                            settings: PutProfiles {
                                main: vec![],
                                sub: vec![],
                            },
                        };
                        a.put_resource(
                            ResourceKind::Camera,
                            &cam_id,
                            Condition::Create,
                            serde_json::to_value(put)?,
                        )?;
                        Ok(())
                    })
                })
                .await
                .unwrap();
        }

        pub(crate) async fn issue_viewer_token(&self, grants: Vec<PutGrant>) -> String {
            let user_id = id(&Uuid::new_v4().hyphenated().to_string());
            let receipt_key = id(&Uuid::new_v4().hyphenated().to_string());
            self.server
                .shared()
                .database(move |c| {
                    c.authorized(Credential::Owner, "unix", |a| {
                        a.put_user(
                            &user_id,
                            Condition::Create,
                            PutUser {
                                email: None,
                                name: "viewer".into(),
                                role: ApiRole::Viewer,
                                grants: grants.clone(),
                                can_switch_mode: None,
                                may_send_links: None,
                            },
                        )?;
                        let receipt = Receipt {
                            key: &receipt_key,
                            method: "POST",
                            target: "/v0/keys",
                            content_type: "application/json",
                            body: b"{}",
                        };
                        let issued = a.key(
                            IssueKey {
                                user_id: user_id.clone(),
                                name: "viewer-key".into(),
                                grants,
                                expires_us: None,
                            },
                            receipt,
                        )?;
                        Ok(issued.token.unwrap().expose().to_owned())
                    })
                })
                .await
                .unwrap()
        }

        /// Gives the viewer other grants.
        pub(crate) async fn put_viewer_grants(&self, grants: Vec<PutGrant>) {
            let (_, users) = self.get_owner("/v0/users").await;
            let viewer = users["items"].as_array().unwrap().iter();
            let viewer = viewer.clone().find(|u| u["value"]["name"] == "viewer");
            let user_id = id(viewer.unwrap()["id"].as_str().unwrap());
            self.server
                .shared()
                .database(move |c| {
                    c.authorized(Credential::Owner, "unix", |a| {
                        let version = a.user(&user_id)?.version;
                        a.put_user(
                            &user_id,
                            Condition::Match(version.into()),
                            PutUser {
                                email: None,
                                name: "viewer".into(),
                                role: ApiRole::Viewer,
                                grants,
                                can_switch_mode: None,
                                may_send_links: None,
                            },
                        )?;
                        Ok(())
                    })
                })
                .await
                .unwrap();
        }

        pub(crate) fn apply(&self, ops: Vec<WriteOp>) {
            self.store.lock().unwrap().apply(ops).unwrap();
        }

        pub(crate) async fn get_owner(&self, target: &str) -> (u16, Value) {
            self.request(Peer::Owner, None, target).await
        }

        pub(crate) async fn get_bearer(&self, token: &str, target: &str) -> (u16, Value) {
            self.request(
                Peer::Tls(IpAddr::V4(Ipv4Addr::LOCALHOST)),
                Some(token),
                target,
            )
            .await
        }

        /// The owner's GET with the answer's body as the server sent it.
        async fn get_owner_bytes(&self, target: &str) -> (u16, Vec<u8>) {
            self.request_bytes(Peer::Owner, None, target).await
        }

        async fn request(&self, peer: Peer, bearer: Option<&str>, target: &str) -> (u16, Value) {
            let (status, bytes) = self.request_bytes(peer, bearer, target).await;
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            (status, body)
        }

        async fn request_bytes(
            &self,
            peer: Peer,
            bearer: Option<&str>,
            target: &str,
        ) -> (u16, Vec<u8>) {
            let app = crate::http::routes()
                .with_state(self.server.shared())
                .layer(Extension(peer));
            let (client_io, server_io) = tokio::io::duplex(256 * 1024);
            let server_task = tokio::spawn(async move {
                let mut builder = hyper::server::conn::http1::Builder::new();
                builder.timer(TokioTimer::new());
                let _ = builder
                    .serve_connection(TokioIo::new(server_io), TowerToHyperService::new(app))
                    .await;
            });
            let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(client_io))
                .await
                .unwrap();
            let client_task = tokio::spawn(conn);
            let mut req = Request::builder()
                .method(Method::GET)
                .uri(target)
                .header(header::HOST, "localhost")
                .header(header::CONNECTION, "close");
            if let Some(token) = bearer {
                req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
            }
            let response = sender
                .send_request(req.body(Body::empty()).unwrap())
                .await
                .unwrap();
            let status = response.status().as_u16();
            let bytes = to_bytes(Body::new(response.into_body()), 8 * 1024 * 1024)
                .await
                .unwrap();
            drop(sender);
            let _ = client_task.await;
            let _ = server_task.await;
            (status, bytes.to_vec())
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn make_incident(
        uuid: Uuid,
        run: RunId,
        camera: &str,
        kind: &str,
        start_us: i64,
        end_us: Option<i64>,
        activity_start_us: i64,
        activity_end_us: i64,
        classes: Vec<(u16, u16)>,
        zones: Vec<String>,
    ) -> IncidentRow {
        IncidentRow {
            uuid,
            run,
            camera: camera.to_owned(),
            kind: kind.to_owned(),
            start_us,
            end_us,
            activity_start_us,
            activity_end_us,
            snapshot: None,
            motion_peak: (kind == "motion").then_some(0.5),
            motion_grid: None,
            detector_ran: None,
            camera_kind: None,
            topic: None,
            end_reason: end_us.map(|_| "ended".to_owned()),
            tracks: Vec::new(),
            classes,
            zones,
            region: None,
            with_person: None,
        }
    }

    pub(crate) fn make_track(
        uuid: Uuid,
        run: RunId,
        camera: &str,
        start_us: i64,
        last_us: i64,
        end_us: Option<i64>,
    ) -> TrackRow {
        TrackRow {
            uuid,
            run,
            camera: camera.to_owned(),
            class: 1,
            start_us,
            last_us,
            end_us,
            end_reason: end_us.map(|_| "lost".to_owned()),
            confirmed_us: Some(start_us),
            moved_us: Some(start_us),
            counted_us: None,
            stationary_since_us: None,
            max_confidence: 55_000,
            samples: 0,
        }
    }

    fn make_sample(at_us: i64, step: u16) -> SampleRow {
        SampleRow {
            at_us,
            x: 1_000 + (step % 500),
            y: 2_000 + (step % 500),
            w: 4_000,
            h: 8_000,
            confidence: 50_000,
            measured: true,
            still: false,
        }
    }

    #[tokio::test]
    async fn incidents_list_and_page() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let mut ops = Vec::new();
        for n in 1..=7_i64 {
            ops.push(WriteOp::Incident(make_incident(
                Uuid::new_v4(),
                h.run_id,
                CAM_A,
                "object",
                n * 10 * SEC,
                Some((n * 10 + 5) * SEC),
                n * 10 * SEC,
                (n * 10 + 4) * SEC,
                vec![(1, 1)],
                vec![],
            )));
        }
        h.apply(ops);

        let (status, body) = h.get_owner("/v0/incidents?limit=3").await;
        assert_eq!(status, 200, "{body}");
        let page1: IncidentPage = serde_json::from_value(body).unwrap();
        let starts1: Vec<i64> = page1
            .items
            .iter()
            .map(|i| i64::from(i.incident.start_us))
            .collect();
        assert_eq!(starts1, vec![70 * SEC, 60 * SEC, 50 * SEC]);
        let cursor1 = page1.next_cursor.expect("first page must return cursor");

        let (status, body) = h
            .get_owner(&format!("/v0/incidents?limit=3&cursor={cursor1}"))
            .await;
        assert_eq!(status, 200, "{body}");
        let page2: IncidentPage = serde_json::from_value(body).unwrap();
        let starts2: Vec<i64> = page2
            .items
            .iter()
            .map(|i| i64::from(i.incident.start_us))
            .collect();
        assert_eq!(starts2, vec![40 * SEC, 30 * SEC, 20 * SEC]);
        let cursor2 = page2.next_cursor.expect("second page must return cursor");

        let (status, body) = h
            .get_owner(&format!("/v0/incidents?limit=3&cursor={cursor2}"))
            .await;
        assert_eq!(status, 200, "{body}");
        let page3: IncidentPage = serde_json::from_value(body).unwrap();
        let starts3: Vec<i64> = page3
            .items
            .iter()
            .map(|i| i64::from(i.incident.start_us))
            .collect();
        assert_eq!(starts3, vec![10 * SEC]);
        assert!(page3.next_cursor.is_none());
    }

    #[tokio::test]
    async fn incidents_filtered_by_parent_class() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let cat_id = Uuid::new_v4();
        let person_id = Uuid::new_v4();
        h.apply(vec![
            WriteOp::Incident(make_incident(
                cat_id,
                h.run_id,
                CAM_A,
                "object",
                10 * SEC,
                Some(20 * SEC),
                12 * SEC,
                18 * SEC,
                vec![(302, 3)],
                vec![],
            )),
            WriteOp::Incident(make_incident(
                person_id,
                h.run_id,
                CAM_A,
                "object",
                30 * SEC,
                Some(40 * SEC),
                32 * SEC,
                38 * SEC,
                vec![(1, 1)],
                vec![],
            )),
        ]);

        let (status, body) = h.get_owner("/v0/incidents?classes=3").await;
        assert_eq!(status, 200, "{body}");
        let page: IncidentPage = serde_json::from_value(body).unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].id.as_str(), cat_id.hyphenated().to_string());
        assert_eq!(page.items[0].incident.classes, vec![302]);
    }

    #[tokio::test]
    async fn vehicles_find_and_count_riders() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let incident = |at: i64, classes: Vec<(u16, u16)>| {
            WriteOp::Incident(make_incident(
                Uuid::new_v4(),
                h.run_id,
                CAM_A,
                "object",
                at * SEC,
                Some((at + 5) * SEC),
                at * SEC,
                (at + 5) * SEC,
                classes,
                vec![],
            ))
        };
        h.apply(vec![
            incident(10, vec![(101, 1), (202, 2)]),
            incident(20, vec![(201, 2)]),
            incident(30, vec![(1, 1)]),
        ]);

        let (status, body) = h.get_owner("/v0/incidents?classes=2&order=asc").await;
        assert_eq!(status, 200, "{body}");
        let page: IncidentPage = serde_json::from_value(body).unwrap();
        let classes: Vec<_> = page.items.iter().map(|i| &i.incident.classes).collect();
        assert_eq!(classes, [&vec![101, 202], &vec![201]]);

        let (status, body) = h
            .get_owner("/v0/activity/days?from=1970-01-01&to=1970-01-01&tz=UTC")
            .await;
        assert_eq!(status, 200, "{body}");
        let day = &body["days"][0];
        assert_eq!(day["count"], 3);
        assert_eq!(day["by_class"], serde_json::json!({"1": 2, "2": 2}));
        assert_eq!(
            day["by_type"],
            serde_json::json!({"1": 1, "101": 1, "201": 1, "202": 1})
        );

        let (status, body) = h
            .get_owner("/v0/activity?start_us=0&end_us=60000000&resolution_us=60000000")
            .await;
        assert_eq!(status, 200, "{body}");
        let bucket = &body["cameras"][0]["buckets"][0];
        assert_eq!(bucket["by_class"], serde_json::json!({"1": 2, "2": 2}));
        assert_eq!(bucket["by_type"]["101"], 1);
    }

    #[tokio::test]
    async fn incident_by_id() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let inc_id = Uuid::new_v4();
        let snap_id = Uuid::new_v4();
        let at_us = 1_800_000_001_000_000_i64;
        let mut inc = make_incident(
            inc_id,
            h.run_id,
            CAM_A,
            "object",
            1_799_999_995_000_000,
            Some(1_800_000_012_000_000),
            1_800_000_000_000_000,
            1_800_000_002_000_000,
            vec![(1, 1)],
            vec![ZONE_1.to_owned()],
        );
        inc.snapshot = Some(snap_id);
        h.apply(vec![WriteOp::Incident(inc)]);
        h.store
            .lock()
            .unwrap()
            .append_snapshot(
                NewSnapshot {
                    uuid: snap_id,
                    incident: inc_id,
                    camera: CAM_A.to_owned(),
                    at_us,
                    media_type: "image/webp".to_owned(),
                    boxes_json: "[]".to_owned(),
                    subject: None,
                },
                vec![
                    Image {
                        width: 640,
                        height: 360,
                        bytes: b"fake-webp-640".to_vec(),
                    },
                    Image {
                        width: 320,
                        height: 180,
                        bytes: b"fake-webp-320".to_vec(),
                    },
                ],
            )
            .unwrap();

        let (status, body) = h
            .get_owner(&format!("/v0/incidents/{}", inc_id.hyphenated()))
            .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["id"], inc_id.hyphenated().to_string());
        assert_eq!(
            body["snapshot"],
            json!({
                "id": snap_id.hyphenated().to_string(),
                "at_us": at_us,
                "widths": [320, 640],
                "subject": null,
            })
        );
        let item: IncidentItem = serde_json::from_value(body).unwrap();
        assert_eq!(item.incident.zone_ids, vec![id(ZONE_1)]);

        let unknown = Uuid::new_v4();
        let (status, body) = h
            .get_owner(&format!("/v0/incidents/{}", unknown.hyphenated()))
            .await;
        assert_eq!(status, 404, "{body}");
        assert_eq!(body["code"], "not_found");
    }

    #[tokio::test]
    async fn track_with_samples() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let track_id = Uuid::new_v4();
        h.apply(vec![
            WriteOp::Track(make_track(
                track_id,
                h.run_id,
                CAM_A,
                10 * SEC,
                12 * SEC,
                None,
            )),
            WriteOp::Samples {
                track: track_id,
                samples: vec![
                    make_sample(10 * SEC, 0),
                    make_sample(11 * SEC, 1),
                    make_sample(12 * SEC, 2),
                ],
            },
            WriteOp::Track(make_track(
                track_id,
                h.run_id,
                CAM_A,
                10 * SEC,
                12 * SEC,
                Some(12 * SEC),
            )),
        ]);

        let (status, body) = h
            .get_owner(&format!(
                "/v0/tracks/{}?samples=true",
                track_id.hyphenated()
            ))
            .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(
            body["samples"],
            json!([
                [10 * SEC, 1000, 2000, 4000, 8000, 50000],
                [11 * SEC, 1001, 2001, 4000, 8000, 50000],
                [12 * SEC, 1002, 2002, 4000, 8000, 50000],
            ])
        );
        let _: TrackDetail = serde_json::from_value(body).unwrap();

        let (status, body) = h
            .get_owner(&format!("/v0/tracks/{}", track_id.hyphenated()))
            .await;
        assert_eq!(status, 200, "{body}");
        assert!(body.get("samples").is_none(), "unexpected samples: {body}");
    }

    #[tokio::test]
    async fn track_samples_are_capped() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let track_id = Uuid::new_v4();
        let total = 10_001_usize;
        let step_us = 100_000_i64;
        let last_us = (total as i64 - 1) * step_us;
        let samples: Vec<SampleRow> = (0..total)
            .map(|i| make_sample(i as i64 * step_us, (i % 60_000) as u16))
            .collect();
        h.apply(vec![
            WriteOp::Track(make_track(track_id, h.run_id, CAM_A, 0, last_us, None)),
            WriteOp::Samples {
                track: track_id,
                samples,
            },
            WriteOp::Track(make_track(
                track_id,
                h.run_id,
                CAM_A,
                0,
                last_us,
                Some(last_us),
            )),
        ]);

        let (status, body) = h
            .get_owner(&format!(
                "/v0/tracks/{}?samples=true",
                track_id.hyphenated()
            ))
            .await;
        assert_eq!(status, 200);
        let page1: TrackDetail = serde_json::from_value(body).unwrap();
        let samples1 = page1.samples.expect("samples requested");
        assert_eq!(samples1.len(), 10_000);
        assert_eq!(i64::from(samples1[0].0), 0);
        let last_of_page1 = i64::from(samples1[9_999].0);
        assert_eq!(last_of_page1, 9_999 * step_us);

        let next_start = last_of_page1 + 1;
        let (status, body) = h
            .get_owner(&format!(
                "/v0/tracks/{}?samples=true&start_us={next_start}",
                track_id.hyphenated()
            ))
            .await;
        assert_eq!(status, 200);
        let page2: TrackDetail = serde_json::from_value(body).unwrap();
        let samples2 = page2.samples.expect("samples requested");
        assert_eq!(samples2.len(), 1);
        assert_eq!(i64::from(samples2[0].0), 10_000 * step_us);
    }

    #[tokio::test]
    async fn camera_tracks_say_per_sample_whether_the_track_was_still_only_when_asked() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let track_id = Uuid::from_u128(0x5e7f_0000_0000_4000_8000_0000_0000_0208);
        // Moving, then parked for two samples, then moving off: the bit the store keeps for each sample.
        let still = |at_us: i64, step: u16, still: bool| SampleRow {
            still,
            ..make_sample(at_us, step)
        };
        h.apply(vec![
            WriteOp::Track(make_track(
                track_id,
                h.run_id,
                CAM_A,
                10 * SEC,
                40 * SEC,
                None,
            )),
            WriteOp::Samples {
                track: track_id,
                samples: vec![
                    still(10 * SEC, 0, false),
                    still(20 * SEC, 1, true),
                    still(30 * SEC, 1, true),
                    still(40 * SEC, 2, false),
                ],
            },
            WriteOp::Track(make_track(
                track_id,
                h.run_id,
                CAM_A,
                10 * SEC,
                40 * SEC,
                Some(40 * SEC),
            )),
        ]);
        let range = format!("start_us={}&end_us={}", 5 * SEC, 45 * SEC);

        let (status, body) = h
            .get_owner(&format!("/v0/cameras/{CAM_A}/tracks?{range}&still=true"))
            .await;
        assert_eq!(status, 200, "{body}");
        // The store's run UUID, the one part of the answer the test doesn't fix.
        let run = body["tracks"][0]["analysis_run_id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            body["tracks"][0]["samples"],
            json!([
                [10 * SEC, 1000, 2000, 4000, 8000, 50000, 0],
                [20 * SEC, 1001, 2001, 4000, 8000, 50000, 1],
                [30 * SEC, 1001, 2001, 4000, 8000, 50000, 1],
                [40 * SEC, 1002, 2002, 4000, 8000, 50000, 0],
            ])
        );
        let _: CameraTracks = serde_json::from_value(body).unwrap();

        // Without the opt-in (or with still=false) the answer is the old one, byte for byte: six elements a sample.
        let (status, plain) = h
            .get_owner_bytes(&format!("/v0/cameras/{CAM_A}/tracks?{range}"))
            .await;
        assert_eq!(status, 200);
        let (_, off) = h
            .get_owner_bytes(&format!("/v0/cameras/{CAM_A}/tracks?{range}&still=false"))
            .await;
        assert_eq!(plain, off);
        // And it is the answer as it was before the opt-in, fixed here.
        let expected = concat!(
            r#"{"camera_id":"00000000-0000-4000-8000-00000000000a","start_us":5000000,"end_us":45000000,"#,
            r#""tracks":[{"id":"5e7f0000-0000-4000-8000-000000000208","#,
            r#""camera_id":"00000000-0000-4000-8000-00000000000a","analysis_run_id":"RUN","#,
            r#""model_version":"rf-detr-nano@1","class":1,"start_us":10000000,"last_us":40000000,"#,
            r#""end_us":40000000,"end_reason":"lost","confirmed_us":10000000,"moved_us":10000000,"#,
            r#""stationary_since_us":null,"zone_ids":[],"max_confidence":55000,"predecessor_id":null,"#,
            r#""successor_id":null,"attributes":{},"samples":[[10000000,1000,2000,4000,8000,50000],"#,
            r#"[20000000,1001,2001,4000,8000,50000],[30000000,1001,2001,4000,8000,50000],"#,
            r#"[40000000,1002,2002,4000,8000,50000]]}]}"#,
        )
        .replace("RUN", &run);
        assert_eq!(String::from_utf8(plain).unwrap(), expected);

        // A track's own read never carries it; a still that isn't a boolean is malformed.
        let (_, body) = h
            .get_owner(&format!(
                "/v0/tracks/{}?samples=true",
                track_id.hyphenated()
            ))
            .await;
        assert_eq!(
            body["samples"][1],
            json!([20 * SEC, 1001, 2001, 4000, 8000, 50000])
        );
        let (status, body) = h
            .get_owner(&format!("/v0/cameras/{CAM_A}/tracks?{range}&still=yes"))
            .await;
        assert_eq!(status, 400, "{body}");
        assert_eq!(body["code"], "malformed");
    }

    #[tokio::test]
    async fn camera_tracks_sidecar() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let t1 = Uuid::new_v4();
        let t2 = Uuid::new_v4();
        let start = 100 * SEC;
        let end = start + 600 * SEC; // 10 min
        h.apply(vec![
            WriteOp::Track(make_track(t1, h.run_id, CAM_A, 50 * SEC, 150 * SEC, None)),
            WriteOp::Samples {
                track: t1,
                samples: vec![
                    make_sample(50 * SEC, 0),
                    make_sample(120 * SEC, 1),
                    make_sample(150 * SEC, 2),
                ],
            },
            WriteOp::Track(make_track(
                t1,
                h.run_id,
                CAM_A,
                50 * SEC,
                150 * SEC,
                Some(150 * SEC),
            )),
            WriteOp::Track(make_track(t2, h.run_id, CAM_A, 650 * SEC, 750 * SEC, None)),
            WriteOp::Samples {
                track: t2,
                samples: vec![
                    make_sample(650 * SEC, 3),
                    make_sample(700 * SEC, 4),
                    make_sample(750 * SEC, 5),
                ],
            },
            WriteOp::Track(make_track(
                t2,
                h.run_id,
                CAM_A,
                650 * SEC,
                750 * SEC,
                Some(750 * SEC),
            )),
        ]);

        let (status, body) = h
            .get_owner(&format!(
                "/v0/cameras/{CAM_A}/tracks?start_us={start}&end_us={end}"
            ))
            .await;
        assert_eq!(status, 200, "{body}");
        let sidecar: CameraTracks = serde_json::from_value(body).unwrap();
        assert_eq!(sidecar.camera_id, id(CAM_A));
        assert_eq!(sidecar.tracks.len(), 2);
        let t1_times: Vec<i64> = sidecar.tracks[0]
            .samples
            .as_ref()
            .unwrap()
            .iter()
            .map(|s| i64::from(s.0))
            .collect();
        let t2_times: Vec<i64> = sidecar.tracks[1]
            .samples
            .as_ref()
            .unwrap()
            .iter()
            .map(|s| i64::from(s.0))
            .collect();
        assert_eq!(t1_times, vec![120 * SEC, 150 * SEC]);
        assert_eq!(t2_times, vec![650 * SEC, 700 * SEC]);

        // Exact one-hour range (3,600,000,000 us) is permitted.
        let end_60m = start + 3_600_000_000;
        let (status, body) = h
            .get_owner(&format!(
                "/v0/cameras/{CAM_A}/tracks?start_us={start}&end_us={end_60m}"
            ))
            .await;
        assert_eq!(status, 200, "{body}");
        let exact_hour: CameraTracks = serde_json::from_value(body).unwrap();
        assert_eq!(exact_hour.tracks.len(), 2);

        // Range of 61 min is 422 invalid_value.
        let end_61m = start + 61 * 60 * SEC;
        let (status, body) = h
            .get_owner(&format!(
                "/v0/cameras/{CAM_A}/tracks?start_us={start}&end_us={end_61m}"
            ))
            .await;
        assert_eq!(status, 422, "{body}");
        assert_eq!(body["code"], "invalid_value");
    }

    #[tokio::test]
    async fn activity_buckets_layout() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        h.add_camera(CAM_B, "Back").await;
        h.apply(vec![WriteOp::Incident(make_incident(
            Uuid::new_v4(),
            h.run_id,
            CAM_A,
            "object",
            60 * SEC,
            Some(120 * SEC),
            65 * SEC,
            75 * SEC,
            vec![(1, 1)],
            vec![],
        ))]);

        let (status, body) = h
            .get_owner("/v0/activity?start_us=0&end_us=7200000000&resolution_us=60000000")
            .await;
        assert_eq!(status, 200, "{body}");
        let act: Activity = serde_json::from_value(body).unwrap();
        assert_eq!(i64::from(act.start_us), 0);
        assert_eq!(u64::from(act.resolution_us), 60_000_000);
        assert_eq!(act.cameras.len(), 2);
        assert_eq!(act.cameras[0].camera_id, id(CAM_A));
        assert_eq!(act.cameras[0].buckets.len(), 120);
        assert_eq!(u64::from(act.cameras[0].buckets[1].count), 1);
        assert_eq!(
            u64::from(act.cameras[0].buckets[1].active_us),
            10 * SEC as u64
        );
        assert_eq!(act.cameras[1].camera_id, id(CAM_B));
        assert_eq!(act.cameras[1].buckets.len(), 120);
        assert!(
            act.cameras[1]
                .buckets
                .iter()
                .all(|b| u64::from(b.count) == 0)
        );
    }

    #[tokio::test]
    async fn activity_resolution_floor() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let (status, body) = h
            .get_owner("/v0/activity?start_us=0&end_us=7200000000&resolution_us=1000000")
            .await;
        assert_eq!(status, 422, "{body}");
        assert_eq!(body["code"], "invalid_value");
    }

    #[tokio::test]
    async fn activity_days_tz() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        // 2026-11-01 in America/Boise is DST fall-back day (25 hours).
        let (status, body) = h
            .get_owner("/v0/activity/days?from=2026-11-01&to=2026-11-02&tz=America/Boise")
            .await;
        assert_eq!(status, 200, "{body}");
        let days: ActivityDays = serde_json::from_value(body).unwrap();
        assert_eq!(days.tz, "America/Boise");
        assert_eq!(days.days.len(), 2);
        assert_eq!(days.days[0].date, "2026-11-01");
        assert_eq!(
            i64::from(days.days[0].end_us) - i64::from(days.days[0].start_us),
            25 * 3_600 * SEC
        );
        assert_eq!(days.days[1].date, "2026-11-02");
        assert_eq!(
            i64::from(days.days[1].end_us) - i64::from(days.days[1].start_us),
            24 * 3_600 * SEC
        );
    }

    #[tokio::test]
    async fn playback_grant_required() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let inc_id = Uuid::new_v4();
        let track_id = Uuid::new_v4();
        h.apply(vec![
            WriteOp::Track(make_track(
                track_id,
                h.run_id,
                CAM_A,
                10 * SEC,
                20 * SEC,
                Some(20 * SEC),
            )),
            WriteOp::Incident(make_incident(
                inc_id,
                h.run_id,
                CAM_A,
                "object",
                10 * SEC,
                Some(20 * SEC),
                12 * SEC,
                18 * SEC,
                vec![(1, 1)],
                vec![],
            )),
        ]);
        let live_only_token = h
            .issue_viewer_token(vec![PutGrant {
                camera_id: id(CAM_A),
                live: true,
                playback: false,
                sound: false,
                talk: false,
            }])
            .await;

        for url in [
            format!("/v0/incidents?cameras={CAM_A}"),
            format!("/v0/incidents/{}", inc_id.hyphenated()),
            format!("/v0/tracks/{}", track_id.hyphenated()),
            format!("/v0/cameras/{CAM_A}/tracks?start_us=0&end_us=60000000"),
            format!(
                "/v0/activity?cameras={CAM_A}&start_us=0&end_us=60000000&resolution_us=60000000"
            ),
            format!("/v0/activity/days?cameras={CAM_A}&from=2026-11-01&to=2026-11-01"),
        ] {
            let (status, body) = h.get_bearer(&live_only_token, &url).await;
            assert_eq!(status, 404, "{url}: {body}");
            assert_eq!(body["code"], "not_found", "{url}: {body}");
        }

        let (status, body) = h.get_bearer(&live_only_token, "/v0/incidents").await;
        assert_eq!(status, 200, "{body}");
        let page: IncidentPage = serde_json::from_value(body).unwrap();
        assert!(page.items.is_empty());
        assert!(page.next_cursor.is_none());
    }

    /// A box around (0.6, 0.7), as a query has it.
    const AREA: &str = "area=0.5,0.5,0.7,0.5,0.7,0.9,0.5,0.9";

    fn grid(col: u16, row: u16) -> sw_geom::CellMask {
        let mut squares = sw_geom::CellMask::empty(20, 12);
        squares.set(col, row, true);
        squares
    }

    /// On camera A, by the second: someone walks into [`AREA`] at 103 in an event from 95 to 110; plain motion in it at 205
    /// in an event from 195 to 220, and elsewhere from 295 to 320; movement in it from 400 to 403 and at 500 that became no
    /// event. The two events' IDs.
    async fn walked_through() -> (Harness, Uuid, Uuid) {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        h.add_camera(CAM_B, "Back").await;
        let event = |kind: &str, from: i64, to: i64| {
            let ids = (Uuid::new_v4(), h.run_id);
            let (start, end) = ((from - 5) * SEC, Some((to + 10) * SEC));
            let active = (from * SEC, to * SEC);
            make_incident(
                ids.0,
                ids.1,
                CAM_A,
                kind,
                start,
                end,
                active.0,
                active.1,
                vec![],
                vec![],
            )
        };
        let track = Uuid::new_v4();
        let row = |end| make_track(track, h.run_id, CAM_A, 100 * SEC, 104 * SEC, end);
        let sample = |at: i64| {
            let x = if at < 102 { 0.1 } else { 0.55 };
            let rect = sw_geom::Rect::new(x, 0.5, 0.1, 0.3).unwrap();
            SampleRow::from_box(at * SEC, rect, 0.8, true, false)
        };
        let walker = IncidentRow {
            tracks: vec![track],
            classes: vec![(1, 1)],
            ..event("object", 100, 104)
        };
        let moved = |from, to, squares: sw_geom::CellMask| IncidentRow {
            motion_grid: Some(squares.to_bytes()),
            ..event("motion", from, to)
        };
        let (here, there) = (moved(200, 210, grid(12, 8)), moved(300, 310, grid(0, 0)));
        let ids = (walker.uuid, here.uuid);
        let movement = [205, 400, 401, 402, 500].map(|at| WriteOp::Movement {
            camera: CAM_A.into(),
            at_us: at * SEC,
            squares: grid(12, 8),
        });
        let mut ops = vec![
            WriteOp::Track(row(None)),
            WriteOp::Samples {
                track,
                samples: (100..=104).map(sample).collect(),
            },
            WriteOp::Track(row(Some(104 * SEC))),
        ];
        ops.extend([walker, here, there].map(WriteOp::Incident));
        ops.extend(movement);
        h.apply(ops);
        (h, ids.0, ids.1)
    }

    #[tokio::test]
    async fn an_area_finds_its_events_and_the_movement_that_became_none() {
        let (h, walker, motion) = walked_through().await;
        let cam = format!("cameras={CAM_A}&{AREA}");
        let list = async |query: String| {
            let (status, body) = h.get_owner(&format!("/v0/incidents?{query}")).await;
            assert_eq!(status, 200, "{query}: {body}");
            let page: IncidentPage = serde_json::from_value(body).unwrap();
            let found = page.items.iter().map(|i| {
                let id = Uuid::parse_str(&String::from(i.id.clone())).unwrap();
                (id, i.area_us.map(|at| i64::from(at) / SEC))
            });
            (found.collect::<Vec<_>>(), page.next_cursor)
        };
        let both = vec![(motion, Some(205)), (walker, Some(103))];
        assert_eq!(list(cam.clone()).await, (both, None));
        // One camera named twice is one.
        let twice = format!("cameras={CAM_A},{CAM_A}&{AREA}&classes=1");
        assert_eq!(list(twice).await.0, [(walker, Some(103))]);
        assert!(list(format!("{cam}&classes=2")).await.0.is_empty());
        // Without an area nothing says when.
        let all = list(format!("cameras={CAM_A}")).await.0;
        assert_eq!(all.len(), 3);
        assert!(all.iter().all(|e| e.1.is_none()));
        let (first, cursor) = list(format!("{cam}&limit=1")).await;
        assert_eq!(first, [(motion, Some(205))]);
        let next = format!("{cam}&limit=1&cursor={}", cursor.unwrap());
        assert_eq!(list(next).await.0, [(walker, Some(103))]);

        let range = "start_us=0&end_us=600000000&resolution_us=600000000";
        let (_, activity) = h.get_owner(&format!("/v0/activity?{cam}&{range}")).await;
        assert_eq!(
            activity["cameras"][0]["buckets"][0]["count"], 2,
            "{activity}"
        );
        let days = "from=1970-01-01&to=1970-01-01&tz=Etc/UTC";
        let (_, days) = h
            .get_owner(&format!("/v0/activity/days?{cam}&{days}"))
            .await;
        assert_eq!(days["days"][0]["count"], 2, "{days}");

        let movement = async |query: &str| {
            let target = format!("/v0/movement?camera={CAM_A}&{AREA}{query}");
            let (status, body) = h.get_owner(&target).await;
            assert_eq!(status, 200, "{query}: {body}");
            assert_eq!(body["recorded_from_us"], 180 * SEC);
            serde_json::from_value::<MovementPage>(body).unwrap()
        };
        let seconds = |page: &MovementPage| -> Vec<(i64, i64, bool)> {
            let second = |at: TimeUs| i64::from(at) / SEC;
            let items = page.items.iter();
            items
                .map(|s| (second(s.start_us), second(s.end_us), s.in_event))
                .collect()
        };
        let all = [(500, 501, false), (400, 403, false), (205, 206, true)];
        let page = movement("").await;
        assert_eq!((seconds(&page), page.next_cursor), (all.to_vec(), None));
        assert_eq!(
            seconds(&movement("&start_us=300000000&end_us=500000000").await),
            all[1..2]
        );
        let (mut paged, mut query) = (Vec::new(), "&limit=1".to_owned());
        loop {
            let page = movement(&query).await;
            paged.extend(seconds(&page));
            let Some(cursor) = page.next_cursor else {
                break;
            };
            query = format!("&limit=1&cursor={cursor}");
        }
        assert_eq!(paged, all);

        let running = &h.server.shared().analysis_available;
        running.store(true, std::sync::atomic::Ordering::Release);
        let (_, info) = h.get_owner("/v0/info").await;
        let listed = info["capabilities"].as_array().unwrap();
        assert!(listed.contains(&sw_api::INCIDENTS_AREA.into()));
    }

    #[tokio::test]
    async fn an_area_needs_one_camera_that_may_be_played_back_and_a_good_outline() {
        let (h, ..) = walked_through().await;
        let grant = |camera, playback| PutGrant {
            camera_id: id(camera),
            live: true,
            playback,
            sound: false,
            talk: false,
        };
        let token = h
            .issue_viewer_token(vec![grant(CAM_A, false), grant(CAM_B, true)])
            .await;
        // What each route asks for besides the camera and the area.
        let routes = [
            ("/v0/incidents", ""),
            (
                "/v0/activity",
                "&start_us=0&end_us=60000000&resolution_us=60000000",
            ),
            ("/v0/activity/days", "&from=1970-01-01&to=1970-01-01"),
            ("/v0/movement", ""),
        ];
        for (route, rest) in routes {
            let name = if route == "/v0/movement" {
                "camera"
            } else {
                "cameras"
            };
            let target = |camera: &str, area: &str| format!("{route}?{name}={camera}&{area}{rest}");
            // Refused before the outline is looked at, so nothing tells a hidden camera from a missing one.
            for area in [AREA, "area=x"] {
                let (status, body) = h.get_bearer(&token, &target(CAM_A, area)).await;
                assert_eq!(
                    (status, &body["code"]),
                    (404, &"not_found".into()),
                    "{route} {area}"
                );
            }
            let (status, body) = h.get_bearer(&token, &target(CAM_B, AREA)).await;
            assert_eq!(status, 200, "{route}: {body}");
            let two = format!("{CAM_A},{CAM_B}");
            let none = format!("{route}?{AREA}{rest}");
            for bad in [
                target(&two, AREA),
                none,
                target(CAM_A, "area="),
                target(CAM_A, "area=0.5,0.5,0.7,0.5,0.7"),
                target(CAM_A, "area=0.5,0.5,0.7,0.5,0.7,here"),
            ] {
                let (status, body) = h.get_owner(&bad).await;
                assert_eq!((status, &body["code"]), (400, &"malformed".into()), "{bad}");
            }
            for (area, reason) in [
                ("0.5,0.5,0.7,0.5", "too_few_points"),
                ("0.5,0.5,1.2,0.5,0.7,0.9", "out_of_range"),
                ("0.5,0.5,nan,0.5,0.7,0.9", "out_of_range"),
                ("0.5,0.5,0.7,0.9,0.7,0.5,0.5,0.9", "crossing_edges"),
                ("0.5,0.5,0.501,0.5,0.5,0.501", "too_small"),
            ] {
                let bad = target(CAM_A, &format!("area={area}"));
                let (status, body) = h.get_owner(&bad).await;
                let said = (status, &body["code"], &body["reason"], &body["field"]);
                let expected = ("invalid_value".into(), reason.into(), "area".into());
                assert_eq!(said, (422, &expected.0, &expected.1, &expected.2), "{bad}");
            }
        }
        let movement = format!("/v0/movement?camera={CAM_A}&{AREA}");
        for (rest, status, code) in [
            ("&cursor=x", 400, "invalid_cursor"),
            ("&limit=0", 422, "invalid_value"),
            ("&limit=501", 422, "invalid_value"),
            ("&start_us=5&end_us=5", 422, "invalid_value"),
        ] {
            let (got, body) = h.get_owner(&format!("{movement}{rest}")).await;
            assert_eq!((got, &body["code"]), (status, &code.into()), "{rest}");
        }
        let (status, body) = h.get_owner(&format!("/v0/movement?camera={CAM_A}")).await;
        assert_eq!((status, &body["code"]), (400, &"malformed".into()));
    }

    #[tokio::test]
    async fn bad_cursor() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let (status, body) = h.get_owner("/v0/incidents?cursor=xyz").await;
        assert_eq!(status, 400, "{body}");
        assert_eq!(body["code"], "invalid_cursor");
    }

    #[tokio::test]
    async fn server_without_analysis_answers_unavailable() {
        let h = Harness::new(false).await;
        h.add_camera(CAM_A, "Front").await;
        for url in [
            "/v0/incidents".to_owned(),
            format!("/v0/incidents/{}", Uuid::new_v4().hyphenated()),
            format!("/v0/tracks/{}", Uuid::new_v4().hyphenated()),
            format!("/v0/cameras/{CAM_A}/tracks?start_us=0&end_us=60000000"),
            "/v0/activity?start_us=0&end_us=60000000&resolution_us=60000000".to_owned(),
            "/v0/activity/days?from=2026-11-01&to=2026-11-01".to_owned(),
        ] {
            let (status, body) = h.get_owner(&url).await;
            assert_eq!(status, 503, "{url}: {body}");
            assert_eq!(body["code"], "unavailable", "{url}: {body}");
        }
    }

    #[tokio::test]
    async fn validation_auth_order_and_edge_cases() {
        let h = Harness::with_timezone(true, "America/Boise").await;
        h.add_camera(CAM_A, "Front").await;
        h.add_camera(CAM_B, "Back").await;
        let inc_b = Uuid::new_v4();
        let track_b = Uuid::new_v4();
        h.apply(vec![
            WriteOp::Track(make_track(
                track_b,
                h.run_id,
                CAM_B,
                10 * SEC,
                20 * SEC,
                Some(20 * SEC),
            )),
            WriteOp::Incident(make_incident(
                inc_b,
                h.run_id,
                CAM_B,
                "object",
                10 * SEC,
                Some(20 * SEC),
                12 * SEC,
                18 * SEC,
                vec![(1, 1)],
                vec![],
            )),
        ]);

        // Viewer can see CAM_A with playback, cannot see CAM_B.
        let viewer = h
            .issue_viewer_token(vec![PutGrant {
                camera_id: id(CAM_A),
                live: false,
                playback: true,
                sound: false,
                talk: false,
            }])
            .await;

        // Hidden camera in cameras= returns 404 before checking rest of query.
        for bad in [
            format!("/v0/incidents?cameras={CAM_B}&limit=0&cursor=xyz"),
            format!("/v0/activity?cameras={CAM_B}&start_us=notanumber"),
            format!("/v0/activity/days?cameras={CAM_B}&from=bad-date"),
            format!("/v0/cameras/{CAM_B}/tracks?start_us=bad"),
            format!("/v0/incidents/{}", inc_b.hyphenated()),
            format!("/v0/tracks/{}?samples=bogus", track_b.hyphenated()),
        ] {
            let (status, body) = h.get_bearer(&viewer, &bad).await;
            assert_eq!(status, 404, "{bad}: {body}");
            assert_eq!(body["code"], "not_found", "{bad}: {body}");
        }

        // Class code validation: 422 for invalid codes, 400 for non-integers.
        for url in [
            "/v0/incidents?classes=100",
            "/v0/incidents?classes=65535",
            "/v0/incidents?classes=-1",
            "/v0/activity?start_us=0&end_us=60000000&resolution_us=60000000&classes=300",
            "/v0/activity/days?from=2026-11-01&to=2026-11-01&classes=10000",
        ] {
            let (status, body) = h.get_owner(url).await;
            assert_eq!(status, 422, "{url}: {body}");
            assert_eq!(body["code"], "invalid_value", "{url}: {body}");
        }
        for url in [
            "/v0/incidents?classes=abc",
            "/v0/incidents?classes=",
            "/v0/incidents?zones=not-a-uuid",
            "/v0/incidents?kinds=",
            "/v0/incidents?cameras=",
            "/v0/activity/days?from=2026-02-29&to=2026-03-01",
        ] {
            let (status, body) = h.get_owner(url).await;
            assert_eq!(status, 400, "{url}: {body}");
            assert_eq!(body["code"], "malformed", "{url}: {body}");
        }

        // Limit bounds, reversed ranges, bucket cap, 62-day cap, unknown tz, dates outside TimeUs.
        for url in [
            "/v0/incidents?limit=0",
            "/v0/incidents?limit=501",
            "/v0/incidents?start_us=20&end_us=20",
            "/v0/incidents?start_us=30&end_us=20",
            "/v0/activity?start_us=60000000&end_us=60000000&resolution_us=60000000",
            "/v0/activity?start_us=0&end_us=120000000001&resolution_us=60000000",
            "/v0/activity/days?from=2026-11-02&to=2026-11-01",
            "/v0/activity/days?from=2026-07-01&to=2026-09-01",
            "/v0/activity/days?from=2026-11-01&to=2026-11-01&tz=Mars/Olympus",
            "/v0/activity/days?from=1600-01-01&to=1600-01-02",
            "/v0/activity/days?from=2300-01-01&to=2300-01-02",
        ] {
            let (status, body) = h.get_owner(url).await;
            assert_eq!(status, 422, "{url}: {body}");
            assert_eq!(body["code"], "invalid_value", "{url}: {body}");
        }

        // 62 inclusive days (July + August) succeeds, default timezone from AnalysisRoutes is used,
        // and unknown query parameters are ignored.
        let (status, body) = h
            .get_owner("/v0/activity/days?from=2026-07-01&to=2026-08-31&unknown_param=1")
            .await;
        assert_eq!(status, 200, "{body}");
        let days: ActivityDays = serde_json::from_value(body).unwrap();
        assert_eq!(days.tz, "America/Boise");
        assert_eq!(days.days.len(), 62);

        // Viewer with zero playback cameras still gets empty results without leaking CAM_B.
        let no_playback = h
            .issue_viewer_token(vec![PutGrant {
                camera_id: id(CAM_B),
                live: true,
                playback: false,
                sound: false,
                talk: false,
            }])
            .await;
        let (status, body) = h
            .get_bearer(
                &no_playback,
                "/v0/activity?start_us=0&end_us=60000000&resolution_us=60000000",
            )
            .await;
        assert_eq!(status, 200, "{body}");
        let act: Activity = serde_json::from_value(body).unwrap();
        assert!(act.cameras.is_empty());

        let (status, body) = h
            .get_bearer(
                &no_playback,
                "/v0/activity/days?from=2026-11-01&to=2026-11-02",
            )
            .await;
        assert_eq!(status, 200, "{body}");
        let days: ActivityDays = serde_json::from_value(body).unwrap();
        assert_eq!(days.days.len(), 2);
        assert_eq!(
            i64::from(days.days[0].end_us) - i64::from(days.days[0].start_us),
            25 * 3_600 * SEC
        );
        assert_eq!(u64::from(days.days[0].count), 0);

        // Out-of-TimeUs dates also return 422 when the caller has zero playback cameras.
        for url in [
            "/v0/activity/days?from=1600-01-01&to=1600-01-02",
            "/v0/activity/days?from=2300-01-01&to=2300-01-02",
        ] {
            let (status, body) = h.get_bearer(&no_playback, url).await;
            assert_eq!(status, 422, "{url}: {body}");
            assert_eq!(body["code"], "invalid_value", "{url}: {body}");
        }

        // Request order is preserved for cameras= and duplicates are deduplicated.
        let (status, body) = h
            .get_owner(&format!(
                "/v0/activity?cameras={CAM_B},{CAM_A},{CAM_B}&start_us=0&end_us=60000000&resolution_us=60000000"
            ))
            .await;
        assert_eq!(status, 200, "{body}");
        let act: Activity = serde_json::from_value(body).unwrap();
        let cam_ids: Vec<Id> = act.cameras.into_iter().map(|c| c.camera_id).collect();
        assert_eq!(cam_ids, vec![id(CAM_B), id(CAM_A)]);

        // samples=false on camera tracks omits the samples key.
        let (status, body) = h
            .get_owner(&format!(
                "/v0/cameras/{CAM_B}/tracks?start_us=0&end_us=60000000&samples=false"
            ))
            .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["tracks"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn conversions_match_api_fixtures() {
        let track_fixture: Value =
            serde_json::from_str(include_str!("../../sw-api/fixtures/track.json")).unwrap();
        let record = TrackRecord {
            row: TrackRow {
                uuid: Uuid::parse_str("00000000-0000-4000-8000-00000000000e").unwrap(),
                run: RunId(1),
                camera: "00000000-0000-4000-8000-000000000002".to_owned(),
                class: 1,
                start_us: 1_799_999_998_000_000,
                last_us: 1_800_000_002_000_000,
                end_us: Some(1_800_000_002_000_000),
                end_reason: Some("lost".to_owned()),
                confirmed_us: Some(1_799_999_999_000_000),
                moved_us: Some(1_800_000_000_000_000),
                counted_us: None,
                stationary_since_us: None,
                max_confidence: 59637,
                samples: 5,
            },
            run_uuid: Uuid::parse_str("00000000-0000-4000-8000-000000000012").unwrap(),
            zones: vec![(
                "00000000-0000-4000-8000-000000000010".to_owned(),
                1_799_999_999_000_000,
            )],
            model: "rf-detr-nano@1".to_owned(),
        };
        let samples = vec![
            SampleRow {
                at_us: 1_799_999_998_000_000,
                x: 13107,
                y: 26214,
                w: 6554,
                h: 19661,
                confidence: 53739,
                measured: true,
                still: false,
            },
            SampleRow {
                at_us: 1_799_999_999_000_000,
                x: 15073,
                y: 26869,
                w: 6554,
                h: 19661,
                confidence: 55049,
                measured: true,
                still: false,
            },
            SampleRow {
                at_us: 1_800_000_000_000_000,
                x: 17039,
                y: 27525,
                w: 6554,
                h: 19661,
                confidence: 56360,
                measured: true,
                still: false,
            },
            SampleRow {
                at_us: 1_800_000_001_000_000,
                x: 19005,
                y: 28180,
                w: 6554,
                h: 19661,
                confidence: 59637,
                measured: true,
                still: false,
            },
            SampleRow {
                at_us: 1_800_000_002_000_000,
                x: 20971,
                y: 28835,
                w: 6554,
                h: 19661,
                confidence: 57015,
                measured: true,
                still: false,
            },
        ];
        assert_eq!(
            serde_json::to_value(track_to_api(&record, Some(&samples))).unwrap(),
            track_fixture
        );

        let page_fixture: Value =
            serde_json::from_str(include_str!("../../sw-api/fixtures/incidents-page.json"))
                .unwrap();
        let inc_record = IncidentRecord {
            row: IncidentRow {
                uuid: Uuid::parse_str("00000000-0000-4000-8000-00000000000d").unwrap(),
                run: RunId(1),
                camera: "00000000-0000-4000-8000-000000000002".to_owned(),
                kind: "object".to_owned(),
                start_us: 1_799_999_995_000_000,
                end_us: Some(1_800_000_012_000_000),
                activity_start_us: 1_800_000_000_000_000,
                activity_end_us: 1_800_000_002_000_000,
                snapshot: Some(Uuid::parse_str("00000000-0000-4000-8000-000000000013").unwrap()),
                motion_peak: None,
                motion_grid: None,
                detector_ran: Some(true),
                camera_kind: None,
                topic: None,
                end_reason: Some("ended".to_owned()),
                tracks: vec![Uuid::parse_str("00000000-0000-4000-8000-00000000000e").unwrap()],
                classes: vec![(1, 1)],
                zones: vec!["00000000-0000-4000-8000-000000000010".to_owned()],
                region: None,
                with_person: None,
            },
            snapshot_at_us: Some(1_800_000_001_000_000),
            snapshot_widths: vec![320, 640],
            snapshot_subject: Some(sw_analysis_store::StoredSubject {
                region: sw_geom::Rect {
                    x: 0.3,
                    y: 0.3,
                    w: 0.4,
                    h: 0.4,
                },
                width: 256,
                height: 144,
            }),
            related: Vec::new(),
            found_later: None,
            area_us: None,
        };
        assert_eq!(
            serde_json::to_value(incident_to_api(&inc_record)).unwrap(),
            page_fixture["items"][0]
        );
    }

    #[tokio::test]
    async fn camera_events_capability_and_camera_incidents_over_http() {
        let h = Harness::new(true).await;
        let cam_str = "00000000-0000-4000-8000-0000000000aa";
        h.add_camera(cam_str, "Front").await;
        let run = h.run_id;
        let cam_inc = Uuid::new_v4();
        let obj_inc = Uuid::new_v4();
        {
            let mut store = h.store.lock().unwrap();
            store
                .apply(vec![
                    WriteOp::Incident(IncidentRow {
                        uuid: cam_inc,
                        run,
                        camera: cam_str.to_owned(),
                        kind: "camera".to_owned(),
                        start_us: 10 * SEC,
                        end_us: Some(25 * SEC),
                        activity_start_us: 10 * SEC,
                        activity_end_us: 25 * SEC,
                        snapshot: None,
                        motion_peak: None,
                        motion_grid: None,
                        detector_ran: None,
                        camera_kind: Some("person".to_owned()),
                        topic: Some("tns1:RuleEngine/MyRuleDetector/PeopleDetect".to_owned()),
                        end_reason: Some("ended".to_owned()),
                        tracks: vec![],
                        classes: vec![],
                        zones: vec![],
                        region: None,
                        with_person: None,
                    }),
                    WriteOp::Incident(IncidentRow {
                        uuid: obj_inc,
                        run,
                        camera: cam_str.to_owned(),
                        kind: "object".to_owned(),
                        start_us: 12 * SEC,
                        end_us: Some(20 * SEC),
                        activity_start_us: 12 * SEC,
                        activity_end_us: 18 * SEC,
                        snapshot: None,
                        motion_peak: None,
                        motion_grid: None,
                        detector_ran: Some(true),
                        camera_kind: None,
                        topic: None,
                        end_reason: Some("ended".to_owned()),
                        tracks: vec![],
                        classes: vec![(1, 1)],
                        zones: vec![],
                        region: None,
                        with_person: None,
                    }),
                ])
                .unwrap();
        }

        // /v0/info advertises incidents.camera_events.
        let (status, info) = h.get_owner("/v0/info").await;
        assert_eq!(status, 200);
        let caps: Vec<&str> = info["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(
            caps.contains(&sw_api::INCIDENTS_CAMERA_EVENTS),
            "missing incidents.camera_events in {caps:?}"
        );

        // Default GET /v0/incidents excludes camera incidents, but links them in `related`.
        let (status, page) = h.get_owner("/v0/incidents").await;
        assert_eq!(status, 200);
        let items = page["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["id"], obj_inc.hyphenated().to_string());
        assert_eq!(
            items[0]["related"],
            serde_json::json!([cam_inc.hyphenated().to_string()])
        );

        // GET /v0/incidents?kinds=camera returns the camera incident with camera_kind, topic, related.
        let (status, page) = h.get_owner("/v0/incidents?kinds=camera").await;
        assert_eq!(status, 200);
        let items = page["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["id"], cam_inc.hyphenated().to_string());
        assert_eq!(items[0]["kind"], "camera");
        assert_eq!(items[0]["camera_kind"], "person");
        assert_eq!(
            items[0]["topic"],
            "tns1:RuleEngine/MyRuleDetector/PeopleDetect"
        );
        assert_eq!(
            items[0]["related"],
            serde_json::json!([obj_inc.hyphenated().to_string()])
        );
    }

    #[tokio::test]
    async fn left_object_and_object_removed_incidents_excluded_from_default_list_and_returned_with_fields()
     {
        const T0: i64 = 1_800_000_000_000_000;
        let rig = Harness::new(true).await;
        let cam = "00000000-0000-4000-8000-0000000000a1";
        let zone = "00000000-0000-4000-8000-0000000000b1";
        rig.add_camera(cam, "Porch").await;
        let obj_id = Uuid::from_u128(0x101);
        let left_id = Uuid::from_u128(0x102);
        let rem_id = Uuid::from_u128(0x103);

        let mut left = make_incident(
            left_id,
            rig.run_id,
            cam,
            "left_object",
            T0,
            Some(T0 + 30 * SEC),
            T0,
            T0 + 30 * SEC,
            vec![],
            vec![zone.to_owned()],
        );
        left.region = Some(sw_geom::Rect::new(0.25, 0.30, 0.125, 0.25).unwrap());
        left.with_person = Some(true);

        let mut rem = make_incident(
            rem_id,
            rig.run_id,
            cam,
            "object_removed",
            T0 + 40 * SEC,
            Some(T0 + 70 * SEC),
            T0 + 40 * SEC,
            T0 + 70 * SEC,
            vec![],
            vec![zone.to_owned()],
        );
        rem.region = Some(sw_geom::Rect::new(0.25, 0.30, 0.125, 0.25).unwrap());
        rem.with_person = Some(false);

        rig.apply(vec![
            WriteOp::Incident(make_incident(
                obj_id,
                rig.run_id,
                cam,
                "object",
                T0,
                Some(T0 + 5 * SEC),
                T0,
                T0 + 5 * SEC,
                vec![(1, 1)],
                vec![],
            )),
            WriteOp::Incident(left),
            WriteOp::Incident(rem),
        ]);

        // Default GET /v0/incidents (no kinds) omits left_object and object_removed.
        let (status, default_page) = rig.get_owner("/v0/incidents").await;
        assert_eq!(status, 200, "{default_page}");
        let items = default_page["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["id"], obj_id.hyphenated().to_string());
        assert!(items[0].get("region").is_none());
        assert!(items[0].get("with_person").is_none());

        // Explicit kinds=left_object,object_removed returns both with region and with_person.
        let (status, filtered) = rig
            .get_owner("/v0/incidents?kinds=left_object,object_removed")
            .await;
        assert_eq!(status, 200, "{filtered}");
        let items = filtered["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        let left_item = items
            .iter()
            .find(|i| i["id"] == left_id.hyphenated().to_string())
            .expect("left_object item");
        assert_eq!(left_item["kind"], "left_object");
        assert_eq!(left_item["with_person"], true);
        assert_eq!(
            left_item["region"],
            serde_json::json!({"x": 0.25, "y": 0.3, "width": 0.125, "height": 0.25})
        );

        let (status, detail) = rig
            .get_owner(&format!("/v0/incidents/{}", rem_id.hyphenated()))
            .await;
        assert_eq!(status, 200, "{detail}");
        assert_eq!(detail["kind"], "object_removed");
        assert_eq!(detail["with_person"], false);
        assert_eq!(
            detail["region"],
            serde_json::json!({"x": 0.25, "y": 0.3, "width": 0.125, "height": 0.25})
        );
    }
}
