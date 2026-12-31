//! `spywake analysis replay`: runs the analysis pipeline over stored footage into a new `replay` run of the analysis
//! store, with chosen settings, and prints how it compares with the live run over the same hours.
//!
//! It runs in its own process beside the server, at nice 15 or lower priority. It reads footage with a read-only
//! archive reader, which takes no writer lock, so recording carries on. It refuses a data directory with no
//! `config.db`, so it never creates one. Opening the configuration runs the same short write transaction at start as
//! every command (schema statements, and default rows filled in where missing, which on a configuration the server
//! has opened changes nothing); the configuration is then read in a read transaction. It writes only its own run to
//! the analysis store, through the same batched writer the live analysis uses (250 ms busy timeout); it never writes
//! the mirror, notices, recording cues, image packs or the live run. It never upgrades the analysis store's schema
//! while a server owns the data directory: only the server does, at start, under `service.lock`.
use crate::analysis::models;
use crate::analysis_config::{
    self, CameraAnalysis, Overrides, aspect_value, camera_config, server_motion,
};
use crate::kept_video::KeptVideo;
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use sw_analysis::camera::CameraConfig;
use sw_analysis::replay::compare::{
    CameraComparison, Comparison, DetectorCounts, KNOWN_DIFFERENCES, OVERLAP_RULE,
    PairCameraComparison, PairSkippedCamera, RunPairComparison, compare, compare_runs,
};
use sw_analysis::replay::{
    CameraReport, Outcome, ReplayCamera, ReplayConfig, ReplayReport, SkippedCamera, replay,
    test_fixture,
};
use sw_analysis::runtime::{DetectorFactory, system_clock};
use sw_analysis::tiles::MAX_TILES;
use sw_analysis_store::{AnalysisStore, NewRun, RunId, RunKind, StoreError, StoreReader};
use sw_api::Compute;
use sw_cadence::Schedule;
use sw_control::{Control, Credential, ResourceKind};
use sw_geom::Us;
use sw_media::StreamKind;
use sw_motion::{Clutter, MotionParams};
use sw_vision::Decoder;
use uuid::Uuid;

const SEC: Us = 1_000_000;
const HOUR: Us = 3_600 * SEC;

/// Subcommands under `analysis replay`.
#[derive(clap::Subcommand)]
pub enum ReplaySubcmd {
    /// Compare two stored replay runs over the same hours.
    Compare(CompareArgs),
}

/// Options of `analysis replay compare <run_a> <run_b>`.
#[derive(clap::Args)]
pub struct CompareArgs {
    /// First replay run (integer ID or UUID).
    pub run_a: String,
    /// Second replay run (integer ID or UUID).
    pub run_b: String,
    /// Print the comparison as JSON.
    #[arg(long)]
    pub json: bool,
}

/// The options of `analysis replay`.
#[derive(clap::Args)]
pub struct ReplayArgs {
    /// Optional subcommand (`compare <run_a> <run_b>`).
    #[command(subcommand)]
    command: Option<ReplaySubcmd>,
    /// Camera to replay (repeat for more). Default: every camera with analysis enabled.
    #[arg(long = "camera", value_name = "ID")]
    cameras: Vec<String>,
    /// Start of the replayed footage, UTC, as YYYY-MM-DDTHH:MM[:SS]Z.
    #[arg(long, value_name = "TIME")]
    from: Option<String>,
    /// End of the replayed footage (excluded), UTC, as YYYY-MM-DDTHH:MM[:SS]Z.
    #[arg(long, value_name = "TIME")]
    to: Option<String>,
    /// Stream to replay for every camera (`main` or `sub`). Default: each camera's own setting.
    #[arg(long, value_name = "STREAM")]
    source: Option<String>,
    /// Native-resolution 640×640 tiles per detector run (0 to 4), as if every camera's `detail_tiles` were N: above 0 a
    /// camera is replayed on its main stream, and one without a main stream on its sub stream with none. Default: each
    /// camera's own.
    #[arg(long, value_name = "N")]
    tiles: Option<u8>,
    /// Detector schedule for every replayed camera (gate, gate-floor-1, steady-1, steady-2, steady-1-gate,
    /// steady-2-gate or always-10). Default: each camera's own.
    #[arg(long)]
    schedule: Option<String>,
    /// Installed detector package as NAME@VERSION, run as it is. Default: the package the server runs for its selected
    /// model.
    #[arg(long, value_name = "NAME@VERSION")]
    model: Option<String>,
    /// Where the detector runs: gpu, or ane (the Neural Engine; all, from earlier versions, means the same). Default:
    /// what the package given with --model was built for, or without one the server's saved setting.
    #[arg(long, value_name = "POLICY", value_parser = parse_compute)]
    compute: Option<Compute>,
    /// IoU in [0.5, 1] above which two boxes of one parent class are one object. Default: each camera's own.
    #[arg(long, value_name = "IOU")]
    duplicate_iou: Option<f64>,
    /// Fraction in [0.5, 1] of a box inside another of its parent class above which it is a duplicate. Default:
    /// each camera's own.
    #[arg(long, value_name = "FRACTION")]
    duplicate_contained: Option<f64>,
    /// Lowest detector score in [0.1, 0.9] a detection needs to be used. Default: each camera's own.
    #[arg(long, value_name = "SCORE")]
    min_confidence: Option<f64>,
    /// Detector score in [0.15, 0.95] at which a detection counts as a strong hit, at least the minimum
    /// confidence. Default: each camera's own.
    #[arg(long, value_name = "SCORE")]
    strong_confidence: Option<f64>,
    /// A motion parameter as KEY=VALUE (repeat for more): k, t_min, t_max, persistence, min_cells, fast_tau_us,
    /// slow_tau_us, stuck_after_us, reset_gap_us, clutter (off, normal or strong; default normal).
    #[arg(long = "motion", value_name = "KEY=VALUE")]
    motion: Vec<String>,
    /// A left-object parameter as KEY=VALUE (repeat for more): hold_us, threshold, min_area, reference_tau_us,
    /// lighting_zone_fraction, lighting_luma_delta, person_window_us.
    #[arg(long = "left", value_name = "KEY=VALUE")]
    left: Vec<String>,
    /// A tracking parameter as KEY=VALUE (repeat for more, each once): moved_sure, the score in [0, 1] below which a
    /// vehicle's box moves its track only where the picture changed too (0 for off); tentative_us, how long a new track
    /// has to be seen three times; lost_us, how long a confirmed one is kept without a box, at least, on the steady
    /// schedules (it also takes three runs without one, and something standing still is kept longer). Default: the
    /// server's.
    #[arg(long = "track", value_name = "KEY=VALUE")]
    track: Vec<String>,
    /// A label stored with the replay run.
    #[arg(long)]
    label: Option<String>,
    /// Detector worker threads.
    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u16).range(1..=16))]
    workers: u16,
    /// Print the comparison as JSON.
    #[arg(long)]
    json: bool,
}

/// What a finished replay printed and whether it completed.
pub struct Printed {
    /// The comparison, as text or JSON.
    pub text: String,
    /// Why the replay did not complete, when it did not.
    pub incomplete: Option<String>,
}

