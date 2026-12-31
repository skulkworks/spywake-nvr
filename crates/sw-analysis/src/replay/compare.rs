//! The comparison a replay prints: per camera and in total, the hours replayed, detector runs per camera-hour,
//! tracks (confirmed and all) and incidents by kind, each beside the live run's over the same hours, with how many
//! incidents of each run overlap one of the other's.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use sw_analysis_store::{
    IncidentQuery, IncidentRecord, RunId, RunKind, RunRow, StoreError, StoreReader,
};
use sw_geom::Us;

use super::ReplayReport;
use super::options::{CameraRunStats, ReplayOptionsRecord, SkippedCamera};

/// What "overlap" means in the comparison, as printed with it.
pub const OVERLAP_RULE: &str = "an incident overlaps when its activity range (activity_start_us to activity_end_us, both included) intersects the activity range of an incident of the same kind on the same camera in the other run";

/// The known sources of small differences between a replay and the tables of the first measurements,
/// printed with the comparison so a reader comparing with the prototype knows them.
pub const KNOWN_DIFFERENCES: [&str; 4] = [
    "sw-motion resets only on a gap strictly over reset_gap_us in whole microseconds, where the prototype could also reset at exactly 2 s",
    "sw-cadence starts a new epoch on any step back or a gap over 2,000,000 µs with no tolerance, where the prototype's tolerance gave a different answer at a gap of exactly 2,000,001 µs and a step back of exactly 1 µs",
    "sw-track always parks a track at a gap of exactly 1 s, where the prototype's answer depended on float rounding",
    "TrackerSettings::prototype() does not reproduce the prototype for two people or animals overlapping at IoU 0.85 or more, since the same-parent duplicate rule applies to them",
];

/// The live run's tracks are read an hour at a time (`StoreReader::camera_tracks` reads at most an hour).
const HOUR_US: Us = 3_600_000_000;

/// Track counts of one run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TrackCounts {
    /// Every stored track.
    pub all: u64,
    /// Tracks that were confirmed.
    pub confirmed: u64,
}

/// Detector call counts and cumulative call durations for one run on one camera (or totalled across cameras).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DetectorCounts {
    /// Full-picture detector calls.
    pub full_calls: u64,
    /// Native-resolution tile detector calls.
    pub tile_calls: u64,
    /// Detector `detect` calls that returned an error.
    pub failed_calls: u64,
    /// Detector tickets that failed before `detect` ran (model load, closed pool, or lost reply).
    pub ticket_errors: u64,
    /// Total completed detector calls (`full_calls + tile_calls`).
    pub total_calls: u64,
    /// Full-picture detector calls per camera-hour.
    pub full_calls_per_camera_hour: f64,
    /// Tile detector calls per camera-hour.
    pub tile_calls_per_camera_hour: f64,
    /// Total detector calls per camera-hour.
    pub total_calls_per_camera_hour: f64,
    /// Cumulative full-picture detector call time in microseconds.
    pub full_time_us: u64,
    /// Cumulative tile detector call time in microseconds.
    pub tile_time_us: u64,
    /// Full-picture detector time in seconds per camera-hour.
    pub full_time_s_per_camera_hour: f64,
    /// Tile detector time in seconds per camera-hour.
    pub tile_time_s_per_camera_hour: f64,
    /// Total detector time in seconds per camera-hour.
    pub total_time_s_per_camera_hour: f64,
}

impl DetectorCounts {
    /// Builds derived per-camera-hour rates from raw counts, durations and `hours`.
    pub fn from_raw(
        full_calls: u64,
        tile_calls: u64,
        failed_calls: u64,
        ticket_errors: u64,
        full_time_us: u64,
        tile_time_us: u64,
        hours: f64,
    ) -> Self {
        let total_calls = full_calls.saturating_add(tile_calls);
        let total_time_us = full_time_us.saturating_add(tile_time_us);
        Self {
            full_calls,
            tile_calls,
            failed_calls,
            ticket_errors,
            total_calls,
            full_calls_per_camera_hour: per_hour(full_calls, hours),
            tile_calls_per_camera_hour: per_hour(tile_calls, hours),
            total_calls_per_camera_hour: per_hour(total_calls, hours),
            full_time_us,
            tile_time_us,
            full_time_s_per_camera_hour: secs_per_hour(full_time_us, hours),
            tile_time_s_per_camera_hour: secs_per_hour(tile_time_us, hours),
            total_time_s_per_camera_hour: secs_per_hour(total_time_us, hours),
        }
    }
}

