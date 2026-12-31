//! The server's own pull of its effective model ("When" and "Meanwhile"): when the
//! effective model (`detector.model`, or the catalogue's default for this platform when that is null) is not installed
//! and the catalogue holds it, the analysis thread pulls it on a thread of its own, through the same
//! [`crate::model_pull::pull::pull`] the command line uses, and scans the models again once it is installed.
//!
//! Recording is untouched. While the pull runs, every analysed camera reports `starting` with `model` null; after a
//! failure, `failed` with `model` null, and each failure is logged with its reason. When the pull is tried again goes by
//! its kind ([`Kind`]): a broken or impossible transfer after 1 minute, the wait doubling to 1 hour; a download the pins
//! or checks refused after 6 hours (the host's archive is not the catalogue's, and asking every minute would not change
//! that); a package this binary or macOS cannot use only once the configuration changes or the server starts again.
//!
//! A finished pull of a model no longer wanted wakes a pass at once, whatever its outcome, so the model wanted now is
//! pulled without waiting for another change; so does a stopped pull of a model wanted again meanwhile. A change of
//! the wanted model tells the old transfer to stop, keeping its part file to resume if that model is wanted again in
//! this run, and the server's stop does the same, waiting up to 1 s for it; the next start's clean-up removes what a
//! stopped pull left. A pull waiting for another's lock on its package stops too.
//!
//! With nothing missing, the same pull gets a package that would run instead of the ones here: a newer version the
//! catalogue's default names, or the model's package for the Neural Engine where the settings and the machine want it
//! ([`ServerPull::neural_of`]). The cameras go on with the package they have, so their health says nothing
//! of it, whatever becomes of it; the log does.
//!
//! Search in words has a pull of its own ([`ServerPull::for_search`]). No camera waits for that model, and it may be in
//! this server's catalogue before it is published: then the log says so once, and the host is asked again every 6 hours.
use super::models::Installed;
use crate::model_pull::Pulling;
use crate::model_pull::pull::{Kind, PullError, Pulled};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use sw_api::AnalysisHealth;

/// The first wait after a failed transfer; a test build may shorten it with `SW_TEST_MODELS_RETRY_MS`.
const FIRST_WAIT: Duration = Duration::from_secs(60);
/// The longest wait between tries of a failed transfer.
const LONGEST_WAIT: Duration = Duration::from_secs(3600);
/// The wait after a download the pins or checks refused.
const REFUSED_WAIT: Duration = Duration::from_secs(6 * 3600);
/// How long the server's stop waits for a running pull to end.
const STOP_WAIT: Duration = Duration::from_secs(1);

/// What every analysed camera reports while the effective model is pulled, or after a pull failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullHealth {
    /// The last pull failed and waits to be tried again.
    pub failed: bool,
    /// When this state began.
    pub since_us: i64,
    /// The cameras whose analysis is on.
    pub cameras: BTreeSet<String>,
}

/// The pull's health, shared with the engine's handle.
pub type SharedPullHealth = Arc<Mutex<Option<PullHealth>>>;

/// A camera's analysis health with the pull's state over the runtime's: `starting` or `failed` with `model` null for
/// an analysed camera while the effective model is still to come.
pub fn health(
    pull: &SharedPullHealth,
    camera: &str,
    runtime: Option<AnalysisHealth>,
) -> Option<AnalysisHealth> {
    let pull = pull.lock().unwrap_or_else(|e| e.into_inner());
    let Some(pull) = pull.as_ref().filter(|p| p.cameras.contains(camera)) else {
        return runtime;
    };
    Some(AnalysisHealth {
        state: if pull.failed { "failed" } else { "starting" }.to_owned(),
        // The wall clock in µs is far inside the exact integer range.
        since_us: sw_api::TimeUs::try_from(pull.since_us).ok()?,
        delay_p95_us: None,
        runs_per_s: 0.0,
        model: None,
        // The writes a motion-only runtime lost meanwhile still count.
        dropped_writes: match runtime {
            Some(r) => r.dropped_writes,
            None => sw_api::Uint::try_from(0u64).ok()?,
        },
        slowed: None,
        failed_update: None,
        detector: None,
    })
}