/// Runs the replay `args` asks for over the footage of the server whose data directory is `data`. `stop` set (by
/// Ctrl-C) ends it early, with its run ended and what it wrote kept.
pub fn run(data: &Path, args: ReplayArgs, stop: Arc<AtomicBool>) -> Result<Printed> {
    if let Some(ReplaySubcmd::Compare(cmp)) = args.command {
        return run_compare(data, cmp, args.json);
    }
    lower_priority()?;
    let from = args.from.as_deref().context("--from is required")?;
    let to = args.to.as_deref().context("--to is required")?;
    let start_us = parse_time(from).context("invalid --from")?;
    let end_us = parse_time(to).context("invalid --to")?;
    ensure!(start_us < end_us, "--from must be before --to");
    let source_override = match args.source.as_deref() {
        None => None,
        Some("main") => Some(StreamKind::Main),
        Some("sub") => Some(StreamKind::Sub),
        Some(other) => bail!("invalid --source {other:?}: use main or sub"),
    };
    let asked_tiles = args.tiles.unwrap_or(0);
    ensure!(
        args.tiles.is_none_or(|n| n <= MAX_TILES),
        "--tiles must be between 0 and {MAX_TILES}"
    );
    ensure!(
        !(asked_tiles > 0 && source_override == Some(StreamKind::Sub)),
        "--tiles cannot be used with --source sub"
    );
    let motion = motion_params(&args.motion)?;
    let left = left_params(&args.left)?;
    let track = track_params(&args.track)?;
    if let Some(name) = &args.schedule {
        Schedule::named(name).map_err(|_| anyhow!("unknown schedule {name:?}"))?;
    }
    for (flag, value) in [
        ("--duplicate-iou", args.duplicate_iou),
        ("--duplicate-contained", args.duplicate_contained),
    ] {
        if let Some(v) = value {
            ensure!((0.5..=1.0).contains(&v), "{flag} must be between 0.5 and 1");
        }
    }
    for (flag, value, low, high) in [
        (
            "--min-confidence",
            args.min_confidence,
            sw_api::MIN_MIN_CONFIDENCE,
            sw_api::MAX_MIN_CONFIDENCE,
        ),
        (
            "--strong-confidence",
            args.strong_confidence,
            sw_api::MIN_STRONG_CONFIDENCE,
            sw_api::MAX_STRONG_CONFIDENCE,
        ),
    ] {
        if let Some(v) = value {
            ensure!(
                v.is_finite() && (low..=high).contains(&v),
                "{flag} must be between {low} and {high}"
            );
        }
    }

    let setup = read_setup(data, &args.cameras, source_override, args.tiles)?;
    ensure!(
        !setup.cameras.is_empty(),
        "no camera to replay: none has analysis enabled; name one with --camera"
    );
    ensure!(
        asked_tiles == 0 || setup.cameras.iter().any(|c| c.analysis.tiles > 0),
        "--tiles needs a main stream, and no camera to replay has one"
    );
    let fixture = test_fixture();
    let detector = match &fixture {
        Some(f) => Detector {
            factory: Arc::clone(&f.detector),
            model: args
                .model
                .clone()
                .or_else(|| setup.model.clone())
                .unwrap_or_else(|| "fake@0".to_owned()),
            sha256: "0".repeat(64),
            compute: compute_name(args.compute.unwrap_or(setup.compute)),
        },
        None => load_detector(data, &args, &setup)?,
    };

    let overrides = Overrides {
        schedule: args.schedule.clone(),
        duplicate_iou: args.duplicate_iou,
        duplicate_contained: args.duplicate_contained,
        min_confidence: args.min_confidence,
        strong_confidence: args.strong_confidence,
        motion: Some(motion),
        left: Some(left),
        report: Some(track.report),
        tentative_us: track.tentative_us,
        lost_us: track.lost_us,
    };
    let mut zone_names = std::collections::HashMap::new();
    for camera in &setup.cameras {
        for zone in &camera.analysis.zones {
            zone_names.insert(zone.id.as_str().to_owned(), zone.value.name.clone());
        }
    }
    let mut cameras = Vec::with_capacity(setup.cameras.len());
    let mut skipped = Vec::new();
    for camera in &setup.cameras {
        let footage = camera.video.footage(start_us, end_us)?;
        if !footage.has_footage() {
            skipped.push(SkippedCamera {
                camera_id: camera.analysis.id.as_str().to_owned(),
                name: camera.name.clone(),
                stream: stream_name(camera.kind).to_owned(),
                reason: "no_footage".to_owned(),
            });
            continue;
        }
        let config = camera_config(&camera.analysis, &overrides)?;
        let settings = settings_document(
            &camera.analysis,
            camera.kind,
            &config,
            &args,
            &detector.model,
        );
        let decoder: Box<dyn Decoder> = match &fixture {
            Some(f) => (f.decoder)(),
            None => {
                let aspect = camera.analysis.aspect.map(|a| aspect_value(Some(a)));
                crate::decoding::decoder(&camera.name, aspect)
                    .map_err(|e| anyhow!("could not make a decoder: {e}"))?
            }
        };
        cameras.push(ReplayCamera {
            id: camera.analysis.id.as_str().to_owned(),
            config,
            settings,
            source: Some(stream_name(camera.kind).to_owned()),
            footage: Box::new(footage),
            decoder,
        });
    }
    ensure!(!cameras.is_empty(), "no camera has footage in this window");

    let (store_path, _) = analysis_config::store_paths(data);
    let store = open_store(data, &store_path, &setup.images)?;
    let reader = store.reader()?;
    let clock = system_clock();
    let report = replay(
        ReplayConfig {
            start_us,
            end_us,
            workers: usize::from(args.workers),
            source: source_override.map(|k| stream_name(k).to_owned()),
            schedule: args.schedule.clone(),
            skipped,
            detector: detector.factory,
            run: NewRun {
                kind: RunKind::Replay,
                model: detector.model,
                model_sha256: detector.sha256,
                compute: detector.compute.to_owned(),
                label: args.label.clone(),
                started_us: clock(),
            },
            stop,
            clock,
        },
        store,
        cameras,
    )?;
    let comparison = compare(&reader, &report)?;
    let text = if args.json {
        let mut text = serde_json::to_string_pretty(&json_output_with_zones(
            &report,
            &comparison,
            &args,
            &zone_names,
        ))?;
        text.push('\n');
        text
    } else {
        text_output_with_zones(&report, &comparison, &args, &zone_names)
    };
    let incomplete = match &report.outcome {
        Outcome::Completed if report.run_ended => None,
        Outcome::Completed => {
            Some("the replay completed but its run could not be ended".to_owned())
        }
        Outcome::Interrupted => Some("the replay was interrupted; its run is ended".to_owned()),
        Outcome::Failed(why) => Some(format!("the replay failed: {why}")),
    };
    Ok(Printed { text, incomplete })
}

