//! `spywake analysis check-speed`: how fast a video check goes on this machine, and what it costs live detection.
//!
//! The running server measures itself, so the live side is its own cameras on its own model. It begins a real check
//! ([`crate::checks`]) of the busiest hour of the last day, lets it load its model, and then has it wait and go on by
//! turns. What live detection did in the stretches with it and in those without is compared. The check is ended after
//! that, and nothing is kept.
//!
//! With `--look-again` it is a look again at kept video ([`crate::look_again`]) in place of the check: what it finds is
//! stored, as if nothing had been found of that hour, but in a store and pictures of its own on the same disks, which are
//! deleted at the end. What that costs the live pictures is counted too.

use crate::analysis_config::store_paths;
use crate::checks::{Checks, Job, Progress};
use crate::look_again::{LookAgain, Trial};
use crate::trials::Maker;
use anyhow::{Context, Result, bail, ensure};
use axum::http::StatusCode;
use axum::{Json, Router, extract::State, routing::post};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use sw_analysis::runtime::Answer;
use sw_analysis_store::StoreReader;
use sw_cadence::{LATE_US, QUIET_US, STOP_US};
use sw_serve::VideoCheck;

const PATH: &str = "/local/check-speed";
/// One stretch with the check or without it: short, so that whatever else the machine does falls on both alike.
const STRETCH: Duration = Duration::from_secs(6);
/// How often it changes from without to with.
const ROUNDS: usize = 4;
/// Left out at the start of each stretch, when what was asked before it is still being answered.
const SETTLE: Duration = Duration::from_secs(1);
/// How long the check may take to load its model and look at its first pictures: longer than it stops for the cameras.
const LOAD: Duration = Duration::from_secs(90);
/// A check held up for longer than this has stopped itself for the cameras.
const STOPPED: Duration = Duration::from_millis(500);
/// What a live picture may wait longer by, beside the one detection of a check that had begun.
const SLACK_MS: f64 = 5.0;

/// What to measure with.
#[derive(clap::Args, Default, Serialize, Deserialize)]
pub struct SpeedArgs {
    /// The camera whose video is looked at, by its id. Without one, the camera with the busiest hour of the last day.
    #[arg(long)]
    camera: Option<String>,
    /// Another installed model (`name@version`) to look with as well, as when one is tried. Without it only the cameras'
    /// own is used, for a lower confidence.
    #[arg(long, conflicts_with = "look_again")]
    model: Option<String>,
    /// Measure a look again at kept video, which stores what it finds, in place of a check.
    #[arg(long)]
    #[serde(default)]
    look_again: bool,
}

/// What the server says of a measurement.
#[derive(Default, Serialize, Deserialize)]
struct Said {
    running: bool,
    report: Option<serde_json::Value>,
    error: Option<String>,
}

/// Has the running server measure, and gives its report as JSON.
pub async fn run(data: &Path, args: SpeedArgs) -> Result<String> {
    let ask = |method, body| crate::service::local(data, method, PATH, body);
    ask(axum::http::Method::POST, serde_json::to_vec(&args)?).await?;
    let what = if args.look_again {
        "a look again at kept video"
    } else {
        "a video check"
    };
    eprintln!("measuring for about a minute: live detection with {what} and without one");
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let said: Said = serde_json::from_slice(&ask(axum::http::Method::GET, vec![]).await?)?;
        if said.running {
            continue;
        }
        if let Some(why) = said.error {
            bail!(why);
        }
        let report = said.report.context("the server has no measurement")?;
        return Ok(serde_json::to_string_pretty(&report)? + "\n");
    }
}

/// The server's side of the command.
#[derive(Clone)]
struct Speed {
    data: PathBuf,
    trials: Arc<Maker>,
    checks: Checks,
    looks: LookAgain,
    said: Arc<Mutex<Said>>,
}

/// What is measured.
enum Work {
    Check(Arc<Job>),
    Look(Trial),
}