/// One incident kind in both runs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KindComparison {
    /// `object` or `motion`.
    pub kind: String,
    /// The replay's incidents of this kind.
    pub replay: u64,
    /// The live run's incidents of this kind whose activity falls in the hours.
    pub live: u64,
    /// The replay's incidents that overlap one of the live run's ([`OVERLAP_RULE`]).
    pub replay_overlapping: u64,
    /// The live run's incidents that overlap one of the replay's.
    pub live_overlapping: u64,
    /// The replay's incidents that do not overlap any live incident.
    pub only_replay: u64,
    /// The live run's incidents that do not overlap any replay incident.
    pub only_live: u64,
    /// For `object` incidents: median box height in analysis pixels of `only_replay` incidents.
    pub only_replay_median_height_px: Option<f64>,
    /// For `object` incidents: median box height in analysis pixels of `only_live` incidents.
    pub only_live_median_height_px: Option<f64>,
}

/// One camera's figures, or the total over every camera.
#[derive(Clone, Debug, PartialEq)]
pub struct CameraComparison {
    /// The camera's id, or `total`.
    pub camera: String,
    /// Camera-hours replayed (the hours given, times the cameras for the total).
    pub hours: f64,
    /// Pictures the replay analysed.
    pub pictures: u64,
    /// The replay's detector runs.
    pub runs: u64,
    /// The replay's detector runs per camera-hour.
    pub runs_per_camera_hour: f64,
    /// Full-picture and tile detector call counts and call times per camera-hour.
    pub detector: DetectorCounts,
    /// The replay's tracks.
    pub replay_tracks: TrackCounts,
    /// The live run's tracks with a sample in the hours.
    pub live_tracks: TrackCounts,
    /// Incidents by kind, `motion` and `object` always listed.
    pub incidents: Vec<KindComparison>,
}

/// Errors from comparing two stored replay runs.
#[derive(Debug, thiserror::Error)]
pub enum CompareError {
    /// One of the named runs does not exist.
    #[error("run {0} was not found")]
    NotFound(String),
    /// One of the named runs is a live run, not a replay run.
    #[error("run {0} is not a replay run")]
    NotReplay(i64),
    /// A replay run has no stored options JSON (from before schema 7).
    #[error("run {0} has no stored replay options")]
    MissingOptions(i64),
    /// A replay run has not finished yet.
    #[error("run {0} is still in progress")]
    InProgress(i64),
    /// A replay run was interrupted before finishing.
    #[error("run {0} was interrupted and is incomplete")]
    Interrupted(i64),
    /// A replay run failed before finishing.
    #[error("run {0} failed and is incomplete")]
    Failed(i64),
    /// A replay run lost writes before reaching the analysis store.
    #[error("run {run} lost {dropped} writes and is incomplete")]
    LostWrites {
        /// Run ID.
        run: i64,
        /// Number of dropped writes.
        dropped: u64,
    },
    /// The two replay runs replayed different hours.
    #[error("runs {a} and {b} cover different hours")]
    DifferentHours {
        /// First run ID.
        a: i64,
        /// Second run ID.
        b: i64,
    },
    /// The two replay runs replayed different sets of cameras.
    #[error("{}", format_camera_mismatch(*a, *b, only_a, only_b))]
    DifferentCameras {
        /// First run ID.
        a: i64,
        /// Second run ID.
        b: i64,
        /// Cameras present only in run A.
        only_a: Vec<String>,
        /// Cameras present only in run B.
        only_b: Vec<String>,
    },
    /// Store read error.
    #[error("the analysis store failed: {0}")]
    Store(#[from] StoreError),
}

/// One replay run's header in a pair comparison.
#[derive(Clone, Debug, PartialEq)]
pub struct RunSummary {
    /// The stored run row.
    pub run: RunRow,
    /// Parsed replay options and stats stored with the run.
    pub options: ReplayOptionsRecord,
}

/// One incident kind compared between two replay runs (`a` and `b`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PairKindComparison {
    /// `object` or `motion`.
    pub kind: String,
    /// Run A's incidents of this kind.
    pub a: u64,
    /// Run B's incidents of this kind.
    pub b: u64,
    /// Run A's incidents overlapping one of run B's ([`OVERLAP_RULE`]).
    pub a_overlapping: u64,
    /// Run B's incidents overlapping one of run A's.
    pub b_overlapping: u64,
    /// Run A's incidents with no overlapping incident in run B.
    pub only_a: u64,
    /// Run B's incidents with no overlapping incident in run A.
    pub only_b: u64,
    /// For `object` incidents: median box height in analysis pixels of `only_a` incidents.
    pub only_a_median_height_px: Option<f64>,
    /// For `object` incidents: median box height in analysis pixels of `only_b` incidents.
    pub only_b_median_height_px: Option<f64>,
}

