//! A camera's analysis settings from the server's configuration, built in one place so the live analysis and
//! the replay give the step the same [`CameraConfig`] for the same configuration.
//!
//! - Incident pre-roll and post-roll come from the camera's main stream's recording policy whichever stream is
//!   analysed, or the analysed stream's when the camera has no main stream.
//! - `camera_index` and `cameras`, which stagger the steady schedules, are the camera's place among every configured
//!   camera with analysis enabled, sorted by id, and their count, whichever cameras a command selects.
//! - Zones label tracks; every mask polygon goes into the motion mask, and `motion_and_detection` ones also filter
//!   detections. With `mask_overlays` on (the default), the analysed stream's burned-in overlay rectangles
//!   ([`CameraAnalysis::osd`]) go into the motion mask too, each grown by 0.01. A change of
//!   them changes the mask only ([`crate::analysis`] applies it with `set_masks`): no rebuild, no track ends.
//! - `preview: false` stores no preview pictures at all, not even one at the start of the camera's picture clock;
//!   otherwise one every `preview_every_us` while the camera is quiet (10 s by default) and every 2 s while
//!   something happens. A change of either goes to the running step in place ([`crate::analysis`] applies it with
//!   `set_preview`): no rebuild, no track or incident ends.
//! - `detail_tiles` above 0 analyses the main stream whatever `source` says, with that many native tiles in each
//!   detector run ([`analysed`]).
//! - The rest is at the design's defaults.
//!
//! [`store_paths`] is where both find the analysis store's database, and [`images`] where they find its pictures.
use anyhow::{Result, anyhow, bail};
use serde_json::Value;
use std::path::{Path, PathBuf};
use sw_analysis::camera::CameraConfig;
use sw_api::{CameraAnalysisValues, Id, Item, Mask, MaskAppliesTo, Zone};
use sw_cadence::Schedule;
use sw_control::Authorized;
use sw_control::recording::{ProfilePlan, RecordingPlan};
use sw_geom::{Polygon, Us};
use sw_incident::{IncidentSettings, PreviewPolicy, SnapshotPolicy};
use sw_media::StreamKind;
use sw_motion::{Clutter, MotionParams, WatchedZone, build_mask};
use sw_track::report::{ReportSettings, ZoneRule};
use sw_track::rider::RiderSettings;
use sw_track::tracker::TrackerSettings;

const SEC: Us = 1_000_000;
/// The longest a motion interval runs before it is split. A motion incident's snapshots are held until
/// it is published, so the snapshot packs' seal grace ([`sw_analysis_store::packs::SNAPSHOT_SEAL_GRACE_US`]) must
/// outlast it, with the quiet gap and a minute for the writer's encode wait and the encode: checked when this
/// builds, so a longer cap cannot ship with a grace that refuses motion snapshots held over midnight.
const MOTION_MAX_US: Us = 600 * SEC;
/// The quiet time that closes a motion interval.
const MOTION_GAP_US: Us = 3 * SEC;
const _: () = assert!(
    MOTION_MAX_US + MOTION_GAP_US + 60 * SEC <= sw_analysis_store::packs::SNAPSHOT_SEAL_GRACE_US
);

/// The analysis store's database, `<data>/analysis.sqlite`, and the folder its image packs live in when no storage
/// location is configured for them, `<data>/analysis/`. The database stays in the data directory wherever the pictures
/// are: [`images`] says where they are.
pub(crate) fn store_paths(data: &Path) -> (PathBuf, PathBuf) {
    (data.join("analysis.sqlite"), data.join("analysis"))
}

/// The dedicated timed-stills database, `<data>/timed-stills.sqlite`, beside `analysis.sqlite`.
pub(crate) fn timed_store_path(data: &Path) -> PathBuf {
    data.join("timed-stills.sqlite")
}

/// Where the analysis stills live: the configured `images` storage location's directory, stamped by
/// the location's own file, or `<data>/analysis/` when none is configured. The one place the live analysis, the replay
/// and the admin commands find the pictures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Images {
    /// The image directory, and for a location the stamp it must hold.
    pub(crate) root: sw_analysis_store::ImageRoot,
    /// The location, when one is configured.
    pub(crate) location: Option<Id>,
    /// The location's free-space reserve (none without a location).
    pub(crate) reserve: u64,
}