/// What a tick found.
#[derive(Debug, PartialEq, Eq)]
pub enum Tick {
    /// A pull installed a package (or found it installed): scan the models again and bring analysis to them.
    Installed,
    /// A pass should run: a failed pull's wait is over, or a pull of a model no longer wanted ended.
    Due,
    /// Nothing to do.
    Idle,
}

/// A pull running on its own thread.
struct Running {
    /// The model it pulls.
    key: String,
    /// Tells it to stop.
    cancel: Arc<AtomicBool>,
    handle: JoinHandle<Result<Pulled, PullError>>,
}

/// The analysis thread's pull of the effective model.
pub struct ServerPull {
    data: PathBuf,
    /// The catalogue, host and machine; `None` when they could not be read (logged at start).
    pulling: Option<Pulling>,
    /// The model to pull now; `None` when nothing is missing.
    key: Option<String>,
    /// The cameras have no model until it is there, which their health says.
    missing: bool,
    /// The pull running.
    running: Option<Running>,
    /// When a failed pull is tried again; `None` with `blocked` set, never until the configuration changes.
    retry_at: Option<Instant>,
    /// The last pull found a package this binary or macOS cannot use.
    blocked: bool,
    /// The wait after the next failed transfer.
    wait: Duration,
    health: SharedPullHealth,
    /// Why the last pull of `key` failed.
    failed: Option<Kind>,
    /// Pulls the search model.
    search: bool,
    /// The log has said that the search model isn't published.
    said: bool,
}

impl ServerPull {
    /// The pull for the server with data directory `data`, going by [`Pulling::configured`].
    pub fn new(data: PathBuf) -> ServerPull {
        let pulling = match Pulling::configured() {
            Ok(pulling) => Some(pulling),
            Err(error) => {
                eprintln!("models are not pulled: {error:#}");
                None
            }
        };
        ServerPull::with(data, pulling)
    }

    /// The pull going by `pulling`.
    fn with(data: PathBuf, pulling: Option<Pulling>) -> ServerPull {
        ServerPull {
            data,
            pulling,
            key: None,
            missing: false,
            running: None,
            retry_at: None,
            blocked: false,
            wait: first_wait(),
            health: SharedPullHealth::default(),
            failed: None,
            search: false,
            said: false,
        }
    }

    /// The pull of the search model for the server with data directory `data`.
    pub fn for_search(data: PathBuf) -> ServerPull {
        ServerPull {
            search: true,
            ..ServerPull::new(data)
        }
    }

    /// The newest search model the catalogue holds for this machine's platform: its `name@version`.
    pub fn search_model(&self) -> Option<String> {
        let pulling = self.pulling.as_ref()?;
        let platform = pulling.machine.platform.as_deref()?;
        pulling.catalogue.search_for(platform).map(|e| e.key())
    }

    /// Why the last pull of the wanted model failed; `None` while one runs or none has.
    pub fn failure(&self) -> Option<Kind> {
        self.failed.filter(|_| self.running.is_none())
    }

    /// How much of the wanted model has arrived, in percent, while it is being pulled.
    pub fn percent(&self) -> Option<u8> {
        let running = self.running.as_ref()?;
        let pulling = self.pulling.as_ref()?;
        let platform = pulling.machine.platform.as_deref()?;
        let entry = pulling.catalogue.find_key(platform, &running.key)?;
        Some(crate::model_pull::pull::percent(&self.data, entry))
    }

    /// The model used when `detector.model` is null: the catalogue's default for this platform, if it has one.
    pub fn default_model(&self) -> Option<String> {
        self.pulling.as_ref()?.default_model()
    }

    /// Whether the catalogue holds `name@version` for this machine's platform.
    pub fn holds(&self, key: &str) -> bool {
        self.pulling.as_ref().is_some_and(|p| p.holds(key))
    }

    /// The plain package to pull for `twin` ([`super::models::plain_twin`]) where no plain one is installed: that, or the
    /// newest of the model where the catalogue doesn't hold its version.
    pub fn plain_of(&self, twin: String) -> String {
        if self.holds(&twin) {
            return twin;
        }
        let newest = self.pulling.as_ref().and_then(|p| {
            let (name, _) = twin.split_once('@')?;
            let platform = p.machine.platform.as_deref()?;
            p.catalogue.find(platform, name, None).map(|e| e.key())
        });
        newest.unwrap_or(twin)
    }

