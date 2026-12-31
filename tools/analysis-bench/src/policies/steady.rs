//! What each policy costs at a steady rate, as a recorder runs all day: some cameras each asking for so many detections
//! a second, through the server's own `DetectorQueue` to two detectors. The pictures are ready in memory, so nothing is
//! decoded and the cost is the detector's own. Each camera asks through the server's own `Cadence`, as a camera that always
//! wants ten a second, and `Pace` slows them all down when the detectors can't keep up, unless `--pace off`.

use super::{Options, spread, watch};
use crate::cases::{Window, images, sleep_until};
use anyhow::{Context, Result, anyhow, ensure};
use serde_json::{Map, Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use sw_cadence::{
    Absorb, Cadence, DetectorQueue, FULL_PACE_US, Load, Pace, QueueStats, Schedule, Urgency,
};
use sw_vision::{CoreMlDetector, Detector, Picture};

/// Detectors, as the server runs.
const WORKERS: usize = 2;
/// A picture that has waited this long is given up, as the server has it.
const STALE_US: i64 = 1_000_000;
/// The server's default lowest confidence.
const MIN_CONFIDENCE: f32 = 0.15;
/// Untimed runs of each detector.
const WARM_UP: usize = 3;

/// A picture waiting for a detector; a newer one of its camera takes its place.
struct Job {
    picture: usize,
    due: Instant,
}

impl Absorb for Job {
    fn absorb(&mut self, _older: Job) {}
}

/// Cameras, and detections a second each asks for: ten at most, as the server's cadence has it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rate {
    pub cameras: usize,
    pub each_per_s: u32,
}

impl Rate {
    /// Reads `4x10`: four cameras asking for ten a second each.
    pub fn parse(text: &str) -> Result<Rate> {
        let read = || -> Option<Rate> {
            let (cameras, each) = text.split_once('x')?;
            Some(Rate {
                cameras: cameras.parse().ok().filter(|n| (1..=64).contains(n))?,
                each_per_s: each.parse().ok().filter(|n| (1..=10).contains(n))?,
            })
        };
        read().with_context(|| format!("{text:?} is not CAMERASxRATE, such as 4x10"))
    }

    fn name(self) -> String {
        format!("{}x{}", self.cameras, self.each_per_s)
    }
}

/// One policy at one rate, over its rounds so far.
#[derive(Default)]
struct Kept {
    /// Time in the detector, and from when the picture was due to its result, in milliseconds.
    runs: Vec<f64>,
    ages: Vec<f64>,
    /// Time between one camera's pictures that were looked at, in milliseconds.
    gaps: Vec<f64>,
    /// Pictures looked at, by camera.
    by_camera: Vec<u64>,
    offered: u64,
    /// Pictures not asked for because the cameras were slowed down.
    held: u64,
    given_up: u64,
    unfinished: u64,
    /// The interval between a camera's pictures at the end of each round, in milliseconds.
    pace_ms: Vec<f64>,
    seconds: f64,
    cpu_s: f64,
    machine: Vec<watch::Pair>,
}

/// What each policy did with the cameras paced as told, by policy and then by rate.
type ByRate = Vec<Vec<Kept>>;

