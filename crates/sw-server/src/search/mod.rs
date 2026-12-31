//! Search in words and Find similar on this server: the model's download and choice, the
//! thread that fills in the vectors of events' pictures ([`worker`]), and what the API's searches go by.
//!
//! Everything here can wait: it has a thread and a database connection of its own, gives the model one picture at a time
//! and none while detection needs what it runs on ([`crate::background`]). What someone typed goes to the model and nowhere else.
mod models;
mod worker;

#[cfg(test)]
mod tests;

use crate::analysis::pulling::{ServerPull, Tick};
use crate::background::{Room, Who};
use crate::background::{Turn as Leave, wait};
use crate::model_pull::pull::Kind;
use anyhow::{Context, Result};
use models::{Installed, Models, Package};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use sw_analysis_store::{SearchStore, StoreReader};
use sw_api::SearchStatus;
use sw_cadence::GiveWay;
use sw_serve::search::Serving;
use sw_vision::Words;
use uuid::Uuid;
use worker::{Ask, Model, Turn, Worker};

/// The longest the thread sleeps while search is on, and while it is off.
const TURN: Duration = Duration::from_secs(1);
const OFF: Duration = Duration::from_secs(60);
/// The wait after the model or the store failed, doubling to the longest.
const FIRST_WAIT: Duration = Duration::from_secs(60);
const LONGEST_WAIT: Duration = Duration::from_secs(3600);
/// How often the packages are listed: one installed by hand is found this way.
const LIST: Duration = Duration::from_secs(5);
/// How often the events still to do are counted.
const COUNT: Duration = Duration::from_secs(60);
/// How long the words half stays in memory after the last search.
const WORDS_IDLE: Duration = Duration::from_secs(600);
/// How long an old model stays after the new one took over: searches begun with it end well before.
const KEEP_OLD: Duration = Duration::from_secs(60);
/// Between two batches of an old model's vectors being deleted.
const DROP_EVERY: Duration = Duration::from_millis(100);
/// How long the server's stop waits for the thread.
const STOP_WAIT: Duration = Duration::from_secs(1);

/// The server's search: its thread, and the switches the analysis thread has on it.
pub struct Search {
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// What the thread, the API and the analysis thread share.
pub struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    stop: AtomicBool,
    words: Mutex<Option<LoadedWords>>,
    models: Arc<dyn Models>,
}

#[derive(Default)]
struct State {
    /// The setting; `None` before it was first read.
    enabled: Option<bool>,
    /// The installed packages may have changed.
    look: bool,
    /// Events from days ago were added.
    added: bool,
    status: Option<SearchStatus>,
    serving: Option<Serving>,
    /// Where the package of each model with vectors is.
    dirs: Vec<(i64, PathBuf)>,
}

struct LoadedWords {
    model: i64,
    words: Box<dyn Words>,
    used: Instant,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    fn new(models: Arc<dyn Models>) -> Shared {
        Shared {
            state: Mutex::default(),
            wake: Condvar::new(),
            stop: AtomicBool::new(false),
            words: Mutex::new(None),
            models,
        }
    }

    /// The search part of the server's status; `None` until the setting was read.
    pub fn status(&self) -> Option<SearchStatus> {
        lock(&self.state).status.clone()
    }

    fn change(&self, change: impl FnOnce(&mut State) -> bool) {
        if change(&mut lock(&self.state)) {
            self.wake.notify_one();
        }
    }

    /// Events were added that began days ago, which the thread wouldn't come by for hours.
    pub fn events_added(&self) {
        self.change(|s| {
            s.added = true;
            true
        });
    }

    /// Sleeps for `rest`, or until something changed.
    fn sleep(&self, rest: Duration) {
        let state = lock(&self.state);
        let was = state.enabled;
        let asleep = |s: &mut State| {
            s.enabled == was && !s.look && !s.added && !self.stop.load(Ordering::Acquire)
        };
        drop(self.wake.wait_timeout_while(state, rest, asleep));
    }
}

impl sw_serve::search::Search for Shared {
    fn serving(&self) -> Option<Serving> {
        lock(&self.state).serving
    }