/// Where the stills live as the configuration in `a`'s transaction says ([`Images`]).
pub(crate) fn images(data: &Path, a: &mut Authorized<'_>) -> sw_control::Result<Images> {
    Ok(match a.images_location()? {
        Some(l) => Images {
            root: sw_analysis_store::ImageRoot::location(&l.directory, &l.stamp, &l.tag),
            location: Some(l.id),
            reserve: l.reserve,
        },
        None => Images {
            root: sw_analysis_store::ImageRoot::data(&store_paths(data).1),
            location: None,
            reserve: 0,
        },
    })
}

/// The free-space reserve of the location `images` names, as the configuration in `a`'s transaction says now: what a
/// running server's retention reads for each pass, so a reserve edit applies without a restart while the directory
/// stays the one the start found. `None` when the configuration names another location,
/// or none: the reserve the start read then still holds until the server is started again.
pub(crate) fn reserve_now(
    data: &Path,
    a: &mut Authorized<'_>,
    started: &Images,
) -> sw_control::Result<Option<u64>> {
    let now = images(data, a)?;
    Ok((now.location == started.location).then_some(now.reserve))
}

/// The stills space cap (`preview_max_bytes`) as the configuration in `a`'s transaction says: what each retention
/// pass reads as it starts, so a new cap applies from the next pass.
pub(crate) fn preview_max_bytes(a: &mut Authorized<'_>) -> sw_control::Result<u64> {
    let installation = a.installation().clone();
    let item = a.resource(sw_control::ResourceKind::Analysis, &installation)?;
    let settings: sw_api::AnalysisSettings = serde_json::from_value(item.value)?;
    Ok(settings.preview_max_bytes.into())
}

/// The server-wide timed-stills space cap (`timed_stills_max_bytes`) as the configuration in `a`'s transaction
/// says: read as each retention pass starts so edits apply from the next pass.
pub(crate) fn timed_stills_max_bytes(a: &mut Authorized<'_>) -> sw_control::Result<u64> {
    let installation = a.installation().clone();
    let item = a.resource(sw_control::ResourceKind::Analysis, &installation)?;
    let settings: sw_api::AnalysisSettings = serde_json::from_value(item.value)?;
    Ok(settings.timed_stills_max_bytes.into())
}

/// Each configured camera's main-stream footage max age in microseconds (`Some(age)` when bounded,
/// `None` when unlimited `max_age_us == 0`), for timed-still retention per camera's footage days.
/// Returns `Ok(None)` when no recording plan is available.
pub(crate) fn timed_stills_max_age_us(
    a: &mut Authorized<'_>,
    legacy: &crate::config::Settings,
) -> sw_control::Result<Option<std::collections::BTreeMap<String, Option<i64>>>> {
    let Some(plan) = a.recording_plan(None, legacy)? else {
        return Ok(None);
    };
    let mut out = std::collections::BTreeMap::new();
    for p in plan.profiles {
        if p.kind == StreamKind::Main {
            let age = if p.max_age_us > 0 {
                Some(i64::try_from(p.max_age_us).unwrap_or(i64::MAX))
            } else {
                None
            };
            out.insert(p.camera.as_str().to_owned(), age);
        }
    }
    Ok(Some(out))
}

/// One configured camera's analysis inputs.
#[derive(Clone)]
pub(crate) struct CameraAnalysis {
    /// The camera.
    pub(crate) id: Id,
    /// Its effective analysis values.
    pub(crate) values: CameraAnalysisValues,
    /// Its display aspect as `(W, H)`, `None` for 16:9.
    pub(crate) aspect: Option<(u8, u8)>,
    /// Its zones.
    pub(crate) zones: Vec<Item<Zone>>,
    /// Its masks.
    pub(crate) masks: Vec<Item<Mask>>,
    /// The stream analysed ([`analysed`]).
    pub(crate) kind: StreamKind,
    /// Native tiles in each detector run ([`analysed`]).
    pub(crate) tiles: u8,
    /// The streams it has an address for.
    pub(crate) has: Streams,
    /// Incident pre-roll, from the main stream's recording policy.
    pub(crate) pre_us: Us,
    /// Incident post-roll, from the main stream's recording policy.
    pub(crate) post_us: Us,
    /// Place among the cameras with analysis enabled, sorted by id (for a disabled camera, the place it would take).
    pub(crate) index: usize,
    /// How many cameras have analysis enabled.
    pub(crate) cameras: usize,
    /// The analysed stream's burned-in overlay rectangles (its health's `osd_rects`), masked from motion when
    /// `mask_overlays` is on. [`cameras`] leaves them empty; the caller fills them in.
    pub(crate) osd: Vec<sw_api::OsdRect>,
}

