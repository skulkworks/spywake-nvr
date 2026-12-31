//! Policy validation and inheritance for both the API and recorder.
use super::{Error, Result};
use std::collections::BTreeMap;
use sw_api::{
    EffectiveSetting, Id, Origin, PutBackup, PutCamera, PutProfiles, ReadSetting, Setting,
    StoragePurpose,
};

pub(crate) fn defaults(location: Option<Id>) -> Result<PutProfiles<Vec<Setting>>> {
    let zero = 0u64.try_into()?;
    let profile = vec![
        Setting::Mode(sw_api::Mode::Continuous),
        Setting::PreRollUs(5_000_000u64.try_into()?),
        Setting::PostRollUs(10_000_000u64.try_into()?),
        Setting::MaxAgeUs(zero),
        Setting::MaxBytes(zero),
        Setting::LocationId(location),
        Setting::Codec(None),
        Setting::Width(None),
        Setting::Height(None),
        Setting::Fps(None),
        Setting::BitrateBps(None),
        Setting::BitrateMode(None),
        Setting::Quality(None),
        Setting::KeyIntervalFrames(None),
        Setting::SmartCodec(None),
        Setting::OsdClock(None),
        Setting::OsdTitle(None),
        Setting::TimeServer(None),
    ];
    // Full-size stills on by default (every 30 s) so gaps between recordings never fall back to the small,
    // blurry sub-stream stills unnoticed. Main stream only.
    let mut main = profile.clone();
    main.push(Setting::TimedStills(sw_api::TimedStills { every_s: 30 }));
    Ok(PutProfiles { main, sub: profile })
}

fn overlay(
    values: &mut BTreeMap<String, EffectiveSetting>,
    settings: &[Setting],
    origin: Origin,
    id: &Id,
) -> Result<()> {
    for leaf in settings {
        let setting: ReadSetting = serde_json::from_value(serde_json::to_value(leaf)?)?;
        values.insert(
            setting.key.clone(),
            EffectiveSetting {
                setting,
                source: origin.clone(),
                source_id: id.clone(),
            },
        );
    }
    Ok(())
}

pub(crate) fn resolve(
    backup: &PutBackup,
    installation: &Id,
    template: Option<&Id>,
    camera: Option<(&Id, &PutCamera)>,
) -> Result<sw_api::Profiles<Vec<EffectiveSetting>>> {
    let profile = |main: bool| -> Result<Vec<EffectiveSetting>> {
        let mut values = BTreeMap::new();
        let choose =
            |s: &PutProfiles<Vec<Setting>>| if main { s.main.clone() } else { s.sub.clone() };
        overlay(
            &mut values,
            &choose(&backup.defaults),
            Origin::Server,
            installation,
        )?;
        if let Some(id) = template {
            let t = backup
                .templates
                .get(id)
                .ok_or(Error::Rule("invalid_value"))?;
            overlay(&mut values, &choose(&t.settings), Origin::Template, id)?;
        }
        if let Some((id, c)) = camera {
            overlay(&mut values, &choose(&c.settings), Origin::Camera, id)?;
        }
        Ok(values.into_values().collect())
    };
    Ok(sw_api::Profiles {
        main: profile(true)?,
        sub: profile(false)?,
    })
}

fn validate_layer(layer: &PutProfiles<Vec<Setting>>, full: bool, backup: &PutBackup) -> Result<()> {
    for (is_main, settings) in [(true, &layer.main), (false, &layer.sub)] {
        let mut keys = std::collections::HashSet::new();
        let mut has_timed_stills = false;
        for setting in settings {
            let key = std::mem::discriminant(setting);
            if let Setting::TimedStills(ts) = setting {
                if !is_main {
                    return Err(Error::invalid(
                        "timed_stills_main_only",
                        "Timed stills are taken from the main stream only.",
                        Some("settings"),
                    ));
                }
                if ts.every_s != 0 && !sw_api::TIMED_STILLS_EVERY_S.contains(&ts.every_s) {
                    return Err(Error::invalid(
                        "timed_stills_cadence",
                        "Timed stills cadence must be off (0), or 10, 30 or 60 seconds.",
                        Some("settings"),
                    ));
                }
                has_timed_stills = true;
            }
            let valid = match setting {
                Setting::LocationId(Some(id)) => backup
                    .storage
                    .get(id)
                    .is_some_and(|s| matches!(s.purpose, StoragePurpose::Footage)),
                Setting::Width(Some(v)) | Setting::Height(Some(v)) => *v > 0,
                Setting::BitrateBps(Some(v)) => u64::from(*v) > 0,
                Setting::Fps(Some(v)) => v.is_finite() && *v > 0.,
                Setting::KeyIntervalFrames(Some(v)) => *v > 0,
                Setting::TimeServer(Some(v)) => {
                    !v.is_empty()
                        && v.len() <= 253
                        && v.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b".:-".contains(&b))
                }
                _ => true,
            };
            if !valid || !keys.insert(key) {
                return Err(Error::Rule("invalid_value"));
            }
        }
        let base_keys = keys.len() - usize::from(has_timed_stills);
        if full && base_keys != 18 {
            return Err(Error::Rule("invalid_value"));
        }
    }
    Ok(())
}

fn same_clock(values: sw_api::Profiles<Vec<EffectiveSetting>>) -> Result<()> {
    let server = |s: Vec<EffectiveSetting>| {
        s.into_iter()
            .find(|v| v.setting.key == "time_server")
            .and_then(|v| v.setting.value)
    };
    if server(values.main) != server(values.sub) {
        return Err(Error::Rule("invalid_value"));
    }
    Ok(())
}