    fn words(&self, model: i64, typed: &str) -> Option<Vec<f32>> {
        let mut words = lock(&self.words);
        if words.as_ref().is_none_or(|w| w.model != model) {
            let dirs = lock(&self.state).dirs.clone();
            let (_, dir) = dirs.into_iter().find(|(id, _)| *id == model)?;
            *words = match self.models.words(&dir) {
                Ok(words) => Some(LoadedWords {
                    model,
                    words,
                    used: Instant::now(),
                }),
                Err(error) => {
                    eprintln!("the words half of the search model can't be loaded: {error}");
                    None
                }
            };
        }
        let loaded = words.as_mut()?;
        loaded.used = Instant::now();
        loaded.words.vector(typed).ok()
    }
}

impl Search {
    /// Starts search for the server with data directory `data`, its pictures under `images`, and hands it to `api`.
    /// `None` where there is no model for this kind of machine.
    pub fn start(
        data: &Path,
        images: &Path,
        room: Arc<Room>,
        neural_engine: bool,
        api: &sw_serve::Server,
    ) -> Result<Option<Search>> {
        if !cfg!(target_os = "macos") {
            return Ok(None);
        }
        let shared = Arc::new(Shared::new(Arc::new(Installed {
            data: data.to_owned(),
            neural_engine,
        })));
        api.set_search(shared.clone());
        let mut runner = Runner::new(
            crate::analysis_config::store_paths(data).0,
            images.to_owned(),
            ServerPull::for_search(data.to_owned()),
            shared.clone(),
        );
        let kept = shared.clone();
        let thread = std::thread::Builder::new()
            .name("search".into())
            .spawn(move || {
                let started = Instant::now();
                while !kept.stop.load(Ordering::Acquire) {
                    let ask = || room.turn(Who::Search);
                    let rest = runner.turn(started.elapsed(), sw_ingest::wall_clock_us(), &ask);
                    kept.sleep(rest);
                }
                runner.pull.stop();
            })
            .context("starting the search thread")?;
        Ok(Some(Search {
            shared,
            thread: Some(thread),
        }))
    }

    /// The part the status reads.
    pub fn shared(&self) -> Arc<Shared> {
        self.shared.clone()
    }

    /// Switches it on or off, as the settings say.
    pub fn set_enabled(&self, enabled: bool) {
        self.shared.change(|s| {
            let changed = s.enabled != Some(enabled);
            s.enabled = Some(enabled);
            changed
        });
    }

    /// The installed packages may have changed.
    pub fn look_again(&self) {
        self.shared.change(|s| {
            s.look = true;
            true
        });
    }

    /// Tells the thread to end, without waiting for it.
    pub fn end(&self) {
        self.shared.change(|_| {
            self.shared.stop.store(true, Ordering::Release);
            true
        });
    }

    /// Ends the thread, waiting up to a second for it: loading a model can't be broken off.
    pub fn stop(&mut self) {
        self.end();
        let until = Instant::now() + STOP_WAIT;
        let Some(thread) = self.thread.take() else {
            return;
        };
        while !thread.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        if thread.is_finished() && thread.join().is_err() {
            eprintln!("the search thread failed");
        }
    }
}

/// The model's name in `name@version`.
fn name_of(key: &str) -> &str {
    key.split_once('@').map_or(key, |(name, _)| name)
}

/// Whether `packages` has the catalogue's model `wanted` (`name@version`), in that version or a newer one.
fn here(wanted: &str, packages: &[Package]) -> bool {
    let version = crate::analysis::models::version_of(wanted);
    packages.iter().any(|p| {
        name_of(&p.key) == name_of(wanted)
            && crate::analysis::models::versions(&p.version, version).is_ge()
    })
}

/// Which installed packages to use: the newest of the catalogue's model `wanted`, or else of any, for new vectors, and
/// beside it one that has gone through every event, for as long as the first hasn't. `complete` holds the hashes of those
/// that have. Another model never goes before the catalogue's: that one would be deleted as a leftover, and downloaded
/// again.
fn choose<'a>(
    packages: &'a [Package],
    wanted: Option<&str>,
    complete: &BTreeSet<String>,
) -> Option<(&'a Package, Option<&'a Package>)> {
    let named = |p: &Package| wanted.is_some_and(|w| name_of(w) == name_of(&p.key));
    let newest = |a: &&Package, b: &&Package| {
        (named(a).cmp(&named(b)))
            .then(crate::analysis::models::versions(&a.version, &b.version))
            .then(a.key.cmp(&b.key))
    };
    let new = packages.iter().max_by(newest)?;
    let done = |p: &&Package| complete.contains(&p.sha256);
    let old = packages.iter().filter(done).max_by(newest);
    Some((new, old.filter(|_| !done(&new))))
}