/// Opens the analysis store without upgrading it underneath a server. `service.lock` is tried first, without waiting,
/// before the store is opened at all: with no server owning the data directory the replay holds
/// the lock for the open and upgrades an older store as the server does at start; while a server owns it, the replay
/// opens the store only at the current version ([`AnalysisStore::open_current`]) and refuses an older one.
fn open_store(
    data: &Path,
    db: &Path,
    images: &sw_analysis_store::ImageRoot,
) -> Result<AnalysisStore> {
    let context = || format!("could not open the analysis store {}", db.display());
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(data.join("service.lock"))?;
    match lock.try_lock() {
        Ok(()) => AnalysisStore::open_images(db, images).with_context(context),
        Err(std::fs::TryLockError::WouldBlock) => {
            match AnalysisStore::open_current_images(db, images) {
                Err(StoreError::TooOld(version)) => bail!(
                    "the analysis store is at an older schema version ({version}) than this replay, and a server owns this data directory: restart the server with this version to upgrade the store, or stop it and run the replay again"
                ),
                other => other.with_context(context),
            }
        }
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

/// Lowers this process to nice 15, or keeps a lower priority it already has.
fn lower_priority() -> Result<()> {
    let now = rustix::process::getpriority_process(None)
        .context("could not read the process priority")?;
    if now < 15 {
        rustix::process::setpriority_process(None, 15)
            .context("could not lower the process priority to nice 15")?;
    }
    Ok(())
}

// --- What is replayed: the server's configuration ---

/// One camera's settings and footage, as the server's configuration gives them.
struct CameraSetup {
    analysis: CameraAnalysis,
    name: String,
    kind: StreamKind,
    video: KeptVideo,
}

fn stream_name(kind: StreamKind) -> &'static str {
    match kind {
        StreamKind::Main => "main",
        StreamKind::Sub => "sub",
    }
}

struct Setup {
    cameras: Vec<CameraSetup>,
    /// Where the stills live ([`analysis_config::images`]).
    images: sw_analysis_store::ImageRoot,
    model: Option<String>,
    compute: Compute,
}

fn read_setup(
    data: &Path,
    wanted: &[String],
    source_override: Option<StreamKind>,
    tiles: Option<u8>,
) -> Result<Setup> {
    ensure!(
        data.join("config.db").is_file(),
        "no server configuration in {}: pass the server's --data-dir",
        data.display()
    );
    let legacy = sw_control::recorder::Database::open(data)?.load()?.server;
    let mut control = Control::open(data)?;
    control.busy_timeout(std::time::Duration::from_millis(250))?;
    let installation = control.installation().clone();
    let mut missing_stream: Option<(String, StreamKind)> = None;
    let result = control.read(Credential::Owner, "unix", |a| {
        let plan = a
            .recording_plan(None, &legacy)?
            .ok_or(sw_control::Error::Unavailable)?;
        let analysis = a
            .resource(ResourceKind::Analysis, &installation)
            .ok()
            .and_then(|item| serde_json::from_value::<sw_api::AnalysisSettings>(item.value).ok());
        let configured = analysis_config::cameras(a, &plan)?;
        let camera_items: Vec<sw_api::Item<sw_api::Camera>> =
            analysis_config::all(|cursor| a.resources(ResourceKind::Camera, 200, cursor))?;
        let camera_names: std::collections::BTreeMap<String, String> = camera_items
            .into_iter()
            .map(|c| (c.id.as_str().to_owned(), c.value.name))
            .collect();
        let mut cameras = Vec::new();
        for mut camera in configured {
            let named = wanted.iter().any(|w| w == camera.id.as_str());
            if !(named || wanted.is_empty() && camera.values.enabled) {
                continue;
            }
            // As the live server would with that setting, then the stream `--source` asks for, if any.
            if let Some(n) = tiles {
                camera.set_detail_tiles(n);
            }
            let kind = source_override.unwrap_or(camera.kind);
            camera.tiles = match source_override {
                None => camera.tiles,
                Some(StreamKind::Main) => camera.values.detail_tiles,
                Some(StreamKind::Sub) => 0,
            };
            let Some(profile) = plan
                .profiles
                .iter()
                .find(|p| p.camera == camera.id && p.kind == kind)
            else {
                if source_override.is_some() {
                    missing_stream = Some((camera.id.as_str().to_owned(), kind));
                    return Err(sw_control::Error::Rule("missing_stream"));
                }
                continue;
            };
            let Some(video) = KeptVideo::of(&plan, profile, legacy.segment_seconds)? else {
                if source_override.is_some() {
                    missing_stream = Some((camera.id.as_str().to_owned(), kind));
                    return Err(sw_control::Error::Rule("missing_stream"));
                }
                continue;
            };
            let name = camera_names
                .get(camera.id.as_str())
                .cloned()
                .unwrap_or_else(|| camera.id.as_str().to_owned());
            cameras.push(CameraSetup {
                name,
                kind,
                video,
                analysis: camera,
            });
        }
        for w in wanted {
            if !cameras.iter().any(|c| c.analysis.id.as_str() == w) {
                return Err(sw_control::Error::Rule("not_found"));
            }
        }
        let (model, compute) = match analysis {
            Some(s) => (s.detector.model, s.detector.compute),
            None => (None, Compute::Ane),
        };
        Ok(Setup {
            cameras,
            images: analysis_config::images(data, a)?.root,
            model,
            compute,
        })
    });
    result.map_err(|e| match e {
        sw_control::Error::Rule("missing_stream") => {
            if let Some((cam, kind)) = missing_stream {
                anyhow!(
                    "camera {cam} has no {} stream configured with a footage location",
                    stream_name(kind)
                )
            } else {
                anyhow!("a camera has no footage location for the requested --source stream")
            }
        }
        sw_control::Error::Rule("not_found") => anyhow!(
            "unknown camera, or one without a footage location for its analysed stream; see camera list"
        ),
        e => anyhow!(e),
    })
}

fn parse_compute(text: &str) -> Result<Compute, String> {
    match text {
        "gpu" => Ok(Compute::Gpu),
        "ane" | "all" => Ok(Compute::Ane),
        _ => Err("it must be gpu or ane".into()),
    }
}

fn compute_name(compute: Compute) -> &'static str {
    match compute {
        Compute::Gpu => models::GPU,
        Compute::Ane => models::ANE,
    }
}

// --- The settings replayed ---

fn motion_params(pairs: &[String]) -> Result<MotionParams> {
    let mut p = server_motion();
    for pair in pairs {
        let (key, value) = pair
            .split_once('=')
            .with_context(|| format!("--motion {pair:?} is not KEY=VALUE"))?;
        let bad = || anyhow!("--motion {key}: {value:?} is not a valid value");
        match key {
            "k" => p.k = value.parse().map_err(|_| bad())?,
            "t_min" => p.t_min = value.parse().map_err(|_| bad())?,
            "t_max" => p.t_max = value.parse().map_err(|_| bad())?,
            "persistence" => p.persistence = value.parse().map_err(|_| bad())?,
            "min_cells" => p.min_cells = value.parse().map_err(|_| bad())?,
            "fast_tau_us" => p.fast_tau_us = value.parse().map_err(|_| bad())?,
            "slow_tau_us" => p.slow_tau_us = value.parse().map_err(|_| bad())?,
            "stuck_after_us" => p.stuck_after_us = value.parse().map_err(|_| bad())?,
            "reset_gap_us" => p.reset_gap_us = value.parse().map_err(|_| bad())?,
            "clutter" => p.clutter = Clutter::named(value).ok_or_else(bad)?,
            _ => bail!(
                "unknown motion parameter {key:?}: use k, t_min, t_max, persistence, min_cells, fast_tau_us, slow_tau_us, stuck_after_us, reset_gap_us or clutter"
            ),
        }
    }
    p.validate().map_err(|_| {
        anyhow!("invalid motion parameters: see the ranges of MotionParams in crates/sw-motion")
    })?;
    Ok(p)
}

fn left_params(pairs: &[String]) -> Result<sw_motion::LeftObjectParams> {
    let mut p = sw_motion::LeftObjectParams::default();
    for pair in pairs {
        let (key, value) = pair
            .split_once('=')
            .with_context(|| format!("--left {pair:?} is not KEY=VALUE"))?;
        let bad = || anyhow!("--left {key}: {value:?} is not a valid value");
        match key {
            "hold_us" => p.hold_us = value.parse().map_err(|_| bad())?,
            "threshold" => p.threshold = value.parse().map_err(|_| bad())?,
            "min_area" => p.min_area = value.parse().map_err(|_| bad())?,
            "reference_tau_us" => p.reference_tau_us = value.parse().map_err(|_| bad())?,
            "lighting_zone_fraction" => {
                p.lighting_zone_fraction = value.parse().map_err(|_| bad())?
            }
            "lighting_luma_delta" => p.lighting_luma_delta = value.parse().map_err(|_| bad())?,
            "person_window_us" => p.person_window_us = value.parse().map_err(|_| bad())?,
            _ => bail!(
                "unknown left-object parameter {key:?}: use hold_us, threshold, min_area, reference_tau_us, lighting_zone_fraction, lighting_luma_delta or person_window_us"
            ),
        }
    }
    p.validate()
        .map_err(|_| anyhow!("invalid left-object parameters"))?;
    Ok(p)
}