/// One camera's comparison between two replay runs (`a` and `b`), or the total across all cameras.
#[derive(Clone, Debug, PartialEq)]
pub struct PairCameraComparison {
    /// Camera identifier, or `"total"`.
    pub camera: String,
    /// Camera-hours covered.
    pub hours: f64,
    /// Pictures analysed in run A.
    pub a_pictures: u64,
    /// Pictures analysed in run B.
    pub b_pictures: u64,
    /// Microseconds of footage actually read in run A (recording gaps excluded).
    pub a_coverage_us: u64,
    /// Microseconds of footage actually read in run B (recording gaps excluded).
    pub b_coverage_us: u64,
    /// Recording gaps in run A.
    pub a_gaps: u64,
    /// Recording gaps in run B.
    pub b_gaps: u64,
    /// Decode errors in run A.
    pub a_decode_errors: u64,
    /// Decode errors in run B.
    pub b_decode_errors: u64,
    /// Warning set when coverage differs between run A and run B by more than 1% of the window.
    pub coverage_warning: Option<String>,
    /// Run A's detector calls and times.
    pub a_detector: DetectorCounts,
    /// Run B's detector calls and times.
    pub b_detector: DetectorCounts,
    /// Run A's tracks.
    pub a_tracks: TrackCounts,
    /// Run B's tracks.
    pub b_tracks: TrackCounts,
    /// Incidents by kind (`motion` and `object` always listed).
    pub incidents: Vec<PairKindComparison>,
}

/// A camera skipped in one or both compared runs and therefore left out of the comparison.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairSkippedCamera {
    /// Camera identifier.
    pub camera_id: String,
    /// Camera display name.
    pub name: String,
    /// Why it was skipped in run A, if run A skipped it.
    pub skipped_in_a: Option<SkippedCamera>,
    /// Why it was skipped in run B, if run B skipped it.
    pub skipped_in_b: Option<SkippedCamera>,
}

/// Comparison of two stored replay runs over the same hours.
#[derive(Clone, Debug, PartialEq)]
pub struct RunPairComparison {
    /// First replay run.
    pub a: RunSummary,
    /// Second replay run.
    pub b: RunSummary,
    /// Inclusive start of the compared hours.
    pub start_us: Us,
    /// Exclusive end of the compared hours.
    pub end_us: Us,
    /// Cameras skipped in either run (listed, not compared or counted).
    pub not_compared: Vec<PairSkippedCamera>,
    /// Per camera.
    pub cameras: Vec<PairCameraComparison>,
    /// Total across all cameras.
    pub total: PairCameraComparison,
}

