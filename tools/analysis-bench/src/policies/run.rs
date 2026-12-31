//! The measuring half of `analysis-bench policies`: everything that runs the detector.

use super::agree::Agreement;
use super::coco::{self, Numbering, Scored};
use super::{Found, LOAD, Options, spread, watch};
use crate::cases::detect::ThroughputCase;
use crate::cases::images;
use anyhow::{Context, Result, anyhow, ensure};
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Mutex, PoisonError, atomic};
use std::thread;
use std::time::Instant;
use sw_vision::{ClassMap, CoreMlDetector, Detector, Picture};

/// Threads turning JPEGs into pictures, and pictures waiting for each detector.
const READERS: usize = 4;
const WAITING: usize = 8;
/// Pictures the reference policy sees a second time, to show how far it differs from itself.
const AGAIN: usize = 500;

/// One policy's detections, by the picture's place in the list.
type Detections = Vec<Vec<Found>>;
/// Each picture's width and height in pixels, as the detector saw it.
type Sizes = Vec<(f64, f64)>;

/// Runs every labelled picture through each policy, then scores and compares them.
pub fn accuracy(options: &Options, family: &str, classes: &ClassMap) -> Result<Value> {
    let mut truth = coco::read(&options.annotations)?;
    let numbering = Numbering::of(family, &truth)?;
    truth.images.truncate(options.count);
    ensure!(!truth.images.is_empty(), "the label file lists no pictures");
    let started = Instant::now();
    // Each policy, and the reference once more.
    let lanes: Vec<(String, usize)> = options
        .policies
        .iter()
        .map(|p| (p.clone(), usize::MAX))
        .chain([(options.reference.clone(), AGAIN)])
        .collect();
    let (sizes, mut found) = detect_all(options, &truth, &numbering, &lanes)?;
    let again = found.pop().unwrap_or_default();
    let used: BTreeSet<u32> = (0..1000)
        .filter(|&l| classes.map(l).is_some())
        .filter_map(|l| numbering.category(l))
        .collect();
    let reference = options
        .policies
        .iter()
        .position(|p| *p == options.reference)
        .context("the reference was not measured")?;
    let mut policies = Map::new();
    for (policy, mine) in options.policies.iter().zip(&found) {
        let pictures: HashMap<u64, Scored<'_>> = truth
            .images
            .iter()
            .zip(&sizes)
            .zip(mine)
            .map(|((image, &size), found)| (image.id, Scored { size, found }))
            .collect();
        let boxes: usize = mine.iter().map(Vec::len).sum();
        policies.insert(
            policy.clone(),
            json!({
                "detections": boxes,
                "precision": coco::precision(&truth, &pictures, &used),
                "agreement": agreement(mine, &found[reference], &used),
            }),
        );
    }
    if let Some(file) = &options.detections {
        let of = |mine: &Detections| -> Vec<Vec<[f64; 6]>> {
            let row = |f: &Found| {
                let [l, t, r, b] = f.corners;
                [l, t, r, b, f.score, f64::from(f.label)]
            };
            mine.iter().map(|p| p.iter().map(row).collect()).collect()
        };
        let by_policy: Map<String, Value> = options
            .policies
            .iter()
            .zip(&found)
            .map(|(p, mine)| (p.clone(), json!(of(mine))))
            .collect();
        let ids: Vec<u64> = truth.images.iter().map(|i| i.id).collect();
        let dump = json!({"images": ids, "sizes": sizes, "server_categories": used, "policies": by_policy});
        std::fs::write(file, dump.to_string()).context("cannot write the detections")?;
    }
    Ok(json!({
        "pictures": truth.images.len(),
        "seconds": started.elapsed().as_secs_f64(),
        "server_categories": used,
        "policies": policies,
        "reference_again": {"pictures": again.len(), "agreement": agreement(&again, &found[reference], &used)},
    }))
}

fn agreement(mine: &Detections, reference: &Detections, used: &BTreeSet<u32>) -> Value {
    let (mut every, mut server) = (Agreement::default(), Agreement::default());
    for (a, b) in mine.iter().zip(reference) {
        every.add(a, b, None);
        server.add(a, b, Some(used));
    }
    // Beside the paired comparison, which starts at 0.13: pictures whose detections, all of them, are the same to the bit.
    let same = mine.iter().zip(reference).filter(|(a, b)| a == b).count();
    json!({"identical_pictures": same, "all_classes": every.summary(), "server_classes": server.summary()})
}