impl Work {
    fn progress(&self) -> Progress {
        match self {
            Work::Check(job) => job.progress(),
            Work::Look(look) => look.progress(),
        }
    }

    fn hold(&self, held: bool) {
        match self {
            Work::Check(job) => job.pause(held),
            Work::Look(look) => look.hold(held),
        }
    }
}

/// What is looked at, for the report.
struct Of {
    camera: String,
    span: (i64, i64),
    model_tried: String,
    events: usize,
}

/// The route on the server's own socket, which only its owner can open.
pub fn router(data: PathBuf, trials: Arc<Maker>, checks: Checks, looks: LookAgain) -> Router {
    Router::new()
        .route(PATH, post(begin).get(said))
        .with_state(Speed {
            data,
            trials,
            checks,
            looks,
            said: Arc::default(),
        })
}

async fn said(State(speed): State<Speed>) -> Json<Said> {
    let said = speed.said.lock().unwrap_or_else(|e| e.into_inner());
    Json(Said {
        running: said.running,
        report: said.report.clone(),
        error: said.error.clone(),
    })
}

async fn begin(
    State(speed): State<Speed>,
    Json(args): Json<SpeedArgs>,
) -> std::result::Result<StatusCode, (StatusCode, &'static str)> {
    {
        let mut said = speed.said.lock().unwrap_or_else(|e| e.into_inner());
        if said.running || speed.checks.busy() || args.look_again && speed.looks.busy() {
            let why = "a video check or a look again is under way; try again when it is done";
            return Err((StatusCode::CONFLICT, why));
        }
        *said = Said {
            running: true,
            ..Said::default()
        };
    }
    tokio::task::spawn_blocking(move || {
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| speed.measure(&args)))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("measuring failed unexpectedly")));
        let mut said = speed.said.lock().unwrap_or_else(|e| e.into_inner());
        *said = match done {
            Ok(report) => Said {
                report: Some(report),
                ..Said::default()
            },
            Err(e) => Said {
                error: Some(format!("{e:#}")),
                ..Said::default()
            },
        };
    });
    Ok(StatusCode::ACCEPTED)
}

/// Live detection in the stretches of one sort.
#[derive(Default)]
struct Live {
    seconds: f64,
    answers: Vec<Answer>,
    /// Live pictures lost because every worker was busy.
    lost: u64,
    /// Those of an event or a preview that weren't stored, as the pictures' drive was busy.
    not_stored: u64,
}

/// How long something took, over many of them, in ms.
#[derive(Serialize)]
struct Times {
    median: f64,
    p95: f64,
    p99: f64,
    most: f64,
}

impl Times {
    fn of(mut us: Vec<i64>) -> Times {
        us.sort_unstable();
        let at = |part: f64| {
            let n = (us.len() as f64 * part) as usize;
            let us = us.get(n.min(us.len().saturating_sub(1)));
            us.map_or(0.0, |us| tenths(*us as f64 / 1e3))
        };
        Times {
            median: at(0.5),
            p95: at(0.95),
            p99: at(0.99),
            most: at(1.0),
        }
    }
}

#[derive(Serialize)]
struct LiveSaid {
    seconds: f64,
    pictures: usize,
    pictures_per_second: f64,
    /// From the moment the detector was asked to its answer.
    waited_ms: Times,
    /// From the picture's arrival to the answer.
    picture_to_answer_ms: Times,
    /// Answers later than the limit.
    late: usize,
    lost: u64,
    not_stored: u64,
}

impl Live {
    fn said(&self) -> LiveSaid {
        let of = |us: fn(&Answer) -> i64| Times::of(self.answers.iter().map(us).collect());
        LiveSaid {
            seconds: tenths(self.seconds),
            pictures: self.answers.len(),
            pictures_per_second: tenths(self.answers.len() as f64 / self.seconds.max(0.001)),
            waited_ms: of(|a| a.waited_us),
            picture_to_answer_ms: of(|a| a.delay_us),
            late: self
                .answers
                .iter()
                .filter(|a| a.waited_us > LATE_US)
                .count(),
            lost: self.lost,
            not_stored: self.not_stored,
        }
    }
}