/// Compares two stored replay runs over the same hours.
pub fn compare_runs(
    reader: &StoreReader,
    run_a: RunId,
    run_b: RunId,
) -> Result<RunPairComparison, CompareError> {
    let a = load_replay_run(reader, run_a)?;
    let b = load_replay_run(reader, run_b)?;
    if a.options.from_us != b.options.from_us || a.options.to_us != b.options.to_us {
        return Err(CompareError::DifferentHours {
            a: run_a.0,
            b: run_b.0,
        });
    }
    let start_us = a.options.from_us;
    let end_us = a.options.to_us;
    let window_us = u64::try_from(end_us.saturating_sub(start_us)).unwrap_or(0);
    let hours = hours_between(start_us, end_us);

    let mut cams_a: Vec<String> = Vec::new();
    let mut set_a: BTreeSet<String> = BTreeSet::new();
    for c in &a.options.cameras {
        if set_a.insert(c.id.clone()) {
            cams_a.push(c.id.clone());
        }
    }
    if cams_a.is_empty() {
        for cam in reader.run_cameras(run_a)? {
            if set_a.insert(cam.clone()) {
                cams_a.push(cam);
            }
        }
    }
    let mut skipped_a: BTreeMap<String, SkippedCamera> = BTreeMap::new();
    for s in &a.options.skipped {
        set_a.insert(s.camera_id.clone());
        skipped_a
            .entry(s.camera_id.clone())
            .or_insert_with(|| s.clone());
    }

    let mut set_b: BTreeSet<String> = BTreeSet::new();
    for c in &b.options.cameras {
        set_b.insert(c.id.clone());
    }
    if set_b.is_empty() {
        for cam in reader.run_cameras(run_b)? {
            set_b.insert(cam);
        }
    }
    let mut skipped_b: BTreeMap<String, SkippedCamera> = BTreeMap::new();
    for s in &b.options.skipped {
        set_b.insert(s.camera_id.clone());
        skipped_b
            .entry(s.camera_id.clone())
            .or_insert_with(|| s.clone());
    }

    if set_a != set_b {
        let only_a: Vec<String> = set_a.difference(&set_b).cloned().collect();
        let only_b: Vec<String> = set_b.difference(&set_a).cloned().collect();
        return Err(CompareError::DifferentCameras {
            a: run_a.0,
            b: run_b.0,
            only_a,
            only_b,
        });
    }

    let skipped_ids: BTreeSet<String> = skipped_a.keys().chain(skipped_b.keys()).cloned().collect();
    let mut not_compared = Vec::with_capacity(skipped_ids.len());
    for cam_id in &skipped_ids {
        let sa = skipped_a.get(cam_id).cloned();
        let sb = skipped_b.get(cam_id).cloned();
        let name = sa
            .as_ref()
            .or(sb.as_ref())
            .map(|s| s.name.clone())
            .unwrap_or_default();
        not_compared.push(PairSkippedCamera {
            camera_id: cam_id.clone(),
            name,
            skipped_in_a: sa,
            skipped_in_b: sb,
        });
    }
    let camera_ids: Vec<String> = cams_a
        .into_iter()
        .filter(|id| !skipped_ids.contains(id))
        .collect();

    let mut cameras = Vec::with_capacity(camera_ids.len());
    let mut total_only_a_heights = Vec::new();
    let mut total_only_b_heights = Vec::new();

    for cam_id in camera_ids {
        let stats_a = a
            .options
            .cameras
            .iter()
            .find(|c| c.id == cam_id)
            .cloned()
            .unwrap_or_else(|| CameraRunStats {
                id: cam_id.clone(),
                analysis_height: 360,
                ..CameraRunStats::default()
            });
        let stats_b = b
            .options
            .cameras
            .iter()
            .find(|c| c.id == cam_id)
            .cloned()
            .unwrap_or_else(|| CameraRunStats {
                id: cam_id.clone(),
                analysis_height: 360,
                ..CameraRunStats::default()
            });
        let height_a = non_zero_height(stats_a.analysis_height);
        let height_b = non_zero_height(stats_b.analysis_height);

        let inc_a = incidents_range(reader, &cam_id, start_us, end_us, Some(run_a))?;
        let inc_b = incidents_range(reader, &cam_id, start_us, end_us, Some(run_b))?;
        let stats = pair_kinds(reader, &inc_a, &inc_b, height_a, height_b)?;
        total_only_a_heights.extend(stats.only_a_heights);
        total_only_b_heights.extend(stats.only_b_heights);

        let (a_all, a_conf) = reader.run_track_counts(run_a, &cam_id, start_us, end_us)?;
        let (b_all, b_conf) = reader.run_track_counts(run_b, &cam_id, start_us, end_us)?;

        cameras.push(PairCameraComparison {
            camera: cam_id,
            hours,
            a_pictures: stats_a.pictures,
            b_pictures: stats_b.pictures,
            a_coverage_us: stats_a.coverage_us,
            b_coverage_us: stats_b.coverage_us,
            a_gaps: stats_a.gaps,
            b_gaps: stats_b.gaps,
            a_decode_errors: stats_a.decode_errors,
            b_decode_errors: stats_b.decode_errors,
            coverage_warning: coverage_warning(stats_a.coverage_us, stats_b.coverage_us, window_us),
            a_detector: DetectorCounts::from_raw(
                stats_a.full_calls,
                stats_a.tile_calls,
                stats_a.failed_calls,
                stats_a.ticket_errors,
                stats_a.full_time_us,
                stats_a.tile_time_us,
                hours,
            ),
            b_detector: DetectorCounts::from_raw(
                stats_b.full_calls,
                stats_b.tile_calls,
                stats_b.failed_calls,
                stats_b.ticket_errors,
                stats_b.full_time_us,
                stats_b.tile_time_us,
                hours,
            ),
            a_tracks: TrackCounts {
                all: a_all,
                confirmed: a_conf,
            },
            b_tracks: TrackCounts {
                all: b_all,
                confirmed: b_conf,
            },
            incidents: stats.kinds,
        });
    }

    let total = pair_total(
        &cameras,
        window_us.saturating_mul(cameras.len() as u64),
        &mut total_only_a_heights,
        &mut total_only_b_heights,
    );
    Ok(RunPairComparison {
        a,
        b,
        start_us,
        end_us,
        not_compared,
        cameras,
        total,
    })
}

fn load_replay_run(reader: &StoreReader, run_id: RunId) -> Result<RunSummary, CompareError> {
    let stored = reader
        .run(run_id)?
        .ok_or_else(|| CompareError::NotFound(run_id.0.to_string()))?;
    if stored.row.run.kind != RunKind::Replay {
        return Err(CompareError::NotReplay(run_id.0));
    }
    let options = stored
        .options
        .as_deref()
        .and_then(ReplayOptionsRecord::from_json)
        .ok_or(CompareError::MissingOptions(run_id.0))?;
    if stored.row.ended_us.is_none() || options.outcome.is_none() {
        return Err(CompareError::InProgress(run_id.0));
    }
    match options.outcome.as_deref() {
        Some("completed") => {}
        Some("interrupted") => return Err(CompareError::Interrupted(run_id.0)),
        _ => return Err(CompareError::Failed(run_id.0)),
    }
    if options.dropped_writes > 0 {
        return Err(CompareError::LostWrites {
            run: run_id.0,
            dropped: options.dropped_writes,
        });
    }
    Ok(RunSummary {
        run: stored.row,
        options,
    })
}