/// What `--track` changes; `None` keeps the server's.
#[derive(Debug, Default, PartialEq)]
struct TrackParams {
    report: sw_track::ReportSettings,
    tentative_us: Option<Us>,
    lost_us: Option<Us>,
}

fn track_params(pairs: &[String]) -> Result<TrackParams> {
    let mut p = TrackParams::default();
    let mut given = Vec::new();
    for pair in pairs {
        let (key, value) = pair
            .split_once('=')
            .with_context(|| format!("--track {pair:?} is not KEY=VALUE"))?;
        if given.contains(&key) {
            bail!("--track {key} is given twice");
        }
        given.push(key);
        let time = || {
            value
                .parse()
                .ok()
                .filter(|v| (0..=60_000_000).contains(v))
                .with_context(|| format!("--track {key}: {value:?} is not from 0 to 60000000"))
        };
        match key {
            "moved_sure" => {
                p.report.moved_sure = value
                    .parse()
                    .ok()
                    .filter(|v| (0.0..=1.0).contains(v))
                    .with_context(|| format!("--track {key}: {value:?} is not from 0 to 1"))?;
            }
            "tentative_us" => p.tentative_us = Some(time()?),
            "lost_us" => p.lost_us = Some(time()?),
            _ => {
                bail!("unknown tracking parameter {key:?}: use moved_sure, tentative_us or lost_us")
            }
        }
    }
    Ok(p)
}

/// The settings document stored with the run for each camera.
fn settings_document(
    camera: &CameraAnalysis,
    kind: StreamKind,
    config: &CameraConfig,
    args: &ReplayArgs,
    model: &str,
) -> String {
    let m = &config.motion;
    let l = &config.left_params;
    json!({
        "model": model,
        "workers": args.workers,
        "source": stream_name(kind),
        "tiles": config.tiles,
        "schedule": config.schedule.name(),
        "display_aspect": camera.aspect.map(|(w, h)| format!("{w}:{h}")),
        "duplicate_iou": config.tracker.duplicate_iou,
        "duplicate_contained": config.tracker.duplicate_contained,
        "min_confidence": config.tracker.min_confidence,
        "strong_confidence": config.tracker.strong,
        "moved_sure": config.report.moved_sure,
        "tentative_us": config.tracker.tentative_us,
        "lost_us": config.tracker.steady_lost_us,
        "motion": {
            "k": m.k, "t_min": m.t_min, "t_max": m.t_max, "persistence": m.persistence,
            "min_cells": m.min_cells, "fast_tau_us": m.fast_tau_us, "slow_tau_us": m.slow_tau_us,
            "stuck_after_us": m.stuck_after_us, "reset_gap_us": m.reset_gap_us,
            "clutter": m.clutter.name(),
        },
        "left_objects": {
            "hold_us": l.hold_us,
            "threshold": l.threshold,
            "min_area": l.min_area,
            "reference_tau_us": l.reference_tau_us,
            "lighting_zone_fraction": l.lighting_zone_fraction,
            "lighting_luma_delta": l.lighting_luma_delta,
            "person_window_us": l.person_window_us,
            "zones": camera.zones.iter().filter(|z| z.value.left_objects).map(|z| z.id.as_str()).collect::<Vec<_>>(),
        },
        "zones": camera.zones.iter().map(|z| z.id.as_str()).collect::<Vec<_>>(),
        "masks": camera.masks.iter().map(|m| &m.value.name).collect::<Vec<_>>(),
        "pre_roll_us": config.incidents.pre_roll_us,
        "post_roll_us": config.incidents.post_roll_us,
        "camera_index": config.camera_index,
        "cameras": config.cameras,
    })
    .to_string()
}

// --- The detector and the decoder ---

struct Detector {
    factory: DetectorFactory,
    model: String,
    sha256: String,
    /// The policy it runs on.
    compute: &'static str,
}

/// The package a replay runs and its policy: the one `--model` names, on `--compute` or what it was built for; without
/// `--model`, what the server runs for its selected model ([`models::packages`]).
fn load_detector(data: &Path, args: &ReplayArgs, setup: &Setup) -> Result<Detector> {
    let neural_engine = sw_vision::has_neural_engine();
    if let Some(model) = &args.model {
        let (dir, manifest) = package(data, model)?;
        let built_for_it = neural_engine && manifest.compute.iter().any(|c| c == models::ANE);
        let compute = compute_name(args.compute.unwrap_or(if built_for_it {
            Compute::Ane
        } else {
            Compute::Gpu
        }));
        return Ok(Detector {
            factory: platform_detector(dir, compute.to_owned())?,
            model: model.clone(),
            sha256: manifest.package_sha256,
            compute,
        });
    }
    let selected = setup.model.as_deref().context(
        "no detector model: select one in the server's analysis settings or pass --model NAME@VERSION",
    )?;
    let installed = models::scan(data);
    let compute = args.compute.unwrap_or(setup.compute);
    let (runs, compute) = models::exactly(selected, compute, neural_engine, &installed)
        .with_context(|| {
            format!("model {selected} has no valid package installed for where it is to run")
        })?;
    let dir = runs.dir.clone().context("the model has no package")?;
    Ok(Detector {
        factory: platform_detector(dir, compute.to_owned())?,
        model: runs.key(),
        sha256: runs.model.package_sha256.clone(),
        compute,
    })
}

/// The installed package `name@version` from `<data>/models/<name>/<version>/`, checked before the replay starts.
fn package(data: &Path, model: &str) -> Result<(PathBuf, sw_vision::Manifest)> {
    let (name, version) = model
        .split_once('@')
        .context("--model must be NAME@VERSION")?;
    let plain = |s: &str| !s.is_empty() && s != "." && s != ".." && !s.contains(['/', '\\', '\0']);
    ensure!(
        plain(name) && plain(version),
        "--model must be NAME@VERSION"
    );
    let dir: PathBuf = data.join("models").join(name).join(version);
    let (manifest, _) = sw_vision::load_package(&dir)
        .map_err(|e| anyhow!("model {model} is not installed or not valid: {e}"))?;
    Ok((dir, manifest))
}

#[cfg(target_os = "macos")]
fn platform_detector(dir: PathBuf, compute: String) -> Result<DetectorFactory> {
    Ok(Arc::new(move || {
        let detector = sw_vision::CoreMlDetector::load(&dir, &compute)?;
        let classes = detector.class_map().clone();
        Ok(sw_analysis::runtime::LoadedDetector {
            detector: Box::new(detector),
            classes,
        })
    }))
}

#[cfg(not(target_os = "macos"))]
fn platform_detector(dir: PathBuf, compute: String) -> Result<DetectorFactory> {
    crate::analysis::platform_detector(dir, compute)
        .context("there is no detector for this kind of machine")
}

// --- Times ---

/// `YYYY-MM-DDTHH:MM[:SS]Z` as Unix microseconds.
fn parse_time(text: &str) -> Result<Us> {
    let full = match text.strip_suffix('Z') {
        Some(minutes) if minutes.len() == 16 => format!("{minutes}:00Z"),
        _ => text.to_owned(),
    };
    // Written back the same, so none of the other forms a timestamp may take is accepted.
    full.parse::<jiff::Timestamp>()
        .ok()
        .map(|at| at.as_microsecond())
        .filter(|us| format_time(*us) == full)
        .with_context(|| format!("{text:?} is not a UTC time as YYYY-MM-DDTHH:MM[:SS]Z"))
}

