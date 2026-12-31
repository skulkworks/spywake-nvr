//! Loading a package beside the running one before the cameras move to it.
//!
//! When another package of the model in use is to run (a newer version, or the one for the Neural Engine where the plain
//! one stands in), it is loaded and given one picture on a thread of its own while the cameras go on with the one they
//! have. They move only to one that managed that. One that didn't is left alone until the server starts again.
use super::ModelKey;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use sw_analysis::runtime::DetectorFactory;
use sw_vision::VisionError;

/// How long the server's stop waits for a load under way.
const STOP_WAIT: Duration = Duration::from_secs(1);

struct Running {
    model: ModelKey,
    handle: JoinHandle<Result<(), VisionError>>,
}

/// The packages tried, and the one being tried.
#[derive(Default)]
pub(super) struct Trial {
    wanted: Option<(ModelKey, DetectorFactory)>,
    running: Option<Running>,
    loaded: Vec<ModelKey>,
    failed: Vec<ModelKey>,
}

impl Trial {
    /// Whether `model` was tried and ran.
    pub fn loaded(&self, model: &ModelKey) -> bool {
        self.loaded.contains(model)
    }

    /// Whether `model` was tried and did not run.
    pub fn failed(&self, model: &ModelKey) -> bool {
        self.failed.contains(model)
    }

    /// The package to try next, if any; one being tried is not interrupted.
    pub fn want(&mut self, wanted: Option<(ModelKey, DetectorFactory)>) {
        self.wanted = wanted;
    }

    /// Whether a package is being tried or is to be.
    pub fn busy(&self) -> bool {
        self.wanted.is_some() || self.running()
    }

    /// Whether a package is being tried now.
    pub fn running(&self) -> bool {
        self.running.is_some()
    }

    /// Each turn of the analysis thread: collects a finished trial and, if it `may_start` one, starts the next. Returns
    /// whether one finished, well or not.
    pub fn tick(&mut self, may_start: bool) -> bool {
        let done = self.running.take_if(|r| r.handle.is_finished());
        let finished = done.is_some();
        if let Some(Running { model, handle }) = done {
            let result = handle.join().unwrap_or_else(|_| {
                Err(VisionError::NotLoaded(
                    "loading it failed unexpectedly".into(),
                ))
            });
            self.record(model, result);
        }
        if self.running.is_none()
            && may_start
            && let Some((model, load)) = self.wanted.take()
            && !self.loaded(&model)
            && !self.failed(&model)
        {
            let spawned = std::thread::Builder::new()
                .name("model trial".into())
                .spawn(move || try_out(&load));
            match spawned {
                Ok(handle) => self.running = Some(Running { model, handle }),
                Err(error) => {
                    self.record(model, Err(VisionError::NotLoaded(error.to_string())));
                    return true;
                }
            }
        }
        finished
    }

    fn record(&mut self, model: ModelKey, result: Result<(), VisionError>) {
        match result {
            Ok(()) => self.loaded.push(model),
            Err(error) => {
                eprintln!(
                    "model {} does not run and is not used: {error}; it is tried again when the server starts again",
                    model.key
                );
                self.failed.push(model);
            }
        }
    }

    /// At the server's stop: gives a load under way [`STOP_WAIT`] to end, which nothing can interrupt.
    pub fn stop(&mut self) {
        self.wanted = None;
        let Some(running) = self.running.take() else {
            return;
        };
        let until = Instant::now() + STOP_WAIT;
        while !running.handle.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Loads a detector and gives it a grey picture.
fn try_out(load: &DetectorFactory) -> Result<(), VisionError> {
    let mut loaded = load()?;
    loaded.detector.detect(&super::capacity::grey()?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use sw_analysis::runtime::LoadedDetector;
    use sw_vision::fake::FakeDetector;

    fn key(name: &str) -> ModelKey {
        ModelKey {
            key: name.into(),
            sha256: name.into(),
            compute: "gpu".into(),
        }
    }

    /// A detector that loads or not, and then detects or not.
    fn detector(loads: bool, detects: bool) -> DetectorFactory {
        let bad = |what: &str| VisionError::NotLoaded(what.into());
        Arc::new(move || {
            if !loads {
                return Err(bad("no load"));
            }
            Ok(LoadedDetector {
                detector: Box::new(FakeDetector::new(Box::new(move |_| {
                    if detects {
                        Ok(vec![])
                    } else {
                        Err(bad("no detection"))
                    }
                }))),
                classes: sw_vision::ClassMap::from_toml("[labels]\n1 = 1\n")?,
            })
        })
    }

    fn finish(trial: &mut Trial) {
        let until = Instant::now() + Duration::from_secs(20);
        while !trial.tick(true) {
            assert!(Instant::now() < until, "still loading");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_package_is_good_once_it_loaded_and_looked_at_a_picture() {
        let mut trial = Trial::default();
        for (name, loads, detects) in [
            ("good", true, true),
            ("no load", false, true),
            ("no detection", true, false),
        ] {
            trial.want(Some((key(name), detector(loads, detects))));
            assert!(trial.busy() && !trial.running());
            finish(&mut trial);
            assert!(!trial.busy());
            let good = loads && detects;
            let found = (trial.loaded(&key(name)), trial.failed(&key(name)));
            assert_eq!(found, (good, !good), "{name}");
        }
    }

    #[test]
    fn a_trial_waits_for_its_turn_and_a_package_is_tried_once() {
        let mut trial = Trial::default();
        trial.want(Some((key("m"), detector(false, false))));
        assert!(!trial.tick(false) && !trial.running() && trial.busy());
        finish(&mut trial);
        // Asked for again by a pass that ran meanwhile.
        trial.want(Some((key("m"), detector(true, true))));
        assert!(!trial.tick(true) && !trial.busy());
        assert!(trial.failed(&key("m")) && !trial.loaded(&key("m")));
        // No longer wanted before it began.
        trial.want(Some((key("n"), detector(true, true))));
        trial.want(None);
        assert!(!trial.tick(true) && !trial.busy());
    }
}