/// The check in the stretches it ran in.
#[derive(Default)]
struct Ran {
    seconds: f64,
    looked_us: i64,
    pictures: u64,
    detecting: Duration,
    /// How long it had stopped itself for the cameras.
    stopped: Duration,
}

impl Ran {
    fn speed(&self) -> f64 {
        self.looked_us as f64 / 1e6 / self.seconds.max(0.001)
    }

    fn picture_ms(&self) -> f64 {
        self.detecting.as_secs_f64() * 1e3 / self.pictures.max(1) as f64
    }
}

fn tenths(n: f64) -> f64 {
    (n * 10.0).round() / 10.0
}

/// What is wrong with these numbers; nothing when the check keeps out of the way.
fn bad(loading: &LiveSaid, without: &LiveSaid, with: &LiveSaid, ran: &Ran) -> Vec<String> {
    let mut bad = Vec::new();
    if without.pictures == 0 || with.pictures == 0 {
        bad.push(
            "No live picture was looked at, so this says nothing about live detection.".into(),
        );
    }
    let slow = |live: &LiveSaid| live.late * 50 > live.pictures;
    if slow(loading) && !slow(without) || loading.lost > without.lost {
        bad.push(format!(
            "While the check loaded its model, {} of {} live answers took over {} ms and {} live pictures were never looked at.",
            loading.late,
            loading.pictures,
            LATE_US / 1000,
            loading.lost
        ));
    }
    let more = with.waited_ms.p95 - without.waited_ms.p95;
    let may = ran.picture_ms() + SLACK_MS;
    if more > may {
        bad.push(format!(
            "One live answer in 20 came {more:.0} ms later with the check: more than the {may:.0} ms one of its own pictures explains."
        ));
    }
    if with.late > without.late && slow(with) {
        bad.push(format!(
            "{} of {} live answers took over {} ms with the check, {} of {} without.",
            with.late,
            with.pictures,
            LATE_US / 1000,
            without.late,
            without.pictures
        ));
    }
    if slow(without) {
        bad.push(format!(
            "{} of {} live answers took over {} ms without the check too: something else keeps this machine busy. Measure again when it is quiet.",
            without.late,
            without.pictures,
            LATE_US / 1000
        ));
    }
    if with.lost > without.lost {
        bad.push(format!(
            "{} live pictures were never looked at with the check, {} without.",
            with.lost, without.lost
        ));
    }
    if with.not_stored > without.not_stored {
        bad.push(format!(
            "{} live pictures were not stored with it, {} without.",
            with.not_stored, without.not_stored
        ));
    }
    if !ran.stopped.is_zero() {
        bad.push(format!(
            "The check stopped itself for the cameras for {:.0} s of {:.0} s.",
            ran.stopped.as_secs_f64(),
            ran.seconds
        ));
    }
    if ran.speed() < 1.0 {
        bad.push("A check takes longer than the video it looks at.".into());
    }
    bad
}

impl Speed {
    fn measure(&self, args: &SpeedArgs) -> Result<serde_json::Value> {
        let (plan, events) = {
            let (store, images) = store_paths(&self.data);
            let reader = StoreReader::open(&store, &images).context("reading the events")?;
            sw_control::Control::open(&self.data)?.read(
                sw_control::Credential::Owner,
                "unix",
                |a| {
                    self.trials.busiest_hour(
                        a,
                        &reader,
                        args.camera.as_deref(),
                        args.model.as_deref(),
                    )
                },
            )?
        };
        let mut of = Of {
            camera: plan.camera.clone(),
            span: plan.day,
            model_tried: plan.sides[1].1.clone(),
            events,
        };
        if args.look_again {
            of.span.0 = self.liveliest(&of)?;
            let camera = of.camera.clone().try_into()?;
            let mut work = Work::Look(self.looks.measure(camera, of.span)?);
            let mut report = self.with(&work, &of)?;
            if let Work::Look(look) = &mut work {
                report["check"]["events_added"] = look.added().into();
                let took = look.take_away();
                report["check"]["ms_to_take_them_away"] =
                    took.map(|t| tenths(t.as_secs_f64() * 1e3)).into();
            }
            return Ok(report);
        }
        let never = Box::new(|_: &_, _: &_| Err(sw_control::Error::Unavailable));
        let job = self.checks.add(plan, never)?;
        let measured = self.with(&Work::Check(job.clone()), &of);
        job.cancel();
        measured
    }

