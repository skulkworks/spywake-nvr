//! The bench side of a run: one process per case, its helpers sampled, the deadline kept, the results written after
//! every case, and the scratch directory removed at the end whatever happened.
//!
//! A case process (`analysis-bench case SPEC`) sets up, writes `"ready"`, waits for `go` on its standard input,
//! measures, writes `{"done": ...}`, and waits for `release` before it exits, so its helper processes are still
//! there for the last sample. Each case has its own process so that its peak memory and its helpers are its own.

use crate::helpers::Sampler;
use crate::report::{
    CaseKind, CaseRecord, CaseSpec, Message, NO_COMPUTE_PLAN, Results, Status, redact,
};
use crate::system;
use anyhow::{Context, Result};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

/// How often helper processes are sampled during a case.
const POLL: Duration = Duration::from_millis(250);
/// How long a case process may take to exit after `release`.
const EXIT_GRACE: Duration = Duration::from_secs(10);
/// Prefix of the scratch directory's name.
pub const SCRATCH_PREFIX: &str = "analysis-bench-scratch-";

/// One planned case: its spec, or why it is not run.
pub enum Planned {
    /// Run this.
    Run(CaseSpec),
    /// Record this without running anything.
    Record(Box<CaseRecord>),
}

/// Everything `execute` needs besides the plan.
pub struct Run<'a> {
    /// Where the results go.
    pub output: &'a Path,
    /// When the run started: `elapsed_s` and the deadline both count from it.
    pub started: Instant,
    /// The run's deadline.
    pub deadline: Instant,
    /// Strings that must not appear in the results.
    pub private: &'a [String],
    /// Makes the command for a case process.
    pub command: &'a dyn Fn(&CaseSpec) -> Command,
    /// Sample helper processes (off in tests).
    pub sample_helpers: bool,
}

/// Runs `plan`, filling `results.cases` and writing the results after every case. The scratch directory `scratch` is
/// removed before this returns, on success or failure.
pub fn execute(
    run: &Run<'_>,
    results: &mut Results,
    scratch: tempfile::TempDir,
    plan: Vec<Planned>,
) -> Result<()> {
    let started = run.started;
    let outcome = (|| -> Result<()> {
        for planned in plan {
            let record = match planned {
                Planned::Record(r) => *r,
                Planned::Run(mut spec) => {
                    spec.scratch = scratch.path().to_path_buf();
                    let mut record = CaseRecord::empty(&spec.name, spec.kind.label(), Status::Ok);
                    if matches!(
                        spec.kind,
                        CaseKind::Throughput { .. }
                            | CaseKind::Load { .. }
                            | CaseKind::Tiles { .. }
                    ) {
                        record.compute_plan_note = Some(NO_COMPUTE_PLAN.into());
                    }
                    if Instant::now() >= run.deadline {
                        record.status = Status::SkippedDeadline;
                        record.error = Some("the run's 15-minute deadline had passed".into());
                    } else {
                        eprintln!("analysis-bench: {}", spec.name);
                        run_case(
                            &mut record,
                            (run.command)(&spec),
                            run.deadline,
                            run.sample_helpers,
                        );
                    }
                    record
                }
            };
            results.cases.push(record);
            results.elapsed_s = started.elapsed().as_secs_f64();
            write(run.output, results, run.private)?;
        }
        results.complete = true;
        Ok(())
    })();
    if let Err(e) = &outcome {
        results.error = Some(format!("{e:#}"));
    }
    // The scratch directory goes first, so a failure to write the results cannot leave it behind.
    let removed = scratch
        .close()
        .context("cannot remove the scratch directory");
    results.elapsed_s = started.elapsed().as_secs_f64();
    let written = write(run.output, results, run.private);
    outcome.and(removed).and(written)
}

/// Writes the results atomically (a temporary file renamed over the output), with private strings replaced in
/// their free-text values (see `report::redact`); the serialized text itself is never edited.
pub fn write(output: &Path, results: &mut Results, private: &[String]) -> Result<()> {
    results.uptime_end = system::uptime();
    let mut value = serde_json::to_value(&*results)?;
    // The count is of what the results hold now (they only grow), so it is set, not added, on every write.
    let found = redact(&mut value, private);
    results.privacy_redactions = found;
    value["privacy_redactions"] = found.into();
    let text = serde_json::to_string_pretty(&value)?;
    let tmp = partial_path(output);
    fs::write(&tmp, text + "\n").context("cannot write the results")?;
    fs::rename(&tmp, output).context("cannot write the results")?;
    Ok(())
}