/// Runs every policy at every rate in turn, round after round.
pub fn steady(options: &Options) -> Result<Value> {
    let paths = images::list(&options.pictures, crate::cases::IMAGES)?;
    let pictures = images::pictures(&paths)?;
    let mut kept: Vec<ByRate> = (options.paced.iter())
        .map(|_| {
            (options.rates.iter())
                .map(|_| options.policies.iter().map(|_| Kept::default()).collect())
                .collect()
        })
        .collect();
    for round in 0..options.rounds {
        for n in 0..options.policies.len() {
            let at = (n + round) % options.policies.len();
            let mut detectors = (0..WORKERS)
                .map(|_| {
                    let mut d = CoreMlDetector::load(&options.model, &options.policies[at])?;
                    for _ in 0..WARM_UP {
                        d.detect(&pictures[0])?;
                    }
                    Ok(d)
                })
                .collect::<Result<Vec<_>>>()?;
            for (paced, kept) in options.paced.iter().zip(&mut kept) {
                for (rate, kept) in options.rates.iter().zip(kept) {
                    thread::sleep(watch::SETTLE);
                    let work = || {
                        run(
                            &mut detectors,
                            &pictures,
                            *rate,
                            *paced,
                            options.seconds,
                            &mut kept[at],
                        )
                    };
                    let ((), pair) =
                        watch::beside_idle(options.macmon.as_deref(), options.idle, work)?;
                    kept[at].machine.extend(pair);
                }
            }
        }
    }
    let mut out = json!({"seconds_per_run": options.seconds, "idle_seconds": options.idle.as_secs_f64(), "rounds": options.rounds,
        "detectors": WORKERS, "picture_size": [640, 360], "nice": 15});
    for (paced, kept) in options.paced.iter().zip(kept) {
        let mut rates = Map::new();
        for (rate, kept) in options.rates.iter().zip(kept) {
            let policies: Map<String, Value> = (options.policies.iter().cloned())
                .zip(kept.into_iter().map(Kept::summary))
                .collect();
            rates.insert(
                rate.name(),
                json!({"cameras": rate.cameras, "each_per_s": rate.each_per_s, "policies": policies}),
            );
        }
        out[if *paced { "rates" } else { "rates_unpaced" }] = rates.into();
    }
    Ok(out)
}

/// Offers pictures at `rate` for `seconds`, the cameras spread evenly over each interval, and adds what came of them.
fn run(
    detectors: &mut [CoreMlDetector],
    pictures: &[Picture],
    rate: Rate,
    paced: bool,
    seconds: f64,
    kept: &mut Kept,
) -> Result<()> {
    let queue: DetectorQueue<Job> = DetectorQueue::new(rate.cameras, STALE_US);
    let schedule = Schedule::named("always-10")?;
    let mut cadences: Vec<Cadence> = (0..rate.cameras)
        .map(|n| Cadence::new(schedule, n, rate.cameras))
        .collect();
    let mut pace = Pace::new();
    let start = Instant::now();
    let now_us = || i64::try_from(start.elapsed().as_micros()).unwrap_or(i64::MAX);
    let stop = AtomicBool::new(false);
    let window = Window::start();
    let (offered, held, done) = thread::scope(|scope| {
        let workers: Vec<_> = detectors
            .iter_mut()
            .map(|detector| {
                let (queue, now_us, stop) = (&queue, &now_us, &stop);
                scope.spawn(move || worker(detector, queue, pictures, now_us, stop))
            })
            .collect();
        let per_s = rate.cameras as f64 * f64::from(rate.each_per_s);
        let (mut offered, mut held) = (0u64, 0u64);
        for n in 0.. {
            let after = n as f64 / per_s;
            if after >= seconds {
                break;
            }
            let due = start + Duration::from_secs_f64(after);
            sleep_until(due);
            let camera = n % rate.cameras;
            if paced {
                pace.observe(now_us(), Load::new(&queue.stats(), held));
            }
            cadences[camera].set_pace(pace.interval_us());
            let picture = cadences[camera].frame((after * 1e6) as i64, &[], None);
            held += u64::from(picture.held);
            if picture.ticket.is_none() {
                continue;
            }
            let job = Job {
                picture: n % pictures.len(),
                due,
            };
            // Refused only by a closed queue or an unknown camera, and this one is neither.
            let _ = queue.offer(camera, now_us(), Urgency::Routine, job);
            offered += 1;
        }
        sleep_until(start + Duration::from_secs_f64(seconds));
        queue.close();
        stop.store(true, Ordering::Release);
        let done: Vec<_> = workers.into_iter().map(|w| w.join()).collect();
        (offered, held, done)
    });
    let measured = window.finish();
    // The first call after a close counts the jobs still waiting; the workers may have stopped without making it.
    let _ = queue.next(0);
    let mut looked_at: Vec<Vec<Instant>> = vec![Vec::new(); rate.cameras];
    for w in done {
        for run in w.map_err(|_| anyhow!("a detector's thread panicked"))?? {
            kept.runs.push(run.ms);
            kept.ages.push(run.age_ms);
            looked_at[run.camera].push(run.due);
        }
    }
    kept.by_camera.resize(rate.cameras, 0);
    for (count, mut at) in kept.by_camera.iter_mut().zip(looked_at) {
        *count += at.len() as u64;
        at.sort_unstable();
        kept.gaps
            .extend(at.windows(2).map(|w| ms(w[1].duration_since(w[0]))));
    }
    let stats = queue.stats();
    kept.offered += offered;
    kept.held += held;
    kept.given_up += given_up(&stats);
    kept.unfinished += stats.closed;
    kept.pace_ms
        .push(pace.interval_us().max(FULL_PACE_US) as f64 / 1000.0);
    kept.seconds += measured.measured_s;
    kept.cpu_s += measured.process_cpu_pct / 100.0 * measured.measured_s;
    ensure!(!kept.runs.is_empty(), "no detection finished");
    Ok(())
}

