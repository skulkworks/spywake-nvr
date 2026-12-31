//! Step outputs as store rows and mirror entries.

use sw_analysis_store::{IncidentRow, RunId, RunRow, TrackRow};
use sw_geom::{Rect, Us};
use sw_incident::{CloseReason, IncidentState};
use sw_track::report::TrackState;
use uuid::Uuid;

use super::SnapshotMeta;
use crate::camera::SnapshotBox;

/// The stored name of an incident's close reason.
pub(crate) fn close_reason(reason: CloseReason) -> &'static str {
    match reason {
        CloseReason::Ended => "ended",
        CloseReason::Split => "split",
        CloseReason::Stalled => "stalled",
        CloseReason::SettingsChanged => "settings_changed",
        CloseReason::AnalysisFailed => "analysis_failed",
        CloseReason::ServerRestart => "server_restart",
    }
}

/// The track's row. An ended track's `end_us` is its `last_us`.
pub(crate) fn track_row(camera: &str, run: RunId, s: &TrackState) -> TrackRow {
    TrackRow {
        uuid: s.id,
        run,
        camera: camera.to_string(),
        class: s.class,
        start_us: s.start_us,
        last_us: s.last_us,
        end_us: s.end.map(|_| s.last_us),
        end_reason: s.end.map(|r| r.as_str().to_string()),
        confirmed_us: s.confirmed_us,
        moved_us: s.moved_us,
        counted_us: s.counted_us,
        stationary_since_us: s.stationary_since_us,
        max_confidence: sw_geom::quantise(s.max_confidence),
        samples: 0,
    }
}

/// The incident's row, with its classes' parents and its zones as their ids.
pub(crate) fn incident_row(camera: &str, run: RunId, s: &IncidentState) -> IncidentRow {
    IncidentRow {
        uuid: s.id,
        run,
        camera: camera.to_string(),
        kind: s.kind.as_str().to_string(),
        start_us: s.start_us,
        end_us: s.end_us,
        activity_start_us: s.activity_start_us,
        activity_end_us: s.activity_end_us,
        snapshot: s.snapshot,
        motion_peak: s.motion_peak,
        motion_grid: s.motion_grid.as_ref().map(sw_geom::CellMask::to_bytes),
        detector_ran: match s.kind {
            sw_incident::Kind::LeftObject | sw_incident::Kind::ObjectRemoved => None,
            _ => Some(s.detector_ran),
        },
        camera_kind: None,
        topic: None,
        end_reason: s.close.map(|r| close_reason(r).to_string()),
        tracks: s.tracks.clone(),
        classes: s.classes.iter().map(|&c| (c, sw_geom::parent(c))).collect(),
        zones: s.zones.iter().map(|z| z.hyphenated().to_string()).collect(),
        region: s.region,
        with_person: s.with_person,
    }
}

/// A snapshot's boxes as the `snapshots.boxes` JSON: `[{track_id, class, x, y, width, height, active}]`, the box in
/// 16-bit fractions and `active` whether the member was active at the run (older rows lack it).
/// Every value is a uuid, an integer or a boolean, so nothing needs escaping.
pub(crate) fn boxes_json(boxes: &[SnapshotBox]) -> String {
    let items: Vec<String> = boxes
        .iter()
        .map(|b| {
            let [x, y, w, h] = b.rect.quantised();
            format!(
                "{{\"track_id\":\"{}\",\"class\":{},\"x\":{x},\"y\":{y},\"width\":{w},\"height\":{h},\"active\":{}}}",
                b.track.hyphenated(),
                b.class,
                b.active
            )
        })
        .collect();
    format!("[{}]", items.join(","))
}

/// A region in the API's fractions, rounded to six decimals (a thousandth of a pixel on a 640×360 picture), so a
/// region cut at whole pixels reads as the fractions it is (0.3, not 0.30000001192092896).
pub(crate) fn api_region(r: Rect) -> sw_api::Region {
    let f = |v: f32| (f64::from(v) * 1e6).round() / 1e6;
    sw_api::Region {
        x: f(r.x),
        y: f(r.y),
        width: f(r.w),
        height: f(r.h),
    }
}