/// Why a stream or management address is refused, as a reason code and words that finish "the … address …" (never the
/// address itself).
fn endpoint_fault(text: &str, management: bool) -> Option<(&'static str, &'static str)> {
    let (address, login, query) = if management {
        ("management_address", "management_login", "management_query")
    } else {
        ("stream_address", "stream_login", "stream_query")
    };
    let Ok(url) = url::Url::parse(text) else {
        return Some((address, "is not a URL"));
    };
    let scheme = if management {
        matches!(url.scheme(), "https" | "http")
    } else {
        url.scheme() == "rtsp"
    };
    if !scheme || !url.has_host() || url.fragment().is_some() {
        return Some((
            address,
            if management {
                "is not an http:// or https:// address with a host"
            } else {
                "is not an rtsp:// address with a host"
            },
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Some((
            login,
            "holds a user name or password: the camera's login is kept apart from it",
        ));
    }
    if !clean_query(&url, !management, QueryRule::Api) {
        return Some((
            query,
            if management {
                "has a query parameter the server doesn't take: only channel, subtype, stream and profile (numbers)"
            } else {
                "has a query parameter the server doesn't take: only channel, subtype, stream and profile (numbers), \
                 unicast (true or false) and proto (letters and digits)"
            },
        ));
    }
    None
}

/// Where a camera address's query is checked: the two paths kept their own rule for the routing values when the
/// Dahua parameters came in.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum QueryRule {
    /// A write through the API: a routing value is one or more digits.
    Api,
    /// The recorder's configuration file and the cameras it stored: a routing value is digits, possibly none, as that
    /// check always took, so a configuration saved under it still loads.
    File,
}

/// Whether every query parameter of a camera address is one the server takes. Every address takes the numeric routing
/// parameters (`channel`, `subtype`, `stream`, `profile`; see [`QueryRule`] for an empty value). A stream address
/// (`rtsp`) also takes the two a Dahua-family camera (Lorex among them) adds to every stream URI it reports over ONVIF,
/// `unicast` (`true` or `false`) and `proto` (1 to 16 ASCII letters and digits); a management address does not.
/// Nothing else, so no other value (a token, a login) is stored in an address.
///
/// Keys and values are compared as decoded and are case-sensitive (`Proto`, `unicast=TRUE` are refused). An encoded
/// spelling of a key is that key (`pro%74o=Onvif` is `proto=Onvif`), as the routing keys were always read; a value's
/// encoded delimiter decodes to a character no rule takes (`proto=On%26x` is refused). A repeated key is checked each
/// time and taken when each is valid: the camera receives the address as written.
pub(crate) fn clean_query(url: &url::Url, rtsp: bool, rule: QueryRule) -> bool {
    url.query_pairs().all(|(k, v)| match k.as_ref() {
        "channel" | "subtype" | "stream" | "profile" => {
            (rule == QueryRule::File || !v.is_empty()) && v.bytes().all(|b| b.is_ascii_digit())
        }
        "unicast" if rtsp => matches!(v.as_ref(), "true" | "false"),
        "proto" if rtsp => {
            !v.is_empty() && v.len() <= 16 && v.bytes().all(|b| b.is_ascii_alphanumeric())
        }
        _ => false,
    })
}

const MAX_ITEMS_PER_CAMERA: usize = 32;

const SCHEDULES: [&str; 7] = [
    "gate",
    "gate-floor-1",
    "steady-1",
    "steady-2",
    "steady-1-gate",
    "steady-2-gate",
    "always-10",
];

const DETECTOR_KEYS: [&str; 2] = ["model", "compute"];

pub(crate) const CAMERA_ANALYSIS_KEYS: [&str; 17] = [
    "enabled",
    "source",
    "schedule",
    "display_aspect",
    "mask_overlays",
    "overlay_view",
    "motion_records",
    "record_classes",
    "motion_notifies",
    "duplicate_iou",
    "duplicate_contained",
    "min_confidence",
    "strong_confidence",
    "detail_tiles",
    "detected_by",
    "preview",
    "preview_every_us",
];

/// Default installation analysis settings used when seeding a fresh or migrated database.
/// `detector.model` is `None` (analysis off until a model is installed and chosen) and
/// `detector.compute` defaults to the Neural Engine, which a machine without one takes as the GPU.
pub(crate) fn default_analysis_settings() -> sw_api::AnalysisSettings {
    sw_api::AnalysisSettings {
        detector: sw_api::DetectorSetting {
            model: None,
            compute: sw_api::Compute::Ane,
        },
        models: Vec::new(),
        defaults: sw_api::CameraAnalysisValues::default(),
        preview_max_bytes: sw_api::DEFAULT_PREVIEW_MAX_BYTES,
        timed_stills_max_bytes: sw_api::DEFAULT_TIMED_STILLS_MAX_BYTES,
        search: sw_api::SearchSetting::default(),
    }
}

fn valid_display_aspect(s: &str) -> bool {
    let Some((w, h)) = s.split_once(':') else {
        return false;
    };
    if w.is_empty()
        || h.is_empty()
        || w.starts_with('0')
        || h.starts_with('0')
        || !w.bytes().all(|b| b.is_ascii_digit())
        || !h.bytes().all(|b| b.is_ascii_digit())
    {
        return false;
    }
    let Ok(w) = w.parse::<u32>() else {
        return false;
    };
    let Ok(h) = h.parse::<u32>() else {
        return false;
    };
    (1..=64).contains(&w) && (1..=64).contains(&h)
}

/// Clean and validate polygon vertices using [`sw_geom::Polygon::new`], preserving the kept `f64` coordinates. A
/// refusal carries the reason [`sw_geom::Polygon::new`] found; for crossing edges its message names them by
/// the request's own point numbers, counted from 1.
pub(crate) fn clean_polygon(points: &[sw_api::Point]) -> Result<Vec<sw_api::Point>> {
    clean_polygon_with(points, sw_geom::first_crossing)
}

/// Checks the outline of an area drawn for a search as a zone's is, with the same reasons, about the field `area`.
pub fn validate_outline(points: &[sw_api::Point]) -> Result<sw_geom::Polygon> {
    let kept = clean_polygon(points).map_err(|e| match e {
        Error::Invalid {
            reason, message, ..
        } => Error::invalid(reason, message, Some("area")),
        e => e,
    })?;
    let kept = kept.iter().map(|p| sw_geom::Point {
        x: p.x as f32,
        y: p.y as f32,
    });
    // Just checked.
    sw_geom::Polygon::new(kept.collect()).map_err(|_| Error::Rule("invalid_value"))
}

/// [`clean_polygon`] with the crossing scan given, so a test can count its calls: it runs only once
/// [`sw_geom::Polygon::new`] has refused the outline for crossing edges, after its point count and range checks.
pub(crate) fn clean_polygon_with(
    points: &[sw_api::Point],
    first_crossing: impl FnOnce(&[sw_geom::Point]) -> Option<(usize, usize)>,
) -> Result<Vec<sw_api::Point>> {
    const FIELD: Option<&str> = Some("polygon");
    for p in points {
        if !p.x.is_finite()
            || !p.y.is_finite()
            || !(0.0..=1.0).contains(&p.x)
            || !(0.0..=1.0).contains(&p.y)
        {
            return Err(Error::invalid(
                "out_of_range",
                "Every point of the outline must be inside the picture: x and y from 0 to 1.",
                FIELD,
            ));
        }
    }
    let norm = |v: f64| if v == 0.0 { 0.0 } else { v };
    let mut kept_api: Vec<sw_api::Point> = Vec::with_capacity(points.len());
    let mut kept_geom: Vec<sw_geom::Point> = Vec::with_capacity(points.len());
    // Where each kept point is in the request, to name crossing edges as the caller numbered its points.
    let mut kept_at: Vec<usize> = Vec::with_capacity(points.len());
    for (at, &p) in points.iter().enumerate() {
        let p = sw_api::Point {
            x: norm(p.x),
            y: norm(p.y),
        };
        let gp = sw_geom::Point {
            x: p.x as f32,
            y: p.y as f32,
        };
        if kept_geom.last() != Some(&gp) {
            kept_geom.push(gp);
            kept_api.push(p);
            kept_at.push(at);
        }
    }
    if kept_geom.len() > 1 && kept_geom.last() == kept_geom.first() {
        kept_geom.pop();
        kept_api.pop();
        kept_at.pop();
    }
    // The kept points stay here for the crossing scan, which runs only on that refusal.
    sw_geom::Polygon::new(kept_geom.clone()).map_err(|e| {
        let (reason, message) = match e {
            sw_geom::GeomError::TooFewPoints => (
                "too_few_points",
                "The outline needs at least 3 different points.".to_owned(),
            ),
            sw_geom::GeomError::TooManyPoints => (
                "too_many_points",
                format!(
                    "The outline can have at most {} points.",
                    sw_geom::Polygon::MAX_POINTS
                ),
            ),
            sw_geom::GeomError::SelfIntersecting => (
                "crossing_edges",
                crossing_message(first_crossing(&kept_geom), &kept_at),
            ),
            sw_geom::GeomError::TooSmall => (
                "too_small",
                "The outline is too small: it must cover at least 0.01% of the picture.".to_owned(),
            ),
            _ => (
                "out_of_range",
                "Every point of the outline must be inside the picture: x and y from 0 to 1."
                    .to_owned(),
            ),
        };
        Error::invalid(reason, message, FIELD)
    })?;
    Ok(kept_api)
}

/// Which edges cross, by the request's point numbers counted from 1: edge `i` of the kept points runs from kept point
/// `i` to the next, the last back to the first.
fn crossing_message(crossing: Option<(usize, usize)>, kept_at: &[usize]) -> String {
    let edge = |i: usize| {
        let from = kept_at.get(i).copied()?;
        let to = kept_at.get((i + 1) % kept_at.len()).copied()?;
        Some(format!(
            "the edge from point {} to point {}",
            from + 1,
            to + 1
        ))
    };
    match crossing.and_then(|(a, b)| Some((edge(a)?, edge(b)?))) {
        Some((a, b)) => format!("The outline's edges cross or touch: {a} meets {b}."),
        None => "The outline's edges cross or touch.".to_owned(),
    }
}

/// The refusal of a zone or mask written with another camera than it has, from a direct write or an import: it never
/// moves.
pub(crate) fn camera_changed(noun: &str) -> Error {
    Error::invalid(
        "camera_changed",
        format!("A {noun} stays on its camera: draw a new one on the other camera instead."),
        Some("camera_id"),
    )
}

/// An item name as zones and masks take it: no unprintable character, 1 to 64 characters once trimmed.
fn validate_item_name(name: &str) -> Result<&str> {
    const FIELD: Option<&str> = Some("name");
    if name.chars().any(super::local::is_unprintable_display_char) {
        return Err(Error::invalid(
            "name_unprintable",
            "The name contains an invisible or control character.",
            FIELD,
        ));
    }
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(Error::invalid("name_empty", "The name is empty.", FIELD));
    }
    if trimmed.chars().count() > 64 {
        return Err(Error::invalid(
            "name_too_long",
            "The name is longer than 64 characters.",
            FIELD,
        ));
    }
    Ok(trimmed)
}

