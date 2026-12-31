//! The results file and the messages between the bench and its case processes.
//!
//! Every type here is written to `results.json` or passed from a case process to the bench. None of them carries a
//! path: a case's spec (which does) goes from the bench to the case only.

use crate::clips::ClipEntry;
use crate::stats::Summary;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Why `compute_plan` is empty in every detector case.
pub const NO_COMPUTE_PLAN: &str =
    "cidre 0.29 has no MLComputePlan binding, so Core ML's chosen devices cannot be read";

/// Version of the results format.
pub const FORMAT: &str = "spywake-analysis-bench/1";

/// The whole results file.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Results {
    /// [`FORMAT`].
    pub format: String,
    /// `true` once every case has run or been recorded as skipped.
    pub complete: bool,
    /// The run ended early (a failure of the bench itself, not of a case), with why.
    pub error: Option<String>,
    /// `--short` was given.
    pub short: bool,
    /// Measured seconds per case (1 with `--short`).
    pub seconds_per_case: f64,
    /// The run's deadline in seconds (900).
    pub deadline_s: f64,
    /// Seconds from start to the last write of this file.
    pub elapsed_s: f64,
    /// Start of the run, Unix seconds.
    pub started_unix_s: u64,
    /// Git revision the binary was built from (`-dirty` when the checkout had changes), or `unknown`.
    pub revision: String,
    /// The machine.
    pub machine: Machine,
    /// Installed model packages, checked against their manifest hashes.
    pub models: Vec<ModelEntry>,
    /// The bundled public fixtures used.
    pub fixtures: Fixtures,
    /// Local clips from `--clips`, anonymised; empty without `--clips`.
    pub clips: Vec<ClipEntry>,
    /// Directory entries under `--clips` that could not be read.
    pub clip_entries_skipped: usize,
    /// `uptime` when the run started.
    pub uptime_start: String,
    /// `uptime` when the file was last written.
    pub uptime_end: String,
    /// Occurrences of a private string (a clip path component, the user or host name) found in an `error` value and
    /// replaced before writing; anything above 0 is a bug in the bench.
    pub privacy_redactions: usize,
    /// One entry per case, in the order run.
    pub cases: Vec<CaseRecord>,
}

/// The machine the run was on. No host or user name.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Machine {
    /// `hw.model`, for example `Mac16,10`.
    pub model: String,
    /// `machdep.cpu.brand_string`, for example `Apple M4`.
    pub chip: String,
    /// Logical CPU count.
    pub cpus: u32,
    /// Physical memory in GiB.
    pub memory_gib: f64,
    /// `sw_vers -productVersion`.
    pub macos: String,
    /// `sw_vers -buildVersion`.
    pub macos_build: String,
}

/// One model package.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ModelEntry {
    /// Package name.
    pub name: String,
    /// Package version.
    pub version: String,
    /// `package_sha256` from the manifest.
    pub package_sha256: String,
    /// Compute policies the package was built for; one set of detector cases runs per policy.
    pub compute: Vec<String>,
    /// Square input side.
    pub input: u32,
    /// Licence.
    pub licence: String,
    /// Why `load_package` refused the package (its cases are then not run), or `null`.
    pub error: Option<String>,
}

/// The public fixtures.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Fixtures {
    /// Public clips decoded as sub streams.
    pub clips: Vec<FixtureClip>,
    /// Public COCO images used by the throughput cases.
    pub images: usize,
    /// `NOTICE` was found beside the fixtures.
    pub notice: bool,
}

/// One public clip.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct FixtureClip {
    /// File stem (`day`, `night`, `walk`).
    pub name: String,
    /// `h264` or `hevc`.
    pub codec: String,
    /// Coded width.
    pub width: u16,
    /// Coded height.
    pub height: u16,
    /// Duration in seconds.
    pub duration_s: f64,
    /// Frames a second (samples over duration).
    pub fps: f64,
}

/// What became of a case.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Ran to the end.
    Ok,
    /// The case failed; see `error`.
    Failed,
    /// Still running at the run's deadline: stopped, no figures.
    StoppedAtDeadline,
    /// Not started: the deadline had passed.
    SkippedDeadline,
    /// Not run because its input does not exist (for example main-stream decode without a main fixture).
    NotMeasured,
}

