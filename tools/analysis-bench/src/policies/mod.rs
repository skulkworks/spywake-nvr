//! `analysis-bench policies`: one model package on each compute policy (`gpu`, `ane`, `all`), run through the server's
//! own detector (`sw_vision::CoreMlDetector`): accuracy on labelled public pictures, agreement with a reference policy,
//! speed, load time and what it costs the machine at a steady rate. One command, one JSON file:
//!
//! ```text
//! analysis-bench policies --model models/rf-detr-medium/2026.12.2 --pictures DIR --annotations instances_val2017.json \
//!     --output results.json [--macmon /opt/homebrew/bin/macmon]
//! ```
//!
//! - `--model DIR`: the package. Policies its manifest does not list are measured too; that is the point.
//! - `--pictures DIR`, `--annotations FILE`: COCO val2017 and its `instances_val2017.json`.
//! - `--output FILE`: the results; written after each part. They hold no path.
//! - `--policies gpu,ane,all`, `--reference gpu`: what to measure, and what the others are compared with.
//! - `--count N`: only the first N labelled pictures (by number). Default: all.
//! - `--parts accuracy,speed,steady`: only some of them. The last two are best run with nothing else going on.
//! - `--seconds S` (default 8), `--rounds N` (default 3): each round times every policy for S seconds with one detector
//!   and S seconds with two, in turn, so a change in the machine's load falls on all of them alike.
//! - `--detectors 1,2`: the numbers of detectors the speed part times.
//! - `--steady 1x10,4x10`: the steady rates, as cameras and the detections a second each asks for (see `steady.rs`), timed
//!   for `--seconds` a round like the rest.
//! - `--pace on,off`: whether the steady part slows the cameras down as the server does when the detector can't keep up
//!   (`on`, the default), lets every camera ask at its full rate (`off`), or does each in turn.
//! - `--macmon FILE`: the `macmon` program (MIT), which reads the machine's power, CPU use and GPU use without `sudo`.
//!   They are the whole machine's, so each is given beside the same reading taken idle just before, for `--idle` seconds
//!   (default 3). CPU time a run is the bench's own and needs no `macmon`.
//! - `--detections FILE`: also write every detection, for checking the figures with another program.
//!
//! Like the rest of the bench it runs at nice 15 or above, installs nothing and makes no network request.
//!
//! Accuracy uses pictures at their own size; speed uses the bench's usual 100 pictures at 640×360, the size the server
//! analyses. The detector drops boxes under 0.1, so AP is of what the server can see, a little under the model's own.

mod agree;
mod coco;
mod run;
mod steady;
mod watch;

use crate::stats::nearest_rank;
use crate::system;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use sw_vision::RawDetection;

/// The hidden command that times a load in a process of its own.
pub const LOAD: &str = "policy-load";

/// A detection as the scoring needs it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Found {
    /// Left, top, right and bottom in fractions of the picture.
    pub corners: [f64; 4],
    pub score: f64,
    /// The COCO category, whatever the model's own numbering.
    pub label: u32,
}

impl Found {
    /// A detection with its label turned into a COCO category; an error if the model has no such class.
    fn new(d: &RawDetection, numbering: &coco::Numbering) -> Result<Found> {
        let r = d.rect;
        Ok(Found {
            corners: [r.x, r.y, r.x + r.w, r.y + r.h].map(f64::from),
            score: f64::from(d.confidence),
            label: numbering.category(d.label).with_context(|| {
                format!("the model gave label {}, which is no COCO class", d.label)
            })?,
        })
    }
}

struct Options {
    model: PathBuf,
    pictures: PathBuf,
    annotations: PathBuf,
    output: PathBuf,
    policies: Vec<String>,
    reference: String,
    count: usize,
    parts: Vec<String>,
    seconds: f64,
    rounds: usize,
    detectors: Vec<usize>,
    rates: Vec<steady::Rate>,
    /// Whether the steady part slows the cameras down under too much load, for each time it is run.
    paced: Vec<bool>,
    idle: Duration,
    macmon: Option<PathBuf>,
    detections: Option<PathBuf>,
}

const USAGE: &str = "usage: analysis-bench policies --model DIR --pictures DIR --annotations FILE --output FILE [--policies gpu,ane,all] [--reference gpu] [--count N] [--parts accuracy,speed,steady] [--seconds S] [--rounds N] [--detectors 1,2] [--steady 1x10,4x10] [--pace on,off] [--macmon FILE] [--idle S] [--detections FILE]";

