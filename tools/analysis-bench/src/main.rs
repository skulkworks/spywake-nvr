//! `analysis-bench`: the analysis benchmark command.
//!
//! Built into a self-contained bundle by `bundle.sh` and run there as `./run.sh --output results.json`. It measures
//! the product crates on this machine and writes one JSON file; it runs at nice 15 or above (it raises its own level),
//! installs nothing, makes no network request, and stops at a 15-minute deadline. `run.sh` runs it under
//! `sandbox-exec` with every network operation denied, and refuses to run where `/usr/bin/sandbox-exec` is missing.
//!
//! # Options
//!
//! - `--output FILE`: where the results go (default `results.json`). Written after every case, so a stopped run
//!   still leaves the cases it finished; `complete` is `true` only at the end.
//! - `--short`: one second per case instead of eight (the store builds take as long as they take).
//! - `--clips DIR`: also decode local footage, found under `DIR` (see `clips.rs`). The results name each file only
//!   `clip-1`, `clip-2` and so on, with its role (`main` or `sub`), codec, resolution and duration: never a path,
//!   a folder name or a camera name.
//! - `--tiles`: run the tile cases instead of the cases below (see "Tile cases").
//! - `--root DIR`: the bundle directory holding `models/` and `fixtures/` (default: the directory of the binary).
//! - `--only PREFIX[,PREFIX...]`: run only the cases whose names start with one of the prefixes (for development;
//!   the others are left out of the results).
//!
//! # Cases
//!
//! In this order: `decode/sub` and `decode_motion/sub` (ten paced streams of the public clips `day`, `night` and
//! `walk` in turn, as sub streams; with motion detection on every picture in the second), `decode/main` (recorded as
//! not measured: there is no public main-stream fixture), `decode/clips-main` and `decode/clips-sub` with `--clips`;
//! then for every installed model package and every compute policy it lists, `detect/<model>/<policy>/serial`,
//! `.../inflight-2`, and `.../load-10`, `-20`, `-40` and `-100` (ten cameras offering that many analyses a second
//! through the real `DetectorQueue` to two workers); then `store_build/month`, `queries/month`, `retain/month`,
//! `store_build/month-x10` and `queries/month-x10`.
//!
//! # Tile cases
//!
//! With `--tiles`, only what a camera's close-up looks (`detail_tiles`) cost, for nine cameras:
//! `tiles/decode/sub` and `tiles/decode/main` (nine paced streams, nothing detected), then for every installed model
//! package and compute policy `tiles/<model>/<policy>/tiles-<N>-at-<R>`: nine main streams decoded, each camera offering
//! R runs a second (1, the default schedule while quiet, and 5, about what a busy street makes of it) with N tiles (0,
//! 1, 2 and 4) besides the full picture, to two workers. `details` has `detector_ms_per_run`,
//! `detector_ms_per_camera_per_s`, `decode_ms_per_picture`, `decode_ms_per_camera_per_s` and `tile_calls`; `tickets`
//! has what the detector could not keep up with. The streams are the `--clips` main footage when there is any,
//! otherwise the bundled `fixtures/main-4k.mp4` (`main-fixture.sh`). `--only tiles/rf-detr-medium` keeps to one model.
//!
//! # Compute policies
//!
//! `analysis-bench policies ...` is a separate command: one model on each compute policy, its accuracy on labelled
//! pictures, its agreement with a reference policy and its speed. See `policies/mod.rs`.
//!
//! # Results
//!
//! Top level: `format`, `complete`, `error`, `short`, `seconds_per_case`, `deadline_s`, `elapsed_s`,
//! `started_unix_s`, `revision`, `machine` (model, chip, CPU count, memory, macOS version and build), `models` (name,
//! version, `package_sha256`, compute policies, input, licence, error), `fixtures` (the public clips and image count),
//! `clips` (anonymised `--clips` entries: `name`, `role`, `codec`, `width`, `height`, `duration_s`, `readable`, `reason`),
//! `clip_entries_skipped`, `uptime_start`, `uptime_end`,
//! `privacy_redactions`, and `cases`. Each case: `name`, `kind`, `status` (`ok`, `failed`, `stopped_at_deadline`,
//! `skipped_deadline`, `not_measured`), `error`, `uptime_before`, `uptime_after`, `elapsed_s`, `measured_s`, `cpu`
//! (`process_pct`, `helpers` by launchd service, `helpers_pct`, `total_pct`, all percent of one core), `memory`
//! (`process_peak_mib`, `helpers_peak_mib`, `total_peak_mib`), `ready_age_ms` (`count`, `p50`, `p95`, `max`),
//! `tickets` (queue counters, `replaced_after_take`, `closed_at_end` and `discarded`), `compute_units_requested`, `compute_plan` and `compute_plan_note`,
//! `decoders` (per stream: `pictures`, `pool_full_counter`, `errors`), `unreadable_reads`, and `details` (the
//! case's own figures: runs a second, query and retention timings, store sizes). See `report.rs` for every field.