/// Unix microseconds as `YYYY-MM-DDTHH:MM:SSZ`.
fn format_time(us: Us) -> String {
    jiff::Timestamp::from_second(us.div_euclid(SEC))
        .unwrap_or_default()
        .to_string()
}

// --- The output ---

fn outcome_name(outcome: &Outcome) -> &'static str {
    match outcome {
        Outcome::Completed => "completed",
        Outcome::Interrupted => "interrupted",
        Outcome::Failed(_) => "failed",
    }
}

/// Plain motion incidents with the clutter filter off and at the level replayed, by the UTC hour of their activity
/// start. The hours run from the one holding the replay's start to the one holding its end, every one listed.
#[derive(Debug, PartialEq)]
struct PlainMotion {
    /// The level replayed (the same for every camera: `--motion clutter=` or the server's `normal`).
    filter: Clutter,
    /// Start of the first hour.
    first_hour_us: Us,
    /// Incidents with the filter off, per hour.
    off: Vec<u64>,
    /// Incidents with the filter at `filter`, per hour (all zero when it is off).
    on: Vec<u64>,
}

impl PlainMotion {
    /// The incidents starting at `off` (filter off) and `on` (filter at `filter`) over the hours from `start_us` to
    /// `end_us`.
    fn new(start_us: Us, end_us: Us, filter: Clutter, off: &[Us], on: &[Us]) -> Self {
        let first_hour_us = start_us.div_euclid(HOUR) * HOUR;
        let last_us = end_us.saturating_sub(1).max(start_us);
        let hours = usize::try_from((last_us - first_hour_us) / HOUR).unwrap_or(0) + 1;
        let mut m = PlainMotion {
            filter,
            first_hour_us,
            off: vec![0; hours],
            on: vec![0; hours],
        };
        for &at in off {
            let i = m.hour(at);
            m.off[i] += 1;
        }
        for &at in on {
            let i = m.hour(at);
            m.on[i] += 1;
        }
        m
    }

    /// One camera's counts.
    fn camera(report: &ReplayReport, camera: &CameraReport) -> Self {
        PlainMotion::new(
            report.start_us,
            report.end_us,
            camera.clutter,
            &camera.unfiltered_motion_starts,
            &camera.motion_starts,
        )
    }

    /// Every camera's counts added up.
    fn total(report: &ReplayReport) -> Self {
        let filter = report.cameras.first().map_or(Clutter::Off, |c| c.clutter);
        let mut sum = PlainMotion::new(report.start_us, report.end_us, filter, &[], &[]);
        for camera in &report.cameras {
            let m = PlainMotion::camera(report, camera);
            for (a, b) in sum.off.iter_mut().zip(&m.off) {
                *a += b;
            }
            for (a, b) in sum.on.iter_mut().zip(&m.on) {
                *a += b;
            }
        }
        sum
    }

    /// The hour holding `at_us`, clamped to the replayed hours.
    fn hour(&self, at_us: Us) -> usize {
        let i = usize::try_from((at_us - self.first_hour_us).div_euclid(HOUR)).unwrap_or(0);
        i.min(self.off.len() - 1)
    }

    fn filtered(&self) -> bool {
        self.filter != Clutter::Off
    }

    /// The counts as JSON; `hours` is the camera-hours replayed.
    fn json(&self, hours: f64) -> Value {
        let off: u64 = self.off.iter().sum();
        let on: u64 = self.on.iter().sum();
        let on = self.filtered().then_some(on);
        json!({
            "filter": self.filter.name(),
            "off": off,
            "on": on,
            "off_per_camera_hour": per_hour(off, hours),
            "on_per_camera_hour": on.map(|n| per_hour(n, hours)),
            "hours": self.off.iter().zip(&self.on).enumerate().map(|(i, (off, on))| json!({
                "hour": format_time(self.first_hour_us + i as Us * HOUR),
                "off": off,
                "on": self.filtered().then_some(on),
            })).collect::<Vec<_>>(),
        })
    }

    /// The counts as text lines; `hours` is the camera-hours replayed.
    fn text(&self, out: &mut String, hours: f64) {
        use std::fmt::Write;
        let off: u64 = self.off.iter().sum();
        let on: u64 = self.on.iter().sum();
        if !self.filtered() {
            let _ = writeln!(
                out,
                "  plain motion incidents   {off} ({:.1} per camera-hour), clutter filter off",
                per_hour(off, hours)
            );
        } else {
            let _ = writeln!(
                out,
                "  plain motion incidents   filter off {off} ({:.1} per camera-hour), filter {} {on} ({:.1} per camera-hour)",
                per_hour(off, hours),
                self.filter.name(),
                per_hour(on, hours)
            );
        }
        let level = if self.filtered() {
            self.filter.name()
        } else {
            ""
        };
        let _ = writeln!(out, "    hour (UTC)                  off {level:>8}");
        for (i, (off, on)) in self.off.iter().zip(&self.on).enumerate() {
            let hour = format_time(self.first_hour_us + i as Us * HOUR);
            if self.filtered() {
                let _ = writeln!(out, "    {hour:<24} {off:>6} {on:>8}");
            } else {
                let _ = writeln!(out, "    {hour:<24} {off:>6}");
            }
        }
    }
}

fn per_hour(n: u64, hours: f64) -> f64 {
    if hours > 0.0 { n as f64 / hours } else { 0.0 }
}

fn sum_left_stats<'a>(
    zones: impl Iterator<Item = &'a sw_analysis::replay::ZoneLeftReport>,
) -> sw_motion::ZoneLeftStats {
    let mut sum = sw_motion::ZoneLeftStats::default();
    for z in zones {
        sum.left_object = sum.left_object.saturating_add(z.stats.left_object);
        sum.left_object_with_person = sum
            .left_object_with_person
            .saturating_add(z.stats.left_object_with_person);
        sum.object_removed = sum.object_removed.saturating_add(z.stats.object_removed);
        sum.object_removed_with_person = sum
            .object_removed_with_person
            .saturating_add(z.stats.object_removed_with_person);
        sum.lighting_resets = sum.lighting_resets.saturating_add(z.stats.lighting_resets);
        sum.half_hold = sum.half_hold.saturating_add(z.stats.half_hold);
        sum.evicted = sum.evicted.saturating_add(z.stats.evicted);
        sum.qualified_by_track = sum
            .qualified_by_track
            .saturating_add(z.stats.qualified_by_track);
        sum.qualified_by_motion = sum
            .qualified_by_motion
            .saturating_add(z.stats.qualified_by_motion);
        sum.rejected_ring_lighting = sum
            .rejected_ring_lighting
            .saturating_add(z.stats.rejected_ring_lighting);
    }
    sum
}

fn left_objects_json(
    zones: &[sw_analysis::replay::ZoneLeftReport],
    zone_names: &std::collections::HashMap<String, String>,
) -> Value {
    let sum = sum_left_stats(zones.iter());
    json!({
        "left_object": sum.left_object,
        "left_object_with_person": sum.left_object_with_person,
        "object_removed": sum.object_removed,
        "object_removed_with_person": sum.object_removed_with_person,
        "lighting_resets": sum.lighting_resets,
        "half_hold": sum.half_hold,
        "evicted": sum.evicted,
        "qualified_by_track": sum.qualified_by_track,
        "qualified_by_motion": sum.qualified_by_motion,
        "rejected_ring_lighting": sum.rejected_ring_lighting,
        "zones": zones.iter().map(|z| json!({
            "zone_id": z.zone_id,
            "zone_name": zone_names.get(&z.zone_id),
            "left_object": z.stats.left_object,
            "left_object_with_person": z.stats.left_object_with_person,
            "object_removed": z.stats.object_removed,
            "object_removed_with_person": z.stats.object_removed_with_person,
            "lighting_resets": z.stats.lighting_resets,
            "half_hold": z.stats.half_hold,
            "evicted": z.stats.evicted,
            "qualified_by_track": z.stats.qualified_by_track,
            "qualified_by_motion": z.stats.qualified_by_motion,
            "rejected_ring_lighting": z.stats.rejected_ring_lighting,
        })).collect::<Vec<_>>(),
    })
}