    /// The catalogue's Neural Engine package of the model `plain` is of, for this machine's platform.
    pub fn neural_of(&self, plain: &Installed) -> Option<String> {
        let pulling = self.pulling.as_ref()?;
        let platform = pulling.machine.platform.as_deref()?;
        pulling
            .catalogue
            .neural_of(platform, &plain.model.name, &plain.checkpoint_sha256)
            .map(|e| e.key())
    }

    /// The pull's health, for the engine's handle.
    pub fn shared_health(&self) -> SharedPullHealth {
        self.health.clone()
    }

    /// Each pass: `effective` is the effective model, `installed` whether a package of it is, of any version, `better` a
    /// package that would run instead of that once there, `cameras` the cameras whose analysis is on, and `changed` whether the
    /// configuration changed since the last pass. A missing model the catalogue holds is pulled, or else `better`, unless a
    /// pull runs or a failed one waits; anything else ends the pull's health. A running pull of another model is told to
    /// stop.
    pub fn want(
        &mut self,
        effective: Option<&str>,
        installed: bool,
        better: Option<&str>,
        cameras: BTreeSet<String>,
        changed: bool,
    ) {
        let missing = effective.filter(|key| !installed && self.holds(key));
        let target = missing.or(better.filter(|_| installed));
        if let Some(running) = &self.running
            && target != Some(running.key.as_str())
        {
            running.cancel.store(true, Ordering::Release);
        }
        let Some(key) = target else {
            self.key = None;
            self.failed = None;
            self.retry_at = None;
            self.blocked = false;
            self.wait = first_wait();
            *self.health.lock().unwrap_or_else(|e| e.into_inner()) = None;
            return;
        };
        if self.key.as_deref() != Some(key) || self.missing != missing.is_some() {
            self.key = Some(key.to_owned());
            self.missing = missing.is_some();
            self.failed = None;
            self.retry_at = None;
            self.blocked = false;
            self.wait = first_wait();
            *self.health.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        if changed && self.blocked {
            self.blocked = false;
        }
        if self.running.is_none()
            && !self.blocked
            && self.retry_at.is_none_or(|t| Instant::now() >= t)
        {
            self.retry_at = None;
            match self.start(key) {
                Ok(()) => {
                    *self.health.lock().unwrap_or_else(|e| e.into_inner()) = None;
                }
                Err(error) => self.failed(key, Kind::Transfer, &format!("{error:#}")),
            }
        }
        if !self.missing {
            return;
        }
        let mut health = self.health.lock().unwrap_or_else(|e| e.into_inner());
        let state = health.get_or_insert_with(|| PullHealth {
            failed: false,
            since_us: sw_ingest::wall_clock_us(),
            cameras: BTreeSet::new(),
        });
        state.cameras = cameras;
    }

    /// Each turn of the analysis thread: collects a finished pull, and says when a pass should run.
    pub fn tick(&mut self) -> Tick {
        if self
            .running
            .as_ref()
            .is_some_and(|r| r.handle.is_finished())
        {
            let Some(Running { key, handle, .. }) = self.running.take() else {
                return Tick::Idle;
            };
            let result = handle.join().unwrap_or_else(|_| {
                Err(PullError::new(
                    Kind::Transfer,
                    "the pull failed unexpectedly",
                ))
            });
            let still_wanted = self.key.as_deref() == Some(key.as_str());
            let cancelled = matches!(&result, Err(e) if e.kind == Kind::Cancelled);
            match result {
                Ok(Pulled::Installed(installed)) => {
                    eprintln!("model {installed} was downloaded and installed");
                    self.wait = first_wait();
                    return Tick::Installed;
                }
                Ok(Pulled::AlreadyInstalled(_)) => {
                    self.wait = first_wait();
                    return Tick::Installed;
                }
                Err(error) if still_wanted && error.kind != Kind::Cancelled => {
                    self.failed(&key, error.kind, &error.to_string());
                }
                Err(error) => {
                    eprintln!("pulling model {key} ended: {error}");
                }
            }
            // Another model is wanted now, or a cancelled pull's model is wanted again (A, then B, then A before A's
            // pull ended): a pass starts it at once, with no wait.
            if !still_wanted || (cancelled && self.key.is_some()) {
                self.retry_at = None;
                return Tick::Due;
            }
        }
        if self.running.is_none()
            && self.key.is_some()
            && self.retry_at.is_some_and(|t| Instant::now() >= t)
        {
            return Tick::Due;
        }
        Tick::Idle
    }

    /// At the server's stop: tells a running pull to stop and waits up to [`STOP_WAIT`] for it; one still running then
    /// is left to end on its own. The next start's clean-up removes what it left in `.staging/`.
    pub fn stop(&mut self) {
        let Some(running) = self.running.take() else {
            return;
        };
        running.cancel.store(true, Ordering::Release);
        let until = Instant::now() + STOP_WAIT;
        while !running.handle.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        if running.handle.is_finished() {
            let _ = running.handle.join();
        } else {
            eprintln!("the pull of model {} did not stop within 1 s", running.key);
        }
    }

    /// Starts pulling `key` on a thread of its own.
    fn start(&mut self, key: &str) -> anyhow::Result<()> {
        let pulling = self
            .pulling
            .clone()
            .ok_or_else(|| anyhow::anyhow!("no catalogue"))?;
        let (name, version) = key
            .split_once('@')
            .ok_or_else(|| anyhow::anyhow!("{key} is not name@version"))?;
        let (name, version, data) = (name.to_owned(), version.to_owned(), self.data.clone());
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        if !self.said {
            eprintln!("model {key} is not installed; downloading it");
        }
        let handle = std::thread::Builder::new()
            .name("model pull".into())
            .spawn(move || {
                crate::model_pull::pull::pull_with(
                    &data,
                    &pulling.catalogue,
                    &pulling.source,
                    &pulling.machine,
                    &name,
                    Some(&version),
                    &stop,
                    &mut |_| {},
                )
            })?;
        self.running = Some(Running {
            key: key.to_owned(),
            cancel,
            handle,
        });
        Ok(())
    }

    /// Records a failed pull of `key`: `failed` from now, and when it is tried again by its `kind`.
    fn failed(&mut self, key: &str, kind: Kind, reason: &str) {
        self.failed = Some(kind);
        if self.search && kind == Kind::Absent {
            self.retry_at = Some(Instant::now() + REFUSED_WAIT);
            if !std::mem::replace(&mut self.said, true) {
                eprintln!(
                    "search in words isn't available yet: its model {key} isn't published; it is looked for again every {} hours",
                    REFUSED_WAIT.as_secs() / 3600
                );
            }
            return;
        }
        let again = match kind {
            Kind::Unsuitable => {
                self.blocked = true;
                self.retry_at = None;
                "it is tried again once the configuration changes or the server starts again"
                    .to_owned()
            }
            Kind::Refused => {
                self.retry_at = Some(Instant::now() + REFUSED_WAIT);
                format!("it is tried again in {} s", REFUSED_WAIT.as_secs())
            }
            Kind::Transfer | Kind::Absent | Kind::Cancelled => {
                self.retry_at = Some(Instant::now() + self.wait);
                let again = format!("it is tried again in {} s", self.wait.as_secs_f64());
                self.wait = (self.wait * 2).min(LONGEST_WAIT);
                again
            }
        };
        eprintln!("pulling model {key} failed: {reason}; {again}");
        if !self.missing {
            return;
        }
        let mut health = self.health.lock().unwrap_or_else(|e| e.into_inner());
        let cameras = health.take().map(|h| h.cameras).unwrap_or_default();
        *health = Some(PullHealth {
            failed: true,
            since_us: sw_ingest::wall_clock_us(),
            cameras,
        });
    }
}

fn first_wait() -> Duration {
    sw_serve::test_duration("SW_TEST_MODELS_RETRY_MS").unwrap_or(FIRST_WAIT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model_pull::catalogue::{Catalogue, OsVersion};
    use crate::model_pull::pull::{Machine, Roots, Source};
    use crate::model_pull::test_host::{self, Host, Mode};

    fn uint(n: u64) -> sw_api::Uint {
        sw_api::Uint::try_from(n).unwrap()
    }

    #[test]
    fn the_pull_state_stands_over_the_runtime_for_analysed_cameras_only() {
        let shared = SharedPullHealth::default();
        let running = AnalysisHealth {
            state: "failed".into(),
            since_us: sw_api::TimeUs::try_from(5).unwrap(),
            delay_p95_us: None,
            runs_per_s: 0.0,
            model: None,
            dropped_writes: uint(3),
            slowed: None,
            failed_update: None,
            detector: None,
        };
        assert!(health(&shared, "a", None).is_none());
        *shared.lock().unwrap() = Some(PullHealth {
            failed: false,
            since_us: 10,
            cameras: ["a".to_owned()].into(),
        });
        let a = health(&shared, "a", Some(running.clone())).unwrap();
        assert_eq!(
            (a.state.as_str(), a.model, a.dropped_writes),
            ("starting", None, uint(3))
        );
        assert_eq!(health(&shared, "a", None).unwrap().dropped_writes, uint(0));
        assert_eq!(health(&shared, "b", Some(running)).unwrap().state, "failed");
        assert!(health(&shared, "b", None).is_none());
        shared.lock().unwrap().as_mut().unwrap().failed = true;
        assert_eq!(health(&shared, "a", None).unwrap().state, "failed");
    }

    #[test]
    fn nothing_is_pulled_without_a_catalogue_entry() {
        let data = tempfile::tempdir().unwrap();
        // A catalogue of its own, empty whatever the built-in one holds: nothing is held, so nothing runs and no
        // health is reported.
        let empty = Pulling {
            catalogue: Catalogue::parse("").unwrap(),
            ..pulling(&Host::start(), "")
        };
        let mut pull = ServerPull::with(data.path().to_owned(), Some(empty));
        pull.want(
            Some("rf-detr-small@2026.12.1"),
            false,
            None,
            ["a".to_owned()].into(),
            true,
        );
        assert!(pull.running.is_none());
        assert!(pull.shared_health().lock().unwrap().is_none());
        assert_eq!(pull.tick(), Tick::Idle);
    }

    /// A test host serving good packages `a@1` and `b@1`, and a catalogue holding them with `extra` lines (each entry).
    fn pulling(host: &Host, extra: &str) -> Pulling {
        let mut catalogue = String::new();
        for name in ["a", "b"] {
            let files = test_host::package_files(name, "1", "MIT");
            let archive = test_host::archive(&files, &[]);
            catalogue.push_str(&test_host::entry_toml(
                name,
                "1",
                &archive,
                &test_host::package_hash(&files),
                "",
            ));
            catalogue.push_str(extra);
            catalogue.push('\n');
            host.put(&format!("macos-arm64-coreml/{name}/1.tar"), archive);
        }
        Pulling {
            catalogue: Catalogue::parse(&catalogue).unwrap(),
            source: Source {
                base: url::Url::parse(&host.base).unwrap(),
                roots: Roots::Only(vec![host.root_pem.clone()]),
            },
            machine: Machine {
                platform: Some("macos-arm64-coreml".into()),
                os: OsVersion::parse("27.2"),
            },
        }
    }

    /// Ticks until the running pull has ended and been collected.
    fn finish(pull: &mut ServerPull) -> Tick {
        let started = Instant::now();
        loop {
            let tick = pull.tick();
            if pull.running.is_none() {
                return tick;
            }
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "the pull never ended"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn cameras() -> BTreeSet<String> {
        ["c".to_owned()].into()
    }

    /// A pull of `a@1` held at the host when the wanted model changes to `b@1` is told to
    /// stop, keeps its part, and its end wakes a pass that starts `b@1` with no other change.
    #[test]
    fn a_finished_pull_of_a_model_no_longer_wanted_wakes_the_next() {
        let host = Host::start();
        host.set_mode(Mode::HoldOnce);
        let data = tempfile::tempdir().unwrap();
        let mut pull = ServerPull::with(data.path().to_owned(), Some(pulling(&host, "")));
        pull.want(Some("a@1"), false, None, cameras(), true);
        assert_eq!(pull.running.as_ref().unwrap().key, "a@1");
        let started = Instant::now();
        while host.requests().is_empty() {
            assert!(started.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(10));
        }
        // The settings change to b@1: a's pull still runs, so b waits.
        pull.want(Some("b@1"), false, None, cameras(), true);
        assert_eq!(pull.running.as_ref().unwrap().key, "a@1");
        assert_eq!(finish(&mut pull), Tick::Due);
        assert!(
            data.path()
                .join("models/.staging/macos-arm64-coreml@a@1.tar.part")
                .exists()
        );
        // The pass that Due wakes, with nothing else changed.
        pull.want(Some("b@1"), false, None, cameras(), false);
        assert_eq!(pull.running.as_ref().unwrap().key, "b@1");
        assert_eq!(finish(&mut pull), Tick::Installed);
        assert!(data.path().join("models/b/1/manifest.json").exists());
        host.release();
    }

    /// The Neural Engine package of a model that runs is pulled without a word in the cameras' health, whether it fails or
    /// not; a model that is missing comes first, and says so.
    #[test]
    fn a_better_package_is_pulled_quietly_and_after_a_missing_model() {
        let host = Host::start();
        host.set_mode(Mode::Down);
        let data = tempfile::tempdir().unwrap();
        let mut pull = ServerPull::with(data.path().to_owned(), Some(pulling(&host, "")));
        let health = |pull: &ServerPull| pull.shared_health().lock().unwrap().clone();
        pull.want(Some("a@1"), true, Some("b@1"), cameras(), true);
        assert_eq!(pull.running.as_ref().unwrap().key, "b@1");
        assert_eq!(health(&pull), None);
        assert_eq!(finish(&mut pull), Tick::Idle);
        assert!(pull.retry_at.is_some());
        assert_eq!(health(&pull), None);

        // The running model's own package went missing meanwhile.
        host.set_mode(Mode::Serve);
        pull.want(Some("a@1"), false, Some("b@1"), cameras(), false);
        assert_eq!(pull.running.as_ref().unwrap().key, "a@1");
        assert_eq!(health(&pull).map(|h| h.cameras), Some(cameras()));
        assert_eq!(finish(&mut pull), Tick::Installed);
        pull.want(Some("a@1"), true, Some("b@1"), cameras(), false);
        assert_eq!(health(&pull), None);
        assert_eq!(finish(&mut pull), Tick::Installed);
        assert!(data.path().join("models/b/1/manifest.json").exists());
        // Both there: nothing more is asked for.
        let asked = host.requests().len();
        pull.want(Some("a@1"), true, None, cameras(), false);
        assert!(pull.running.is_none() && host.requests().len() == asked);
    }

    /// The search model may be in the catalogue before it is published: it is asked for once, and hours later again.
    #[test]
    fn a_search_model_that_is_not_published_is_not_asked_for_again_soon() {
        let host = Host::start();
        let mut pulling = pulling(&host, "");
        // Nothing is served under this address.
        pulling.source.base = pulling.source.base.join("elsewhere/").unwrap();
        let data = tempfile::tempdir().unwrap();
        let mut pull = ServerPull {
            search: true,
            ..ServerPull::with(data.path().to_owned(), Some(pulling))
        };
        pull.want(Some("a@1"), false, None, BTreeSet::new(), false);
        assert_eq!(pull.percent(), Some(0));
        assert_eq!(finish(&mut pull), Tick::Idle);
        assert_eq!((pull.failure(), pull.percent()), (Some(Kind::Absent), None));
        pull.want(Some("a@1"), false, None, BTreeSet::new(), false);
        assert!(pull.running.is_none() && host.requests().len() == 1);
        let wait = pull.retry_at.unwrap() - Instant::now();
        assert!(wait > Duration::from_secs(5 * 3600));
    }

    /// Waits until the host has had `n` requests.
    fn requests(host: &Host, n: usize) {
        let started = Instant::now();
        while host.requests().len() < n {
            assert!(started.elapsed() < Duration::from_secs(20), "no request");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// `a@1`, then `b@1`, then `a@1` again before a's cancelled pull is collected. Its end wakes a
    /// pass that pulls `a@1` again with no other change, resuming from its part.
    #[test]
    fn a_cancelled_pull_of_a_model_wanted_again_starts_again() {
        let host = Host::start();
        let data = tempfile::tempdir().unwrap();
        let pulling = pulling(&host, "");
        let archive = test_host::archive(&test_host::package_files("a", "1", "MIT"), &[]);
        let staging = data.path().join("models/.staging");
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(
            staging.join("macos-arm64-coreml@a@1.tar.part"),
            &archive[..1000],
        )
        .unwrap();
        host.set_mode(Mode::HoldOnce);
        let mut pull = ServerPull::with(data.path().to_owned(), Some(pulling));
        pull.want(Some("a@1"), false, None, cameras(), true);
        requests(&host, 1);
        pull.want(Some("b@1"), false, None, cameras(), true);
        pull.want(Some("a@1"), false, None, cameras(), true);
        assert_eq!(pull.running.as_ref().unwrap().key, "a@1");
        assert_eq!(finish(&mut pull), Tick::Due);
        // The pass that Due wakes, with nothing else changed.
        pull.want(Some("a@1"), false, None, cameras(), false);
        assert_eq!(pull.running.as_ref().unwrap().key, "a@1");
        assert_eq!(finish(&mut pull), Tick::Installed);
        let ranges: Vec<Option<String>> = host
            .requests()
            .iter()
            .map(|r| r.header("range").map(str::to_owned))
            .collect();
        assert_eq!(
            ranges,
            [
                Some("bytes=1000-".to_owned()),
                Some("bytes=1000-".to_owned())
            ]
        );
        assert!(data.path().join("models/a/1/manifest.json").exists());
        host.release();
    }

    /// Takes `key`'s package lock as another pull (the command line's) would.
    fn hold_lock(data: &std::path::Path, key: &str) -> std::fs::File {
        let staging = data.join("models/.staging");
        std::fs::create_dir_all(&staging).unwrap();
        let (name, version) = key.split_once('@').unwrap();
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(staging.join(format!("macos-arm64-coreml@{name}@{version}.lock")))
            .unwrap();
        lock.lock().unwrap();
        lock
    }

    /// While another pull holds `a@1`'s lock, the server's pull of `a@1` waits for it; choosing
    /// `b@1` stops that wait, and `b@1` is pulled at once.
    #[test]
    fn a_pull_waiting_for_a_lock_gives_way_to_the_next_model() {
        let host = Host::start();
        let data = tempfile::tempdir().unwrap();
        let _held = hold_lock(data.path(), "a@1");
        let mut pull = ServerPull::with(data.path().to_owned(), Some(pulling(&host, "")));
        pull.want(Some("a@1"), false, None, cameras(), true);
        // Time to reach the lock.
        std::thread::sleep(Duration::from_millis(300));
        pull.want(Some("b@1"), false, None, cameras(), true);
        assert_eq!(finish(&mut pull), Tick::Due);
        pull.want(Some("b@1"), false, None, cameras(), false);
        assert_eq!(pull.running.as_ref().unwrap().key, "b@1");
        assert_eq!(finish(&mut pull), Tick::Installed);
        assert!(data.path().join("models/b/1/manifest.json").exists());
        assert!(host.requests().iter().all(|r| r.path.contains("/b/")));
    }

    /// The server's stop collects a pull waiting for another's lock within its second.
    #[test]
    fn the_stop_ends_a_pull_waiting_for_a_lock_in_time() {
        let host = Host::start();
        let data = tempfile::tempdir().unwrap();
        let _held = hold_lock(data.path(), "a@1");
        let mut pull = ServerPull::with(data.path().to_owned(), Some(pulling(&host, "")));
        pull.want(Some("a@1"), false, None, cameras(), true);
        std::thread::sleep(Duration::from_millis(300));
        assert!(!pull.running.as_ref().unwrap().handle.is_finished());
        let stopping = Instant::now();
        pull.stop();
        assert!(stopping.elapsed() < STOP_WAIT, "{:?}", stopping.elapsed());
        assert!(host.requests().is_empty());
    }

    /// The server's stop tells a pull held at the host to stop and is done within its second.
    #[test]
    fn the_stop_ends_a_held_pull_in_time() {
        let host = Host::start();
        host.set_mode(Mode::HoldOnce);
        let data = tempfile::tempdir().unwrap();
        let mut pull = ServerPull::with(data.path().to_owned(), Some(pulling(&host, "")));
        pull.want(Some("a@1"), false, None, cameras(), true);
        let started = Instant::now();
        while host.requests().is_empty() {
            assert!(started.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(10));
        }
        let handle = &pull.running.as_ref().unwrap().handle;
        assert!(!handle.is_finished());
        let stopping = Instant::now();
        pull.stop();
        assert!(stopping.elapsed() < STOP_WAIT, "{:?}", stopping.elapsed());
        assert!(pull.running.is_none());
        host.release();
    }

    /// Doubt (a): a transfer that fails is tried again after the back-off; a download the pins refused after 6 hours;
    /// a package this machine cannot use only once the configuration changes.
    #[test]
    fn each_kind_of_failure_waits_its_own_way() {
        let data = tempfile::tempdir().unwrap();
        let near = |at: Option<Instant>, wait: Duration| {
            let at = at.expect("a retry time");
            let left = at.saturating_duration_since(Instant::now());
            assert!(
                left <= wait && left + Duration::from_secs(60) > wait,
                "{left:?} for {wait:?}"
            );
        };

        // A host that is down: the back-off.
        let host = Host::start();
        host.set_mode(Mode::Down);
        let mut pull = ServerPull::with(data.path().to_owned(), Some(pulling(&host, "")));
        pull.want(Some("a@1"), false, None, cameras(), true);
        assert_eq!(finish(&mut pull), Tick::Idle);
        near(pull.retry_at, FIRST_WAIT);
        assert!(
            pull.shared_health()
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .failed
        );

        // A wrong archive pin: 6 hours.
        let host = Host::start();
        let mut refused = pulling(&host, "");
        let mut text = String::new();
        for name in ["a", "b"] {
            let e = refused
                .catalogue
                .find_key("macos-arm64-coreml", &format!("{name}@1"))
                .unwrap();
            text.push_str(&test_host::entry_toml(
                name,
                "1",
                &vec![0; e.size as usize],
                &e.package_sha256,
                "",
            ));
        }
        refused.catalogue = Catalogue::parse(&text).unwrap();
        let mut pull = ServerPull::with(data.path().to_owned(), Some(refused));
        pull.want(Some("a@1"), false, None, cameras(), true);
        assert_eq!(finish(&mut pull), Tick::Idle);
        near(pull.retry_at, REFUSED_WAIT);

        // A newer macOS needed: never again until the configuration changes.
        let host = Host::start();
        let mut old_mac = pulling(&host, "");
        old_mac.machine.os = OsVersion::parse("11.0");
        let mut pull = ServerPull::with(data.path().to_owned(), Some(old_mac));
        pull.want(Some("a@1"), false, None, cameras(), true);
        assert_eq!(finish(&mut pull), Tick::Idle);
        assert!(pull.retry_at.is_none() && pull.blocked);
        pull.want(Some("a@1"), false, None, cameras(), false);
        assert!(pull.running.is_none());
        assert_eq!(pull.tick(), Tick::Idle);
        pull.want(Some("a@1"), false, None, cameras(), true);
        assert!(pull.running.is_some());
        assert_eq!(finish(&mut pull), Tick::Idle);
        assert!(host.requests().is_empty());
    }

    #[test]
    fn waits_double_to_an_hour() {
        let data = tempfile::tempdir().unwrap();
        let mut pull = ServerPull::new(data.path().to_owned());
        pull.missing = true;
        let mut waits = vec![];
        for _ in 0..8 {
            waits.push(pull.wait.as_secs());
            pull.failed("m@1", Kind::Transfer, "down");
        }
        assert_eq!(waits, [60, 120, 240, 480, 960, 1920, 3600, 3600]);
        assert!(
            pull.shared_health()
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .failed
        );
    }
}