/// Pictures a newer one replaced, or that waited too long. The few still waiting when the time is up are not among them.
fn given_up(s: &QueueStats) -> u64 {
    s.replaced + s.stale_urgent + s.stale_routine
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// One detection: its camera, when its picture was due, the detector's time and the time from due to result.
struct Done {
    camera: usize,
    due: Instant,
    ms: f64,
    age_ms: f64,
}

fn worker(
    detector: &mut CoreMlDetector,
    queue: &DetectorQueue<Job>,
    pictures: &[Picture],
    now_us: &dyn Fn() -> i64,
    stop: &AtomicBool,
) -> Result<Vec<Done>> {
    let classes = detector.class_map().clone();
    let mut done = Vec::new();
    loop {
        let next = queue.next_wait(now_us, Duration::from_millis(50));
        let Some(taken) = next.job else {
            if stop.load(Ordering::Acquire) {
                return Ok(done);
            }
            continue;
        };
        let started = Instant::now();
        let raw = detector.detect(&pictures[taken.job.picture])?;
        let _ = classes.apply(&raw, MIN_CONFIDENCE);
        done.push(Done {
            camera: taken.camera,
            due: taken.job.due,
            ms: ms(started.elapsed()),
            age_ms: ms(taken.job.due.elapsed()),
        });
        queue.done(taken.camera);
    }
}

impl Kept {
    fn summary(self) -> Value {
        let done = self.runs.len() as f64;
        let per_s = done / self.seconds.max(f64::EPSILON);
        let mut out = json!({
            "offered": self.offered,
            "held_back": self.held,
            "done": self.runs.len(),
            "given_up": self.given_up,
            "unfinished": self.unfinished,
            "runs_per_s": per_s,
            "ms": spread(&self.runs),
            "due_to_result_ms": spread(&self.ages),
            "between_a_cameras_pictures_ms": spread(&self.gaps),
            "done_by_camera": self.by_camera,
            "pace_ms_by_round": self.pace_ms,
            "process_cpu_ms_per_run": 1000.0 * self.cpu_s / done.max(1.0),
            "process_cpu_pct_of_a_core": 100.0 * self.cpu_s / self.seconds.max(f64::EPSILON),
        });
        if let Some(machine) = watch::summary(&self.machine, per_s) {
            out["machine"] = machine;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_are_cameras_by_detections_a_second() {
        let rate = Rate::parse("4x10").unwrap();
        assert_eq!((rate.cameras, rate.each_per_s), (4, 10));
        assert_eq!(rate.name(), "4x10");
        for bad in [
            "", "4", "x", "0x10", "4x0", "4x10x2", "-1x5", "65x1", "4x11",
        ] {
            assert!(Rate::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_summary_counts_cpu_time_a_run_and_what_was_given_up() {
        let kept = Kept {
            runs: vec![5.0; 20],
            ages: vec![6.0; 20],
            offered: 22,
            given_up: 2,
            seconds: 2.0,
            cpu_s: 0.1,
            ..Kept::default()
        };
        let s = kept.summary();
        assert_eq!(
            (&s["done"], &s["offered"], &s["given_up"]),
            (&json!(20), &json!(22), &json!(2))
        );
        assert_eq!(
            (&s["runs_per_s"], &s["process_cpu_ms_per_run"]),
            (&json!(10.0), &json!(5.0))
        );
        assert_eq!(s["process_cpu_pct_of_a_core"], 5.0);
        assert!(s["machine"].is_null());
    }
}