mod cases;
mod clips;
mod helpers;
mod mp4;
#[cfg(target_os = "macos")]
mod policies;
#[cfg(not(target_os = "macos"))]
mod policies {
    pub const LOAD: &str = "policy-load";
    pub fn main(_: &[String]) -> anyhow::Result<()> {
        anyhow::bail!("comparing compute policies needs macOS: the detector runs on Core ML")
    }
    pub use main as load;
}
mod report;
mod runner;
mod stats;
mod system;

use anyhow::{Context, Result, bail};
use report::{
    CaseKind, CaseRecord, CaseSpec, FixtureClip, Fixtures, ModelEntry, Results, Source, Status,
};
use runner::{Planned, Run};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The run stops here, whatever is left.
const DEADLINE: Duration = Duration::from_secs(15 * 60);
/// Measured seconds per case without `--short`.
const FULL_SECONDS: f64 = 8.0;
/// Public clips decoded as sub streams, in turn across the ten streams.
const PUBLIC_CLIPS: [&str; 3] = ["day", "night", "walk"];
/// Analyses a second offered across the ten cameras in the load cases.
const RATES: [u32; 4] = [10, 20, 40, 100];
/// Cameras (streams) in the decode and load cases.
const STREAMS: usize = 10;
/// Cameras in the tile cases: nine 4K cameras.
const TILE_CAMERAS: usize = 9;
/// Tiles a run in the tile cases.
const TILES: [u8; 4] = [0, 1, 2, 4];
/// Runs a second each camera offers in the tile cases.
const TILE_RATES: [u32; 2] = [1, 5];
/// The bundled main stream of the tile cases, without `--clips`.
const MAIN_FIXTURE: &str = "main-4k";

struct Options {
    output: PathBuf,
    short: bool,
    clips: Option<PathBuf>,
    root: Option<PathBuf>,
    only: Vec<String>,
    tiles: bool,
}

const USAGE: &str = "usage: run.sh [--short] [--clips DIR] [--output FILE] [--root DIR] [--tiles] [--only PREFIX,...]";

fn parse(args: &[String]) -> Result<Options> {
    let mut o = Options {
        output: PathBuf::from("results.json"),
        short: false,
        clips: None,
        root: None,
        only: Vec::new(),
        tiles: false,
    };
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut value = || {
            it.next()
                .cloned()
                .with_context(|| format!("{arg} needs a value\n{USAGE}"))
        };
        match arg.as_str() {
            "--short" => o.short = true,
            "--tiles" => o.tiles = true,
            "--output" => o.output = PathBuf::from(value()?),
            "--clips" => o.clips = Some(PathBuf::from(value()?)),
            "--root" => o.root = Some(PathBuf::from(value()?)),
            "--only" => {
                o.only = value()?
                    .split(',')
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            }
            "-h" | "--help" => bail!("{USAGE}"),
            other => bail!("unknown option {other}\n{USAGE}"),
        }
    }
    Ok(o)
}

fn main() {
    system::lower_priority(NICE);
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("case") {
        let code = cases::main(args.get(1).map_or("", String::as_str));
        std::process::exit(code);
    }
    let outcome = match args.split_first() {
        Some((first, rest)) if first == "policies" => policies::main(rest),
        Some((first, rest)) if first == policies::LOAD => policies::load(rest),
        _ => bench(&args),
    };
    if let Err(e) = outcome {
        eprintln!("analysis-bench: {e:#}");
        std::process::exit(1);
    }
}