fn left_objects_total_json(report: &ReplayReport) -> Value {
    let sum = sum_left_stats(report.cameras.iter().flat_map(|c| c.left_objects.iter()));
    json!({
        "left_object": sum.left_object,
        "left_object_with_person": sum.left_object_with_person,
        "object_removed": sum.object_removed,
        "object_removed_with_person": sum.object_removed_with_person,
        "lighting_resets": sum.lighting_resets,
        "half_hold": sum.half_hold,
        "evicted": sum.evicted,
        "qualified_by_track": sum.qualified_by_track,
        "qualified_by_motion": sum.qualified_by_motion,
        "rejected_ring_lighting": sum.rejected_ring_lighting,
    })
}

fn left_objects_text(
    out: &mut String,
    zones: &[sw_analysis::replay::ZoneLeftReport],
    zone_names: &std::collections::HashMap<String, String>,
) {
    use std::fmt::Write;
    if zones.is_empty() {
        return;
    }
    let sum = sum_left_stats(zones.iter());
    let _ = writeln!(
        out,
        "  left objects             left {} (with person {}), removed {} (with person {}), lighting resets {}, half-hold {}, evicted {}, track {}, motion {}, ring-light {}",
        sum.left_object,
        sum.left_object_with_person,
        sum.object_removed,
        sum.object_removed_with_person,
        sum.lighting_resets,
        sum.half_hold,
        sum.evicted,
        sum.qualified_by_track,
        sum.qualified_by_motion,
        sum.rejected_ring_lighting,
    );
    let _ = writeln!(
        out,
        "    zone                                   left  w/person  removed  w/person  resets  half-hold  evicted  track  motion  ring-lt"
    );
    for z in zones {
        let label = match zone_names.get(&z.zone_id) {
            Some(name) => format!("{name} ({})", z.zone_id),
            None => z.zone_id.clone(),
        };
        let _ = writeln!(
            out,
            "    {:<36} {:>6} {:>9} {:>8} {:>9} {:>7} {:>10} {:>8} {:>6} {:>7} {:>8}",
            label,
            z.stats.left_object,
            z.stats.left_object_with_person,
            z.stats.object_removed,
            z.stats.object_removed_with_person,
            z.stats.lighting_resets,
            z.stats.half_hold,
            z.stats.evicted,
            z.stats.qualified_by_track,
            z.stats.qualified_by_motion,
            z.stats.rejected_ring_lighting,
        );
    }
}

fn detector_json(d: &DetectorCounts) -> Value {
    json!({
        "full_calls": d.full_calls,
        "tile_calls": d.tile_calls,
        "failed_calls": d.failed_calls,
        "ticket_errors": d.ticket_errors,
        "total_calls": d.total_calls,
        "full_calls_per_camera_hour": d.full_calls_per_camera_hour,
        "tile_calls_per_camera_hour": d.tile_calls_per_camera_hour,
        "total_calls_per_camera_hour": d.total_calls_per_camera_hour,
        "full_time_us": d.full_time_us,
        "tile_time_us": d.tile_time_us,
        "full_time_s_per_camera_hour": d.full_time_s_per_camera_hour,
        "tile_time_s_per_camera_hour": d.tile_time_s_per_camera_hour,
        "total_time_s_per_camera_hour": d.total_time_s_per_camera_hour,
    })
}

fn camera_json(
    c: &CameraComparison,
    report: Option<&CameraReport>,
    motion: &PlainMotion,
    zone_names: &std::collections::HashMap<String, String>,
    total_left: Option<Value>,
) -> Value {
    let mut v = json!({
        "camera": c.camera,
        "hours": c.hours,
        "pictures": c.pictures,
        "detector_runs": c.runs,
        "detector_runs_per_camera_hour": c.runs_per_camera_hour,
        "full_calls": c.detector.full_calls,
        "tile_calls": c.detector.tile_calls,
        "failed_calls": c.detector.failed_calls,
        "ticket_errors": c.detector.ticket_errors,
        "detector": detector_json(&c.detector),
        "tracks": {
            "replay": { "all": c.replay_tracks.all, "confirmed": c.replay_tracks.confirmed },
            "live": { "all": c.live_tracks.all, "confirmed": c.live_tracks.confirmed },
        },
        "incidents": c.incidents.iter().map(|k| json!({
            "kind": k.kind,
            "replay": k.replay,
            "live": k.live,
            "replay_overlapping_live": k.replay_overlapping,
            "live_overlapping_replay": k.live_overlapping,
            "only_replay": k.only_replay,
            "only_live": k.only_live,
            "only_replay_median_height_px": k.only_replay_median_height_px,
            "only_live_median_height_px": k.only_live_median_height_px,
        })).collect::<Vec<_>>(),
        "plain_motion": motion.json(c.hours),
    });
    if let Some(obj) = v.as_object_mut() {
        if let Some(r) = report {
            obj.insert("tickets".into(), json!(r.tickets));
            obj.insert("gaps".into(), json!(r.gaps));
            obj.insert("stall_ticks".into(), json!(r.stall_ticks));
            obj.insert("decode_errors".into(), json!(r.decode_errors));
            obj.insert(
                "left_objects".into(),
                left_objects_json(&r.left_objects, zone_names),
            );
        } else if let Some(left) = total_left {
            obj.insert("left_objects".into(), left);
        }
    }
    v
}

/// A camera's plain motion counts; none when the replay has no report for it.
fn camera_motion(report: &ReplayReport, camera: Option<&CameraReport>) -> PlainMotion {
    match camera {
        Some(c) => PlainMotion::camera(report, c),
        None => PlainMotion::new(report.start_us, report.end_us, Clutter::Off, &[], &[]),
    }
}

fn json_output_with_zones(
    report: &ReplayReport,
    comparison: &Comparison,
    args: &ReplayArgs,
    zone_names: &std::collections::HashMap<String, String>,
) -> Value {
    let run = &report.run;
    json!({
        "run": {
            "id": run.id.0,
            "uuid": run.uuid.to_string(),
            "kind": "replay",
            "label": run.run.label,
            "model": run.run.model,
            "compute": run.run.compute,
            "ended": report.run_ended,
        },
        "from_us": report.start_us,
        "to_us": report.end_us,
        "source": args.source,
        "tiles": report.tiles,
        "workers": args.workers,
        "outcome": outcome_name(&report.outcome),
        "failure": match &report.outcome { Outcome::Failed(why) => Some(why.as_str()), _ => None },
        "dropped_writes": report.dropped_writes,
        "overlap": OVERLAP_RULE,
        "cameras": comparison.cameras.iter().map(|c| {
            let r = report.cameras.iter().find(|r| r.id == c.camera);
            camera_json(c, r, &camera_motion(report, r), zone_names, None)
        }).collect::<Vec<_>>(),
        "skipped": report.skipped.iter().map(skipped_camera_json).collect::<Vec<_>>(),
        "total": camera_json(
            &comparison.total,
            None,
            &PlainMotion::total(report),
            zone_names,
            Some(left_objects_total_json(report)),
        ),
        "known_differences": KNOWN_DIFFERENCES,
        "for_choosing_defaults": false,
    })
}

fn format_median_height(px: Option<f64>) -> String {
    match px {
        Some(h) => format!("{h:.1} px"),
        None => "-".to_owned(),
    }
}