/// One case in `results.json`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CaseRecord {
    /// For example `decode/sub`, `detect/rf-detr-small/gpu/serial`, `queries/month`.
    pub name: String,
    /// `decode`, `decode_motion`, `throughput`, `load`, `tiles`, `store_build`, `queries` or `retain`.
    pub kind: String,
    /// What became of it.
    pub status: Status,
    /// Why it failed or was not measured.
    pub error: Option<String>,
    /// `uptime` before the case's process started.
    pub uptime_before: String,
    /// `uptime` after it ended.
    pub uptime_after: String,
    /// Seconds from starting the case's process to its end, setup included.
    pub elapsed_s: f64,
    /// Seconds of the measured window.
    pub measured_s: Option<f64>,
    /// CPU over the measured window.
    pub cpu: Option<Cpu>,
    /// Peak memory.
    pub memory: Option<Memory>,
    /// Ready age in milliseconds: from when a picture was due (its unit's time on the paced stream, or the start of a
    /// detector call in the throughput cases) to when its result was ready.
    pub ready_age_ms: Option<Summary>,
    /// Detector tickets through the `DetectorQueue` (load cases).
    pub tickets: Option<Tickets>,
    /// Core ML compute units requested (`cpu_and_gpu`, `cpu_and_ne` or `all`).
    pub compute_units_requested: Option<String>,
    /// Core ML's chosen devices: always `null` for now, see `compute_plan_note`.
    pub compute_plan: Option<String>,
    /// Why `compute_plan` is empty.
    pub compute_plan_note: Option<String>,
    /// Per decoder: pictures out and `pool_full_counter`.
    pub decoders: Vec<DecoderCounters>,
    /// Increase of `sw_vision::apple::unreadable_reads()` in the case's process.
    pub unreadable_reads: Option<u64>,
    /// Case-specific figures.
    pub details: serde_json::Value,
}

impl CaseRecord {
    /// A record with nothing measured.
    pub fn empty(name: &str, kind: &str, status: Status) -> CaseRecord {
        CaseRecord {
            name: name.to_string(),
            kind: kind.to_string(),
            status,
            error: None,
            uptime_before: String::new(),
            uptime_after: String::new(),
            elapsed_s: 0.0,
            measured_s: None,
            cpu: None,
            memory: None,
            ready_age_ms: None,
            tickets: None,
            compute_units_requested: None,
            compute_plan: None,
            compute_plan_note: None,
            decoders: Vec::new(),
            unreadable_reads: None,
            details: serde_json::Value::Null,
        }
    }

    /// Copies what the case process measured.
    pub fn take(&mut self, m: Measured) {
        self.measured_s = Some(m.measured_s);
        self.cpu = Some(Cpu {
            process_pct: m.process_cpu_pct,
            helpers: Vec::new(),
            helpers_pct: 0.0,
            total_pct: m.process_cpu_pct,
        });
        self.memory = Some(Memory {
            process_peak_mib: m.process_peak_mib,
            helpers_peak_mib: 0.0,
            total_peak_mib: m.process_peak_mib,
        });
        self.ready_age_ms = m.ready_age_ms;
        self.tickets = m.tickets;
        self.compute_units_requested = m.compute_units_requested;
        self.decoders = m.decoders;
        self.unreadable_reads = m.unreadable_reads;
        self.details = m.details;
        if let Some(failure) = m.failure {
            self.status = Status::Failed;
            self.error = Some(failure);
        }
    }

    /// Adds the helper processes' CPU and peak memory.
    pub fn add_helpers(&mut self, helpers: Vec<Helper>) {
        // Folded from 0.0: an empty `sum` of floats is -0.0.
        let cpu = helpers.iter().fold(0.0, |a, h| a + h.cpu_pct);
        let mem = helpers.iter().fold(0.0, |a, h| a + h.peak_mib);
        if let Some(c) = &mut self.cpu {
            c.helpers_pct = cpu;
            c.total_pct = c.process_pct + cpu;
            c.helpers = helpers;
        }
        if let Some(m) = &mut self.memory {
            m.helpers_peak_mib = mem;
            m.total_peak_mib = m.process_peak_mib + mem;
        }
    }
}

/// CPU as a percentage of one core, over the measured window.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Cpu {
    /// The case's own process (user and system time from `getrusage`).
    pub process_pct: f64,
    /// Its own VideoToolbox and Core ML helper processes (launchd services in its pid domain).
    pub helpers: Vec<Helper>,
    /// Sum of `helpers`.
    pub helpers_pct: f64,
    /// `process_pct + helpers_pct`.
    pub total_pct: f64,
}