/// Reads the pictures once and gives each to every lane's detector; returns the pictures' sizes and each lane's
/// detections. The lanes run side by side, which changes how long a run takes but not what it finds.
fn detect_all(
    options: &Options,
    truth: &coco::Truth,
    numbering: &Numbering,
    lanes: &[(String, usize)],
) -> Result<(Sizes, Vec<Detections>)> {
    let total = truth.images.len();
    let mut detectors = Vec::new();
    for (policy, _) in lanes {
        detectors.push(CoreMlDetector::load(&options.model, policy)?);
    }
    let sizes = Mutex::new(vec![(0.0, 0.0); total]);
    let next = atomic::AtomicUsize::new(0);
    let found = thread::scope(|scope| -> Result<Vec<Detections>> {
        let (senders, workers): (Vec<SyncSender<_>>, Vec<_>) = detectors
            .into_iter()
            .zip(lanes)
            .map(|(detector, (_, most))| {
                let (send, receive) = sync_channel(WAITING);
                let most = (*most).min(total);
                (
                    send,
                    scope.spawn(move || lane(detector, &receive, numbering, most)),
                )
            })
            .unzip();
        let readers: Vec<_> = (0..READERS)
            .map(|_| {
                let (senders, sizes, next) = (senders.clone(), &sizes, &next);
                scope.spawn(move || -> Result<()> {
                    loop {
                        let n = next.fetch_add(1, atomic::Ordering::Relaxed);
                        let Some(image) = truth.images.get(n) else {
                            return Ok(());
                        };
                        let picture = images::whole(&options.pictures.join(&image.file_name))
                            .with_context(|| format!("picture {}", image.file_name))?;
                        let size = (f64::from(picture.width()), f64::from(picture.height()));
                        sizes.lock().unwrap_or_else(PoisonError::into_inner)[n] = size;
                        for (send, (_, most)) in senders.iter().zip(lanes) {
                            if n < *most {
                                send.send((n, picture.clone()))
                                    .map_err(|_| anyhow!("a detector stopped"))?;
                            }
                        }
                    }
                })
            })
            .collect();
        drop(senders);
        let read: Vec<Result<()>> = readers
            .into_iter()
            .map(|r| r.join().map_err(|_| anyhow!("a reader panicked"))?)
            .collect();
        let found: Result<Vec<Detections>> = workers
            .into_iter()
            .map(|w| w.join().map_err(|_| anyhow!("a detector panicked"))?)
            .collect();
        // A detector's own error says more than its reader's "stopped".
        let found = found?;
        read.into_iter().collect::<Result<()>>()?;
        Ok(found)
    })?;
    Ok((
        sizes.into_inner().unwrap_or_else(PoisonError::into_inner),
        found,
    ))
}

fn lane(
    mut detector: CoreMlDetector,
    pictures: &Receiver<(usize, Picture)>,
    numbering: &Numbering,
    total: usize,
) -> Result<Detections> {
    let mut out = vec![Vec::new(); total];
    for (n, picture) in pictures {
        out[n] = detector
            .detect(&picture)?
            .iter()
            .map(|d| Found::new(d, numbering))
            .collect::<Result<_>>()?;
    }
    Ok(out)
}

/// Two loads in this process, in milliseconds: package check, Core ML load and first prediction.
pub fn load_times(package: &Path, policy: &str) -> Result<Vec<f64>> {
    (0..2)
        .map(|_| {
            Ok(CoreMlDetector::load(package, policy)?
                .load_time()
                .as_secs_f64()
                * 1000.0)
        })
        .collect()
}