    /// When the few minutes that are looked at in the measurement have the most events, a little before the first.
    fn liveliest(&self, of: &Of) -> Result<i64> {
        const MINUTES_US: i64 = 180_000_000;
        const BEFORE_US: i64 = 10_000_000;
        let (store, images) = store_paths(&self.data);
        let day = StoreReader::open(&store, &images)?.day(&of.camera, of.span.0, of.span.1)?;
        let of_objects = day.incidents.iter().filter(|i| i.row.kind == "object");
        let starts: Vec<i64> = of_objects.map(|i| i.row.activity_start_us).collect();
        let many = |from: i64| {
            let to = from + MINUTES_US;
            starts.iter().filter(|at| (from..to).contains(at)).count()
        };
        let best = starts.iter().copied().max_by_key(|at| many(*at));
        Ok(best.map_or(of.span.0, |at| (at - BEFORE_US).max(of.span.0)))
    }

    fn with(&self, job: &Work, of: &Of) -> Result<serde_json::Value> {
        let gone = "analysis stopped while it was measured";
        let live = |from| self.checks.equipment().live(from).context(gone);
        let (began, from) = (Instant::now(), sw_control::now_us()?);
        let (_, before) = live(from)?;
        let refused = self.looks.pictures_refused();
        while job.progress().looked_us == 0 {
            let progress = job.progress();
            ensure!(
                !progress.over,
                "the check failed; the server's log says why"
            );
            ensure!(
                began.elapsed() < LOAD,
                "the check did not get to begin within {} s: live detection left it no room",
                LOAD.as_secs()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        let load = began.elapsed();
        let (answers, after) = live(from)?;
        let loading = Live {
            seconds: load.as_secs_f64(),
            answers,
            lost: after.crowded_out.saturating_sub(before.crowded_out),
            not_stored: self.looks.pictures_refused() - refused,
        };
        let (mut without, mut with, mut ran) = (Live::default(), Live::default(), Ran::default());
        for _ in 0..ROUNDS {
            job.hold(true);
            self.stretch(&mut without, || Ok(()))?;
            job.hold(false);
            std::thread::sleep(SETTLE);
            let (at, before) = (Instant::now(), job.progress());
            let mut last = Instant::now();
            let mut stopped = Duration::ZERO;
            self.stretch(&mut with, || {
                let Progress { waits, over, .. } = job.progress();
                ensure!(!over, "the check ended before it was measured");
                if waits > STOPPED {
                    stopped += last.elapsed();
                }
                last = Instant::now();
                Ok(())
            })?;
            let after = job.progress();
            ran.seconds += at.elapsed().as_secs_f64();
            ran.looked_us += after.looked_us - before.looked_us;
            ran.pictures += after.pictures - before.pictures;
            ran.detecting += after.detecting - before.detecting;
            ran.stopped += stopped;
        }
        let (loading, without, with) = (loading.said(), without.said(), with.said());
        Ok(serde_json::json!({
            "machine": machine(),
            "server": env!("CARGO_PKG_VERSION"),
            "model": self.checks.equipment().running(),
            "model_tried": of.model_tried,
            "bad": bad(&loading, &without, &with, &ran),
            "live_while_the_check_loads": loading,
            "live_without_a_check": without,
            "live_with_a_check": with,
            "check": {
                "camera": of.camera,
                "from_us": of.span.0,
                "to_us": of.span.1,
                "events_in_that_hour": of.events,
                "times_real_time": tenths(ran.speed()),
                "minutes_for_an_hour_of_video": tenths(60.0 / ran.speed().max(0.001)),
                "pictures_per_second": tenths(ran.pictures as f64 / ran.seconds),
                "ms_per_picture": tenths(ran.picture_ms()),
                "seconds": tenths(ran.seconds),
                "stopped_seconds": tenths(ran.stopped.as_secs_f64()),
                "seconds_to_begin": tenths(load.as_secs_f64()),
            },
            "limits": {
                "late_ms": LATE_US / 1000,
                "stops_for_seconds": STOP_US / 1_000_000,
                "quiet_after_a_live_picture_ms": QUIET_US / 1000,
            },
        }))
    }

    /// Adds a stretch's live detection to `live`, asking `each` a few times a second.
    fn stretch(&self, live: &mut Live, mut each: impl FnMut() -> Result<()>) -> Result<()> {
        std::thread::sleep(SETTLE);
        let gone = "analysis stopped while it was measured";
        let (began, from) = (Instant::now(), sw_control::now_us()?);
        let refused = self.looks.pictures_refused();
        let (_, before) = self.checks.equipment().live(from).context(gone)?;
        while began.elapsed() < STRETCH {
            std::thread::sleep(Duration::from_millis(100));
            each()?;
        }
        let (answers, after) = self.checks.equipment().live(from).context(gone)?;
        live.seconds += began.elapsed().as_secs_f64();
        live.answers.extend(answers);
        live.lost += after.crowded_out.saturating_sub(before.crowded_out);
        live.not_stored += self.looks.pictures_refused() - refused;
        Ok(())
    }
}

/// The processor's name, where the system tells it.
fn machine() -> Option<String> {
    let out = std::process::Command::new("/usr/sbin/sysctl")
        .args(["-n", "machdep.cpu.brand_string"])
        .output()
        .ok()?;
    let name = String::from_utf8(out.stdout).ok()?.trim().to_owned();
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live(waited_ms: i64, late: usize, lost: u64) -> LiveSaid {
        let answer = |waited_ms: i64| Answer {
            at_us: 0,
            delay_us: waited_ms * 1000,
            waited_us: waited_ms * 1000,
        };
        let mut answers = vec![answer(waited_ms); 200 - late];
        answers.extend(vec![answer(150); late]);
        Live {
            seconds: 20.0,
            answers,
            lost,
            not_stored: 0,
        }
        .said()
    }

    #[test]
    fn what_is_bad_is_said() {
        let ran = |looked_s: i64, stopped| Ran {
            seconds: 20.0,
            looked_us: looked_s * 1_000_000,
            pictures: 1000,
            detecting: Duration::from_secs(10),
            stopped: Duration::from_secs(stopped),
        };
        let usual = live(12, 0, 0);
        // One of the check's own pictures, 10 ms, is what a live one may wait for.
        assert_eq!(bad(&usual, &usual, &live(22, 1, 0), &ran(200, 0)), [""; 0]);
        let said = |with, ran| bad(&usual, &usual, &with, &ran).len();
        assert_eq!(said(live(40, 0, 0), ran(200, 0)), 1);
        assert_eq!(said(live(12, 8, 0), ran(200, 0)), 1);
        assert_eq!(said(live(12, 0, 2), ran(200, 0)), 1);
        let mut one_not_stored = live(12, 0, 0);
        one_not_stored.not_stored = 1;
        assert_eq!(said(one_not_stored, ran(200, 0)), 1);
        assert_eq!(said(live(12, 0, 0), ran(200, 5)), 1);
        assert_eq!(said(live(12, 0, 0), ran(10, 0)), 1);
        let busy = live(12, 8, 0);
        assert_eq!(bad(&busy, &usual, &usual, &ran(200, 0)).len(), 1);
        assert_eq!(bad(&usual, &busy, &live(12, 8, 0), &ran(200, 0)).len(), 1);
        assert_eq!(said(Live::default().said(), ran(200, 0)), 1);
    }
}