/// Peak resident memory in MiB.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Memory {
    /// The case's process (`ru_maxrss`, its whole life, setup included).
    pub process_peak_mib: f64,
    /// Sum of the helpers' sampled peaks.
    pub helpers_peak_mib: f64,
    /// `process_peak_mib + helpers_peak_mib`: an upper bound on what was resident at once.
    pub total_peak_mib: f64,
}

/// One helper service of the case's process.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Helper {
    /// launchd label, for example `com.apple.coremedia.videodecoder`.
    pub service: String,
    /// Executable name.
    pub command: String,
    /// Process instances seen.
    pub instances: usize,
    /// CPU over the measured window, percent of one core.
    pub cpu_pct: f64,
    /// Largest sampled resident size, MiB (summed over instances).
    pub peak_mib: f64,
}

/// `DetectorQueue` counters for a case, with the worker's own count of jobs whose picture had been replaced.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Tickets {
    /// Tickets offered.
    pub offered: u64,
    /// Taken by a worker and run (a detector error counts as run). A job found replaced is not counted here.
    pub taken: u64,
    /// Replaced in the queue by a newer ticket of the same camera.
    pub replaced: u64,
    /// Taken from the queue but found replaced: its camera's pending picture was already a newer one, which runs
    /// on its own ticket.
    pub replaced_after_take: u64,
    /// Discarded unrun as stale (urgent).
    pub stale_urgent: u64,
    /// Discarded unrun as stale (routine).
    pub stale_routine: u64,
    /// Still pending when the window ended and the queue was closed: the end of the case, not overload, so not
    /// counted in `discarded`.
    pub closed_at_end: u64,
    /// Taken while promoted.
    pub promoted: u64,
    /// `replaced + replaced_after_take + stale_urgent + stale_routine`: every ticket not run while the case ran.
    pub discarded: u64,
}

/// One decoder's counters.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DecoderCounters {
    /// `stream-1` to `stream-10`.
    pub stream: String,
    /// The clip it decoded (`day`, `night`, `walk` or `clip-N`).
    pub source: String,
    /// Pictures it returned.
    pub pictures: u64,
    /// Units it decoded but could not return because 8 of its pictures were alive; above 0 is a bench bug.
    pub pool_full_counter: u64,
    /// Units refused (`NeedKey`, `Reordered`, `Failed`, `Unsupported`).
    pub errors: u64,
}

/// What a case process sends back.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Measured {
    /// Seconds of the measured window.
    pub measured_s: f64,
    /// Process CPU over the window, percent of one core.
    pub process_cpu_pct: f64,
    /// Process peak resident memory, MiB.
    pub process_peak_mib: f64,
    /// Ready age, when the case has one.
    pub ready_age_ms: Option<Summary>,
    /// Queue counters, for load cases.
    pub tickets: Option<Tickets>,
    /// Compute units requested, for detector cases.
    pub compute_units_requested: Option<String>,
    /// Decoder counters.
    pub decoders: Vec<DecoderCounters>,
    /// Unreadable reads during the case, for cases with decoders.
    pub unreadable_reads: Option<u64>,
    /// Case-specific figures.
    pub details: serde_json::Value,
    /// Set when the case ran but its figures show it did not work (a decode case with no pictures, only errors):
    /// the case is recorded `failed` with this as its error, and keeps its figures.
    #[serde(default)]
    pub failure: Option<String>,
}

/// A line a case process writes on its standard output.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Message {
    /// Set up; waiting for `go`.
    Ready,
    /// Finished; waiting for `release`.
    Done(Box<Measured>),
    /// Failed.
    Error(String),
}

/// What the bench asks a case process to do. Carries paths: never written to the results.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CaseSpec {
    /// Case name.
    pub name: String,
    /// Seconds to measure.
    pub seconds: f64,
    /// The bundle directory (models and fixtures).
    pub root: PathBuf,
    /// The run's scratch directory.
    pub scratch: PathBuf,
    /// What to run.
    pub kind: CaseKind,
}

/// A stream to decode: a label for the results and the file.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Source {
    /// `day`, `night`, `walk` or `clip-N`.
    pub label: String,
    /// The file.
    pub path: PathBuf,
}