/// A track's or incident's id as the mirror's `Id`.
pub(crate) fn api_id(uuid: Uuid) -> Option<sw_api::Id> {
    id(uuid)
}

fn id(uuid: Uuid) -> Option<sw_api::Id> {
    sw_api::Id::try_from(uuid.hyphenated().to_string()).ok()
}

fn time(us: Us) -> Option<sw_api::TimeUs> {
    sw_api::TimeUs::try_from(us).ok()
}

fn opt_time(us: Option<Us>) -> Option<Option<sw_api::TimeUs>> {
    match us {
        None => Some(None),
        Some(us) => time(us).map(Some),
    }
}

/// The camera id as the mirror's `Id` (the control database's camera ids are uuids); `None` for any other id.
pub(crate) fn camera_id(camera: &str) -> Option<sw_api::Id> {
    sw_api::Id::try_from(camera.to_string()).ok()
}

/// The track's mirror value; `None` when a value is outside the API's range (a camera id that is not a uuid, a
/// time beyond 2^53 µs).
pub(crate) fn api_track(camera: &str, run: &RunRow, s: &TrackState) -> Option<sw_api::Track> {
    Some(sw_api::Track {
        camera_id: camera_id(camera)?,
        analysis_run_id: Some(id(run.uuid)?),
        model_version: Some(run.run.model.clone()),
        class: s.class,
        start_us: time(s.start_us)?,
        last_us: time(s.last_us)?,
        end_us: opt_time(s.end.map(|_| s.last_us))?,
        end_reason: s.end.map(|r| r.as_str().to_string()),
        confirmed_us: opt_time(s.confirmed_us)?,
        moved_us: opt_time(s.moved_us)?,
        stationary_since_us: opt_time(s.stationary_since_us)?,
        zone_ids: s
            .zones
            .iter()
            .map(|(z, _)| id(*z))
            .collect::<Option<Vec<_>>>()?,
        max_confidence: sw_geom::quantise(s.max_confidence),
        predecessor_id: None,
        successor_id: None,
        attributes: std::collections::BTreeMap::new(),
    })
}

/// The incident's mirror value, its snapshot as stored (`None` when the snapshot's metadata is not known).
pub(crate) fn api_incident(
    camera: &str,
    s: &IncidentState,
    snapshot: Option<&SnapshotMeta>,
) -> Option<sw_api::Incident> {
    let snapshot = match (s.snapshot, snapshot) {
        (Some(uuid), Some(meta)) => Some(sw_api::SnapshotRef {
            id: id(uuid)?,
            at_us: time(meta.at_us)?,
            widths: meta
                .widths
                .iter()
                .map(|&w| sw_api::Uint::try_from(u64::from(w)).ok())
                .collect::<Option<Vec<_>>>()?,
            subject: match meta.subject {
                Some((region, width)) => Some(sw_api::SubjectCrop {
                    region: api_region(region),
                    widths: vec![sw_api::Uint::try_from(u64::from(width)).ok()?],
                }),
                None => None,
            },
        }),
        _ => None,
    };
    Some(sw_api::Incident {
        camera_id: camera_id(camera)?,
        kind: s.kind.as_str().to_string(),
        start_us: time(s.start_us)?,
        end_us: opt_time(s.end_us)?,
        activity_start_us: time(s.activity_start_us)?,
        activity_end_us: time(s.activity_end_us)?,
        track_ids: s
            .tracks
            .iter()
            .map(|t| id(*t))
            .collect::<Option<Vec<_>>>()?,
        classes: s.classes.clone(),
        zone_ids: s.zones.iter().map(|z| id(*z)).collect::<Option<Vec<_>>>()?,
        snapshot,
        motion_peak: s.motion_peak.map(f64::from),
        detector_ran: match s.kind {
            sw_incident::Kind::LeftObject | sw_incident::Kind::ObjectRemoved => None,
            _ => Some(s.detector_ran),
        },
        camera_kind: None,
        topic: None,
        related: Vec::new(),
        region: s.region.map(api_region),
        with_person: s.with_person,
        found_later: None,
    })
}