fn partial_path(output: &Path) -> PathBuf {
    let mut name = output
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(format!(".{}.partial", std::process::id()));
    output.with_file_name(name)
}

/// Kills and reaps the case process if it is still running when this is dropped.
struct Reaped(Child);

impl Drop for Reaped {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

/// Runs one case process and fills `record`: its figures, or why there are none.
pub fn run_case(
    record: &mut CaseRecord,
    mut command: Command,
    deadline: Instant,
    sample_helpers: bool,
) {
    record.uptime_before = system::uptime();
    let started = Instant::now();
    let outcome = drive(record, &mut command, deadline, sample_helpers);
    record.elapsed_s = started.elapsed().as_secs_f64();
    record.uptime_after = system::uptime();
    match outcome {
        Ok(()) => {}
        Err(Stop::Deadline) => {
            record.status = Status::StoppedAtDeadline;
            record.error = Some("still running at the run's 15-minute deadline: stopped".into());
            record.measured_s = None;
            record.cpu = None;
            record.memory = None;
        }
        Err(Stop::Failed(e)) => {
            record.status = Status::Failed;
            record.error = Some(e);
        }
    }
}

enum Stop {
    Deadline,
    Failed(String),
}

fn fail(e: impl std::fmt::Display) -> Stop {
    Stop::Failed(e.to_string())
}

fn drive(
    record: &mut CaseRecord,
    command: &mut Command,
    deadline: Instant,
    sample_helpers: bool,
) -> Result<(), Stop> {
    let child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| Stop::Failed(format!("cannot start the case process: {e}")))?;
    let mut child = Reaped(child);
    let pid = child.0.id();
    let mut stdin = child.0.stdin.take().ok_or_else(|| fail("no stdin"))?;
    let stdout = child.0.stdout.take().ok_or_else(|| fail("no stdout"))?;
    let (tx, rx) = mpsc::channel::<String>();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let next =
        |rx: &mpsc::Receiver<String>, sampler: &mut Option<Sampler>| -> Result<Message, Stop> {
            loop {
                if Instant::now() >= deadline {
                    return Err(Stop::Deadline);
                }
                let wait = POLL.min(deadline.saturating_duration_since(Instant::now()));
                match rx.recv_timeout(wait) {
                    Ok(line) => match serde_json::from_str::<Message>(&line) {
                        Ok(m) => return Ok(m),
                        // Anything else on standard output is passed on as a progress line.
                        Err(_) => eprintln!("{line}"),
                    },
                    Err(RecvTimeoutError::Timeout) => {
                        if let Some(s) = sampler {
                            s.poll(pid, false);
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        return Err(Stop::Failed(
                            "the case process ended without a result".into(),
                        ));
                    }
                }
            }
        };
    let mut no_sampler = None;
    match next(&rx, &mut no_sampler)? {
        Message::Ready => {}
        Message::Error(e) => return Err(Stop::Failed(e)),
        Message::Done(_) => return Err(Stop::Failed("result before go".into())),
    }
    let mut sampler = sample_helpers.then(Sampler::default);
    if let Some(s) = &mut sampler {
        s.poll(pid, true);
    }
    let window = Instant::now();
    writeln!(stdin, "go").map_err(fail)?;
    let measured = match next(&rx, &mut sampler)? {
        Message::Done(m) => m,
        Message::Error(e) => return Err(Stop::Failed(e)),
        Message::Ready => return Err(Stop::Failed("ready twice".into())),
    };
    let seconds = window.elapsed().as_secs_f64();
    if let Some(s) = &mut sampler {
        s.poll(pid, false);
    }
    record.take(*measured);
    if let Some(s) = &sampler {
        // CPU over the case's own measured window, as the process's CPU is; the bench's view of the window
        // (`seconds`) holds it and is the fallback.
        let window_s = record.measured_s.filter(|&s| s > 0.0).unwrap_or(seconds);
        record.add_helpers(s.report(window_s));
    }
    // Release, then give the process a moment to exit; `Reaped` stops it otherwise.
    let _ = writeln!(stdin, "release");
    drop(stdin);
    let exit_by =
        (Instant::now() + EXIT_GRACE).min(deadline.max(Instant::now() + Duration::from_secs(1)));
    while Instant::now() < exit_by {
        if let Ok(Some(_)) = child.0.try_wait() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

/// Removes scratch directories left by earlier runs whose process no longer exists (a run that was killed).
pub fn sweep_leftovers(parent: &Path) {
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(rest) = name.strip_prefix(SCRATCH_PREFIX) else {
            continue;
        };
        let Some(pid) = rest.split('-').next().and_then(|p| p.parse::<i32>().ok()) else {
            continue;
        };
        if pid > 0 && !system::alive(pid) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// Makes the scratch directory under `parent`, named with this process's id.
pub fn scratch_dir(parent: &Path) -> Result<tempfile::TempDir> {
    tempfile::Builder::new()
        .prefix(&format!("{SCRATCH_PREFIX}{}-", std::process::id()))
        .tempdir_in(parent)
        .context("cannot make the scratch directory")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(name: &str) -> CaseSpec {
        CaseSpec {
            name: name.into(),
            seconds: 1.0,
            root: PathBuf::new(),
            scratch: PathBuf::new(),
            kind: CaseKind::Queries { days: 1 },
        }
    }

    /// A case process played by `sh`: the script decides how it behaves.
    fn sh(script: &str) -> Command {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", script]);
        c
    }

    const DONE: &str = r#"{"done":{"measured_s":1.0,"process_cpu_pct":5.0,"process_peak_mib":10.0,"ready_age_ms":null,"tickets":null,"compute_units_requested":null,"decoders":[{"stream":"stream-1","source":"day","pictures":15,"pool_full_counter":0,"errors":0}],"unreadable_reads":0,"details":{}}}"#;

    #[test]
    fn a_case_that_finishes_is_recorded_with_its_figures_and_decoder_counters() {
        let mut record = CaseRecord::empty("x", "decode", Status::Ok);
        let script = format!("echo '\"ready\"'; read go; echo '{DONE}'; read release");
        run_case(
            &mut record,
            sh(&script),
            Instant::now() + Duration::from_secs(20),
            false,
        );
        assert_eq!(record.status, Status::Ok, "{:?}", record.error);
        assert_eq!(record.cpu.as_ref().unwrap().process_pct, 5.0);
        assert_eq!(record.decoders[0].pool_full_counter, 0);
        assert_eq!(record.unreadable_reads, Some(0));
        assert!(!record.uptime_before.is_empty() && !record.uptime_after.is_empty());
    }

    #[test]
    fn a_case_running_past_the_deadline_is_stopped_and_recorded_as_such() {
        let mut record = CaseRecord::empty("x", "load", Status::Ok);
        let started = Instant::now();
        run_case(
            &mut record,
            sh("echo '\"ready\"'; read go; sleep 30"),
            started + Duration::from_millis(600),
            false,
        );
        assert_eq!(record.status, Status::StoppedAtDeadline);
        assert!(record.cpu.is_none());
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        // One that never gets ready is stopped too.
        let mut record = CaseRecord::empty("y", "load", Status::Ok);
        run_case(
            &mut record,
            sh("sleep 30"),
            Instant::now() + Duration::from_millis(300),
            false,
        );
        assert_eq!(record.status, Status::StoppedAtDeadline);
    }

    #[test]
    fn a_failing_case_is_recorded_with_its_error() {
        let mut record = CaseRecord::empty("x", "decode", Status::Ok);
        run_case(
            &mut record,
            sh(r#"echo '{"error":"no model"}'; exit 1"#),
            Instant::now() + Duration::from_secs(20),
            false,
        );
        assert_eq!(
            (record.status, record.error.as_deref()),
            (Status::Failed, Some("no model"))
        );
        let mut record = CaseRecord::empty("x", "decode", Status::Ok);
        run_case(
            &mut record,
            sh("exit 3"),
            Instant::now() + Duration::from_secs(20),
            false,
        );
        assert_eq!(record.status, Status::Failed);
    }

    #[test]
    fn scratch_is_removed_after_a_run_that_fails_part_way() {
        let parent = tempfile::tempdir().unwrap();
        let scratch = scratch_dir(parent.path()).unwrap();
        let scratch_path = scratch.path().to_path_buf();
        fs::write(scratch_path.join("analysis.sqlite"), b"x").unwrap();
        // The first case writes into the scratch directory and fails; then the results cannot be written.
        let out_dir = parent.path().join("out");
        fs::create_dir(&out_dir).unwrap();
        let output = out_dir.join("results.json");
        let command = |s: &CaseSpec| {
            sh(&format!(
                "echo data > '{}/case-file'; echo '{{\"error\":\"boom\"}}'",
                s.scratch.display()
            ))
        };
        let run = Run {
            output: &output,
            started: Instant::now(),
            deadline: Instant::now() + Duration::from_secs(30),
            private: &[],
            command: &command,
            sample_helpers: false,
        };
        let mut results = Results::default();
        // A directory where the results should go makes the write fail after the first case.
        fs::create_dir(partial_path(&output)).unwrap();
        let err = execute(
            &run,
            &mut results,
            scratch,
            vec![Planned::Run(spec("a")), Planned::Run(spec("b"))],
        );
        assert!(err.is_err());
        assert!(!scratch_path.exists(), "scratch left behind");
        assert_eq!(results.cases[0].status, Status::Failed);
        assert!(!results.complete);
    }

    #[test]
    fn a_complete_run_writes_results_and_removes_scratch() {
        let parent = tempfile::tempdir().unwrap();
        let scratch = scratch_dir(parent.path()).unwrap();
        let scratch_path = scratch.path().to_path_buf();
        let output = parent.path().join("results.json");
        let script = format!("echo '\"ready\"'; read go; echo '{DONE}'; read release");
        let command = |_: &CaseSpec| sh(&script);
        let private = vec!["SecretFolder".to_string()];
        let run = Run {
            output: &output,
            started: Instant::now(),
            deadline: Instant::now() + Duration::from_secs(30),
            private: &private,
            command: &command,
            sample_helpers: false,
        };
        let mut results = Results::default();
        let mut skipped = CaseRecord::empty("decode/main", "decode", Status::NotMeasured);
        skipped.error = Some("no main fixture under SecretFolder".into());
        execute(
            &run,
            &mut results,
            scratch,
            vec![Planned::Run(spec("a")), Planned::Record(Box::new(skipped))],
        )
        .unwrap();
        assert!(!scratch_path.exists());
        let text = fs::read_to_string(&output).unwrap();
        assert!(!text.contains("SecretFolder"));
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["complete"], true);
        assert_eq!(v["privacy_redactions"], 1);
        assert_eq!(v["cases"][0]["status"], "ok");
        assert_eq!(v["cases"][1]["status"], "not_measured");
    }

    #[test]
    fn private_names_that_match_keys_or_fixed_fields_leave_the_json_intact() {
        let parent = tempfile::tempdir().unwrap();
        let output = parent.path().join("results.json");
        let mut results = Results {
            format: crate::report::FORMAT.into(),
            complete: true,
            ..Results::default()
        };
        results.machine.model = "Mac16,10".into();
        results.machine.chip = "Apple M4".into();
        results
            .cases
            .push(CaseRecord::empty("decode/clips-sub", "decode", Status::Ok));
        let private: Vec<String> = ["Mac", "clips", "true", "cases", "decode", "status"]
            .map(String::from)
            .to_vec();
        write(&output, &mut results, &private).unwrap();
        let text = fs::read_to_string(&output).unwrap();
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["machine"]["model"], "Mac16,10");
        assert_eq!(v["machine"]["chip"], "Apple M4");
        assert_eq!(v["format"], crate::report::FORMAT);
        assert_eq!(v["complete"], true);
        assert!(v["clips"].is_array());
        assert_eq!(v["cases"][0]["name"], "decode/clips-sub");
        assert_eq!(v["cases"][0]["kind"], "decode");
        assert_eq!(v["cases"][0]["status"], "ok");
        assert_eq!(v["privacy_redactions"], 0);
    }

    #[test]
    fn cases_after_the_deadline_are_skipped() {
        let parent = tempfile::tempdir().unwrap();
        let output = parent.path().join("results.json");
        let command = |_: &CaseSpec| sh("exit 1");
        let run = Run {
            output: &output,
            started: Instant::now(),
            deadline: Instant::now(),
            private: &[],
            command: &command,
            sample_helpers: false,
        };
        let mut results = Results::default();
        execute(
            &run,
            &mut results,
            scratch_dir(parent.path()).unwrap(),
            vec![Planned::Run(spec("a"))],
        )
        .unwrap();
        assert_eq!(results.cases[0].status, Status::SkippedDeadline);
    }

    #[test]
    fn leftovers_of_dead_runs_are_swept_and_live_ones_kept() {
        let parent = tempfile::tempdir().unwrap();
        let live = scratch_dir(parent.path()).unwrap();
        // pid 0 is never a process: but it is refused by the sweep; use a pid that cannot exist on macOS (above
        // kern.maxproc's limit).
        let dead = parent.path().join(format!("{SCRATCH_PREFIX}99999999-abc"));
        fs::create_dir(&dead).unwrap();
        sweep_leftovers(parent.path());
        assert!(live.path().exists());
        assert!(!dead.exists());
    }
}