/// The least nice level the bench runs at (its case processes inherit it), so a recorder on the same Mac keeps
/// priority. A higher level set by the caller is kept.
const NICE: i32 = 15;

fn bench(args: &[String]) -> Result<()> {
    let options = parse(args)?;
    let started = Instant::now();
    let deadline = started + DEADLINE;
    let exe = std::env::current_exe().context("cannot find the binary")?;
    let root = match &options.root {
        Some(r) => r.clone(),
        None => exe
            .parent()
            .context("cannot find the bundle directory")?
            .to_path_buf(),
    };
    let (found, skipped) = match &options.clips {
        Some(dir) => {
            if !dir.is_dir() {
                bail!("--clips must name a directory");
            }
            clips::find(dir)
        }
        None => (Vec::new(), 0),
    };
    let mut private = system::private_names();
    if let Some(dir) = &options.clips {
        let dir = dir.canonicalize().unwrap_or_else(|_| dir.clone());
        private.extend(clips::private_strings(&dir, &found));
        private.extend(clips::private_strings(
            options.clips.as_deref().unwrap_or(&dir),
            &found,
        ));
    }
    let seconds = if options.short { 1.0 } else { FULL_SECONDS };
    let (models, packages) = models(&root);
    let fixtures = fixtures(&root);
    let mut results = Results {
        format: report::FORMAT.into(),
        short: options.short,
        seconds_per_case: seconds,
        deadline_s: DEADLINE.as_secs_f64(),
        started_unix_s: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
        revision: option_env!("ANALYSIS_BENCH_REVISION")
            .unwrap_or("unknown")
            .to_string(),
        machine: system::machine(),
        models,
        fixtures,
        clips: found.iter().map(|f| f.entry.clone()).collect(),
        clip_entries_skipped: skipped,
        uptime_start: system::uptime(),
        ..Results::default()
    };
    let plan = if options.tiles {
        tile_plan(&root, seconds, &packages, &found, &options.only)
    } else {
        plan(&root, seconds, &packages, &found, &options.only)
    };
    let scratch_parent = std::env::temp_dir();
    runner::sweep_leftovers(&scratch_parent);
    let scratch = runner::scratch_dir(&scratch_parent)?;
    if let Some(parent) = options
        .output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).context("cannot make the output directory")?;
    }
    let command = |spec: &CaseSpec| {
        let mut c = Command::new(&exe);
        c.arg("case")
            .arg(serde_json::to_string(spec).unwrap_or_default());
        c
    };
    let run = Run {
        output: &options.output,
        started,
        deadline,
        private: &private,
        command: &command,
        sample_helpers: true,
    };
    runner::execute(&run, &mut results, scratch, plan)?;
    let ok = results
        .cases
        .iter()
        .filter(|c| c.status == Status::Ok)
        .count();
    eprintln!(
        "analysis-bench: {ok} of {} cases measured in {:.0} s; results in {}",
        results.cases.len(),
        results.elapsed_s,
        options.output.display()
    );
    Ok(())
}