fn parse(args: &[String]) -> Result<Options> {
    let list = |v: &str| -> Vec<String> { v.split(',').map(str::to_string).collect() };
    let (mut model, mut pictures, mut annotations, mut output) = (None, None, None, None);
    let mut o = Options {
        model: PathBuf::new(),
        pictures: PathBuf::new(),
        annotations: PathBuf::new(),
        output: PathBuf::new(),
        policies: list("gpu,ane,all"),
        reference: "gpu".into(),
        count: usize::MAX,
        parts: list("accuracy,speed,steady"),
        seconds: 8.0,
        rounds: 3,
        detectors: vec![1, 2],
        rates: rates("1x10,4x10")?,
        paced: vec![true],
        idle: Duration::from_secs(3),
        macmon: None,
        detections: None,
    };
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if arg == "-h" || arg == "--help" {
            bail!("{USAGE}");
        }
        let value = it
            .next()
            .with_context(|| format!("{arg} needs a value\n{USAGE}"))?;
        let number = || format!("{arg}: {value} is not a number");
        match arg.as_str() {
            "--model" => model = Some(PathBuf::from(value)),
            "--pictures" => pictures = Some(PathBuf::from(value)),
            "--annotations" => annotations = Some(PathBuf::from(value)),
            "--output" => output = Some(PathBuf::from(value)),
            "--policies" => o.policies = list(value),
            "--reference" => o.reference.clone_from(value),
            "--count" => o.count = value.parse().with_context(number)?,
            "--parts" => o.parts = list(value),
            "--seconds" => o.seconds = value.parse().with_context(number)?,
            "--rounds" => o.rounds = value.parse().with_context(number)?,
            "--steady" => o.rates = rates(value)?,
            "--detectors" => {
                o.detectors = value
                    .split(',')
                    .map(|n| n.parse().ok().filter(|n| (1..=MOST_DETECTORS).contains(n)))
                    .collect::<Option<_>>()
                    .with_context(|| {
                        format!("--detectors: {value} is not a list of 1 to {MOST_DETECTORS}")
                    })?;
            }
            "--pace" => {
                o.paced = value
                    .split(',')
                    .map(|p| match p {
                        "on" => Ok(true),
                        "off" => Ok(false),
                        _ => bail!("--pace: {p} is not on or off"),
                    })
                    .collect::<Result<_>>()?;
            }
            "--idle" => {
                let s: f64 = value.parse().with_context(number)?;
                ensure!(
                    (1.0..=600.0).contains(&s),
                    "--idle must be 1 to 600 seconds"
                );
                o.idle = Duration::from_secs_f64(s);
            }
            "--macmon" => o.macmon = Some(PathBuf::from(value)),
            "--detections" => o.detections = Some(PathBuf::from(value)),
            other => bail!("unknown option {other}\n{USAGE}"),
        }
    }
    let need =
        |v: Option<PathBuf>, name: &str| v.with_context(|| format!("{name} is required\n{USAGE}"));
    o.model = need(model, "--model")?;
    o.pictures = need(pictures, "--pictures")?;
    o.annotations = need(annotations, "--annotations")?;
    o.output = need(output, "--output")?;
    for p in o.policies.iter().chain([&o.reference]) {
        ensure!(
            ["gpu", "ane", "all"].contains(&p.as_str()),
            "unknown policy {p}"
        );
    }
    ensure!(
        o.policies.contains(&o.reference),
        "--policies must include the reference, {}",
        o.reference
    );
    for p in &o.parts {
        ensure!(
            ["accuracy", "speed", "steady"].contains(&p.as_str()),
            "unknown part {p}"
        );
    }
    ensure!(
        o.count > 0 && o.rounds > 0 && o.seconds > 0.0 && o.seconds <= 600.0,
        "--count, --rounds and --seconds must be above 0 (--seconds at most 600)"
    );
    Ok(o)
}

/// Most detectors timed at once.
const MOST_DETECTORS: usize = 8;

/// What the results call `n` detectors running at once.
fn detectors_name(n: usize) -> String {
    match n {
        1 => "one_detector".into(),
        2 => "two_detectors".into(),
        n => format!("{n}_detectors"),
    }
}

/// The steady rates named by a list.
fn rates(text: &str) -> Result<Vec<steady::Rate>> {
    text.split(',').map(steady::Rate::parse).collect()
}