/// Times each policy's load as a program that has never loaded the model, and again as one that has.
///
/// Core ML keeps what it compiled for a program in `~/Library/Caches/<program's name>`, so a copy of this binary under
/// a new name starts with nothing. The copy's cache is removed afterwards.
pub fn loads(options: &Options) -> Result<Value> {
    let scratch = tempfile::tempdir().context("no temporary folder")?;
    let caches = std::env::var_os("HOME")
        .map(|h| Path::new(&h).join("Library/Caches"))
        .context("HOME is not set")?;
    let mut out = Map::new();
    for policy in &options.policies {
        let name = format!("spywake-policy-load-{}-{policy}", std::process::id());
        let program = scratch.path().join(&name);
        std::fs::copy(std::env::current_exe()?, &program).context("cannot copy the binary")?;
        let cache = caches.join(&name);
        ensure!(!cache.exists(), "a cache named {name} is already there");
        let run = || -> Result<Vec<f64>> {
            let done = Command::new(&program)
                .arg(LOAD)
                .arg(&options.model)
                .arg(policy)
                .stderr(Stdio::null())
                .output()
                .context("cannot start the load process")?;
            ensure!(done.status.success(), "loading for {policy} failed");
            Ok(serde_json::from_slice(&done.stdout)?)
        };
        let times = run().and_then(|first| Ok((first, run()?)));
        let kept = cache.exists();
        if kept {
            std::fs::remove_dir_all(&cache).context("cannot remove the load test's own cache")?;
        }
        let (first, later) = times?;
        out.insert(
            policy.clone(),
            json!({"never_loaded_ms": first.first(), "loaded_before_ms": later.first(), "again_in_process_ms": later.last(), "core_ml_kept_a_cache": kept}),
        );
    }
    Ok(Value::Object(out))
}

/// One policy's timed runs so far, with one detector or two.
#[derive(Default)]
struct Timed {
    times: Vec<f64>,
    rounds: Vec<Value>,
    runs: f64,
    seconds: f64,
    cpu: f64,
    /// The machine, one entry a round.
    machine: Vec<watch::Pair>,
}

/// Times every policy in turn, round after round.
pub fn speed(options: &Options) -> Result<Value> {
    let paths = images::list(&options.pictures, crate::cases::IMAGES)?;
    let pictures = images::pictures(&paths)?;
    let mut timed: Vec<Vec<Timed>> = options
        .policies
        .iter()
        .map(|_| options.detectors.iter().map(|_| Timed::default()).collect())
        .collect();
    for round in 0..options.rounds {
        // Each round starts one policy later, so none is always first.
        for n in 0..options.policies.len() {
            let at = (n + round) % options.policies.len();
            for (kept, &in_flight) in timed[at].iter_mut().zip(&options.detectors) {
                let mut case = ThroughputCase::prepare(
                    &options.model,
                    &options.policies[at],
                    in_flight,
                    pictures.clone(),
                )?;
                // The load and warm-up just done must not count as the machine's idle load.
                thread::sleep(watch::SETTLE);
                let ((times, measured), machine) =
                    watch::beside_idle(options.macmon.as_deref(), options.idle, || {
                        case.timed(options.seconds)
                    })?;
                let mut line = spread(&times);
                line["round"] = json!(round + 1);
                line["uptime"] = json!(crate::system::uptime());
                kept.rounds.push(line);
                kept.runs += times.len() as f64;
                kept.seconds += measured.measured_s;
                kept.cpu += measured.process_cpu_pct * measured.measured_s;
                kept.times.extend(times);
                kept.machine.extend(machine);
            }
        }
    }
    let mut out = Map::new();
    for (policy, timed) in options.policies.iter().zip(timed) {
        let by_count: Map<String, Value> = (options.detectors.iter())
            .zip(timed)
            .map(|(&n, timed)| (super::detectors_name(n), timed.summary()))
            .collect();
        out.insert(policy.clone(), by_count.into());
    }
    Ok(
        json!({"seconds_per_run": options.seconds, "idle_seconds": options.idle.as_secs_f64(), "rounds": options.rounds, "pictures": pictures.len(),
        "picture_size": [640, 360], "batch": 1, "nice": 15, "policies": out}),
    )
}

impl Timed {
    fn summary(self) -> Value {
        let per_s = self.runs / self.seconds.max(f64::EPSILON);
        let mut out = json!({
            "ms": spread(&self.times),
            "runs_per_s": per_s,
            "process_cpu_pct_of_a_core": self.cpu / self.seconds.max(f64::EPSILON),
            "process_cpu_ms_per_run": 10.0 * self.cpu / self.runs.max(1.0),
            "rounds": self.rounds,
        });
        if let Some(machine) = watch::summary(&self.machine, per_s) {
            out["machine"] = machine;
        }
        out
    }
}