/// The checks zones and masks share, in order: the camera, the camera unchanged, the name, the name unique on the
/// camera and the cap per camera. `existing` is each other item's ID, camera and name.
fn validate_area<'a>(
    noun: &str,
    id: &Id,
    camera_id: &Id,
    name: &str,
    existing: impl Iterator<Item = (&'a Id, &'a Id, &'a str)> + Clone,
    cameras: &[Id],
) -> Result<()> {
    const CAMERA: Option<&str> = Some("camera_id");
    if !cameras.contains(camera_id) {
        return Err(Error::invalid(
            "unknown_camera",
            format!("There is no camera {}.", camera_id.as_str()),
            CAMERA,
        ));
    }
    if existing
        .clone()
        .any(|(eid, camera, _)| eid == id && camera != camera_id)
    {
        return Err(camera_changed(noun));
    }
    let trimmed = validate_item_name(name)?;
    let mut count = 0usize;
    for (eid, camera, other) in existing {
        if eid == id || camera != camera_id {
            continue;
        }
        if other.trim() == trimmed {
            return Err(Error::invalid(
                "name_taken",
                format!("Another {noun} on this camera already has this name."),
                Some("name"),
            ));
        }
        count = count.saturating_add(1);
    }
    if count >= MAX_ITEMS_PER_CAMERA {
        return Err(Error::invalid(
            "too_many_areas",
            format!("A camera can have at most {MAX_ITEMS_PER_CAMERA} {noun}s."),
            None,
        ));
    }
    Ok(())
}