fn format_camera_mismatch(a: i64, b: i64, only_a: &[String], only_b: &[String]) -> String {
    let mut parts = Vec::new();
    if !only_a.is_empty() {
        parts.push(format!("only in run {a}: {}", only_a.join(", ")));
    }
    if !only_b.is_empty() {
        parts.push(format!("only in run {b}: {}", only_b.join(", ")));
    }
    format!(
        "runs {a} and {b} have different camera sets ({})",
        parts.join("; ")
    )
}

fn coverage_warning(a_us: u64, b_us: u64, window_us: u64) -> Option<String> {
    if window_us == 0 {
        return None;
    }
    let diff = a_us.abs_diff(b_us);
    if u128::from(diff).saturating_mul(100) > u128::from(window_us) {
        let a_pct = (a_us as f64 / window_us as f64) * 100.0;
        let b_pct = (b_us as f64 / window_us as f64) * 100.0;
        let diff_pct = (diff as f64 / window_us as f64) * 100.0;
        Some(format!(
            "unequal footage coverage: differs by {diff_pct:.1}% of the window (A {a_pct:.1}%, B {b_pct:.1}%)"
        ))
    } else {
        None
    }
}

fn non_zero_height(h: u16) -> u16 {
    if h > 0 { h } else { 360 }
}

/// The whole comparison.
#[derive(Clone, Debug, PartialEq)]
pub struct Comparison {
    /// Per camera, in the replay's order.
    pub cameras: Vec<CameraComparison>,
    /// Over every camera.
    pub total: CameraComparison,
}

/// Compares the replay's run with the live runs over the same hours, reading both from `reader`.
pub fn compare(reader: &StoreReader, report: &ReplayReport) -> Result<Comparison, StoreError> {
    let hours = hours_between(report.start_us, report.end_us);
    let mut cameras = Vec::with_capacity(report.cameras.len());
    let mut total_only_replay_h = Vec::new();
    let mut total_only_live_h = Vec::new();
    for camera in &report.cameras {
        let replay = incidents_range(
            reader,
            &camera.id,
            report.start_us,
            report.end_us,
            Some(report.run.id),
        )?;
        let live = incidents_range(reader, &camera.id, report.start_us, report.end_us, None)?;
        let height = non_zero_height(camera.analysis_height);
        let stats = kinds(reader, &replay, &live, height)?;
        total_only_replay_h.extend(stats.only_a_heights);
        total_only_live_h.extend(stats.only_b_heights);
        cameras.push(CameraComparison {
            camera: camera.id.clone(),
            hours,
            pictures: camera.pictures,
            runs: camera.runs,
            runs_per_camera_hour: per_hour(camera.runs, hours),
            detector: DetectorCounts::from_raw(
                camera.full_calls,
                camera.tile_calls,
                camera.failed_calls,
                camera.ticket_errors,
                camera.full_time_us,
                camera.tile_time_us,
                hours,
            ),
            replay_tracks: TrackCounts {
                all: camera.tracks,
                confirmed: camera.confirmed_tracks,
            },
            live_tracks: live_tracks(reader, &camera.id, report.start_us, report.end_us)?,
            incidents: stats.kinds,
        });
    }
    let total = total(&cameras, &mut total_only_replay_h, &mut total_only_live_h);
    Ok(Comparison { cameras, total })
}

fn hours_between(start_us: Us, end_us: Us) -> f64 {
    // Whole microseconds well inside f64's exact range for any sensible span.
    end_us.saturating_sub(start_us) as f64 / HOUR_US as f64
}

fn per_hour(n: u64, hours: f64) -> f64 {
    if hours > 0.0 { n as f64 / hours } else { 0.0 }
}

fn secs_per_hour(us: u64, hours: f64) -> f64 {
    if hours > 0.0 {
        (us as f64 / 1_000_000.0) / hours
    } else {
        0.0
    }
}

/// The run's incidents on the camera whose activity falls in `[start_us, end_us)` (`run: None`: the live runs).
fn incidents_range(
    reader: &StoreReader,
    camera: &str,
    start_us: Us,
    end_us: Us,
    run: Option<RunId>,
) -> Result<Vec<IncidentRecord>, StoreError> {
    let mut out = Vec::new();
    let mut cursor = None;
    loop {
        let (page, next) = reader.incidents(&IncidentQuery {
            cameras: vec![camera.to_string()],
            start_us: Some(start_us),
            end_us: Some(end_us),
            ascending: true,
            cursor,
            run,
            ..IncidentQuery::default()
        })?;
        let empty = page.is_empty();
        out.extend(
            page.into_iter()
                .filter(|i| i.row.activity_start_us < end_us && i.row.activity_end_us >= start_us),
        );
        match next {
            Some(next) if !empty => cursor = Some(next),
            _ => break,
        }
    }
    Ok(out)
}