/// What is left of older models once the newest has taken over.
struct Leftovers {
    at: Duration,
    models: Vec<i64>,
    dirs: Vec<PathBuf>,
    /// How far the first model's vectors are gone.
    after: i64,
}

/// The thread's work.
struct Runner {
    db: PathBuf,
    images: PathBuf,
    pull: ServerPull,
    shared: Arc<Shared>,
    worker: Option<Worker>,
    /// The number of the model being filled.
    filling: Option<i64>,
    /// The model searches go by.
    serving: Option<(Package, Serving)>,
    look: bool,
    /// The packages there were at the last listing.
    listed: Vec<Package>,
    /// Those of them whose files were hashed and are right.
    good: Vec<Package>,
    /// The packages the worker runs: the one being filled, and the one beside it.
    running: Option<(Package, Option<Package>)>,
    leftovers: Option<Leftovers>,
    /// The model or the store failed and is tried again at `retry_at`.
    failed: bool,
    /// The last load was turned down for want of room.
    turned_down: bool,
    failed_on: Option<Uuid>,
    retry_at: Duration,
    wait: Duration,
    asked_at: Duration,
    count_at: Duration,
    waiting: u64,
}

impl Runner {
    fn new(db: PathBuf, images: PathBuf, pull: ServerPull, shared: Arc<Shared>) -> Runner {
        Runner {
            db,
            images,
            pull,
            shared,
            worker: None,
            filling: None,
            serving: None,
            look: true,
            listed: vec![],
            good: vec![],
            running: None,
            leftovers: None,
            failed: false,
            turned_down: false,
            failed_on: None,
            retry_at: Duration::ZERO,
            wait: FIRST_WAIT,
            asked_at: Duration::ZERO,
            count_at: Duration::ZERO,
            waiting: 0,
        }
    }

    /// One step, and how long to rest after it. `up` is a clock that only goes forward.
    fn turn(&mut self, up: Duration, now_us: i64, ask: Ask<'_>) -> Duration {
        let enabled = {
            let mut state = lock(&self.shared.state);
            self.look |= std::mem::take(&mut state.look);
            if std::mem::take(&mut state.added)
                && let Some(worker) = &mut self.worker
            {
                worker.added();
            }
            state.enabled
        };
        if enabled != Some(true) {
            self.off(enabled.is_some());
            return OFF;
        }
        let ticked = self.pull.tick();
        self.look |= ticked == Tick::Installed;
        if up >= self.asked_at || ticked != Tick::Idle {
            self.asked_at = up + LIST;
            self.want();
        }
        let mut rest = TURN;
        if self.look && up >= self.retry_at {
            self.look = false;
            // Turned down before, it asks again as soon as it is told to, or a video check takes every turn. It asks first
            // then: what a load does before that reads the disk.
            let given = || Ok(Leave::default());
            let asked = self.turned_down.then(ask).transpose();
            let loaded = match asked.map(|leave| leave.map(drop)) {
                Ok(None) => self.load(up, now_us, ask),
                Ok(Some(())) => self.load(up, now_us, &given),
                Err(why) => Ok(Err(why)),
            };
            self.turned_down = matches!(loaded, Ok(Err(_)));
            match loaded {
                Ok(Ok(())) => self.failed = false,
                Ok(Err(why)) => {
                    self.look = true;
                    rest = wait(why);
                    self.retry_at = up + rest;
                }
                Err(error) => self.fail(up, &error),
            }
        }
        if let Some(worker) = &mut self.worker {
            match worker.turn(now_us, up, ask) {
                Ok(Turn::Ran) => {
                    self.wait = FIRST_WAIT;
                    rest = Duration::ZERO;
                }
                Ok(Turn::Wait(wait)) => rest = rest.min(wait),
                Ok(Turn::Finished) => {
                    // The packages are chosen anew: this one may take over now.
                    self.look = true;
                    self.count_at = up;
                    rest = Duration::ZERO;
                }
                Err(error) => {
                    self.failed_on = worker.failed_on();
                    self.worker = None;
                    self.fail(up, &error);
                }
            }
        }
        rest = rest.min(self.tidy(up));
        {
            let mut words = lock(&self.shared.words);
            if words
                .as_ref()
                .is_some_and(|w| w.used.elapsed() >= WORDS_IDLE)
            {
                *words = None;
            }
        }
        self.publish(up, now_us);
        rest
    }