impl CameraAnalysis {
    /// Whether the camera detects by itself (`detected_by`).
    pub(crate) fn detects_itself(&self) -> bool {
        self.values.detected_by == sw_api::BY_CAMERA
    }

    /// Analyses a camera that detects by itself as that goes: every picture is taken with what the camera says is on it,
    /// so there is no schedule to keep to, and nothing for close-up looks to look with.
    pub(crate) fn take_its_own(&mut self) {
        self.values.schedule = "always-10".into();
        self.set_detail_tiles(0);
    }

    /// Analyses the camera as if its `detail_tiles` were `tiles`, on the stream that gives.
    pub(crate) fn set_detail_tiles(&mut self, tiles: u8) {
        self.values.detail_tiles = tiles;
        (self.kind, self.tiles) = analysed(&self.values, self.has);
    }
}

/// The motion parameters every camera analyses with: the detector's defaults with the clutter filter at `normal`,
/// so wind in foliage, rain, snow, insects and flicker make no plain motion incidents. The library's own default
/// leaves the filter off, which is the behaviour without the clutter filter.
pub(crate) fn server_motion() -> MotionParams {
    MotionParams {
        clutter: Clutter::Normal,
        ..MotionParams::default()
    }
}

/// Settings a command chooses in place of a camera's own.
#[derive(Default)]
pub(crate) struct Overrides {
    /// Detector schedule name.
    pub(crate) schedule: Option<String>,
    /// Same-parent duplicate IoU.
    pub(crate) duplicate_iou: Option<f64>,
    /// Same-parent duplicate containment.
    pub(crate) duplicate_contained: Option<f64>,
    /// Lowest detection confidence the tracker uses.
    pub(crate) min_confidence: Option<f64>,
    /// Confidence at which a detection counts as a strong hit.
    pub(crate) strong_confidence: Option<f64>,
    /// Motion parameters. Default: [`server_motion`].
    pub(crate) motion: Option<MotionParams>,
    /// Left-object parameters. Default: [`sw_motion::LeftObjectParams::default`].
    pub(crate) left: Option<sw_motion::LeftObjectParams>,
    /// How tracks are reported. Default: [`ReportSettings::default`].
    pub(crate) report: Option<ReportSettings>,
    /// How long an unconfirmed track lasts. Default: the tracker's.
    pub(crate) tentative_us: Option<Us>,
    /// How long a confirmed track lasts without a match. Default: the tracker's.
    pub(crate) lost_us: Option<Us>,
}

/// Every configured camera's analysis inputs, sorted by id, read in `a`'s transaction with the recording `plan` read
/// in it too. The paged reads keep no cursor rows, so a read transaction stays read-only: a write in it would fail at
/// once (`SQLITE_BUSY_SNAPSHOT`) whenever another connection, such as the running server's analysis mirror, has
/// written since it began.
pub(crate) fn cameras(
    a: &mut Authorized<'_>,
    plan: &RecordingPlan,
) -> sw_control::Result<Vec<CameraAnalysis>> {
    a.without_keeping_pages();
    let zones: Vec<Item<Zone>> =
        all(|cursor| a.resources(sw_control::ResourceKind::Zone, 200, cursor))?;
    let masks: Vec<Item<Mask>> =
        all(|cursor| a.resources(sw_control::ResourceKind::Mask, 200, cursor))?;
    let ids: std::collections::BTreeSet<&Id> = plan.profiles.iter().map(|p| &p.camera).collect();
    let mut out = Vec::with_capacity(ids.len());
    let mut enabled = 0usize;
    for id in ids {
        let values = a.effective_analysis(id)?.values;
        let profile = |k: StreamKind| {
            plan.profiles
                .iter()
                .find(|p| &p.camera == id && p.kind == k)
        };
        let configured = |k| profile(k).is_some_and(|p| p.configured);
        let has = Streams {
            main: configured(StreamKind::Main),
            sub: configured(StreamKind::Sub),
        };
        let (kind, tiles) = analysed(&values, has);
        let roll: Option<&ProfilePlan> = profile(StreamKind::Main).or_else(|| profile(kind));
        let (pre_us, post_us) = roll.map_or((0, 0), |p| {
            (p.pre_us, Us::try_from(p.post_us).unwrap_or(Us::MAX))
        });
        out.push(CameraAnalysis {
            id: id.clone(),
            aspect: values.display_aspect.as_deref().and_then(parse_aspect),
            zones: zones
                .iter()
                .filter(|z| &z.value.camera_id == id)
                .cloned()
                .collect(),
            masks: masks
                .iter()
                .filter(|m| &m.value.camera_id == id)
                .cloned()
                .collect(),
            kind,
            tiles,
            has,
            pre_us,
            post_us,
            index: enabled,
            cameras: 0,
            osd: vec![],
            values,
        });
        if out.last().is_some_and(|c| c.values.enabled) {
            enabled = enabled.saturating_add(1);
        }
    }
    for camera in &mut out {
        camera.cameras = enabled.max(camera.index.saturating_add(1));
    }
    Ok(out)
}