/// Every model package under `root/models/<name>/<version>/`, checked by `load_package`; and the directories of
/// those that passed, with their compute policies.
fn models(root: &Path) -> (Vec<ModelEntry>, Vec<Package>) {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for name in read_dir_sorted(&root.join("models")) {
        dirs.extend(
            read_dir_sorted(&name)
                .into_iter()
                .filter(|d| d.join("manifest.json").is_file()),
        );
    }
    let mut entries = Vec::new();
    let mut packages = Vec::new();
    for dir in dirs {
        let label = |d: &Path| {
            d.file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        match sw_vision::load_package(&dir) {
            Ok((m, _)) => {
                packages.push((m.name.clone(), dir.clone(), m.compute.clone()));
                entries.push(ModelEntry {
                    name: m.name,
                    version: m.version,
                    package_sha256: m.package_sha256,
                    compute: m.compute,
                    input: m.input,
                    licence: m.licence,
                    error: None,
                });
            }
            Err(e) => entries.push(ModelEntry {
                name: dir.parent().map(label).unwrap_or_default(),
                version: label(&dir),
                error: Some(e.to_string()),
                ..ModelEntry::default()
            }),
        }
    }
    (entries, packages)
}

/// An installed package that passed `load_package`: name, directory and compute policies.
type Package = (String, PathBuf, Vec<String>);

fn read_dir_sorted(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|r| {
            r.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.is_dir())
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

fn fixtures(root: &Path) -> Fixtures {
    let dir = root.join("fixtures");
    let clips = PUBLIC_CLIPS
        .iter()
        .filter_map(|name| {
            let info = mp4::info(&dir.join(format!("{name}.mp4"))).ok()?;
            Some(FixtureClip {
                name: (*name).to_string(),
                codec: clips::codec_name(info.codec).to_string(),
                width: info.width,
                height: info.height,
                duration_s: info.duration_s,
                fps: if info.duration_s > 0.0 {
                    info.samples as f64 / info.duration_s
                } else {
                    0.0
                },
            })
        })
        .collect();
    let images = std::fs::read_dir(dir.join("val2017"))
        .map(|r| {
            r.filter_map(Result::ok)
                .filter(|e| {
                    e.path()
                        .extension()
                        .is_some_and(|x| x.eq_ignore_ascii_case("jpg"))
                })
                .count()
        })
        .unwrap_or(0)
        .min(cases::IMAGES);
    Fixtures {
        clips,
        images,
        notice: dir.join("NOTICE").is_file(),
    }
}

/// Ten sources from `pool`, in turn.
fn ten(pool: &[Source]) -> Vec<Source> {
    streams(pool, STREAMS)
}

/// `count` sources from `pool`, in turn.
fn streams(pool: &[Source], count: usize) -> Vec<Source> {
    (0..count).map(|i| pool[i % pool.len()].clone()).collect()
}

/// The public sub clips found under `root`.
fn public_clips(root: &Path) -> Vec<Source> {
    PUBLIC_CLIPS
        .iter()
        .map(|n| Source {
            label: (*n).to_string(),
            path: root.join(format!("fixtures/{n}.mp4")),
        })
        .filter(|s| s.path.is_file())
        .collect()
}

/// The tile cases (`--tiles`): what decoding main costs against sub, and a run's detector time with each tile count.
fn tile_plan(
    root: &Path,
    seconds: f64,
    packages: &[Package],
    found: &[clips::Found],
    only: &[String],
) -> Vec<Planned> {
    let wanted = |name: &str| only.is_empty() || only.iter().any(|p| name.starts_with(p.as_str()));
    let mut main = role_sources(found, "main");
    if main.is_empty() {
        main.push(Source {
            label: MAIN_FIXTURE.to_string(),
            path: root.join(format!("fixtures/{MAIN_FIXTURE}.mp4")),
        });
        main.retain(|s| s.path.is_file());
    }
    let mut sub = role_sources(found, "sub");
    if sub.is_empty() {
        sub = public_clips(root);
    }
    let mut plan = Vec::new();
    let mut add = |name: String, pool: &[Source], kind: &dyn Fn(Vec<Source>) -> CaseKind| {
        if !wanted(&name) {
            return;
        }
        plan.push(if pool.is_empty() {
            let mut r = CaseRecord::empty(&name, "tiles", Status::NotMeasured);
            r.error = Some(
                "no stream to decode: give --clips with the footage, or bundle the fixtures (main-fixture.sh makes the main one)".into(),
            );
            Planned::Record(Box::new(r))
        } else {
            Planned::Run(CaseSpec {
                name,
                seconds,
                root: root.to_path_buf(),
                scratch: PathBuf::new(),
                kind: kind(streams(pool, TILE_CAMERAS)),
            })
        });
    };
    for (role, pool) in [("sub", &sub), ("main", &main)] {
        add(format!("tiles/decode/{role}"), pool, &|streams| {
            CaseKind::Decode {
                streams,
                motion: false,
            }
        });
    }
    for (model, dir, policies) in packages {
        for compute in policies {
            for per_camera in TILE_RATES {
                for tiles in TILES {
                    let name = format!("tiles/{model}/{compute}/tiles-{tiles}-at-{per_camera}");
                    add(name, &main, &|streams| CaseKind::Tiles {
                        package: dir.clone(),
                        compute: compute.clone(),
                        tiles,
                        per_camera,
                        streams,
                    });
                }
            }
        }
    }
    plan
}

fn plan(
    root: &Path,
    seconds: f64,
    packages: &[Package],
    found: &[clips::Found],
    only: &[String],
) -> Vec<Planned> {
    let wanted = |name: &str| only.is_empty() || only.iter().any(|p| name.starts_with(p.as_str()));
    let spec = |name: String, kind: CaseKind| CaseSpec {
        name,
        seconds,
        root: root.to_path_buf(),
        scratch: PathBuf::new(),
        kind,
    };
    let mut plan = Vec::new();
    let public = public_clips(root);
    for motion in [false, true] {
        let name = if motion {
            "decode_motion/sub"
        } else {
            "decode/sub"
        };
        if !wanted(name) {
            continue;
        }
        if public.is_empty() {
            let mut r = CaseRecord::empty(
                name,
                if motion { "decode_motion" } else { "decode" },
                Status::NotMeasured,
            );
            r.error = Some("no public clips in fixtures/".into());
            plan.push(Planned::Record(Box::new(r)));
        } else {
            plan.push(Planned::Run(spec(
                name.into(),
                CaseKind::Decode {
                    streams: ten(&public),
                    motion,
                },
            )));
        }
    }
    let main_clips: Vec<Source> = role_sources(found, "main");
    if wanted("decode/main") {
        let mut r = CaseRecord::empty("decode/main", "decode", Status::NotMeasured);
        r.error = Some(if main_clips.is_empty() {
            "no main-stream fixture: the model fixtures hold only 640×360 clips; give --clips with main-stream footage".into()
        } else {
            "main-stream decode is measured on the --clips footage: see decode/clips-main".into()
        });
        plan.push(Planned::Record(Box::new(r)));
    }
    for role in ["main", "sub"] {
        let name = format!("decode/clips-{role}");
        let pool = role_sources(found, role);
        if !pool.is_empty() && wanted(&name) {
            plan.push(Planned::Run(spec(
                name,
                CaseKind::Decode {
                    streams: ten(&pool),
                    motion: false,
                },
            )));
        }
    }
    for (model, dir, policies) in packages {
        for compute in policies {
            let base = format!("detect/{model}/{compute}");
            for (suffix, in_flight) in [("serial", 1), ("inflight-2", 2)] {
                let name = format!("{base}/{suffix}");
                if wanted(&name) {
                    let kind = CaseKind::Throughput {
                        package: dir.clone(),
                        compute: compute.clone(),
                        in_flight,
                    };
                    plan.push(Planned::Run(spec(name, kind)));
                }
            }
            for rate in RATES {
                let name = format!("{base}/load-{rate}");
                if !wanted(&name) {
                    continue;
                }
                if public.is_empty() {
                    let mut r = CaseRecord::empty(&name, "load", Status::NotMeasured);
                    r.error = Some("no public clips in fixtures/".into());
                    plan.push(Planned::Record(Box::new(r)));
                } else {
                    let kind = CaseKind::Load {
                        package: dir.clone(),
                        compute: compute.clone(),
                        rate,
                        streams: ten(&public),
                    };
                    plan.push(Planned::Run(spec(name, kind)));
                }
            }
        }
    }
    for (name, kind) in [
        (
            "store_build/month",
            CaseKind::StoreBuild {
                days: 31,
                packs: true,
            },
        ),
        ("queries/month", CaseKind::Queries { days: 31 }),
        ("retain/month", CaseKind::Retain { days: 31 }),
        (
            "store_build/month-x10",
            CaseKind::StoreBuild {
                days: 310,
                packs: false,
            },
        ),
        ("queries/month-x10", CaseKind::Queries { days: 310 }),
    ] {
        if wanted(name) {
            plan.push(Planned::Run(spec(name.into(), kind)));
        }
    }
    plan
}

fn role_sources(found: &[clips::Found], role: &str) -> Vec<Source> {
    found
        .iter()
        .filter(|f| f.entry.readable && f.entry.role == role)
        .map(|f| Source {
            label: f.entry.name.clone(),
            path: f.path.clone(),
        })
        .collect()
}
