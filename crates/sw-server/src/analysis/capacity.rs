//! How many detections a second this Mac's Neural Engine manages with a model, or on Linux the graphics card or the
//! processor the detector runs on, timed once and kept.
//!
//! It chooses nothing. It says whether the cameras could ask for more than that, which is then known before they do. The server slows the cameras down by what really happens ([`sw_cadence::Pace`]), not by this.
//!
//! The figures are in `<data>/models/.capacity.json` and stand until the package, the chip or the macOS build changes (on
//! Linux: what the detector runs on, or the kernel). The file can be deleted at any time: the model is then timed again.
use super::models::Installed;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use sw_analysis::runtime::DetectorFactory;
use sw_vision::{Picture, VisionError};

/// The most of the detections in a timing that may be the cameras' own. They run on detectors besides the two timed, which
/// gets more out of a busy engine than the server will.
const CAMERAS_SHARE: f64 = 0.2;
/// How long after a timing the cameras were too busy for it is tried again.
const AGAIN: Duration = Duration::from_secs(600);
/// How long the detectors are timed.
const TIMED: Duration = Duration::from_secs(2);
/// Detections before the clock starts.
const WARM_UP: usize = 3;
/// The most a busy camera asks for: one detection every 100 ms.
const BUSY_CAMERA_PER_S: f64 = 10.0;
/// What is enough: this many times what every camera would ask for if all were busy at once.
const MARGIN: f64 = 1.25;
/// How long the server's stop waits for a timing under way.
const STOP_WAIT: Duration = Duration::from_secs(1);

/// What this machine manages with one package.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Capacity {
    /// Detections a second, flat out.
    pub per_s: f64,
}

impl Capacity {
    /// Whether it covers `cameras` busy at once with a quarter to spare: `per_s >= 1.25 x 10 x cameras`.
    pub fn enough_for(&self, cameras: usize) -> bool {
        self.per_s >= MARGIN * busiest_per_s(cameras)
    }
}

/// Detections a second `cameras` ask for if all are busy at once.
pub fn busiest_per_s(cameras: usize) -> f64 {
    BUSY_CAMERA_PER_S * cameras as f64
}

/// What a timing holds for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Key {
    package_sha256: String,
    /// On Linux the name of the card or processor the detector runs on.
    chip: String,
    /// On Linux the kernel's release.
    macos_build: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Kept {
    #[serde(flatten)]
    key: Key,
    #[serde(flatten)]
    capacity: Capacity,
}

struct Running {
    key: Key,
    model: String,
    /// Set when it is to end early, and its figure is then not used.
    stop: Arc<AtomicBool>,
    /// `None`: the cameras were too busy to tell.
    handle: JoinHandle<Result<Option<Capacity>>>,
}

/// Times models in the background and keeps what it found.
pub struct Timer {
    file: PathBuf,
    /// This Mac's chip and macOS build; `None` when they can't be read, and then nothing is timed. On Linux known once a
    /// detector is loaded ([`Self::runs_on`]).
    machine: Option<(String, String)>,
    kept: Vec<Kept>,
    running: Option<Running>,
    /// Packages whose timing failed: not tried again until the server restarts.
    failed: BTreeSet<String>,
    /// No timing before this.
    not_before: Option<Instant>,
}

impl Timer {
    /// The timer of the server with data directory `data`, with what earlier runs found.
    pub fn new(data: &Path) -> Timer {
        Timer::on(data, machine())
    }

    fn on(data: &Path, machine: Option<(String, String)>) -> Timer {
        let file = data.join("models/.capacity.json");
        // Missing, or not readable as this version's: timed again.
        let kept = std::fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Timer {
            file,
            machine,
            kept,
            running: None,
            failed: BTreeSet::new(),
            not_before: None,
        }
    }

    /// On Linux: the name of what the running detector runs on, `None` while none runs.
    pub fn runs_on(&mut self, name: Option<String>) {
        if name.as_ref() != self.machine.as_ref().map(|(chip, _)| chip) {
            let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
            self.machine = name.map(|name| (name, kernel.trim().to_owned()));
        }
    }

    /// What is timed, for the log.
    pub fn engine(&self) -> String {
        match &self.machine {
            Some((name, _)) if cfg!(target_os = "linux") => format!("the {name}"),
            _ => "this Mac's Neural Engine".to_owned(),
        }
    }

    fn key(&self, package: &Installed) -> Option<Key> {
        let (chip, macos_build) = self.machine.clone()?;
        Some(Key {
            package_sha256: package.model.package_sha256.clone(),
            chip,
            macos_build,
        })
    }

    /// What was found for `package` on this machine as it is now.
    pub fn of(&self, package: &Installed) -> Option<Capacity> {
        let key = self.key(package)?;
        self.kept.iter().find(|k| k.key == key).map(|k| k.capacity)
    }