/// The kinds of case.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseKind {
    /// Ten paced streams decoded (and, with `motion`, run through `sw-motion`).
    Decode {
        /// One source per stream.
        streams: Vec<Source>,
        /// Run motion detection on every picture.
        motion: bool,
    },
    /// Detector throughput on the public images with `in_flight` workers.
    Throughput {
        /// Model package directory.
        package: PathBuf,
        /// Compute policy.
        compute: String,
        /// Worker threads, each with its own detector.
        in_flight: usize,
    },
    /// Ten paced streams offering `rate` analyses a second in all through the real `DetectorQueue` to two workers.
    Load {
        /// Model package directory.
        package: PathBuf,
        /// Compute policy.
        compute: String,
        /// Analyses a second offered across the ten cameras.
        rate: u32,
        /// One source per camera.
        streams: Vec<Source>,
    },
    /// Main streams decoded and detected on with `tiles` native tiles a run, through the same queue
    /// and workers as `Load`.
    Tiles {
        /// Model package directory.
        package: PathBuf,
        /// Compute policy.
        compute: String,
        /// Native 640×640 tiles in each run, besides the full picture.
        tiles: u8,
        /// Runs a second each camera offers.
        per_camera: u32,
        /// One main stream per camera.
        streams: Vec<Source>,
    },
    /// Builds the synthetic analysis store of `days` days for ten cameras in the scratch directory.
    StoreBuild {
        /// Days of data.
        days: u32,
        /// Also write image packs (preview and snapshot).
        packs: bool,
    },
    /// Times the range queries on the store of `days` days.
    Queries {
        /// Which store.
        days: u32,
    },
    /// Times retention passes on the store of `days` days.
    Retain {
        /// Which store.
        days: u32,
    },
}

impl CaseKind {
    /// The `kind` written to the results.
    pub fn label(&self) -> &'static str {
        match self {
            CaseKind::Decode { motion: false, .. } => "decode",
            CaseKind::Decode { motion: true, .. } => "decode_motion",
            CaseKind::Throughput { .. } => "throughput",
            CaseKind::Load { .. } => "load",
            CaseKind::Tiles { .. } => "tiles",
            CaseKind::StoreBuild { .. } => "store_build",
            CaseKind::Queries { .. } => "queries",
            CaseKind::Retain { .. } => "retain",
        }
    }
}

/// The keys whose string values are free text (error messages): the only values the safety net may change. Every
/// other key and value (the machine, format, names, kinds, statuses, revision) is fixed by the bench and is left
/// alone, even where a private string happens to match part of it.
const FREE_TEXT_KEYS: &[&str] = &["error"];

/// The safety net behind keeping paths and names out at the source: replaces each private string inside free-text
/// values (see [`FREE_TEXT_KEYS`]) of the serialized results with `[redacted]`, and returns how many it replaced.
/// It walks the parsed value, so keys, literals and fixed fields can never be rewritten.
pub fn redact(value: &mut serde_json::Value, private: &[String]) -> usize {
    match value {
        serde_json::Value::Object(map) => map
            .iter_mut()
            .map(|(key, v)| match v {
                serde_json::Value::String(text) if FREE_TEXT_KEYS.contains(&key.as_str()) => {
                    redact_text(text, private)
                }
                _ => redact(v, private),
            })
            .sum(),
        serde_json::Value::Array(items) => items.iter_mut().map(|v| redact(v, private)).sum(),
        _ => 0,
    }
}