/// The live runs' tracks of the camera with a sample in the hours, read an hour at a time.
fn live_tracks(
    reader: &StoreReader,
    camera: &str,
    start_us: Us,
    end_us: Us,
) -> Result<TrackCounts, StoreError> {
    let mut seen = BTreeSet::new();
    let mut counts = TrackCounts::default();
    let mut from = start_us;
    while from < end_us {
        // `camera_tracks` reads `[from, to]` inclusive: the hour's last microsecond is the next hour's first.
        let to = from.saturating_add(HOUR_US).min(end_us).saturating_sub(1);
        for (track, _) in reader.camera_tracks(camera, from, to, false)? {
            if seen.insert(track.row.uuid) {
                counts.all = counts.all.saturating_add(1);
                if track.row.confirmed_us.is_some() {
                    counts.confirmed = counts.confirmed.saturating_add(1);
                }
            }
        }
        from = to.saturating_add(1);
    }
    Ok(counts)
}

/// Both activity ranges, both ends included, intersect.
fn overlaps(a: &IncidentRecord, b: &IncidentRecord) -> bool {
    a.row.kind == b.row.kind
        && a.row.activity_start_us <= b.row.activity_end_us
        && b.row.activity_start_us <= a.row.activity_end_us
}

/// Median box height in analysis pixels across the stored samples of `incident`'s linked tracks.
fn incident_median_height_px(
    reader: &StoreReader,
    incident: &IncidentRecord,
    analysis_height: u16,
) -> Result<Option<f64>, StoreError> {
    let mut heights = Vec::new();
    let range = Some((incident.row.activity_start_us, incident.row.activity_end_us));
    for &track_id in &incident.row.tracks {
        let mut samples = reader.track_samples(track_id, range)?;
        if samples.is_empty() {
            samples = reader.track_samples(track_id, None)?;
        }
        for s in samples {
            heights.push((f64::from(s.h) / 65535.0) * f64::from(analysis_height));
        }
    }
    Ok(median(&mut heights))
}

fn median(values: &mut [f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        Some(values[mid])
    } else {
        Some((values[mid - 1] + values[mid]) * 0.5)
    }
}

struct KindStats<K> {
    kinds: Vec<K>,
    only_a_heights: Vec<f64>,
    only_b_heights: Vec<f64>,
}

fn kinds(
    reader: &StoreReader,
    replay: &[IncidentRecord],
    live: &[IncidentRecord],
    analysis_height: u16,
) -> Result<KindStats<KindComparison>, StoreError> {
    let mut by_kind: BTreeMap<String, KindComparison> = ["motion", "object"]
        .into_iter()
        .map(|k| {
            (
                k.to_string(),
                KindComparison {
                    kind: k.to_string(),
                    ..KindComparison::default()
                },
            )
        })
        .collect();
    let mut only_replay_heights = Vec::new();
    let mut only_live_heights = Vec::new();
    for r in replay {
        let k = kind_entry(&mut by_kind, &r.row.kind);
        k.replay = k.replay.saturating_add(1);
        if live.iter().any(|l| overlaps(r, l)) {
            k.replay_overlapping = k.replay_overlapping.saturating_add(1);
        } else {
            k.only_replay = k.only_replay.saturating_add(1);
            if r.row.kind == "object"
                && let Some(h) = incident_median_height_px(reader, r, analysis_height)?
            {
                only_replay_heights.push(h);
            }
        }
    }
    for l in live {
        let k = kind_entry(&mut by_kind, &l.row.kind);
        k.live = k.live.saturating_add(1);
        if replay.iter().any(|r| overlaps(l, r)) {
            k.live_overlapping = k.live_overlapping.saturating_add(1);
        } else {
            k.only_live = k.only_live.saturating_add(1);
            if l.row.kind == "object"
                && let Some(h) = incident_median_height_px(reader, l, analysis_height)?
            {
                only_live_heights.push(h);
            }
        }
    }
    if let Some(obj) = by_kind.get_mut("object") {
        obj.only_replay_median_height_px = median(&mut only_replay_heights.clone());
        obj.only_live_median_height_px = median(&mut only_live_heights.clone());
    }
    Ok(KindStats {
        kinds: by_kind.into_values().collect(),
        only_a_heights: only_replay_heights,
        only_b_heights: only_live_heights,
    })
}