    /// Lets go of everything while the setting is off. The vectors and the package stay.
    fn off(&mut self, known: bool) {
        self.pull.want(None, false, None, BTreeSet::new(), false);
        // Only to collect a pull that was told to stop.
        self.pull.tick();
        (self.worker, self.filling, self.serving) = (None, None, None);
        self.leftovers = None;
        self.look = true;
        (self.failed, self.retry_at, self.wait) = (false, Duration::ZERO, FIRST_WAIT);
        self.asked_at = Duration::ZERO;
        *lock(&self.shared.words) = None;
        let mut state = lock(&self.shared.state);
        state.serving = None;
        state.dirs.clear();
        state.status = known.then(|| status("off", None, 0, None, None)).flatten();
    }

    /// Lists the packages, and has the catalogue's model pulled unless that or a newer one is here.
    fn want(&mut self) {
        let wanted = self.pull.search_model();
        self.list();
        let here = wanted.as_deref().is_some_and(|w| here(w, &self.good));
        self.pull
            .want(wanted.as_deref(), here, None, BTreeSet::new(), false);
    }

    /// Lists the packages, and checks the files of those that weren't there before.
    fn list(&mut self) {
        let models = self.shared.models.clone();
        let all = models.packages();
        if all == self.listed {
            return;
        }
        self.look = true;
        self.good.retain(|p| all.contains(p));
        for package in &all {
            if self.good.contains(package) {
                continue;
            }
            match models.check(&package.dir) {
                Ok(()) => self.good.push(package.clone()),
                Err(error) => {
                    eprintln!("the search model in {}: {error}", package.dir.display());
                }
            }
        }
        self.listed = all;
    }

    /// Has searches go by `package`.
    fn serve(&mut self, package: &Package, serving: Serving) {
        self.serving = Some((package.clone(), serving));
        let mut state = lock(&self.shared.state);
        state.dirs.retain(|(model, _)| *model != serving.model);
        state.dirs.push((serving.model, package.dir.clone()));
        state.serving = Some(serving);
    }

    fn fail(&mut self, up: Duration, error: &anyhow::Error) {
        eprintln!(
            "search in words: {error:#}; it is tried again in {} s",
            self.wait.as_secs()
        );
        self.failed = true;
        self.look = true;
        self.retry_at = up + self.wait;
        self.wait = (self.wait * 2).min(LONGEST_WAIT);
    }

    /// Chooses among the installed packages, and loads what goes on with them unless it runs already. `Ok(Err(_))`:
    /// detection has no room for that now.
    fn load(
        &mut self,
        up: Duration,
        now_us: i64,
        ask: Ask<'_>,
    ) -> Result<std::result::Result<(), GiveWay>> {
        self.list();
        let good = self.good.clone();
        let store = SearchStore::open(&self.db)?;
        let stored = store.models()?;
        let complete = stored.iter().filter(|m| m.complete);
        let complete: BTreeSet<String> = complete.map(|m| m.package.clone()).collect();
        let wanted = self.pull.search_model();
        let Some((new, old)) = choose(&good, wanted.as_deref(), &complete) else {
            (self.worker, self.filling, self.serving) = (None, None, None);
            anyhow::ensure!(
                self.listed.is_empty(),
                "no installed search model can be used"
            );
            return Ok(Ok(()));
        };
        let id = store.model(&new.sha256)?;
        let done = complete.contains(&new.sha256);
        let used = old.unwrap_or(new);
        let serving = Serving {
            model: store.model(&used.sha256)?,
            cut_off: used.cut_off,
            similar_cut_off: used.similar_cut_off,
            searched_from_us: (old.is_none() && !done).then_some(now_us),
        };
        let complete = done || old.is_some();
        if complete {
            // It ran here until every event was done, and searches need only the words: they don't wait for the picture
            // half, or for detection to have room for it.
            self.serve(used, serving);
            self.publish(up, now_us);
        }
        let chosen = (new.clone(), old.cloned());
        if self.worker.is_none() || self.running.as_ref() != Some(&chosen) {
            if let Err(why) = ask() {
                return Ok(Err(why));
            }
            self.start(store, id, done, serving.model, &chosen, now_us)?;
            if !complete {
                self.serve(used, serving);
            }
            self.running = Some(chosen);
            self.count_at = up;
        }
        // Only now that the new one is known to run.
        self.leftovers = done.then(|| Leftovers {
            at: up + KEEP_OLD,
            models: stored.iter().map(|m| m.id).filter(|m| *m != id).collect(),
            dirs: (self.listed.iter().map(|p| p.dir.clone()))
                .filter(|dir| *dir != new.dir)
                .collect(),
            after: 0,
        });
        Ok(Ok(()))
    }