/// Runs the command.
pub fn main(args: &[String]) -> Result<()> {
    let options = parse(args)?;
    let started = Instant::now();
    let (manifest, classes) = sw_vision::load_package(&options.model)?;
    let mut results = json!({
        "format": "spywake-compute-policies/3",
        "complete": false,
        "revision": option_env!("ANALYSIS_BENCH_REVISION").unwrap_or("unknown"),
        "started_unix_s": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()),
        "machine": system::machine(),
        "uptime_start": system::uptime(),
        "model": {"name": manifest.name, "version": manifest.version, "package_sha256": manifest.package_sha256,
            "input": manifest.input, "listed_policies": manifest.compute},
        "reference": options.reference,
    });
    let wants = |part: &str| options.parts.iter().any(|p| p == part);
    if wants("accuracy") {
        results["accuracy"] = run::accuracy(&options, &manifest.family, &classes)?;
        write(&options.output, &mut results, started)?;
    }
    if wants("speed") {
        results["load"] = run::loads(&options)?;
        results["speed"] = run::speed(&options)?;
        write(&options.output, &mut results, started)?;
    }
    if wants("steady") {
        results["steady"] = steady::steady(&options)?;
    }
    results["complete"] = true.into();
    write(&options.output, &mut results, started)?;
    eprintln!("analysis-bench: results in {}", options.output.display());
    Ok(())
}

fn write(output: &Path, results: &mut Value, started: Instant) -> Result<()> {
    results["elapsed_s"] = started.elapsed().as_secs_f64().into();
    results["uptime_end"] = system::uptime().into();
    std::fs::write(output, serde_json::to_string_pretty(results)? + "\n")
        .context("cannot write the results")
}

/// Runs the hidden load command: `policy-load PACKAGE POLICY` prints two loads' times in milliseconds.
pub fn load(args: &[String]) -> Result<()> {
    let [package, policy] = args else {
        bail!("usage: analysis-bench {LOAD} PACKAGE POLICY");
    };
    let times = run::load_times(Path::new(package), policy)?;
    println!("{}", serde_json::to_string(&times)?);
    Ok(())
}

/// Count, mean, median, 90th and 99th percentiles and maximum of times in milliseconds.
fn spread(samples: &[f64]) -> Value {
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    json!({
        "count": sorted.len(),
        "mean": sorted.iter().sum::<f64>() / sorted.len().max(1) as f64,
        "p50": nearest_rank(&sorted, 0.5),
        "p90": nearest_rank(&sorted, 0.9),
        "p99": nearest_rank(&sorted, 0.99),
        "max": sorted.last(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(extra: &[&str]) -> Vec<String> {
        [
            "--model",
            "m",
            "--pictures",
            "p",
            "--annotations",
            "a",
            "--output",
            "o",
        ]
        .iter()
        .chain(extra)
        .map(|s| s.to_string())
        .collect()
    }

    #[test]
    fn options_have_defaults_and_refuse_what_cannot_be_measured() {
        let o = parse(&args(&[])).unwrap();
        assert_eq!(
            (o.policies.len(), o.reference.as_str(), o.rounds),
            (3, "gpu", 3)
        );
        assert_eq!(parse(&args(&["--count", "5"])).unwrap().count, 5);
        assert_eq!(
            parse(&args(&["--detectors", "1,4"])).unwrap().detectors,
            [1, 4]
        );
        assert_eq!(
            parse(&args(&["--pace", "off,on"])).unwrap().paced,
            [false, true]
        );
        assert!(parse(&[]).is_err());
        for bad in [
            ["--policies", "cpu"],
            ["--policies", "ane,all"],
            ["--reference", "cpu"],
            ["--parts", "power"],
            ["--count", "0"],
            ["--rounds", "x"],
            ["--what", "1"],
            ["--steady", "4"],
            ["--idle", "0"],
            ["--detectors", "0"],
            ["--detectors", "1,9"],
            ["--pace", "maybe"],
        ] {
            assert!(parse(&args(&bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_detection_carries_its_category_and_one_of_no_class_is_an_error() {
        let raw = RawDetection {
            rect: sw_geom::Rect::from_corners(0.25, 0.25, 0.75, 0.5).unwrap(),
            confidence: 0.5,
            label: 1,
        };
        let places = coco::Numbering::Places(vec![1, 2, 3]);
        let found = Found::new(&raw, &places).unwrap();
        assert_eq!((found.label, found.corners), (2, [0.25, 0.25, 0.75, 0.5]));
        assert!(Found::new(&RawDetection { label: 3, ..raw }, &places).is_err());
    }

    #[test]
    fn spread_gives_the_asked_percentiles() {
        let v: Vec<f64> = (1..=200).rev().map(f64::from).collect();
        let s = spread(&v);
        assert_eq!(
            (s["p50"].as_f64(), s["p90"].as_f64()),
            (Some(100.0), Some(180.0))
        );
        assert_eq!(
            (s["p99"].as_f64(), s["max"].as_f64()),
            (Some(198.0), Some(200.0))
        );
        assert_eq!(s["count"], 200);
    }
}