/// The streams a camera has an address for. The recording plan has a profile of each kind for every camera, with an
/// address or not.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Streams {
    /// A main stream, to cut tiles from.
    pub(crate) main: bool,
    /// A sub stream.
    pub(crate) sub: bool,
}

impl Streams {
    /// Whether there is one to analyse.
    pub(crate) fn any(self) -> bool {
        self.main || self.sub
    }
}

/// The stream a camera is analysed on and its native tiles in each detector run: its main stream with `detail_tiles`
/// tiles when that is above 0, whatever `source` says; otherwise the stream `source` names, or the other one where the
/// camera has only that. One with neither keeps what `source` names: the live server does not analyse it
/// ([`Streams::any`]), and a replay reads the footage it has from before.
fn analysed(values: &CameraAnalysisValues, has: Streams) -> (StreamKind, u8) {
    if values.detail_tiles > 0 && has.main {
        (
            StreamKind::Main,
            values.detail_tiles.min(sw_analysis::tiles::MAX_TILES),
        )
    } else {
        let kind = match (has.main, has.sub) {
            (true, false) => StreamKind::Main,
            (false, true) => StreamKind::Sub,
            _ if values.source == "main" => StreamKind::Main,
            _ => StreamKind::Sub,
        };
        (kind, 0)
    }
}

/// The step's configuration for `camera`, with `overrides` in place of its own values.
pub(crate) fn camera_config(
    camera: &CameraAnalysis,
    overrides: &Overrides,
) -> Result<CameraConfig> {
    let schedule_name = overrides
        .schedule
        .as_deref()
        .unwrap_or(&camera.values.schedule);
    let schedule = Schedule::named(schedule_name)
        .map_err(|_| anyhow!("unknown schedule {schedule_name:?}"))?;
    let mut polygons = Vec::with_capacity(camera.masks.len());
    let mut detection_masks = Vec::new();
    for mask in &camera.masks {
        let p = polygon(&mask.value.polygon)?;
        if mask.value.applies_to == MaskAppliesTo::MotionAndDetection {
            detection_masks.push(p.clone());
        }
        polygons.push(p);
    }
    let mut zones = Vec::with_capacity(camera.zones.len());
    let mut left_zones = Vec::new();
    for zone in &camera.zones {
        let id = uuid::Uuid::parse_str(zone.id.as_str())
            .map_err(|_| anyhow!("a stored zone id is not a UUID"))?;
        let poly = polygon(&zone.value.polygon)?;
        if zone.value.left_objects {
            left_zones.push(WatchedZone {
                id: *id.as_bytes(),
                polygon: poly.clone(),
            });
        }
        zones.push(ZoneRule {
            id,
            polygon: poly,
            classes: zone.value.classes.clone(),
        });
    }
    let min_confidence = overrides
        .min_confidence
        .unwrap_or(camera.values.min_confidence);
    let strong_confidence = overrides
        .strong_confidence
        .unwrap_or(camera.values.strong_confidence);
    if strong_confidence < min_confidence {
        bail!(
            "the confidence to start a box ({strong_confidence}) is below the minimum confidence ({min_confidence})"
        );
    }
    let tracker = TrackerSettings {
        min_confidence: min_confidence as f32,
        strong: strong_confidence as f32,
        duplicate_iou: overrides
            .duplicate_iou
            .unwrap_or(camera.values.duplicate_iou) as f32,
        duplicate_contained: Some(
            overrides
                .duplicate_contained
                .unwrap_or(camera.values.duplicate_contained) as f32,
        ),
        tentative_us: overrides
            .tentative_us
            .unwrap_or(TrackerSettings::default().tentative_us),
        steady_lost_us: overrides
            .lost_us
            .unwrap_or(TrackerSettings::default().steady_lost_us),
        ..TrackerSettings::default()
    };
    Ok(CameraConfig {
        camera_index: camera.index,
        cameras: camera.cameras.max(camera.index.saturating_add(1)),
        schedule,
        aspect: aspect_value(camera.aspect),
        motion: overrides.motion.unwrap_or_else(server_motion),
        motion_mask: build_mask(&polygons, &overlay_rects(camera)),
        detection_masks,
        zones,
        left_zones,
        tiles: camera.tiles,
        left_params: overrides.left.unwrap_or_default(),
        saved_left_states: Vec::new(),
        tracker,
        riders: RiderSettings::default(),
        report: overrides.report.unwrap_or_default(),
        incidents: IncidentSettings {
            pre_roll_us: camera.pre_us,
            post_roll_us: camera.post_us,
            max_len_us: 1_800 * SEC,
            motion_gap_us: MOTION_GAP_US,
            motion_min_us: 2 * SEC,
            motion_max_us: MOTION_MAX_US,
            activity_hold_us: 2 * SEC,
            motion_records: camera.values.motion_records,
            record_classes: record_classes(camera.values.record_classes.as_deref()),
        },
        snapshot: SnapshotPolicy::default(),
        preview: camera.values.preview.then(|| PreviewPolicy {
            quiet_us: Us::try_from(u64::from(camera.values.preview_every_us)).unwrap_or(Us::MAX),
            ..PreviewPolicy::default()
        }),
    })
}