/// Validate a zone write against existing zones and active cameras.
///
/// `id` is the item being written: an existing entry with that id is left out of the name and cap checks,
/// and if it exists with another `camera_id` the write is refused (a zone never changes camera).
/// Names containing characters refused by [`is_unprintable_display_char`] are rejected; name length
/// (1 to 64 Unicode scalar values) and per-camera uniqueness are checked after trimming, and writes
/// store the trimmed name.
/// Polygon vertices are validated through [`sw_geom::Polygon::new`], which drops consecutive repeats and a
/// closing point equal to the first before checking count, bounds, self-intersection and minimum area.
/// Zone `classes` are validated using [`sw_api::valid_class_code`] plus `< 100` (top-level codes, because
/// `sw-control` has no access to `/info`), and duplicate codes are refused.
/// Each refusal is [`Error::Invalid`] with the reason of the check that refused it.
pub fn validate_zone(
    id: &Id,
    zone: &sw_api::PutZone,
    existing: &[(Id, sw_api::Zone)],
    cameras: &[Id],
) -> Result<()> {
    validate_area(
        "zone",
        id,
        &zone.camera_id,
        &zone.name,
        existing
            .iter()
            .map(|(eid, z)| (eid, &z.camera_id, z.name.as_str())),
        cameras,
    )?;
    clean_polygon(&zone.polygon)?;
    let mut seen = std::collections::HashSet::new();
    for &code in &zone.classes {
        if !sw_api::valid_class_code(code) || code >= 100 {
            return Err(Error::invalid(
                "unknown_class",
                format!(
                    "{code} is not a class code a zone can name: zones take the top-level classes, 1 to 99."
                ),
                Some("classes"),
            ));
        }
        if !seen.insert(code) {
            return Err(Error::invalid(
                "duplicate_class",
                format!("Class {code} is listed twice."),
                Some("classes"),
            ));
        }
    }
    Ok(())
}

/// Validate a mask write against existing masks and active cameras.
///
/// `id` is the item being written: an existing entry with that id is left out of the name and cap checks,
/// and if it exists with another `camera_id` the write is refused (a mask never changes camera).
/// Names containing characters refused by [`is_unprintable_display_char`] are rejected; name length
/// (1 to 64 Unicode scalar values) and per-camera uniqueness are checked after trimming, and writes
/// store the trimmed name.
/// Polygon vertices are validated through [`sw_geom::Polygon::new`].
pub fn validate_mask(
    id: &Id,
    mask: &sw_api::PutMask,
    existing: &[(Id, sw_api::Mask)],
    cameras: &[Id],
) -> Result<()> {
    validate_area(
        "mask",
        id,
        &mask.camera_id,
        &mask.name,
        existing
            .iter()
            .map(|(eid, m)| (eid, &m.camera_id, m.name.as_str())),
        cameras,
    )?;
    clean_polygon(&mask.polygon)?;
    Ok(())
}