fn text_camera(
    out: &mut String,
    c: &CameraComparison,
    motion: &PlainMotion,
    left_zones: &[sw_analysis::replay::ZoneLeftReport],
    zone_names: &std::collections::HashMap<String, String>,
) {
    use std::fmt::Write;
    let _ = writeln!(out, "  hours replayed           {:.2}", c.hours);
    let _ = writeln!(out, "  pictures                 {}", c.pictures);
    let _ = writeln!(
        out,
        "  detector runs            {} ({:.1} per camera-hour)",
        c.runs, c.runs_per_camera_hour
    );
    let _ = writeln!(
        out,
        "  detector calls           full {} ({:.1}/cam-h, {:.2} s/cam-h)   tile {} ({:.1}/cam-h, {:.2} s/cam-h)   failed {}   ticket errors {}",
        c.detector.full_calls,
        c.detector.full_calls_per_camera_hour,
        c.detector.full_time_s_per_camera_hour,
        c.detector.tile_calls,
        c.detector.tile_calls_per_camera_hour,
        c.detector.tile_time_s_per_camera_hour,
        c.detector.failed_calls,
        c.detector.ticket_errors,
    );
    let _ = writeln!(
        out,
        "  tracks, confirmed/all    replay {}/{}   live {}/{}",
        c.replay_tracks.confirmed, c.replay_tracks.all, c.live_tracks.confirmed, c.live_tracks.all
    );
    let _ = writeln!(
        out,
        "  incidents                replay   live   replay overlapping live   live overlapping replay   only replay   only live"
    );
    for k in &c.incidents {
        let _ = writeln!(
            out,
            "    {:<22} {:>6} {:>6}   {:>25}   {:>23}   {:>11}   {:>9}",
            k.kind,
            k.replay,
            k.live,
            k.replay_overlapping,
            k.live_overlapping,
            k.only_replay,
            k.only_live,
        );
        if k.kind == "object" && (k.only_replay > 0 || k.only_live > 0) {
            let _ = writeln!(
                out,
                "      object only-in-run median height: replay {}   live {}",
                format_median_height(k.only_replay_median_height_px),
                format_median_height(k.only_live_median_height_px),
            );
        }
    }
    motion.text(out, c.hours);
    left_objects_text(out, left_zones, zone_names);
}

// --- Comparing two stored replay runs (`analysis replay compare <run_a> <run_b>`) ---

fn run_compare(data: &Path, args: CompareArgs, outer_json: bool) -> Result<Printed> {
    ensure!(
        data.join("config.db").is_file(),
        "no server configuration in {}: pass the server's --data-dir",
        data.display()
    );
    let (store_path, default_images) = analysis_config::store_paths(data);
    ensure!(
        store_path.is_file(),
        "no analysis store in {}: run a replay first",
        data.display()
    );
    let reader = StoreReader::open(&store_path, &default_images)
        .with_context(|| format!("could not open the analysis store {}", store_path.display()))?;
    let id_a = resolve_run(&reader, &args.run_a)?;
    let id_b = resolve_run(&reader, &args.run_b)?;
    let cmp = compare_runs(&reader, id_a, id_b)?;
    let as_json = args.json || outer_json;
    let text = if as_json {
        let mut s = serde_json::to_string_pretty(&pair_json_output(&cmp))?;
        s.push('\n');
        s
    } else {
        pair_text_output(&cmp)
    };
    Ok(Printed {
        text,
        incomplete: None,
    })
}

fn resolve_run(reader: &StoreReader, spec: &str) -> Result<RunId> {
    if let Ok(id) = spec.parse::<i64>() {
        return Ok(RunId(id));
    }
    if let Ok(uuid) = Uuid::parse_str(spec) {
        let stored = reader
            .run_by_uuid(uuid)?
            .ok_or_else(|| anyhow!("run {spec} was not found"))?;
        return Ok(stored.row.id);
    }
    bail!("invalid run identifier {spec:?}: pass an integer run ID or UUID")
}

fn skipped_camera_json(s: &SkippedCamera) -> Value {
    json!({
        "camera_id": s.camera_id,
        "name": s.name,
        "stream": s.stream,
        "reason": s.reason,
    })
}

fn run_summary_json(s: &sw_analysis::replay::compare::RunSummary) -> Value {
    json!({
        "id": s.run.id.0,
        "uuid": s.run.uuid.to_string(),
        "label": s.run.run.label,
        "model": s.run.run.model,
        "compute": s.run.run.compute,
        "source": s.options.source,
        "tiles": s.options.tiles,
        "schedule": s.options.schedule,
        "workers": s.options.workers,
        "skipped": s.options.skipped.iter().map(skipped_camera_json).collect::<Vec<_>>(),
    })
}

fn pair_skipped_json(s: &PairSkippedCamera) -> Value {
    let detail = |opt: &Option<SkippedCamera>| {
        opt.as_ref().map(|c| {
            json!({
                "stream": c.stream,
                "reason": c.reason,
            })
        })
    };
    json!({
        "camera_id": s.camera_id,
        "name": s.name,
        "skipped_in_a": detail(&s.skipped_in_a),
        "skipped_in_b": detail(&s.skipped_in_b),
    })
}

fn pair_camera_json(c: &PairCameraComparison) -> Value {
    json!({
        "camera": c.camera,
        "hours": c.hours,
        "coverage_warning": c.coverage_warning,
        "a": {
            "pictures": c.a_pictures,
            "coverage_us": c.a_coverage_us,
            "gaps": c.a_gaps,
            "decode_errors": c.a_decode_errors,
            "detector": detector_json(&c.a_detector),
            "tracks": { "all": c.a_tracks.all, "confirmed": c.a_tracks.confirmed },
        },
        "b": {
            "pictures": c.b_pictures,
            "coverage_us": c.b_coverage_us,
            "gaps": c.b_gaps,
            "decode_errors": c.b_decode_errors,
            "detector": detector_json(&c.b_detector),
            "tracks": { "all": c.b_tracks.all, "confirmed": c.b_tracks.confirmed },
        },
        "incidents": c.incidents.iter().map(|k| json!({
            "kind": k.kind,
            "a": k.a,
            "b": k.b,
            "a_overlapping_b": k.a_overlapping,
            "b_overlapping_a": k.b_overlapping,
            "only_a": k.only_a,
            "only_b": k.only_b,
            "only_a_median_height_px": k.only_a_median_height_px,
            "only_b_median_height_px": k.only_b_median_height_px,
        })).collect::<Vec<_>>(),
    })
}

fn pair_json_output(cmp: &RunPairComparison) -> Value {
    json!({
        "a": run_summary_json(&cmp.a),
        "b": run_summary_json(&cmp.b),
        "from_us": cmp.start_us,
        "to_us": cmp.end_us,
        "overlap": OVERLAP_RULE,
        "not_compared": cmp.not_compared.iter().map(pair_skipped_json).collect::<Vec<_>>(),
        "cameras": cmp.cameras.iter().map(pair_camera_json).collect::<Vec<_>>(),
        "total": pair_camera_json(&cmp.total),
    })
}

fn run_tag(s: &sw_analysis::replay::compare::RunSummary) -> String {
    let label = s
        .run
        .run
        .label
        .as_deref()
        .map(|l| format!(" \"{l}\""))
        .unwrap_or_default();
    let source = s.options.source.as_deref().unwrap_or("default");
    format!(
        "run {} ({}){} [source={}, tiles={}, model={} ({})]",
        s.run.id.0, s.run.uuid, label, source, s.options.tiles, s.run.run.model, s.run.run.compute
    )
}