fn pair_kinds(
    reader: &StoreReader,
    inc_a: &[IncidentRecord],
    inc_b: &[IncidentRecord],
    height_a: u16,
    height_b: u16,
) -> Result<KindStats<PairKindComparison>, StoreError> {
    let mut by_kind: BTreeMap<String, PairKindComparison> = ["motion", "object"]
        .into_iter()
        .map(|k| {
            (
                k.to_string(),
                PairKindComparison {
                    kind: k.to_string(),
                    ..PairKindComparison::default()
                },
            )
        })
        .collect();
    let mut only_a_heights = Vec::new();
    let mut only_b_heights = Vec::new();
    for a in inc_a {
        let k = pair_kind_entry(&mut by_kind, &a.row.kind);
        k.a = k.a.saturating_add(1);
        if inc_b.iter().any(|b| overlaps(a, b)) {
            k.a_overlapping = k.a_overlapping.saturating_add(1);
        } else {
            k.only_a = k.only_a.saturating_add(1);
            if a.row.kind == "object"
                && let Some(h) = incident_median_height_px(reader, a, height_a)?
            {
                only_a_heights.push(h);
            }
        }
    }
    for b in inc_b {
        let k = pair_kind_entry(&mut by_kind, &b.row.kind);
        k.b = k.b.saturating_add(1);
        if inc_a.iter().any(|a| overlaps(b, a)) {
            k.b_overlapping = k.b_overlapping.saturating_add(1);
        } else {
            k.only_b = k.only_b.saturating_add(1);
            if b.row.kind == "object"
                && let Some(h) = incident_median_height_px(reader, b, height_b)?
            {
                only_b_heights.push(h);
            }
        }
    }
    if let Some(obj) = by_kind.get_mut("object") {
        obj.only_a_median_height_px = median(&mut only_a_heights.clone());
        obj.only_b_median_height_px = median(&mut only_b_heights.clone());
    }
    Ok(KindStats {
        kinds: by_kind.into_values().collect(),
        only_a_heights,
        only_b_heights,
    })
}

fn kind_entry<'a>(
    by_kind: &'a mut BTreeMap<String, KindComparison>,
    kind: &str,
) -> &'a mut KindComparison {
    by_kind
        .entry(kind.to_string())
        .or_insert_with(|| KindComparison {
            kind: kind.to_string(),
            ..KindComparison::default()
        })
}

fn pair_kind_entry<'a>(
    by_kind: &'a mut BTreeMap<String, PairKindComparison>,
    kind: &str,
) -> &'a mut PairKindComparison {
    by_kind
        .entry(kind.to_string())
        .or_insert_with(|| PairKindComparison {
            kind: kind.to_string(),
            ..PairKindComparison::default()
        })
}

fn total(
    cameras: &[CameraComparison],
    only_replay_heights: &mut [f64],
    only_live_heights: &mut [f64],
) -> CameraComparison {
    let mut hours = 0.0;
    let mut pictures: u64 = 0;
    let mut runs: u64 = 0;
    let mut replay_tracks = TrackCounts::default();
    let mut live_tracks = TrackCounts::default();
    let mut incidents: HashMap<String, KindComparison> = HashMap::new();
    for c in cameras {
        hours += c.hours;
        pictures = pictures.saturating_add(c.pictures);
        runs = runs.saturating_add(c.runs);
        for (sum, add) in [
            (&mut replay_tracks, c.replay_tracks),
            (&mut live_tracks, c.live_tracks),
        ] {
            sum.all = sum.all.saturating_add(add.all);
            sum.confirmed = sum.confirmed.saturating_add(add.confirmed);
        }
        for k in &c.incidents {
            let sum = incidents
                .entry(k.kind.clone())
                .or_insert_with(|| KindComparison {
                    kind: k.kind.clone(),
                    ..KindComparison::default()
                });
            sum.replay = sum.replay.saturating_add(k.replay);
            sum.live = sum.live.saturating_add(k.live);
            sum.replay_overlapping = sum.replay_overlapping.saturating_add(k.replay_overlapping);
            sum.live_overlapping = sum.live_overlapping.saturating_add(k.live_overlapping);
            sum.only_replay = sum.only_replay.saturating_add(k.only_replay);
            sum.only_live = sum.only_live.saturating_add(k.only_live);
        }
    }
    if let Some(obj) = incidents.get_mut("object") {
        obj.only_replay_median_height_px = median(only_replay_heights);
        obj.only_live_median_height_px = median(only_live_heights);
    }
    let mut incidents: Vec<KindComparison> = incidents.into_values().collect();
    incidents.sort_by(|a, b| a.kind.cmp(&b.kind));
    CameraComparison {
        camera: "total".to_string(),
        hours,
        pictures,
        runs,
        runs_per_camera_hour: per_hour(runs, hours),
        detector: DetectorCounts::from_raw(
            cameras.iter().map(|c| c.detector.full_calls).sum(),
            cameras.iter().map(|c| c.detector.tile_calls).sum(),
            cameras.iter().map(|c| c.detector.failed_calls).sum(),
            cameras.iter().map(|c| c.detector.ticket_errors).sum(),
            cameras.iter().map(|c| c.detector.full_time_us).sum(),
            cameras.iter().map(|c| c.detector.tile_time_us).sum(),
            hours,
        ),
        replay_tracks,
        live_tracks,
        incidents,
    }
}