    /// Loads the picture halves of `new`, numbered `id`, and of the one beside it, numbered `beside`, and sets a worker to
    /// them. The one there was goes on if that fails.
    fn start(
        &mut self,
        store: SearchStore,
        id: i64,
        done: bool,
        beside: i64,
        (new, old): &(Package, Option<Package>),
        now_us: i64,
    ) -> Result<()> {
        let models = self.shared.models.clone();
        let pictures = |package: &Package, id| -> Result<Model> {
            let loaded = models.pictures(&package.dir);
            Ok(Model {
                id,
                side: package.side,
                pictures: loaded.with_context(|| format!("loading {}", package.key))?,
            })
        };
        let beside = old.as_ref().map(|old| pictures(old, beside)).transpose()?;
        let reader = StoreReader::open(&self.db, &self.images)?;
        let model = pictures(new, id)?;
        let mut worker = Worker::new(store, reader, model, done, beside, now_us)?;
        worker.after(self.failed_on);
        self.worker = Some(worker);
        self.filling = Some(id);
        Ok(())
    }

    /// Deletes a little of what older models left.
    fn tidy(&mut self, up: Duration) -> Duration {
        let Some(left) = self.leftovers.as_mut().filter(|l| up >= l.at) else {
            return TURN;
        };
        if let Some(model) = left.models.last() {
            left.at = up + DROP_EVERY;
            let dropped = SearchStore::open(&self.db);
            match dropped.and_then(|mut s| s.drop_model(*model, left.after)) {
                Ok(Some(after)) => left.after = after,
                Ok(None) => {
                    left.after = 0;
                    left.models.pop();
                }
                Err(error) => {
                    eprintln!("deleting an old search model's vectors: {error}; it goes on later");
                    left.at = up + LONGEST_WAIT;
                    return TURN;
                }
            }
            return DROP_EVERY;
        }
        let dirs = std::mem::take(&mut left.dirs);
        self.leftovers = None;
        lock(&self.shared.state)
            .dirs
            .retain(|(_, d)| !dirs.contains(d));
        for dir in dirs {
            if let Err(error) = self.shared.models.remove(&dir) {
                eprintln!(
                    "deleting the old search model in {}: {error}",
                    dir.display()
                );
            }
        }
        TURN
    }

    /// Tells the API and the status how things are.
    fn publish(&mut self, up: Duration, now_us: i64) {
        if let (Some(worker), Some((_, serving))) = (&self.worker, &mut self.serving) {
            if self.filling == Some(serving.model) {
                serving.searched_from_us = worker.filled_from(now_us);
            }
            if up >= self.count_at {
                self.count_at = up + COUNT;
                self.waiting = worker
                    .waiting(serving.model, now_us)
                    .unwrap_or(self.waiting);
            }
        }
        let status = match &self.serving {
            Some((package, serving)) => {
                let state = match serving.searched_from_us {
                    _ if self.failed => "failed",
                    Some(_) => "filling",
                    None => "ready",
                };
                let key = Some(package.key.clone());
                status(state, key, self.waiting, serving.searched_from_us, None)
            }
            None => {
                let percent = self.pull.percent();
                let state = match self.pull.failure() {
                    _ if percent.is_some() => "downloading",
                    Some(Kind::Absent | Kind::Unsuitable) => "unavailable",
                    Some(_) => "failed",
                    None if self.failed => "failed",
                    // About to begin, or just arrived.
                    None if self.pull.search_model().is_some() => "downloading",
                    None => "unavailable",
                };
                status(state, None, 0, None, percent)
            }
        };
        let mut state = lock(&self.shared.state);
        // The setting may have been switched off meanwhile: the next turn sees to that.
        state.status = status;
        state.serving = self.serving.as_ref().map(|(_, s)| *s);
    }
}

fn status(
    state: &str,
    model: Option<String>,
    waiting: u64,
    searched_from_us: Option<i64>,
    downloaded_percent: Option<u8>,
) -> Option<SearchStatus> {
    Some(SearchStatus {
        state: state.to_owned(),
        model,
        // The API's integers go to 2^53, and no count of events comes near.
        waiting: waiting.try_into().ok()?,
        searched_from_us: searched_from_us.and_then(|t| t.try_into().ok()),
        downloaded_percent,
    })
}