/// Validate sparse per-camera analysis overrides.
///
/// Every key must be a field of [`sw_api::CameraAnalysisValues`] with a non-null value of the matching
/// type and range. `null` is refused for every key but `record_classes`, including `display_aspect` (a camera
/// overriding to 16:9 writes `"16:9"`), because TOML backups have no null; `record_classes` is null for anything
/// recognised, which a backup writes as `"any"` ([`crate::record_classes`]). `display_aspect` accepts `W:H` where both
/// integers are in `1..=64` with no leading zeros.
pub fn validate_camera_analysis(
    overrides: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<()> {
    for (key, value) in overrides {
        let valid = match key.as_str() {
            "enabled" | "mask_overlays" | "motion_records" | "motion_notifies" | "preview" => {
                value.is_boolean()
            }
            "source" => value.as_str().is_some_and(|s| matches!(s, "sub" | "main")),
            "schedule" => value.as_str().is_some_and(|s| SCHEDULES.contains(&s)),
            "display_aspect" => value.as_str().is_some_and(valid_display_aspect),
            "overlay_view" => value
                .as_str()
                .is_some_and(|s| matches!(s, "same" | "separate")),
            "duplicate_iou" | "duplicate_contained" => value
                .as_f64()
                .is_some_and(|x| x.is_finite() && (0.5..=1.0).contains(&x)),
            "min_confidence" => value.as_f64().is_some_and(|x| {
                x.is_finite()
                    && (sw_api::MIN_MIN_CONFIDENCE..=sw_api::MAX_MIN_CONFIDENCE).contains(&x)
            }),
            "strong_confidence" => value.as_f64().is_some_and(|x| {
                x.is_finite()
                    && (sw_api::MIN_STRONG_CONFIDENCE..=sw_api::MAX_STRONG_CONFIDENCE).contains(&x)
            }),
            "detail_tiles" => valid_detail_tiles(value),
            "detected_by" => value
                .as_str()
                .is_some_and(|s| sw_api::DETECTED_BY.contains(&s)),
            "preview_every_us" => value
                .as_u64()
                .is_some_and(|us| sw_api::PREVIEW_EVERY_US.contains(&us)),
            "record_classes" => match value {
                serde_json::Value::Null => true,
                serde_json::Value::Array(codes) => codes
                    .iter()
                    .map(|code| code.as_u64().and_then(|c| u16::try_from(c).ok()))
                    .collect::<Option<Vec<u16>>>()
                    .is_some_and(|codes| valid_record_classes(&codes)),
                _ => false,
            },
            _ => false,
        };
        if !valid {
            return Err(Error::Rule("invalid_value"));
        }
    }
    // One map that sets both is held to the order too; against the server's defaults it is checked once the camera
    // has them (`validate_confidence_order`).
    if let (Some(min), Some(strong)) = (
        overrides
            .get("min_confidence")
            .and_then(serde_json::Value::as_f64),
        overrides
            .get("strong_confidence")
            .and_then(serde_json::Value::as_f64),
    ) {
        super::confidence::check_order(min, strong, "These overrides", "strong_confidence")?;
    }
    Ok(())
}

/// A `record_classes` list: at most [`sw_api::MAX_RECORD_CLASSES`] codes, each in the class table `/info` gives
/// (`sw_geom::builtin_classes`) but unknown (0), or the no-kind code of a class with kinds there (300, Other animals:
/// `sw_incident::no_kind`), with no repeats.
pub(crate) fn valid_record_classes(codes: &[u16]) -> bool {
    let mut seen = std::collections::HashSet::new();
    codes.len() <= sw_api::MAX_RECORD_CLASSES
        && codes.iter().all(|&code| {
            code != sw_geom::UNKNOWN
                && (sw_geom::is_builtin_class(code) || is_no_kind(code))
                && seen.insert(code)
        })
}

/// Whether `code` is a top-level class's no-kind code (`parent × 100`) for a class with kinds in the class table.
pub(crate) fn is_no_kind(code: u16) -> bool {
    let parent = code / 100;
    code.is_multiple_of(100)
        && (1..100).contains(&parent)
        && sw_geom::builtin_classes()
            .iter()
            .any(|c| c.parent == Some(parent))
}

fn validate_camera_analysis_values(v: &sw_api::CameraAnalysisValues) -> Result<()> {
    if !matches!(v.source.as_str(), "sub" | "main")
        || !SCHEDULES.contains(&v.schedule.as_str())
        || v.display_aspect
            .as_deref()
            .is_some_and(|s| !valid_display_aspect(s))
        || !matches!(v.overlay_view.as_str(), "same" | "separate")
        || !v.duplicate_iou.is_finite()
        || !(0.5..=1.0).contains(&v.duplicate_iou)
        || !v.duplicate_contained.is_finite()
        || !(0.5..=1.0).contains(&v.duplicate_contained)
        || !v.min_confidence.is_finite()
        || !(sw_api::MIN_MIN_CONFIDENCE..=sw_api::MAX_MIN_CONFIDENCE).contains(&v.min_confidence)
        || !v.strong_confidence.is_finite()
        || !(sw_api::MIN_STRONG_CONFIDENCE..=sw_api::MAX_STRONG_CONFIDENCE)
            .contains(&v.strong_confidence)
        || v.detail_tiles > sw_api::MAX_DETAIL_TILES
        || !sw_api::DETECTED_BY.contains(&v.detected_by.as_str())
        || !sw_api::PREVIEW_EVERY_US.contains(&u64::from(v.preview_every_us))
        || v.record_classes
            .as_deref()
            .is_some_and(|codes| !valid_record_classes(codes))
    {
        return Err(Error::Rule("invalid_value"));
    }
    super::confidence::check_defaults(v)
}

fn valid_model_part(part: &str) -> bool {
    !part.is_empty()
        && part != "."
        && part != ".."
        && !part.contains(['@', '/', '\\'])
        && !part
            .chars()
            .any(|c| c.is_whitespace() || super::local::is_unprintable_display_char(c))
}

fn valid_model_id(s: &str) -> bool {
    let Some((name, version)) = s.split_once('@') else {
        return false;
    };
    valid_model_part(name) && valid_model_part(version)
}

/// Validate `detector.model` form (`name@version`) and all `defaults` values without checking
/// whether the model is currently installed.
pub(crate) fn validate_analysis_form(settings: &sw_api::PutAnalysisSettings) -> Result<()> {
    if let Some(model) = &settings.detector.model
        && !valid_model_id(model)
    {
        return Err(Error::Rule("invalid_value"));
    }
    if settings
        .preview_max_bytes
        .is_some_and(|cap| u64::from(cap) < sw_api::MIN_PREVIEW_MAX_BYTES)
    {
        return Err(Error::Rule("invalid_value"));
    }
    if settings
        .timed_stills_max_bytes
        .is_some_and(|cap| u64::from(cap) < sw_api::MIN_TIMED_STILLS_MAX_BYTES)
    {
        return Err(Error::invalid(
            "timed_stills_cap_too_small",
            "Timed stills space limit must be at least 10 GB.",
            Some("timed_stills_max_bytes"),
        ));
    }
    validate_camera_analysis_values(&settings.defaults)
}

/// Validate installation analysis settings against the server's installed model ids (`name@version`).
///
/// `detector.model` must be `None` or a valid `name@version` identifier present in `installed`.
/// Every field in `defaults` is validated against the same constraints as [`validate_camera_analysis`].
///
/// On `put_resource(ResourceKind::Analysis)`, this installed-model check runs only when
/// `detector.model` differs from the stored value; a PUT that keeps the stored model, configuration
/// imports, and other writes check only the `name@version` form and `defaults`.
pub fn validate_analysis(
    settings: &sw_api::PutAnalysisSettings,
    installed: &[String],
) -> Result<()> {
    validate_analysis_form(settings)?;
    if let Some(model) = &settings.detector.model
        && !installed.iter().any(|id| id == model)
    {
        return Err(Error::Rule("invalid_value"));
    }
    Ok(())
}

/// `detail_tiles` as a write may give it: a whole number up to [`sw_api::MAX_DETAIL_TILES`].
fn valid_detail_tiles(value: &serde_json::Value) -> bool {
    value
        .as_u64()
        .is_some_and(|n| n <= u64::from(sw_api::MAX_DETAIL_TILES))
}

/// Refuse any unknown key inside `detector` or `defaults` of a raw JSON analysis payload, and a `detail_tiles` number out
/// of range there: one its type can't hold would otherwise read as a malformed body.
pub(crate) fn validate_analysis_raw_keys(input: &serde_json::Value) -> Result<()> {
    let Some(obj) = input.as_object() else {
        return Err(Error::Rule("malformed"));
    };
    if let Some(detector) = obj.get("detector").and_then(serde_json::Value::as_object)
        && detector
            .keys()
            .any(|k| !DETECTOR_KEYS.contains(&k.as_str()))
    {
        return Err(Error::Rule("invalid_value"));
    }
    if let Some(defaults) = obj.get("defaults").and_then(serde_json::Value::as_object)
        && defaults
            .keys()
            .any(|k| !CAMERA_ANALYSIS_KEYS.contains(&k.as_str()))
    {
        return Err(Error::Rule("invalid_value"));
    }
    if let Some(tiles) = obj.get("defaults").and_then(|d| d.get("detail_tiles"))
        && tiles.is_number()
        && !valid_detail_tiles(tiles)
    {
        return Err(Error::Rule("invalid_value"));
    }
    Ok(())
}

/// A refusal by one of a camera's own checks: `what` finishes a sentence about the camera ("the main stream address
/// is …"). The camera being written is "this camera" and needs no name; another one is named by its public ID, never
/// by its name or any other stored value.
fn camera_refusal(own: bool, id: &Id, reason: &'static str, what: &str, field: &str) -> Error {
    let message = if own {
        let mut first = what.chars();
        first
            .next()
            .map(|c| c.to_uppercase().chain(first).collect::<String>() + ".")
            .unwrap_or_default()
    } else {
        format!("Camera {}: {what}.", id.as_str())
    };
    Error::invalid(reason, message, Some(field))
}

/// A camera's own checks, each refusal with its reason and field. `own` says it is the camera being written.
fn validate_camera(
    backup: &PutBackup,
    installation: &Id,
    id: &Id,
    c: &PutCamera,
    own: bool,
) -> Result<()> {
    let refuse = |reason, what: &str, field| camera_refusal(own, id, reason, what, field);
    if c.name.trim().is_empty() {
        return Err(refuse("name_empty", "the name is empty", "name"));
    }
    if super::items::valid_name(&c.name).is_err() {
        return Err(refuse(
            "name_too_long",
            "the name is longer than 256 bytes",
            "name",
        ));
    }
    if c.template_id
        .as_ref()
        .is_some_and(|id| !backup.templates.contains_key(id))
    {
        return Err(refuse(
            "template_missing",
            "its template is not one the server has",
            "template_id",
        ));
    }
    if c.credential_id
        .as_ref()
        .is_some_and(|id| !backup.credentials.contains_key(id))
    {
        return Err(refuse(
            "login_missing",
            "its login is not one of the server's saved logins",
            "credential_id",
        ));
    }
    for (profile, url) in [("main", &c.endpoints.main), ("sub", &c.endpoints.sub)] {
        if let Some((reason, fault)) = url.as_deref().and_then(|u| endpoint_fault(u, false)) {
            return Err(refuse(
                reason,
                &format!("the {profile} stream address {fault}"),
                &format!("endpoints.{profile}"),
            ));
        }
    }
    if let Some(m) = &c.management {
        if !matches!(m.driver.as_str(), "onvif" | "dahua") {
            return Err(refuse(
                "management_driver",
                "its management type is neither ONVIF nor Dahua",
                "management.driver",
            ));
        }
        if let Some((reason, fault)) = endpoint_fault(&m.url, true) {
            return Err(refuse(
                reason,
                &format!("the management address {fault}"),
                "management.url",
            ));
        }
    }
    validate_layer(&c.settings, false, backup).map_err(|err| match err {
        Error::Invalid {
            reason,
            message,
            field,
        } => {
            let what = message.strip_suffix('.').unwrap_or(&message).to_lowercase();
            camera_refusal(
                own,
                id,
                reason,
                &what,
                field.as_deref().unwrap_or("settings"),
            )
        }
        _ => refuse(
            "setting_invalid",
            "one of its own video or recording settings is not valid",
            "settings",
        ),
    })?;
    same_clock(resolve(
        backup,
        installation,
        c.template_id.as_ref(),
        Some((id, c)),
    )?)
    .map_err(|_| {
        refuse(
            "time_server_differs",
            "its main and sub streams would set different time servers",
            "settings",
        )
    })
}

pub(crate) fn validate(backup: &PutBackup, installation: &Id) -> Result<()> {
    validate_writing(backup, installation, None)
}

/// [`validate`] for a write of the camera `written`: a refusal by that camera's own checks speaks of it as the
/// camera being saved, and one by another camera's names that camera's ID.
pub(crate) fn validate_writing(
    backup: &PutBackup,
    installation: &Id,
    written: Option<&Id>,
) -> Result<()> {
    if backup.schema_version != 0 {
        return Err(Error::Rule("invalid_value"));
    }
    let (mut index, mut images) = (0, 0);
    let mut roots = std::collections::HashSet::new();
    for s in backup.storage.values() {
        super::items::valid_name(&s.name).map_err(|_| {
            if s.name.trim().is_empty() {
                Error::invalid("name_empty", "The name is empty.", Some("name"))
            } else {
                Error::invalid(
                    "name_too_long",
                    "The name is longer than 256 bytes.",
                    Some("name"),
                )
            }
        })?;
        if !roots.insert(&s.directory) {
            return Err(Error::invalid(
                "folder_taken",
                "Another storage location already uses this folder.",
                Some("directory"),
            ));
        }
        match s.purpose {
            StoragePurpose::Index => index += 1,
            StoragePurpose::Images => images += 1,
            StoragePurpose::Footage => {}
        }
    }
    // At most one index location, and at most one for the analysis stills.
    if index > 1 || images > 1 {
        return Err(Error::invalid(
            "purpose_taken",
            if index > 1 {
                "There is already an index location: a server has at most one."
            } else {
                "There is already an images location: a server has at most one."
            },
            Some("purpose"),
        ));
    }
    validate_layer(&backup.defaults, true, backup)?;
    same_clock(resolve(backup, installation, None, None)?)?;
    for (id, t) in &backup.templates {
        super::items::valid_name(&t.name)?;
        validate_layer(&t.settings, false, backup)?;
        if !backup
            .cameras
            .values()
            .any(|c| c.template_id.as_ref() == Some(id))
        {
            same_clock(resolve(backup, installation, Some(id), None)?)?;
        }
    }
    // The camera being written first: when it and another camera both fail, the refusal is about this one.
    let cameras = written
        .and_then(|w| backup.cameras.get_key_value(w))
        .into_iter()
        .chain(backup.cameras.iter().filter(|(id, _)| Some(*id) != written));
    for (id, c) in cameras {
        validate_camera(backup, installation, id, c, Some(id) == written)?;
    }
    let cameras: Vec<Id> = backup.cameras.keys().cloned().collect();
    let zones: Vec<(Id, sw_api::Zone)> = backup
        .zones
        .iter()
        .map(|(id, z)| {
            (
                id.clone(),
                sw_api::Zone {
                    camera_id: z.camera_id.clone(),
                    name: z.name.clone(),
                    polygon: z.polygon.clone(),
                    classes: z.classes.clone(),
                    left_objects: z.left_objects,
                },
            )
        })
        .collect();
    for (id, z) in &backup.zones {
        validate_zone(id, z, &zones, &cameras)?;
    }
    let masks: Vec<(Id, sw_api::Mask)> = backup
        .masks
        .iter()
        .map(|(id, m)| {
            (
                id.clone(),
                sw_api::Mask {
                    camera_id: m.camera_id.clone(),
                    name: m.name.clone(),
                    polygon: m.polygon.clone(),
                    applies_to: m.applies_to,
                },
            )
        })
        .collect();
    for (id, m) in &backup.masks {
        validate_mask(id, m, &masks, &cameras)?;
    }
    for (cam_id, overrides) in &backup.camera_analysis {
        if !backup.cameras.contains_key(cam_id) {
            return Err(Error::Rule("invalid_value"));
        }
        validate_camera_analysis(&overrides.0)?;
    }
    if let Some(settings) = &backup.analysis {
        validate_analysis_form(settings)?;
    }
    validate_confidence_order(backup)
}

/// A box starts from strong hits, which are detections the camera keeps, so the confidence that starts one may not
/// be below the confidence under which detections are dropped. Checked on the server's defaults and on each camera's
/// own values (its overrides over the defaults), because either side may be the one a write changes. `backup` carries
/// the defaults that will be in effect: a write or import that brings no `[analysis]` is given the stored one by its
/// caller.
fn validate_confidence_order(backup: &PutBackup) -> Result<()> {
    let defaults = backup
        .analysis
        .as_ref()
        .map_or_else(sw_api::CameraAnalysisValues::default, |a| {
            a.defaults.clone()
        });
    super::confidence::check_defaults(&defaults)?;
    for (id, overrides) in &backup.camera_analysis {
        let value = |key: &str, fallback: f64| {
            overrides
                .0
                .get(key)
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(fallback)
        };
        super::confidence::check_order(
            value("min_confidence", defaults.min_confidence),
            value("strong_confidence", defaults.strong_confidence),
            &format!("Camera {}", id.as_str()),
            "strong_confidence",
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The stream URIs Dahua-family cameras (Lorex among them) report are taken; other parameters are not.
    #[test]
    fn a_stream_address_takes_the_routing_parameters_and_dahuas_unicast_and_proto() {
        let fault = |u: &str| endpoint_fault(u, false).map(|(reason, _)| reason);
        for taken in [
            "rtsp://192.0.2.7:554/cam/realmonitor?channel=1&subtype=0",
            "rtsp://192.0.2.7:554/cam/realmonitor?channel=1&subtype=0&unicast=true&proto=Onvif",
            "rtsp://192.0.2.7/cam/realmonitor?channel=2&subtype=1&unicast=false&proto=Private3",
            "rtsp://192.0.2.7:5554/Streaming/Channels/101",
        ] {
            assert_eq!(fault(taken), None, "{taken}");
        }
        for (refused, reason) in [
            ("rtsp://192.0.2.7/x?channel=1&extra=1", "stream_query"),
            ("rtsp://192.0.2.7/x?unicast=yes", "stream_query"),
            ("rtsp://192.0.2.7/x?proto=", "stream_query"),
            ("rtsp://192.0.2.7/x?proto=On%20vif", "stream_query"),
            ("rtsp://192.0.2.7/x?proto=OnvifOnvifOnvifOn", "stream_query"),
            ("rtsp://192.0.2.7/x?channel=a", "stream_query"),
            ("rtsp://user:pass@192.0.2.7/x", "stream_login"),
            ("http://192.0.2.7/x", "stream_address"),
            ("rtsp://192.0.2.7/x#frag", "stream_address"),
            ("not a url", "stream_address"),
        ] {
            assert_eq!(fault(refused), Some(reason), "{refused}");
        }
        assert_eq!(
            endpoint_fault("http://192.0.2.7/onvif/device_service", true),
            None
        );
    }

    /// The RTSP query rule, pinned case by case.
    #[test]
    fn the_stream_query_rule_case_by_case() {
        let rtsp = |q: &str| {
            endpoint_fault(&format!("rtsp://192.0.2.7/cam/realmonitor?{q}"), false).is_none()
        };
        // Repeated keys are each checked, and taken when each is valid: the camera gets the address as written.
        assert!(rtsp("channel=1&channel=2"));
        assert!(rtsp("unicast=true&unicast=false&proto=Onvif&proto=Onvif"));
        assert!(!rtsp("channel=1&channel=x"));
        // Keys and the unicast values are case-sensitive.
        assert!(!rtsp("Proto=Onvif"));
        assert!(!rtsp("UNICAST=true"));
        assert!(!rtsp("unicast=TRUE"));
        // An empty proto, and through the API an empty routing value, are refused.
        assert!(!rtsp("proto="));
        assert!(!rtsp("profile="));
        // A value is checked as decoded: an encoded delimiter is not a letter or digit.
        assert!(!rtsp("proto=On%26x"));
        assert!(!rtsp("channel=1%262"));
        // A key is checked as decoded too, as the routing keys always were: an encoded spelling of a key is that key.
        assert!(rtsp("pro%74o=Onvif"));
        assert!(rtsp("chann%65l=1"));
        assert!(!rtsp("pro%74o=On%20vif"));
    }

    /// A camera whose template is gone is refused by its own check, which names it by ID when
    /// the refusal comes from the existing configuration while another camera is written.
    #[test]
    fn a_missing_template_is_its_own_check_and_names_an_existing_camera() {
        let id =
            |n: u8| Id::try_from(format!("00000000-0000-4000-8000-0000000000{n:02x}")).unwrap();
        let camera = |template: Option<Id>| {
            serde_json::json!({"name":"Cam","enabled":true,"template_id":template,
                "endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}})
        };
        let backup: PutBackup = serde_json::from_value(serde_json::json!({
            "schema_version": 0,
            "defaults": defaults(None).unwrap(),
            "cameras": {id(1).as_str(): camera(Some(id(9))), id(2).as_str(): camera(None)},
            "templates": {}, "storage": {}, "credentials": {}, "zones": {}, "masks": {}, "camera_analysis": {},
        }))
        .unwrap();
        let installation = id(0xf0);
        let refused = |written: Option<&Id>| match validate_writing(&backup, &installation, written)
        {
            Err(Error::Invalid {
                reason,
                message,
                field,
            }) => (reason, message, field),
            other => panic!("{other:?}"),
        };
        let (reason, message, field) = refused(Some(&id(2)));
        assert_eq!(
            (reason, field.as_deref()),
            ("template_missing", Some("template_id"))
        );
        assert_eq!(
            message,
            format!(
                "Camera {}: its template is not one the server has.",
                id(1).as_str()
            )
        );
        let (_, message, _) = refused(Some(&id(1)));
        assert_eq!(message, "Its template is not one the server has.");
    }

    /// Unicast and proto are for stream addresses only; a management address keeps its rule.
    #[test]
    fn a_management_address_does_not_take_unicast_or_proto() {
        let management =
            |q: &str| endpoint_fault(&format!("http://192.0.2.7/onvif/device_service?{q}"), true);
        assert_eq!(
            management("proto=Onvif").map(|(r, _)| r),
            Some("management_query")
        );
        assert_eq!(
            management("unicast=true").map(|(r, _)| r),
            Some("management_query")
        );
        assert_eq!(management("channel=1"), None);
    }
}