fn pair_total(
    cameras: &[PairCameraComparison],
    total_window_us: u64,
    only_a_heights: &mut [f64],
    only_b_heights: &mut [f64],
) -> PairCameraComparison {
    let mut hours = 0.0;
    let mut a_pictures: u64 = 0;
    let mut b_pictures: u64 = 0;
    let mut a_coverage_us: u64 = 0;
    let mut b_coverage_us: u64 = 0;
    let mut a_gaps: u64 = 0;
    let mut b_gaps: u64 = 0;
    let mut a_decode_errors: u64 = 0;
    let mut b_decode_errors: u64 = 0;
    let mut a_tracks = TrackCounts::default();
    let mut b_tracks = TrackCounts::default();
    let mut incidents: HashMap<String, PairKindComparison> = HashMap::new();
    for c in cameras {
        hours += c.hours;
        a_pictures = a_pictures.saturating_add(c.a_pictures);
        b_pictures = b_pictures.saturating_add(c.b_pictures);
        a_coverage_us = a_coverage_us.saturating_add(c.a_coverage_us);
        b_coverage_us = b_coverage_us.saturating_add(c.b_coverage_us);
        a_gaps = a_gaps.saturating_add(c.a_gaps);
        b_gaps = b_gaps.saturating_add(c.b_gaps);
        a_decode_errors = a_decode_errors.saturating_add(c.a_decode_errors);
        b_decode_errors = b_decode_errors.saturating_add(c.b_decode_errors);
        for (sum, add) in [(&mut a_tracks, c.a_tracks), (&mut b_tracks, c.b_tracks)] {
            sum.all = sum.all.saturating_add(add.all);
            sum.confirmed = sum.confirmed.saturating_add(add.confirmed);
        }
        for k in &c.incidents {
            let sum = incidents
                .entry(k.kind.clone())
                .or_insert_with(|| PairKindComparison {
                    kind: k.kind.clone(),
                    ..PairKindComparison::default()
                });
            sum.a = sum.a.saturating_add(k.a);
            sum.b = sum.b.saturating_add(k.b);
            sum.a_overlapping = sum.a_overlapping.saturating_add(k.a_overlapping);
            sum.b_overlapping = sum.b_overlapping.saturating_add(k.b_overlapping);
            sum.only_a = sum.only_a.saturating_add(k.only_a);
            sum.only_b = sum.only_b.saturating_add(k.only_b);
        }
    }
    if let Some(obj) = incidents.get_mut("object") {
        obj.only_a_median_height_px = median(only_a_heights);
        obj.only_b_median_height_px = median(only_b_heights);
    }
    let mut incidents: Vec<PairKindComparison> = incidents.into_values().collect();
    incidents.sort_by(|a, b| a.kind.cmp(&b.kind));
    PairCameraComparison {
        camera: "total".to_string(),
        hours,
        a_pictures,
        b_pictures,
        a_coverage_us,
        b_coverage_us,
        a_gaps,
        b_gaps,
        a_decode_errors,
        b_decode_errors,
        coverage_warning: coverage_warning(a_coverage_us, b_coverage_us, total_window_us),
        a_detector: DetectorCounts::from_raw(
            cameras.iter().map(|c| c.a_detector.full_calls).sum(),
            cameras.iter().map(|c| c.a_detector.tile_calls).sum(),
            cameras.iter().map(|c| c.a_detector.failed_calls).sum(),
            cameras.iter().map(|c| c.a_detector.ticket_errors).sum(),
            cameras.iter().map(|c| c.a_detector.full_time_us).sum(),
            cameras.iter().map(|c| c.a_detector.tile_time_us).sum(),
            hours,
        ),
        b_detector: DetectorCounts::from_raw(
            cameras.iter().map(|c| c.b_detector.full_calls).sum(),
            cameras.iter().map(|c| c.b_detector.tile_calls).sum(),
            cameras.iter().map(|c| c.b_detector.failed_calls).sum(),
            cameras.iter().map(|c| c.b_detector.ticket_errors).sum(),
            cameras.iter().map(|c| c.b_detector.full_time_us).sum(),
            cameras.iter().map(|c| c.b_detector.tile_time_us).sum(),
            hours,
        ),
        a_tracks,
        b_tracks,
        incidents,
    }
}