/// What starts a recording (`record_classes`): any for null, otherwise the list. A list longer than the grouping holds,
/// which validation never lets through, records any rather than nothing.
fn record_classes(codes: Option<&[u16]>) -> sw_incident::RecordClasses {
    codes
        .and_then(sw_incident::RecordClasses::only)
        .unwrap_or(sw_incident::RecordClasses::ANY)
}

/// The camera's overlay rectangles the motion mask leaves out: the analysed stream's, when `mask_overlays` is on.
pub(crate) fn overlay_rects(camera: &CameraAnalysis) -> Vec<sw_geom::Rect> {
    if !camera.values.mask_overlays {
        return vec![];
    }
    camera
        .osd
        .iter()
        .map(|r| sw_geom::Rect {
            x: r.x as f32,
            y: r.y as f32,
            w: r.width as f32,
            h: r.height as f32,
        })
        .collect()
}

/// Every page of a collection.
pub(crate) fn all<T: serde::de::DeserializeOwned>(
    mut page: impl FnMut(Option<&str>) -> sw_control::Result<sw_api::Page<Value>>,
) -> sw_control::Result<Vec<T>> {
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let p = page(cursor.as_deref())?;
        for item in p.items {
            out.push(serde_json::from_value(item)?);
        }
        match p.next_cursor {
            Some(next) => cursor = Some(next),
            None => return Ok(out),
        }
    }
}

/// `W:H` with both in 1..=64.
pub(crate) fn parse_aspect(text: &str) -> Option<(u8, u8)> {
    let (w, h) = text.split_once(':')?;
    let (w, h): (u8, u8) = (w.parse().ok()?, h.parse().ok()?);
    ((1..=64).contains(&w) && (1..=64).contains(&h)).then_some((w, h))
}

/// The aspect as width over height, 16:9 when `None`.
pub(crate) fn aspect_value(aspect: Option<(u8, u8)>) -> f32 {
    aspect.map_or(16.0 / 9.0, |(w, h)| f32::from(w) / f32::from(h))
}