    /// Whether a timing is under way, or told to end and not yet done with the engine.
    pub fn timing(&self) -> bool {
        self.running.is_some()
    }

    /// Whether `package` has still to be timed and can be now.
    pub fn wants(&self, package: &Installed) -> bool {
        self.running.is_none()
            && self.machine.is_some()
            && self.not_before.is_none_or(|t| Instant::now() >= t)
            && !self.failed.contains(&package.model.package_sha256)
            && self.of(package).is_none()
    }

    /// Whether to start on `package` now. Not while the cameras are `slowed` down: the figure would say what is known, that
    /// the detector can't keep up, and the timing would only take it from them for seconds, every [`AGAIN`].
    pub fn may_start(&self, package: &Installed, slowed: bool) -> bool {
        !slowed && self.wants(package)
    }

    /// Starts timing `package` with `detectors` detectors from `load`. `others` counts the detections the cameras are given
    /// meanwhile, which the engine manages besides.
    pub fn start(
        &mut self,
        package: &Installed,
        detectors: usize,
        load: DetectorFactory,
        others: impl Fn() -> u64 + Send + 'static,
    ) {
        let Some(key) = self.key(package) else { return };
        let stop = Arc::new(AtomicBool::new(false));
        let told = stop.clone();
        let spawned = std::thread::Builder::new()
            .name("model timing".into())
            .spawn(move || measure(&load, detectors, &others, TIMED, &told));
        match spawned {
            Ok(handle) => {
                self.running = Some(Running {
                    key,
                    model: package.key(),
                    stop,
                    handle,
                });
            }
            Err(error) => self.gave_up(&key, &package.key(), &error),
        }
    }

    /// Ends a timing under way unless it is of `running`, the package the cameras' detectors run on the Neural Engine. What
    /// the cameras were given meanwhile would then be another package's or the GPU's.
    pub fn only(&mut self, running: Option<&Installed>) {
        let stands =
            |r: &Running| running.is_some_and(|p| p.model.package_sha256 == r.key.package_sha256);
        if let Some(other) = self.running.as_mut().filter(|r| !stands(r)) {
            // It ends within a detection or a load, and [`Self::tick`] collects it. Nothing else is timed or tried before.
            other.stop.store(true, Ordering::Release);
        }
    }

    fn gave_up(&mut self, key: &Key, model: &str, why: &dyn std::fmt::Display) {
        eprintln!("model {model} could not be timed: {why}");
        self.failed.insert(key.package_sha256.clone());
    }

    /// Collects a finished timing; returns whether one finished, well or not.
    pub fn tick(&mut self) -> bool {
        if !self
            .running
            .as_ref()
            .is_some_and(|r| r.handle.is_finished())
        {
            return false;
        }
        let Some(done) = self.running.take() else {
            return false;
        };
        if done.stop.load(Ordering::Acquire) {
            return true;
        }
        let result = done
            .handle
            .join()
            .unwrap_or_else(|_| Err(anyhow::anyhow!("the timing failed unexpectedly")));
        match result {
            Ok(None) => self.not_before = Some(Instant::now() + AGAIN),
            Ok(Some(capacity)) => {
                eprintln!(
                    "model {} manages {:.0} detections a second on {}",
                    done.model,
                    capacity.per_s,
                    self.engine()
                );
                // One figure a package: another chip's or macOS build's no longer holds.
                self.kept
                    .retain(|k| k.key.package_sha256 != done.key.package_sha256);
                self.kept.push(Kept {
                    key: done.key,
                    capacity,
                });
                if let Err(error) = self.save() {
                    eprintln!("a model's timing was not kept: {error:#}");
                }
            }
            Err(error) => self.gave_up(&done.key, &done.model, &error),
        }
        true
    }

    /// Written beside the packages, whole or not at all.
    fn save(&self) -> Result<()> {
        let dir = self.file.parent().context("no models directory")?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer_pretty(&mut file, &self.kept)?;
        file.persist(&self.file)?;
        Ok(())
    }