fn pair_text_camera(out: &mut String, c: &PairCameraComparison) {
    use std::fmt::Write;
    let _ = writeln!(out, "  hours                    {:.2}", c.hours);
    let _ = writeln!(
        out,
        "  pictures                 A {}   B {}",
        c.a_pictures, c.b_pictures
    );
    let window_s = c.hours * 3_600.0;
    let pct = |us: u64| {
        if window_s > 0.0 {
            (us as f64 / 1_000_000.0) / window_s * 100.0
        } else {
            0.0
        }
    };
    let _ = writeln!(
        out,
        "  coverage                 A {:.1} s ({:.1}%, {} gaps, {} decode errors)   B {:.1} s ({:.1}%, {} gaps, {} decode errors)",
        c.a_coverage_us as f64 / 1_000_000.0,
        pct(c.a_coverage_us),
        c.a_gaps,
        c.a_decode_errors,
        c.b_coverage_us as f64 / 1_000_000.0,
        pct(c.b_coverage_us),
        c.b_gaps,
        c.b_decode_errors,
    );
    let _ = writeln!(
        out,
        "  detector calls (A)       full {} ({:.1}/cam-h, {:.2} s/cam-h)   tile {} ({:.1}/cam-h, {:.2} s/cam-h)   failed {}   ticket errors {}",
        c.a_detector.full_calls,
        c.a_detector.full_calls_per_camera_hour,
        c.a_detector.full_time_s_per_camera_hour,
        c.a_detector.tile_calls,
        c.a_detector.tile_calls_per_camera_hour,
        c.a_detector.tile_time_s_per_camera_hour,
        c.a_detector.failed_calls,
        c.a_detector.ticket_errors,
    );
    let _ = writeln!(
        out,
        "  detector calls (B)       full {} ({:.1}/cam-h, {:.2} s/cam-h)   tile {} ({:.1}/cam-h, {:.2} s/cam-h)   failed {}   ticket errors {}",
        c.b_detector.full_calls,
        c.b_detector.full_calls_per_camera_hour,
        c.b_detector.full_time_s_per_camera_hour,
        c.b_detector.tile_calls,
        c.b_detector.tile_calls_per_camera_hour,
        c.b_detector.tile_time_s_per_camera_hour,
        c.b_detector.failed_calls,
        c.b_detector.ticket_errors,
    );
    let _ = writeln!(
        out,
        "  tracks, confirmed/all    A {}/{}   B {}/{}",
        c.a_tracks.confirmed, c.a_tracks.all, c.b_tracks.confirmed, c.b_tracks.all
    );
    if let Some(warning) = &c.coverage_warning {
        let _ = writeln!(out, "  WARNING: {warning}");
    }
    let _ = writeln!(
        out,
        "  incidents                A      B      A ov B   B ov A   only A   only B"
    );
    for k in &c.incidents {
        let _ = writeln!(
            out,
            "    {:<20} {:>6} {:>6}   {:>6}   {:>6}   {:>6}   {:>6}",
            k.kind, k.a, k.b, k.a_overlapping, k.b_overlapping, k.only_a, k.only_b
        );
        if k.kind == "object" {
            let _ = writeln!(
                out,
                "      object only-in-run median height: only A {}   only B {}",
                format_median_height(k.only_a_median_height_px),
                format_median_height(k.only_b_median_height_px),
            );
        }
    }
}

fn pair_text_output(cmp: &RunPairComparison) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Compare replay runs ({} to {}):",
        format_time(cmp.start_us),
        format_time(cmp.end_us)
    );
    let _ = writeln!(out, "  A: {}", run_tag(&cmp.a));
    let _ = writeln!(out, "  B: {}", run_tag(&cmp.b));
    for s in &cmp.not_compared {
        let why = match (&s.skipped_in_a, &s.skipped_in_b) {
            (Some(a), None) => format!("skipped in A (no {} footage in this window)", a.stream),
            (None, Some(b)) => format!("skipped in B (no {} footage in this window)", b.stream),
            (Some(a), Some(b)) if a.stream == b.stream => {
                format!(
                    "skipped in A and B (no {} footage in this window)",
                    a.stream
                )
            }
            (Some(a), Some(b)) => format!(
                "skipped in A (no {} footage in this window) and B (no {} footage in this window)",
                a.stream, b.stream
            ),
            (None, None) => "skipped".to_owned(),
        };
        let _ = writeln!(out, "  not compared {} ({}): {why}", s.name, s.camera_id);
    }
    for c in &cmp.cameras {
        let _ = writeln!(out, "\nCamera {}", c.camera);
        pair_text_camera(&mut out, c);
    }
    if cmp.cameras.len() > 1 {
        let _ = writeln!(out, "\nAll cameras");
        pair_text_camera(&mut out, &cmp.total);
    }
    let _ = writeln!(out, "\nOverlap: {OVERLAP_RULE}.");
    out
}

fn text_output_with_zones(
    report: &ReplayReport,
    comparison: &Comparison,
    args: &ReplayArgs,
    zone_names: &std::collections::HashMap<String, String>,
) -> String {
    use std::fmt::Write;
    let run = &report.run;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Replay run {} ({}){}: {} to {}, model {} ({}), {} detector worker{}",
        run.id.0,
        run.uuid,
        run.run
            .label
            .as_deref()
            .map(|l| format!(" \"{l}\""))
            .unwrap_or_default(),
        format_time(report.start_us),
        format_time(report.end_us),
        run.run.model,
        run.run.compute,
        args.workers,
        if args.workers == 1 { "" } else { "s" },
    );
    let _ = writeln!(
        out,
        "Outcome: {}{}",
        outcome_name(&report.outcome),
        match &report.outcome {
            Outcome::Failed(why) => format!(" ({why})"),
            _ => String::new(),
        }
    );
    if report.dropped_writes > 0 {
        let _ = writeln!(out, "Writes dropped: {}", report.dropped_writes);
    }
    for s in &report.skipped {
        let _ = writeln!(
            out,
            "skipped {} ({}): no {} footage in this window",
            s.name, s.camera_id, s.stream
        );
    }
    for c in &comparison.cameras {
        let _ = writeln!(out, "\nCamera {}", c.camera);
        let r = report.cameras.iter().find(|r| r.id == c.camera);
        let left_zones = r.map(|r| r.left_objects.as_slice()).unwrap_or(&[]);
        text_camera(
            &mut out,
            c,
            &camera_motion(report, r),
            left_zones,
            zone_names,
        );
    }
    if comparison.cameras.len() > 1 {
        let _ = writeln!(out, "\nAll cameras");
        text_camera(
            &mut out,
            &comparison.total,
            &PlainMotion::total(report),
            &[],
            zone_names,
        );
        let all_left: Vec<_> = report
            .cameras
            .iter()
            .flat_map(|c| c.left_objects.iter())
            .collect();
        if !all_left.is_empty() {
            let sum = sum_left_stats(all_left.into_iter());
            let _ = writeln!(
                out,
                "  left objects             left {} (with person {}), removed {} (with person {}), lighting resets {}, half-hold {}, evicted {}, track {}, motion {}, ring-light {}",
                sum.left_object,
                sum.left_object_with_person,
                sum.object_removed,
                sum.object_removed_with_person,
                sum.lighting_resets,
                sum.half_hold,
                sum.evicted,
                sum.qualified_by_track,
                sum.qualified_by_motion,
                sum.rejected_ring_lighting,
            );
        }
    }
    let _ = writeln!(out, "\nOverlap: {OVERLAP_RULE}.");
    let _ = writeln!(out, "\nKnown differences from the prototype:");
    for d in KNOWN_DIFFERENCES {
        let _ = writeln!(out, "  - {d}");
    }
    let _ = writeln!(
        out,
        "\nNot yet for choosing defaults: the movement scorer still differs from the prototype's."
    );
    out
}

#[cfg(test)]
mod tests;