/// The outline as the step uses it.
pub(crate) fn polygon(points: &[sw_api::Point]) -> Result<Polygon> {
    Polygon::new(
        points
            .iter()
            .map(|p| sw_geom::Point {
                x: p.x as f32,
                y: p.y as f32,
            })
            .collect(),
    )
    .map_err(|e| anyhow!("a stored polygon is not valid: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sw_control::recording::ImagesChange;
    use sw_control::{Condition, Control, Credential, ResourceKind};

    fn put_images(c: &mut Control, id: &Id, dir: &Path, reserve: u64) {
        c.authorized(Credential::Owner, "unix", |a| {
            let value = serde_json::json!({"name":"Images","directory":dir,"purpose":"images","reserve_bytes":reserve});
            let version = a.resource(ResourceKind::Storage, id)?.version;
            a.put_resource(ResourceKind::Storage, id, Condition::Match(version.into()), value)
                .map(|_| ())
        })
        .unwrap();
    }

    /// `detail_tiles` above 0 means the main stream whatever `source` says, and `source` again once it is back at 0; a
    /// camera with one stream is analysed on that one, with tiles only if it is the main stream.
    #[test]
    fn close_up_looks_mean_the_main_stream_where_there_is_one() {
        let values = |source: &str, detail_tiles| CameraAnalysisValues {
            source: source.into(),
            detail_tiles,
            ..CameraAnalysisValues::default()
        };
        let has = |main, sub| Streams { main, sub };
        for (source, tiles, has, want) in [
            ("sub", 0, has(true, true), (StreamKind::Sub, 0)),
            ("main", 0, has(true, true), (StreamKind::Main, 0)),
            ("sub", 2, has(true, true), (StreamKind::Main, 2)),
            ("main", 4, has(true, true), (StreamKind::Main, 4)),
            ("sub", 2, has(false, true), (StreamKind::Sub, 0)),
            ("main", 2, has(false, true), (StreamKind::Sub, 0)),
            ("main", 0, has(false, true), (StreamKind::Sub, 0)),
            ("sub", 0, has(true, false), (StreamKind::Main, 0)),
            ("sub", 2, has(true, false), (StreamKind::Main, 2)),
            ("main", 2, has(false, false), (StreamKind::Main, 0)),
            ("sub", 2, has(false, false), (StreamKind::Sub, 0)),
        ] {
            assert_eq!(
                analysed(&values(source, tiles), has),
                want,
                "{source} {tiles} {has:?}"
            );
        }
        // The API's limit and the analysis's are the same.
        assert_eq!(sw_api::MAX_DETAIL_TILES, sw_analysis::tiles::MAX_TILES);
    }

    /// Through [`cameras`] with the control database's own plan, which has a main profile for every camera: one with no
    /// main address stays on its sub stream, and a disabled one, whose addresses the
    /// plan leaves out, still replays the stream it was analysed on.
    #[test]
    fn close_up_looks_go_by_the_camera_s_addresses_not_the_plan_s_profiles() {
        let base = tempfile::tempdir().unwrap();
        let mut c = Control::open(base.path()).unwrap();
        let legacy = crate::config::Database::open(base.path())
            .unwrap()
            .load()
            .unwrap()
            .server;
        let sub = "rtsp://127.0.0.1/sub";
        let main = "rtsp://127.0.0.1/main";
        let camera =
            |n: u8| Id::try_from(format!("22222222-0000-4000-8000-0000000000{n:02}")).unwrap();
        let mut add = |n: u8, enabled: bool, main: Option<&str>, sub: Option<&str>| {
            let id = camera(n);
            c.authorized(Credential::Owner, "unix", |a| {
                a.put_resource(
                    ResourceKind::Camera,
                    &id,
                    Condition::Create,
                    serde_json::json!({"name":format!("C{n}"),"enabled":enabled,"endpoints":{"main":main,"sub":sub},"settings":{"main":[],"sub":[]}}),
                )?;
                let version = a.resource(ResourceKind::CameraAnalysis, &id)?.version;
                a.put_resource(
                    ResourceKind::CameraAnalysis,
                    &id,
                    Condition::Match(version.into()),
                    serde_json::json!({"detail_tiles": 2}),
                )
            })
            .unwrap();
        };
        add(1, true, None, Some(sub));
        add(2, true, Some(main), Some(sub));
        add(3, false, Some(main), Some(sub));
        add(4, false, None, Some(sub));
        add(5, true, Some(main), None);
        let got: Vec<(StreamKind, u8)> = c
            .read(Credential::Owner, "unix", |a| {
                let plan = a.recording_plan(None, &legacy)?.unwrap();
                cameras(a, &plan)
            })
            .unwrap()
            .iter()
            .map(|c| (c.kind, c.tiles))
            .collect();
        assert_eq!(
            got,
            [
                (StreamKind::Sub, 0),
                (StreamKind::Main, 2),
                (StreamKind::Main, 2),
                (StreamKind::Sub, 0),
                (StreamKind::Main, 2),
            ]
        );
    }

    /// Through [`cameras`]: a camera is analysed on a stream it has when `source` names the other, when its tiles are
    /// turned off, and when the address it was analysed on is taken away, and goes back once it is there again.
    #[test]
    fn a_camera_is_analysed_on_a_stream_it_has() {
        let base = tempfile::tempdir().unwrap();
        let mut c = Control::open(base.path()).unwrap();
        let legacy = crate::config::Database::open(base.path())
            .unwrap()
            .load()
            .unwrap()
            .server;
        let id = Id::try_from("22222222-0000-4000-8000-000000000001".to_owned()).unwrap();
        let mut put = |main: bool, sub: bool, own: serde_json::Value| {
            c.authorized(Credential::Owner, "unix", |a| {
                let at = |has: bool, name: &str| has.then(|| format!("rtsp://127.0.0.1/{name}"));
                let condition = match a.resource(ResourceKind::Camera, &id) {
                    Ok(item) => Condition::Match(item.version.into()),
                    Err(_) => Condition::Create,
                };
                a.put_resource(
                    ResourceKind::Camera,
                    &id,
                    condition,
                    serde_json::json!({"name":"C","enabled":true,"endpoints":{"main":at(main, "main"),"sub":at(sub, "sub")},"settings":{"main":[],"sub":[]}}),
                )?;
                let version = a.resource(ResourceKind::CameraAnalysis, &id)?.version;
                a.put_resource(
                    ResourceKind::CameraAnalysis,
                    &id,
                    Condition::Match(version.into()),
                    own,
                )
            })
            .unwrap();
            c.read(Credential::Owner, "unix", |a| {
                let plan = a.recording_plan(None, &legacy)?.unwrap();
                Ok(cameras(a, &plan)?.first().map(|c| (c.kind, c.tiles)))
            })
            .unwrap()
            .unwrap()
        };
        let source = |s: &str| serde_json::json!({"source": s});
        let tiles = |n: u8| serde_json::json!({"detail_tiles": n});
        let (main, sub) = (StreamKind::Main, StreamKind::Sub);
        // Only a main stream, with the default `source`: with tiles, then with them turned off.
        assert_eq!(put(true, false, tiles(2)), (main, 2));
        assert_eq!(put(true, false, tiles(0)), (main, 0));
        // A sub stream is added, then taken away again.
        assert_eq!(put(true, true, tiles(0)), (sub, 0));
        assert_eq!(put(true, false, tiles(0)), (main, 0));
        // The main stream is taken away from a camera analysed on it, by `source` and by its tiles.
        assert_eq!(put(true, true, source("main")), (main, 0));
        assert_eq!(put(false, true, source("main")), (sub, 0));
        assert_eq!(put(true, true, tiles(3)), (main, 3));
        assert_eq!(put(false, true, tiles(3)), (sub, 0));
    }

    /// A reserve edited while the server runs is the one the next retention pass reads; another location's is not.
    #[test]
    fn the_reserve_is_read_as_the_configuration_says_now() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().canonicalize().unwrap();
        let data = root.join("data");
        let dir = root.join("images");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let mut c = Control::open(&data).unwrap();
        let id = Id::try_from("11111111-0000-4000-8000-000000000127".to_owned()).unwrap();
        c.authorized(Credential::Owner, "unix", |a| {
            a.move_images_location(ImagesChange::Set {
                id: id.clone(),
                value: sw_api::PutStorage {
                    name: "Images".to_owned(),
                    directory: dir.display().to_string(),
                    purpose: sw_api::StoragePurpose::Images,
                    reserve_bytes: 5u64.try_into()?,
                },
                adopt: false,
            })
        })
        .unwrap();
        let started = c
            .read(Credential::Owner, "unix", |a| images(&data, a))
            .unwrap();
        assert_eq!(started.reserve, 5);
        let now = |c: &mut Control, started: &Images| {
            c.read(Credential::Owner, "unix", |a| {
                reserve_now(&data, a, started)
            })
            .unwrap()
        };
        assert_eq!(now(&mut c, &started), Some(5));

        put_images(&mut c, &id, &dir, 9);
        assert_eq!(now(&mut c, &started), Some(9));
        let other = Images {
            location: Some(
                Id::try_from("11111111-0000-4000-8000-000000000128".to_owned()).unwrap(),
            ),
            ..started.clone()
        };
        assert_eq!(now(&mut c, &other), None);
    }
}