/// Replaces every occurrence of each private string in one free-text value; returns how many were replaced.
fn redact_text(text: &mut String, private: &[String]) -> usize {
    let mut count = 0;
    // Longest first, so a string that contains another is replaced whole.
    let mut sorted: Vec<&String> = private.iter().filter(|s| !s.is_empty()).collect();
    sorted.sort_by_key(|s| std::cmp::Reverse(s.len()));
    for s in sorted {
        let n = text.matches(s.as_str()).count();
        if n > 0 {
            count += n;
            *text = text.replace(s.as_str(), "[redacted]");
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_measure_of_section_5_6_is_in_a_case_record() {
        let mut record = CaseRecord::empty("detect/m/gpu/load-10", "load", Status::Ok);
        record.take(Measured {
            measured_s: 1.0,
            process_cpu_pct: 12.5,
            process_peak_mib: 200.0,
            ready_age_ms: Some(Summary::of(&[1.0, 2.0, 3.0])),
            tickets: Some(Tickets {
                offered: 10,
                taken: 9,
                replaced: 1,
                discarded: 1,
                ..Tickets::default()
            }),
            compute_units_requested: Some("cpu_and_gpu".into()),
            decoders: vec![DecoderCounters {
                stream: "stream-1".into(),
                source: "day".into(),
                ..Default::default()
            }],
            unreadable_reads: Some(0),
            details: serde_json::json!({"runs": 9}),
            failure: None,
        });
        record.add_helpers(vec![Helper {
            service: "com.apple.coremedia.videodecoder".into(),
            command: "VTDecoderXPCService".into(),
            instances: 1,
            cpu_pct: 2.5,
            peak_mib: 30.0,
        }]);
        let v = serde_json::to_value(&record).unwrap();
        for path in [
            "/cpu/process_pct",
            "/cpu/helpers/0/service",
            "/cpu/helpers_pct",
            "/cpu/total_pct",
            "/memory/process_peak_mib",
            "/memory/helpers_peak_mib",
            "/memory/total_peak_mib",
            "/ready_age_ms/p50",
            "/ready_age_ms/p95",
            "/ready_age_ms/max",
            "/tickets/discarded",
            "/compute_units_requested",
            "/decoders/0/pool_full_counter",
            "/unreadable_reads",
            "/uptime_before",
            "/uptime_after",
        ] {
            assert!(
                v.pointer(path).is_some_and(|x| !x.is_null()),
                "{path} missing in {v}"
            );
        }
        assert!(v.get("compute_plan").is_some());
        assert_eq!(v["cpu"]["total_pct"], 15.0);
        assert_eq!(v["memory"]["total_peak_mib"], 230.0);
        assert_eq!(v["status"], "ok");
    }

    #[test]
    fn results_carry_revision_machine_macos_and_model_hashes() {
        let results = Results {
            format: FORMAT.into(),
            revision: "abc".into(),
            machine: Machine {
                model: "Mac16,10".into(),
                macos: "27.2".into(),
                ..Machine::default()
            },
            models: vec![ModelEntry {
                name: "m".into(),
                package_sha256: "f".repeat(64),
                ..ModelEntry::default()
            }],
            ..Results::default()
        };
        let v = serde_json::to_value(&results).unwrap();
        for key in [
            "format",
            "complete",
            "revision",
            "machine",
            "models",
            "fixtures",
            "clips",
            "cases",
            "deadline_s",
        ] {
            assert!(v.get(key).is_some(), "{key}");
        }
        assert_eq!(v["models"][0]["package_sha256"], "f".repeat(64));
        assert_eq!(v["machine"]["macos"], "27.2");
    }

    #[test]
    fn messages_round_trip_as_one_line() {
        let m = Message::Done(Box::new(Measured {
            measured_s: 2.0,
            ..Measured::default()
        }));
        let line = serde_json::to_string(&m).unwrap();
        assert!(!line.contains('\n'));
        assert!(
            matches!(serde_json::from_str::<Message>(&line).unwrap(), Message::Done(d) if d.measured_s == 2.0)
        );
        assert_eq!(serde_json::to_string(&Message::Ready).unwrap(), "\"ready\"");
    }

    #[test]
    fn redaction_replaces_longest_first_and_counts() {
        let mut text = "a Front-Door b Front-Door-Cam c".to_string();
        let n = redact_text(&mut text, &["Front-Door".into(), "Front-Door-Cam".into()]);
        assert_eq!(n, 2);
        assert_eq!(text, "a [redacted] b [redacted] c");
    }

    #[test]
    fn redaction_changes_only_error_values() {
        let mut v = serde_json::json!({
            "error": "cannot read Front-Door",
            "Front-Door": "Front-Door",
            "cases": [{"name": "Front-Door", "error": "Front-Door Front-Door", "details": {"error": 3}}],
        });
        let n = redact(&mut v, &["Front-Door".into()]);
        assert_eq!(n, 3);
        assert_eq!(v["error"], "cannot read [redacted]");
        assert_eq!(v["Front-Door"], "Front-Door");
        assert_eq!(v["cases"][0]["name"], "Front-Door");
        assert_eq!(v["cases"][0]["error"], "[redacted] [redacted]");
        assert_eq!(v["cases"][0]["details"]["error"], 3);
    }
}