    /// At the server's stop: ends a timing under way, waiting up to [`STOP_WAIT`] for it.
    pub fn stop(&mut self) {
        let Some(running) = self.running.take() else {
            return;
        };
        running.stop.store(true, Ordering::Release);
        let until = Instant::now() + STOP_WAIT;
        while !running.handle.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// A grey picture, for a detector to look at.
pub fn grey() -> Result<Picture, VisionError> {
    let (w, h) = (640u16, 360u16);
    let pixels = usize::from(w) * usize::from(h);
    Picture::from_nv12(
        0,
        0,
        w,
        h,
        16.0 / 9.0,
        vec![128; pixels],
        vec![128; pixels / 2],
    )
}

/// Times `count` detectors from `load` for `timed`; `None` when too much of what was done meanwhile was the cameras'.
fn measure(
    load: &DetectorFactory,
    count: usize,
    others: &dyn Fn() -> u64,
    timed: Duration,
    stop: &AtomicBool,
) -> Result<Option<Capacity>> {
    // What is in the picture makes no difference to the time.
    let grey = grey()?;
    let mut detectors = vec![];
    for _ in 0..count {
        ensure!(!stop.load(Ordering::Acquire), "the server is stopping");
        let mut loaded = load()?;
        for _ in 0..WARM_UP {
            loaded.detector.detect(&grey)?;
        }
        detectors.push(loaded);
    }
    let (before, start) = (others(), Instant::now());
    let done: Result<Vec<u64>> = std::thread::scope(|scope| {
        let workers: Vec<_> = detectors
            .iter_mut()
            .map(|loaded| {
                let grey = &grey;
                scope.spawn(move || -> Result<u64> {
                    let mut runs = 0;
                    while start.elapsed() < timed && !stop.load(Ordering::Acquire) {
                        loaded.detector.detect(grey)?;
                        runs += 1;
                    }
                    Ok(runs)
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|w| {
                w.join()
                    .map_err(|_| anyhow::anyhow!("a detector panicked"))?
            })
            .collect()
    });
    let cameras = others().saturating_sub(before);
    let runs = done?.iter().sum::<u64>() + cameras;
    let took = start.elapsed().as_secs_f64();
    ensure!(!stop.load(Ordering::Acquire), "the server is stopping");
    ensure!(runs > 0, "nothing ran");
    if cameras as f64 > CAMERAS_SHARE * runs as f64 {
        return Ok(None);
    }
    Ok(Some(Capacity {
        per_s: runs as f64 / took,
    }))
}

/// This Mac's chip and macOS build.
#[cfg(target_os = "macos")]
fn machine() -> Option<(String, String)> {
    let read = |name| crate::model_pull::pull::sysctl_text(name);
    Some((read(c"machdep.cpu.brand_string")?, read(c"kern.osversion")?))
}

#[cfg(not(target_os = "macos"))]
fn machine() -> Option<(String, String)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Condvar, Mutex};
    use sw_analysis::runtime::LoadedDetector;
    use sw_vision::fake::FakeDetector;

    /// So many Neural Engines, each one detection at a time.
    struct Engines(Mutex<usize>, Condvar);

    /// Detectors that need an engine for 10 ms a detection and nothing else.
    fn machine_with(engines: usize) -> DetectorFactory {
        let engines = Arc::new(Engines(Mutex::new(engines), Condvar::new()));
        Arc::new(move || {
            let engines = engines.clone();
            let detector = FakeDetector::new(Box::new(move |_| {
                let mut free = engines
                    .1
                    .wait_while(engines.0.lock().unwrap(), |free| *free == 0)
                    .unwrap();
                *free -= 1;
                drop(free);
                std::thread::sleep(Duration::from_millis(10));
                *engines.0.lock().unwrap() += 1;
                engines.1.notify_one();
                Ok(vec![])
            }));
            Ok(LoadedDetector {
                detector: Box::new(detector),
                classes: sw_vision::ClassMap::from_toml("[labels]\n1 = 1\n")?,
            })
        })
    }

    fn package(sha: &str) -> Installed {
        Installed {
            model: sw_api::InstalledModel {
                name: "m-ane".into(),
                version: "1".into(),
                family: "fake".into(),
                input: sw_api::Uint::try_from(512).unwrap(),
                licence: "MIT".into(),
                package_sha256: sha.into(),
                model: Some("m".into()),
            },
            dir: None,
            compute: vec!["ane".into()],
            checkpoint_sha256: "0".repeat(64),
        }
    }

    const BRIEF: Duration = Duration::from_millis(400);

    /// [`measure`] of two detectors on a machine with `engines`, with `others` for the cameras.
    fn timed(engines: usize, others: &dyn Fn() -> u64) -> Option<Capacity> {
        let go = AtomicBool::new(false);
        measure(&machine_with(engines), 2, others, BRIEF, &go).unwrap()
    }

    #[test]
    fn two_detectors_fill_one_engine_and_use_a_second() {
        // Never over what the engine can do; how far under depends on how busy this Mac is.
        let one = timed(1, &|| 0).unwrap();
        assert!(one.per_s <= 105.0, "{one:?}");
        let two = timed(2, &|| 0).unwrap();
        assert!(two.per_s > 1.3 * one.per_s, "{two:?}, {one:?}");
    }

    #[test]
    fn what_the_cameras_had_meanwhile_counts_while_it_is_little() {
        let given = std::sync::atomic::AtomicU64::new(0);
        let alone = timed(1, &|| 0).unwrap();
        // One for the whole timing, then most of what was done.
        let few = timed(1, &|| given.fetch_add(1, Ordering::Relaxed)).unwrap();
        assert!(few.per_s <= alone.per_s * 2.0);
        assert_eq!(timed(1, &|| given.fetch_add(1000, Ordering::Relaxed)), None);
    }

    #[test]
    fn a_timing_of_what_the_cameras_no_longer_run_is_dropped() {
        let data = tempfile::tempdir().unwrap();
        std::fs::create_dir(data.path().join("models")).unwrap();
        let mut timer = Timer::on(data.path(), Some(("M4".into(), "26A1".into())));
        let (a, b) = (package("a"), package("b"));
        timer.start(&a, 2, machine_with(1), || 0);
        timer.only(Some(&a));
        assert!(timer.timing());
        // The GPU was chosen, or another model.
        for now in [None, Some(&b)] {
            timer.only(now);
            // Until it has ended nothing else may start, not even for the same package chosen again.
            timer.only(Some(&a));
            assert!(timer.timing() && !timer.wants(&a) && !timer.wants(&b));
            let until = Instant::now() + Duration::from_secs(30);
            while !timer.tick() {
                assert!(timer.timing() && Instant::now() < until);
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(!timer.timing());
            assert_eq!(timer.of(&a), None);
            // Not a failure: it is timed when it runs again.
            assert!(timer.wants(&a));
            timer.start(&a, 2, machine_with(1), || 0);
        }
        timer.stop();
    }

    #[test]
    fn a_timing_the_cameras_were_too_busy_for_waits_its_turn() {
        let data = tempfile::tempdir().unwrap();
        let mut timer = Timer::on(data.path(), Some(("M4".into(), "26A1".into())));
        let given = std::sync::atomic::AtomicU64::new(0);
        timer.start(&package("a"), 2, machine_with(1), move || {
            given.fetch_add(100_000, Ordering::Relaxed)
        });
        let until = Instant::now() + Duration::from_secs(30);
        while !timer.tick() {
            assert!(Instant::now() < until, "still timing");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(timer.of(&package("a")), None);
        assert!(!timer.wants(&package("a")));
        timer.not_before = Some(Instant::now());
        assert!(timer.may_start(&package("a"), false));
        assert!(!timer.may_start(&package("a"), true), "slowed down");
    }

    #[test]
    fn enough_is_an_exact_quarter_over_every_camera_busy() {
        let manages = |per_s| Capacity { per_s };
        assert!(manages(50.0).enough_for(4));
        assert!(!manages(49.999).enough_for(4));
        assert!(manages(0.0).enough_for(0));
    }

    #[test]
    fn a_timing_is_kept_until_the_package_chip_or_macos_changes() {
        let data = tempfile::tempdir().unwrap();
        std::fs::create_dir(data.path().join("models")).unwrap();
        let on =
            |chip: &str, build: &str| Timer::on(data.path(), Some((chip.into(), build.into())));
        let mut timer = on("M4", "26A1");
        let model = package("a");
        assert!(timer.wants(&model));
        timer.start(&model, 2, machine_with(1), || 0);
        assert!(timer.timing() && !timer.wants(&model));
        let until = Instant::now() + Duration::from_secs(30);
        while !timer.tick() {
            assert!(Instant::now() < until, "still timing");
            std::thread::sleep(Duration::from_millis(20));
        }
        let found = timer.of(&model).unwrap();
        assert!(!timer.wants(&model));
        // The next start reads it; anything changed is timed again.
        assert_eq!(on("M4", "26A1").of(&model), Some(found));
        assert!(on("M4", "26A2").wants(&model));
        assert!(on("M5", "26A1").wants(&model));
        assert!(on("M4", "26A1").wants(&package("b")));
        // Unreadable is as good as missing, and a machine that can't be told is never timed.
        std::fs::write(data.path().join("models/.capacity.json"), "{").unwrap();
        assert!(on("M4", "26A1").wants(&model));
        assert!(!Timer::on(data.path(), None).wants(&model));
    }

    #[test]
    fn a_model_that_does_not_load_is_not_tried_again_and_a_stop_is_prompt() {
        let data = tempfile::tempdir().unwrap();
        let mut timer = Timer::on(data.path(), Some(("M4".into(), "26A1".into())));
        let broken: DetectorFactory =
            Arc::new(|| Err(sw_vision::VisionError::NotLoaded("broken".into())));
        timer.start(&package("a"), 2, broken, || 0);
        while !timer.tick() {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!timer.wants(&package("a")));
        assert_eq!(timer.of(&package("a")), None);
        timer.start(&package("b"), 2, machine_with(1), || 0);
        let started = Instant::now();
        timer.stop();
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(!timer.timing());
    }
}
