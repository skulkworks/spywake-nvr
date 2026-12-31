//! Look again: the detector the cameras run on now goes over video that is already
//! kept, and what it finds that isn't there is added to the events.
//!
//! - **It only adds.** What to add is decided by [`sw_replay::later`] and stored by
//!   [`AnalysisStore::add_found`], which can only insert.
//! - **It tells nobody.** What it finds never becomes a notice: there is no way from here to the delivery. Open clients
//!   are told through the mirror as they are of an event that has ended, marked as found later.
//! - **The cameras come first, then checks.** It runs on the checks' thread, takes a turn for every picture as they do
//!   ([`crate::background`]), and lets a waiting check go first between two pictures ([`crate::checks::Between`]).
//! - **It costs no live picture.** Its pictures are written on a thread and a connection of its own
//!   ([`ImagesHand::look`]), and its rows, on another, in short transactions that wait for no drive but the database's.
//! - **It goes on after a restart.** Its notes are in the store, written in the same transaction as what it adds, so the
//!   place it goes on from is always the one up to which everything has been added.
use crate::analysis::equipment::Equipment;
use crate::analysis::hand::{ImagesHand, NotRun};
use crate::analysis::store::WakingMirror;
use crate::background::{Room, Turn, Who, wait};
use crate::checks::{Between, Checks, Progress};
use crate::trials::{Look, Maker};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};
use sw_analysis::camera::SnapshotAsk;
use sw_analysis::outputs::Mirror;
use sw_analysis::replay::check::{Boxes, Halt, Host, Side, check};
use sw_analysis::replay::gather::{Gather, Gathered};
use sw_analysis::runtime::LoadedDetector;
use sw_analysis_store::{
    AnalysisStore, FoundEvent, IncidentQuery, IncidentRecord, NewRun, Ready, StoreError,
    StoreReader,
};
use sw_api::{
    Id, NewRerun, Rerun, RerunDay, RerunOffer, RerunState, RerunVideo, Reruns, TimeUs, Uint,
};
use sw_cadence::GiveWay;
use sw_control::{AnalysisChange, Authorized, Control, Credential, Error, Result};
use sw_geom::Us;
use sw_incident::IncidentState;
use sw_replay::later::{NEAR_US, Shown, is_there, new_tracks};
use sw_replay::video::{Span, WARM_US, length};
use sw_serve::{Later, RerunMaker};
use sw_store::drive::Refused;
use sw_track::report::ReportOut;
use sw_vision::{Picture, WebpEncoder};
use uuid::Uuid;

/// How often what was found is added, and the place written down: this much is looked at again after a crash.
const ADD_EVERY: Duration = Duration::from_secs(60);
/// The most events added in one transaction, which others that write wait for.
const AT_ONCE: usize = 12;
/// How long after a moment has been looked at an event can still turn out to have been going on at it, beside what is kept
/// before an event.
const SLACK_US: Us = 10_000_000;
/// How far past a day's end is looked, for the events that began before it to end.
const TAIL_US: Us = 60_000_000;
/// The last minutes are left alone: their events are still being made.
const NOT_YET_US: Us = 600_000_000;
/// How long it waits before it tries again what failed.
const RETRY: Duration = Duration::from_secs(60);
/// For how long one that was paused or ended tries to store what it had found by then.
const LAST: Duration = Duration::from_secs(2);
/// How soon it asks again for a store or a drive that is busy.
const MOMENT: Duration = Duration::from_millis(50);
/// How long the pictures' drive may take for one call before it counts as away.
const DRIVE: Duration = Duration::from_secs(10);
/// How often a day is begun without getting on before it is left out.
const TRIES: u32 = 5;
/// How long after its start the server leaves the detector to the cameras alone.
const SETTLE: Duration = Duration::from_secs(5);
/// It waits longer than this before it says so.
const SAY_AFTER: Duration = Duration::from_secs(3);
/// The most looks that go on or wait.
const MOST: usize = 20;
/// How much faster than it was recorded video is looked at, before that was measured here: on an M4 Mac mini beside nine
/// cameras.
const SPEED: f64 = 5.7;
/// How much has to have been looked at to say how fast it goes.
const MEASURED_US: f64 = 300e6;
/// How long the notes of one that ended are kept: the video it was about is gone by then.
const KEPT_US: Us = 40 * 86_400_000_000;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn uint(n: Us) -> Result<Uint> {
    Ok(Uint::try_from(u64::try_from(n).unwrap_or(0))?)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    /// There is video left to look at.
    Going,
    Finished,
    Stopped,
    NoModel,
    TakingAway,
}

/// A day with video: its name, when it is, and how much each camera has of it.
type KeptDay = (String, Span, Vec<(Id, Us)>);

/// A day of one camera.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Day {
    camera: Id,
    from_us: Us,
    to_us: Us,
    /// The video there was of it when the look was asked for.
    video_us: Us,
    /// How much of that is done.
    done_us: Us,
    /// Everything before this has been looked at, and what was found has been added.
    at_us: Us,
    done: bool,
    /// How often it was begun since it last got on.
    tries: u32,
    /// It couldn't be read to its end.
    unread: bool,
}

/// What is written down of a look.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Notes {
    cameras: Vec<Id>,
    start_us: Us,
    end_us: Us,
    made_us: Us,
    ended_us: Option<Us>,
    phase: Phase,
    paused: bool,
    model: Option<String>,
    days: Vec<Day>,
    added: u64,
    /// How long it has worked, and how much video it got through in that time.
    took_s: f64,
    did_us: f64,
}

impl Day {
    fn new(camera: Id, (from_us, to_us): Span, video_us: Us) -> Day {
        Day {
            camera,
            from_us,
            to_us,
            video_us,
            done_us: 0,
            at_us: from_us,
            done: false,
            tries: 0,
            unread: false,
        }
    }
}

impl Notes {
    fn new(cameras: Vec<Id>, days: Vec<Day>, (start_us, end_us): Span, made_us: Us) -> Notes {
        Notes {
            cameras,
            start_us,
            end_us,
            made_us,
            ended_us: None,
            phase: Phase::Going,
            paused: false,
            model: None,
            days,
            added: 0,
            took_s: 0.0,
            did_us: 0.0,
        }
    }

    fn next_day(&self) -> Option<usize> {
        self.days.iter().position(|d| !d.done)
    }

    /// Nothing more is done: what somebody asked for meanwhile, to stop it or to take it away, stands.
    fn end(&mut self, phase: Phase) {
        if self.phase == Phase::Going {
            (self.phase, self.ended_us) = (phase, Some(sw_ingest::wall_clock_us()));
        }
    }

    /// The day `n` is done, and with the last the look.
    fn day_done(&mut self, n: usize, unread: bool) {
        let day = &mut self.days[n];
        (day.done, day.unread, day.done_us) = (true, unread, day.video_us);
        if self.next_day().is_none() {
            self.end(Phase::Finished);
        }
    }

    /// Whether `other` asks for the same: today's end moves on, so its last day counts and not its last moment.
    fn same(&self, other: &Notes) -> bool {
        let last = |notes: &Notes| notes.days.first().map(|d| d.from_us);
        self.cameras == other.cameras
            && self.start_us == other.start_us
            && last(self) == last(other)
    }

    fn speed(&self) -> Option<f64> {
        (self.did_us >= MEASURED_US && self.took_s > 0.0)
            .then(|| (self.did_us / 1e6 / self.took_s).max(0.01))
    }
}

/// Why it doesn't get on right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Waits {
    Cameras,
    Check,
    Disk,
}

struct Job {
    id: Uuid,
    notes: Notes,
    /// How far the day under way is, beyond what is written down.
    ahead_us: Us,
    waits: Option<(Waits, Instant)>,
}

impl Job {
    fn new(id: Uuid, notes: Notes) -> Job {
        Job {
            id,
            notes,
            ahead_us: 0,
            waits: None,
        }
    }
}

#[derive(Default)]
struct Jobs {
    /// In the order they were asked for.
    list: Vec<Job>,
    stopped: bool,
}

impl Jobs {
    fn find(&mut self, id: Uuid) -> Option<&mut Job> {
        self.list.iter_mut().find(|j| j.id == id)
    }
}

/// What to do next.
enum Next {
    TakeAway(Uuid),
    Look(Uuid, usize),
}

/// The looks again of the server.
#[derive(Clone)]
pub(crate) struct LookAgain(Arc<Inner>);

struct Inner {
    data: PathBuf,
    /// The folder of the store: the data directory, but for one that is measured.
    kept_in: PathBuf,
    measured: Option<Arc<Measured>>,
    maker: Arc<Maker>,
    checks: Checks,
    hand: ImagesHand,
    recorder: sw_serve::Recorder,
    jobs: Mutex<Jobs>,
    wake: Condvar,
    /// The connection for the notes and the rows of what is added; for one at a time, so what is written last is what was
    /// so last. Nothing that waits for the pictures' drive is done with it.
    store: Mutex<Option<AnalysisStore>>,
    /// The one that is measured, which ends with the server too.
    trial: Mutex<Weak<Inner>>,
    began: Instant,
}

/// Why something wasn't written.
enum NotWritten {
    /// Others write to the database, or live pictures are being stored: in a moment.
    Busy,
    /// The pictures' disk is away, or doesn't answer.
    Away,
    Failed(String),
}

impl From<StoreError> for NotWritten {
    fn from(error: StoreError) -> NotWritten {
        use rusqlite::ErrorCode::{DatabaseBusy, DatabaseLocked};
        match error {
            StoreError::ImageVolumeAway(_) => NotWritten::Away,
            StoreError::Sql(e)
                if matches!(e.sqlite_error_code(), Some(DatabaseBusy | DatabaseLocked)) =>
            {
                NotWritten::Busy
            }
            error => NotWritten::Failed(error.to_string()),
        }
    }
}

impl LookAgain {
    /// Takes up what the server was doing when it stopped, and hands itself to the checks' thread.
    pub(crate) fn start(
        data: PathBuf,
        maker: Arc<Maker>,
        checks: Checks,
        hand: ImagesHand,
        recorder: sw_serve::Recorder,
    ) -> LookAgain {
        let look = LookAgain(Arc::new(Inner {
            kept_in: data.clone(),
            measured: None,
            data,
            maker,
            checks: checks.clone(),
            hand,
            recorder,
            jobs: Mutex::default(),
            wake: Condvar::new(),
            store: Mutex::new(None),
            trial: Mutex::default(),
            began: Instant::now(),
        }));
        match look.0.stored() {
            Ok(list) => lock(&look.0.jobs).list = list,
            Err(error) => eprintln!("the looks again at kept video can't be read: {error}"),
        }
        checks.set_between(Arc::new(look.clone()));
        look
    }
}

impl Inner {
    fn equipment(&self) -> &Equipment {
        self.checks.equipment()
    }

    /// Runs the checks that wait. One that is measured isn't on their thread, and leaves them to it.
    fn checks_first(&self) {
        if self.measured.is_none() {
            self.checks.first();
        }
    }

    /// Waits for as long as one that is measured is held.
    fn held(&self) {
        while let Some(measured) = &self.measured
            && measured.held.load(Ordering::Acquire)
            && !lock(&self.jobs).stopped
        {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn reader(&self) -> std::result::Result<StoreReader, StoreError> {
        let (store, _) = crate::analysis_config::store_paths(&self.kept_in);
        // It reads rows only, so where the pictures are doesn't matter.
        StoreReader::open(&store, &self.data)
    }

    fn stored(&self) -> std::result::Result<Vec<Job>, StoreError> {
        let now = sw_ingest::wall_clock_us();
        let mut list = Vec::new();
        for (id, doc) in self.reader()?.looks()? {
            // Written by a newer server, say: left as it is.
            let Ok(notes) = serde_json::from_str::<Notes>(&doc) else {
                eprintln!("the notes of the look again {id} can't be read");
                continue;
            };
            let old = notes.ended_us.is_some_and(|at| at < now - KEPT_US);
            if old && notes.phase != Phase::TakingAway {
                if self.write(|s| s.forget_look(id)).is_err() {
                    eprintln!("the notes of the look again {id} can't be deleted");
                }
                continue;
            }
            list.push(Job::new(id, notes));
        }
        Ok(list)
    }

    /// Runs `call`, which touches the database alone.
    fn write<R>(
        &self,
        call: impl FnOnce(&mut AnalysisStore) -> std::result::Result<R, StoreError>,
    ) -> std::result::Result<R, NotWritten> {
        self.write_with(&mut lock(&self.store), call)
    }

    fn write_with<R>(
        &self,
        store: &mut Option<AnalysisStore>,
        call: impl FnOnce(&mut AnalysisStore) -> std::result::Result<R, StoreError>,
    ) -> std::result::Result<R, NotWritten> {
        if store.is_none() {
            let opened = self.hand.open();
            *store = Some(opened.map_err(|e| NotWritten::Failed(format!("{e:#}")))?);
        }
        match store {
            Some(store) => Ok(call(store)?),
            None => Err(NotWritten::Busy),
        }
    }

    /// Runs `call`, which needs the pictures' drive, unless live pictures do.
    fn on_drive<R: Send + 'static>(
        &self,
        call: impl FnOnce(&mut AnalysisStore) -> std::result::Result<R, StoreError> + Send + 'static,
    ) -> std::result::Result<R, NotWritten> {
        // One that is measured has a hand of its own: the live pictures are the other's.
        if self.measured.as_ref().is_some_and(|m| m.live.busy()) {
            return Err(NotWritten::Busy);
        }
        match self.hand.look(DRIVE, call) {
            Ok(done) => Ok(done?),
            Err(NotRun::Refused(Refused::Busy)) => Err(NotWritten::Busy),
            Err(NotRun::Refused(Refused::Late)) => Err(NotWritten::Away),
            Err(error) => Err(NotWritten::Failed(error.to_string())),
        }
    }

    /// Changes the notes of a look for good: what isn't written isn't changed.
    fn change<R>(&self, id: Uuid, change: impl Fn(&mut Notes) -> Result<R>) -> Result<R> {
        let done = {
            let mut store = lock(&self.store);
            let mut notes = {
                let mut jobs = lock(&self.jobs);
                let job = jobs.find(id).ok_or(Error::Rule("not_found"))?;
                job.notes.clone()
            };
            let done = change(&mut notes)?;
            let doc = serde_json::to_string(&notes)?;
            match self.write_with(&mut store, |s| s.put_look(id, &doc)) {
                Ok(()) => {}
                Err(NotWritten::Failed(why)) => {
                    eprintln!("the notes of a look again can't be written: {why}");
                    return Err(Error::Unavailable);
                }
                Err(_) => return Err(Error::Unavailable),
            }
            let mut jobs = lock(&self.jobs);
            let job = jobs.find(id).ok_or(Error::Rule("not_found"))?;
            job.notes = notes;
            done
        };
        self.wake.notify_all();
        self.checks.wake();
        Ok(done)
    }

    /// Waits up to `rest`, or until something about `id` changed. False when it isn't to go on.
    fn rest(&self, id: Uuid, rest: Duration) -> bool {
        let until = Instant::now() + rest;
        let mut jobs = lock(&self.jobs);
        loop {
            if !goes_on(&mut jobs, id) {
                return false;
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return true;
            }
            jobs = match self.wake.wait_timeout(jobs, left) {
                Ok((jobs, _)) => jobs,
                Err(e) => e.into_inner().0,
            };
        }
    }

    fn waits(&self, id: Uuid, why: Option<Waits>) {
        if let Some(job) = lock(&self.jobs).find(id) {
            job.waits = match (why, job.waits) {
                (Some(why), Some((was, since))) if was == why => Some((was, since)),
                (why, _) => why.map(|why| (why, Instant::now())),
            };
        }
    }

    /// What to do next: what is to be taken away first, then the look that was asked for first.
    fn next(&self) -> Option<Next> {
        let jobs = lock(&self.jobs);
        if jobs.stopped {
            return None;
        }
        let mut list = jobs.list.iter();
        if let Some(job) = list.clone().find(|j| j.notes.phase == Phase::TakingAway) {
            return Some(Next::TakeAway(job.id));
        }
        let job = list.find(|j| j.notes.phase == Phase::Going && !j.notes.paused)?;
        Some(Next::Look(job.id, job.notes.next_day()?))
    }

    fn take_away(&self, id: Uuid) {
        let more = self.on_drive(move |s| {
            let more = s.take_away(id)?;
            if !more {
                s.forget_look(id)?;
            }
            Ok(more)
        });
        match more {
            Ok(true) => {
                self.waits(id, None);
                // Room for live analysis to write.
                std::thread::sleep(MOMENT);
            }
            Ok(false) => lock(&self.jobs).list.retain(|j| j.id != id),
            Err(why) => {
                let rest = match why {
                    NotWritten::Busy => MOMENT,
                    NotWritten::Away => {
                        self.waits(id, Some(Waits::Disk));
                        RETRY
                    }
                    NotWritten::Failed(why) => {
                        eprintln!("what a look again added can't be taken away: {why}");
                        RETRY
                    }
                };
                // Between checks, and until the server stops.
                let until = Instant::now() + rest;
                while Instant::now() < until && !lock(&self.jobs).stopped {
                    self.checks_first();
                    std::thread::sleep(MOMENT);
                }
            }
        }
    }

    /// The cameras' settings as they are now: of `only`, or of all.
    fn cameras(&self, only: Option<&Id>) -> Result<Vec<Look>> {
        Control::open(&self.data)?.read(Credential::Owner, "unix", |a| self.maker.as_saved(a, only))
    }

    /// Looks at one day of a camera, from where its notes say.
    fn look(&self, id: Uuid, n: usize, kit: &mut Kit) {
        let begun = self.change(id, |notes| {
            if notes.phase != Phase::Going {
                return Err(Error::Rule("conflict"));
            }
            let day = &mut notes.days[n];
            day.tries += 1;
            Ok((day.clone(), day.tries > TRIES))
        });
        let (day, given_up) = match begun {
            Ok(begun) => begun,
            Err(_) => {
                self.rest(id, RETRY);
                return;
            }
        };
        let done = |unread: bool| {
            let noted = self.change(id, |notes| {
                notes.day_done(n, unread);
                Ok(())
            });
            if noted.is_err() {
                self.rest(id, RETRY);
            }
        };
        if given_up {
            eprintln!(
                "a day of camera {} can't be looked at again: it was begun {TRIES} times without getting on",
                day.camera.as_str()
            );
            return done(true);
        }
        let ended = catch_unwind(AssertUnwindSafe(|| self.look_at(id, (n, &day), kit)))
            .unwrap_or_else(|_| Err(Ended::Failed("it failed unexpectedly".into())));
        if let Some(job) = lock(&self.jobs).find(id) {
            job.ahead_us = 0;
        }
        match ended {
            // The other days of a camera that was removed end as soon as they are begun.
            Ok(()) | Err(Ended::Removed) => done(false),
            Err(Ended::Halted) => {}
            Err(Ended::NoModel) => {
                let _ = self.change(id, |notes| {
                    notes.end(Phase::NoModel);
                    Ok(())
                });
            }
            Err(Ended::Away) => {
                // Nothing is wrong with the day: it isn't counted as a try.
                let _ = self.change(id, |notes| {
                    let day = &mut notes.days[n];
                    day.tries = day.tries.saturating_sub(1);
                    Ok(())
                });
                self.waits(id, Some(Waits::Disk));
                self.pause_for(id, RETRY);
            }
            Err(Ended::Failed(why)) => {
                eprintln!(
                    "a look again at camera {} failed: {why}",
                    day.camera.as_str()
                );
                kit.loaded = None;
                self.pause_for(id, RETRY);
            }
        }
    }

    /// Waits before another try, with checks going first.
    fn pause_for(&self, id: Uuid, rest: Duration) {
        let until = Instant::now() + rest;
        while Instant::now() < until && self.rest(id, Duration::from_millis(200)) {
            self.checks_first();
        }
    }

    fn look_at(
        &self,
        id: Uuid,
        (n, day): (usize, &Day),
        kit: &mut Kit,
    ) -> std::result::Result<(), Ended> {
        let failed = |e: &dyn std::fmt::Display| Ended::Failed(e.to_string());
        let looks = self.cameras(Some(&day.camera)).map_err(|e| failed(&e))?;
        let look = looks.first().ok_or(Ended::Removed)?;
        let span = (day.from_us, day.to_us);
        let Some((kind, video, kept)) = look.video(span) else {
            // Gone with the days since, or on a disk that is away.
            let away = |v: &crate::kept_video::KeptVideo| v.stretches(span.0, span.1).is_err();
            let away = look.videos().iter().any(|(_, v)| away(v));
            return if away { Err(Ended::Away) } else { Ok(()) };
        };
        let model = look.model().ok_or(Ended::NoModel)?;
        let config = look.saved(kind).map_err(|e| failed(&e))?;
        let slack_us = config.incidents.pre_roll_us.max(0) + SLACK_US;
        let reader = self.reader().map_err(|e| failed(&e))?;
        let there = shown(&reader, day.camera.as_str(), span, id).map_err(|e| failed(&e))?;
        let mut eye = Eye {
            inner: self,
            id,
            day,
            n,
            kit,
            run: self
                .equipment()
                .run(&model, look.compute())
                .map_err(|e| failed(&e))?,
            reader,
            there,
            room: self.equipment().room(),
            kept,
            slack_us,
            gather: Gather::default(),
            encoder: WebpEncoder::new(),
            at_us: day.at_us,
            added_at: Instant::now(),
            worked: Instant::now(),
            worked_from_us: day.at_us,
            not_added: None,
        };
        eye.load(&model, look.compute())?;
        self.change(id, |notes| {
            notes.model = Some(model.clone());
            Ok(())
        })
        .map_err(|e| failed(&e))?;
        // Also after an update of the model half-way: what is looked at with it needn't be offered.
        let _ = self.write(|s| s.offered(&model));
        let stretch = (day.at_us - WARM_US, day.to_us + TAIL_US);
        let footage = video
            .footage(stretch.0, stretch.1)
            .map_err(|e| failed(&e))?;
        if !footage.has_footage() {
            return Ok(());
        }
        let decoder = self.equipment().decoder(day.camera.as_str(), look.aspect());
        let decoder = decoder.map_err(|e| failed(&format!("no decoder: {e}")))?;
        let sides = vec![Side {
            config,
            detector: 0,
        }];
        match check(Box::new(footage), decoder, stretch, sides, &mut eye) {
            Ok(()) => eye.add(Us::MAX),
            Err(Halt::Failed(why)) => Err(Ended::Failed(why)),
            Err(Halt::Stopped) => {
                if let Some(why) = eye.not_added.take() {
                    return Err(why);
                }
                // Paused or ended by someone: what was found by now is kept, and it goes on from there.
                if !lock(&self.jobs).stopped {
                    eye.add(eye.settled_us())?;
                }
                Err(Ended::Halted)
            }
        }
    }

    /// Tells the open clients of events that were added.
    fn tell(&self, ids: &[Uuid], reader: &StoreReader) {
        let changes = ids.iter().filter_map(|id| reader.incident(*id).ok()?);
        let changes: Vec<AnalysisChange> = changes
            .map(|record| {
                let item = sw_serve::incident_to_api(&record);
                AnalysisChange::IncidentEnd {
                    id: item.id,
                    incident: item.incident,
                }
            })
            .collect();
        let told = Control::open(&self.data).and_then(|control| {
            WakingMirror {
                control,
                recorder: self.recorder.clone(),
                hold: None,
            }
            .publish(changes)
        });
        // They read the events again when they are opened.
        if let Err(error) = told {
            eprintln!("open apps weren't told of events found later: {error}");
        }
    }

    fn said(&self, job: &Job, first: bool, speed: f64) -> Result<Rerun> {
        let notes = &job.notes;
        let total: Us = notes.days.iter().map(|d| d.video_us).sum();
        let done: Us = notes.days.iter().map(|d| d.done_us).sum();
        let done = (done + job.ahead_us).min(total);
        let waits = job.waits.filter(|(_, since)| since.elapsed() >= SAY_AFTER);
        let state = match notes.phase {
            Phase::Finished => RerunState::Finished,
            Phase::Stopped => RerunState::Stopped,
            Phase::NoModel => RerunState::Failed,
            Phase::TakingAway => RerunState::TakingAway,
            Phase::Going if notes.paused => RerunState::Paused,
            Phase::Going if !first => RerunState::Queued,
            Phase::Going if waits.is_some() => RerunState::Waiting,
            Phase::Going => RerunState::Running,
        };
        let reason = match (state, waits) {
            (RerunState::Failed, _) => Some("no_model"),
            (RerunState::Waiting | RerunState::TakingAway, Some((why, _))) => Some(match why {
                Waits::Cameras => "cameras",
                Waits::Check => "check",
                Waits::Disk => "disk",
            }),
            _ => None,
        };
        let left = notes.phase == Phase::Going;
        Ok(Rerun {
            id: job.id.to_string().try_into()?,
            state,
            reason: reason.map(str::to_owned),
            camera_ids: notes.cameras.clone(),
            start_us: TimeUs::try_from(notes.start_us)?,
            end_us: TimeUs::try_from(notes.end_us)?,
            made_us: TimeUs::try_from(notes.made_us)?,
            ended_us: notes.ended_us.map(TimeUs::try_from).transpose()?,
            model: notes.model.clone(),
            total_us: uint(total)?,
            done_us: uint(done)?,
            left_s: left
                .then(|| uint(takes_s(total - done, speed)))
                .transpose()?,
            added: Uint::try_from(notes.added)?,
            unread_days: uint(notes.days.iter().filter(|d| d.unread).count() as Us)?,
        })
    }

    /// How a look stands.
    fn one(&self, id: Uuid) -> Result<Rerun> {
        let mut all = self.every()?;
        let place = all.iter().position(|r| r.id.as_str() == id.to_string());
        Ok(all.swap_remove(place.ok_or(Error::Rule("not_found"))?))
    }

    /// Every look, the newest first.
    fn every(&self) -> Result<Vec<Rerun>> {
        let jobs = lock(&self.jobs);
        let going = |j: &&Job| j.notes.phase == Phase::Going && !j.notes.paused;
        let first = jobs.list.iter().find(going).map(|j| j.id);
        let speed = speed(&jobs);
        let said = jobs.list.iter().rev();
        said.map(|j| self.said(j, first == Some(j.id), speed))
            .collect()
    }

    /// The days with video of `looks`, the newest first, each with how much every camera has of it.
    fn days(&self, looks: &[Look]) -> Result<Vec<KeptDay>> {
        let zone = self.maker.zone();
        let end = sw_control::now_us()? - NOT_YET_US;
        let mut days: BTreeMap<Us, KeptDay> = BTreeMap::new();
        for look in looks {
            // Of a stream that can't be read now there is none.
            let videos = look.videos().iter();
            let kept: Vec<Vec<Span>> = videos
                .filter_map(|(_, v)| v.stretches(0, end).ok())
                .collect();
            let Some(oldest) = kept.iter().filter_map(|k| k.first()).map(|s| s.0).min() else {
                continue;
            };
            let at = Timestamp::from_microsecond(oldest).map_err(|_| Error::Unavailable)?;
            let mut date = zone.to_datetime(at).date();
            loop {
                let next = date.tomorrow().map_err(|_| Error::Unavailable)?;
                let from = sw_serve::local_midnight_us(date, zone)?;
                if from >= end {
                    break;
                }
                let span = (from, sw_serve::local_midnight_us(next, zone)?.min(end));
                let video = kept.iter().map(|k| length(k, span)).max().unwrap_or(0);
                if video > 0 {
                    let day = days.entry(from);
                    let day = day.or_insert_with(|| (date.to_string(), span, Vec::new()));
                    day.2.push((look.camera().clone(), video));
                }
                date = next;
            }
        }
        Ok(days.into_values().rev().collect())
    }

    fn begin(&self, looks: &[Look], new: &NewRerun) -> Result<Rerun> {
        let asked = (i64::from(new.start_us), i64::from(new.end_us));
        let mut cameras: Vec<Id> = looks.iter().map(|l| l.camera().clone()).collect();
        cameras.sort();
        let days: Vec<Day> = self
            .days(looks)?
            .into_iter()
            .filter(|(_, span, _)| span.0 < asked.1 && asked.0 < span.1)
            .flat_map(|(_, span, videos)| {
                let day = move |(camera, video_us)| Day::new(camera, span, video_us);
                videos.into_iter().map(day)
            })
            .collect();
        let (Some(last), Some(first)) = (days.first(), days.last()) else {
            return Err(Error::Invalid {
                reason: "no_video",
                message: "No video is kept of those days.".into(),
                field: None,
            });
        };
        let model = looks.first().and_then(Look::model);
        let span = (first.from_us, last.to_us);
        let notes = Notes::new(cameras, days, span, sw_control::now_us()?);
        let id = {
            let mut jobs = lock(&self.jobs);
            let going = |j: &&Job| j.notes.phase == Phase::Going;
            // Pressed twice, or on two devices.
            let mut there = jobs.list.iter().filter(going);
            if let Some(id) = there.find(|j| j.notes.same(&notes)).map(|j| j.id) {
                drop(jobs);
                return self.one(id);
            }
            if jobs.stopped {
                return Err(Error::Unavailable);
            }
            if jobs.list.iter().filter(going).count() >= MOST {
                return Err(Error::Rule("conflict"));
            }
            let id = Uuid::new_v4();
            jobs.list.push(Job::new(id, notes));
            id
        };
        // Written before it is answered; one that can't be is none.
        if let Err(error) = self.change(id, |_| Ok(())) {
            lock(&self.jobs).list.retain(|j| j.id != id);
            return Err(error);
        }
        if let Some(model) = model {
            let _ = self.write(|s| s.offered(&model));
        }
        self.one(id)
    }

    fn offer(&self) -> Result<Option<RerunOffer>> {
        let Some(model) = self.equipment().running() else {
            return Ok(None);
        };
        let read = || -> std::result::Result<Option<RerunOffer>, StoreError> {
            let reader = self.reader()?;
            let ran = reader.ran_on()?;
            // The first the cameras ever ran on has nothing older to look at.
            let since = ran.iter().skip(1).find(|r| r.model == model);
            let Some(since) = since.filter(|_| !reader.was_offered(&model).unwrap_or(true)) else {
                return Ok(None);
            };
            Ok(TimeUs::try_from(since.since_us)
                .ok()
                .map(|since_us| RerunOffer { model, since_us }))
        };
        read().map_err(|_| Error::Unavailable)
    }
}

fn goes_on(jobs: &mut Jobs, id: Uuid) -> bool {
    !jobs.stopped
        && jobs
            .find(id)
            .is_some_and(|j| j.notes.phase == Phase::Going && !j.notes.paused)
}

/// How much faster than it was recorded video is looked at: as last measured here.
fn speed(jobs: &Jobs) -> f64 {
    let mut measured = jobs.list.iter().rev().filter_map(|j| j.notes.speed());
    measured.next().unwrap_or(SPEED)
}

fn takes_s(video_us: Us, speed: f64) -> Us {
    (video_us.max(0) as f64 / 1e6 / speed).ceil() as Us
}

/// The events with something recognised of `camera` near `at`, as the look `look` sees them.
fn shown(
    reader: &StoreReader,
    camera: &str,
    at: Span,
    look: Uuid,
) -> std::result::Result<Vec<Shown>, StoreError> {
    let mut query = IncidentQuery {
        cameras: vec![camera.to_owned()],
        kinds: vec!["object".to_owned()],
        start_us: Some(at.0.saturating_sub(2 * NEAR_US)),
        end_us: Some(at.1.saturating_add(2 * NEAR_US)),
        ascending: true,
        ..IncidentQuery::default()
    };
    let one = |r: &IncidentRecord| Shown {
        span: (
            r.row.activity_start_us,
            r.row.end_us.map(|_| r.row.activity_end_us),
        ),
        own: r.found_later.as_ref().is_some_and(|f| f.look == Some(look)),
        split: r.row.end_reason.as_deref() == Some("split"),
    };
    let mut out = Vec::new();
    loop {
        let (page, next) = reader.incidents(&query)?;
        out.extend(page.iter().map(one));
        match next {
            Some(cursor) => query.cursor = Some(cursor),
            None => return Ok(out),
        }
    }
}

/// `event` as it is to be added: `None` when it is there, or isn't an event without what is.
fn new_event(
    reader: &StoreReader,
    camera: &str,
    look: Uuid,
    event: Gathered,
) -> std::result::Result<Option<FoundEvent>, StoreError> {
    let at = event.span();
    if is_there(at, &shown(reader, camera, at, look)?) {
        return Ok(None);
    }
    let there: Vec<_> = reader
        .camera_tracks(camera, event.start_us(), at.1, true)?
        .into_iter()
        .filter(|(track, _)| track.row.confirmed_us.is_some())
        .map(|(track, samples)| (track.row.class, samples))
        .collect();
    let keep = new_tracks(event.tracks(), &there);
    Ok(keep.and_then(|keep| event.event(camera, &keep)))
}

/// What the thread keeps from one day to the next.
#[derive(Default)]
struct Kit {
    loaded: Option<(String, LoadedDetector)>,
}

/// Why a day wasn't looked at to its end.
enum Ended {
    /// Paused, ended, or the server stops.
    Halted,
    /// The video's disk is away.
    Away,
    /// The camera was removed.
    Removed,
    NoModel,
    Failed(String),
}

/// The look itself, at one day.
struct Eye<'a> {
    inner: &'a Inner,
    id: Uuid,
    /// The day, as its notes said when it was begun, and its place in them.
    day: &'a Day,
    n: usize,
    kit: &'a mut Kit,
    run: NewRun,
    reader: StoreReader,
    /// The events there were when it began.
    there: Vec<Shown>,
    room: Arc<Room>,
    /// The day's video.
    kept: Vec<Span>,
    slack_us: Us,
    gather: Gather,
    encoder: WebpEncoder,
    at_us: Us,
    added_at: Instant,
    /// Since when, and from where, its speed is measured.
    worked: Instant,
    worked_from_us: Us,
    /// What was found couldn't be added, and why: the place stays where it was, so that it is found again.
    not_added: Option<Ended>,
}

impl Eye<'_> {
    /// Leave to use what the detector runs on, after the checks that wait, however long that takes.
    fn turn(&self) -> std::result::Result<Turn, Halt> {
        loop {
            self.may_go_on()?;
            match self.room.turn(Who::Check) {
                Ok(turn) => {
                    self.inner.waits(self.id, None);
                    return Ok(turn);
                }
                Err(why @ GiveWay::Moment) => std::thread::sleep(wait(why)),
                Err(why @ GiveWay::Cameras) => {
                    self.inner.waits(self.id, Some(Waits::Cameras));
                    self.inner.rest(self.id, wait(why));
                }
            }
        }
    }

    fn may_go_on(&self) -> std::result::Result<(), Halt> {
        if self.inner.measured.is_none() && self.inner.checks.waiting() {
            self.inner.waits(self.id, Some(Waits::Check));
            self.inner.checks_first();
            self.inner.waits(self.id, None);
        }
        self.inner.held();
        if goes_on(&mut lock(&self.inner.jobs), self.id) {
            Ok(())
        } else {
            Err(Halt::Stopped)
        }
    }

    fn load(&mut self, model: &str, compute: sw_api::Compute) -> std::result::Result<(), Ended> {
        if self
            .kit
            .loaded
            .as_ref()
            .is_some_and(|(key, _)| key == model)
        {
            return Ok(());
        }
        // The one before goes first, and nothing is loaded while the cameras need the engine.
        self.kit.loaded = None;
        drop(self.turn().map_err(|_| Ended::Halted)?);
        let failed = |e: String| Ended::Failed(format!("loading {model}: {e}"));
        let make = self.inner.equipment().detector(model, compute);
        let loaded = make.map_err(|e| failed(format!("{e:#}")))?();
        let loaded = loaded.map_err(|e| failed(e.to_string()))?;
        self.kit.loaded = Some((model.to_owned(), loaded));
        Ok(())
    }

    /// Up to when what was found is certain.
    fn settled_us(&self) -> Us {
        let settled = self.gather.settled_us(self.at_us, self.slack_us);
        settled.max(self.day.at_us)
    }

    /// Adds what was found and is new, and writes down that everything before `settled_us` is done.
    fn add(&mut self, settled_us: Us) -> std::result::Result<(), Ended> {
        let failed = |e: StoreError| Ended::Failed(format!("reading what is there: {e}"));
        let camera = self.day.camera.as_str().to_owned();
        let mut new = Vec::new();
        for event in self.gather.take(settled_us) {
            // What began before was gone over the last time, and what begins after the day is the next one's.
            let began = event.span().0;
            if began >= self.day.at_us && began < self.day.to_us {
                let event = new_event(&self.reader, &camera, self.id, event).map_err(failed)?;
                new.extend(event);
            }
        }
        let place = settled_us.min(self.day.to_us);
        let done_us = length(&self.kept, (self.day.from_us, place)).min(self.day.video_us);
        let worked = self.worked.elapsed().as_secs_f64();
        let did = length(&self.kept, (self.worked_from_us, self.at_us)) as f64;
        (self.worked, self.worked_from_us) = (Instant::now(), self.at_us);
        let mut ids = Vec::new();
        let chunks = new.chunks(AT_ONCE).count().max(1);
        let mut new = new.into_iter();
        for chunk in 0..chunks {
            let events: Vec<FoundEvent> = new.by_ref().take(AT_ONCE).collect();
            let last = chunk + 1 == chunks;
            let added = events.len() as u64;
            ids.extend(events.iter().map(|e| e.incident.uuid));
            self.store(events, |notes| {
                notes.added += added;
                if last {
                    let day = &mut notes.days[self.n];
                    // The place is only ever where nothing before is left to add.
                    (day.at_us, day.done_us, day.tries) = (place, done_us, 0);
                    notes.took_s += worked;
                    notes.did_us += did;
                }
            })?;
        }
        if !ids.is_empty() && self.inner.measured.is_none() {
            self.inner.tell(&ids, &self.reader);
            self.inner.equipment().events_added();
        }
        self.added_at = Instant::now();
        Ok(())
    }

    /// Stores `events` with the notes as `change` makes them, waiting for as long as the disk or the store can't take them.
    /// Checks go first meanwhile. Paused or ended by then it gives up: what isn't stored is found again when it goes on.
    fn store(
        &self,
        events: Vec<FoundEvent>,
        change: impl Fn(&mut Notes),
    ) -> std::result::Result<(), Ended> {
        let inner = self.inner;
        let since = Instant::now();
        let mut ready = None;
        while !events.is_empty() && ready.is_none() {
            let events = events.clone();
            match inner.on_drive(move |s| s.prepare_found(events)) {
                Ok(written) => ready = Some(written.ok_or(Ended::Removed)?),
                Err(why) => self.wait_for(why, since)?,
            }
        }
        loop {
            match self.note(ready.as_mut(), &change) {
                Ok(Some(true)) => break,
                Ok(Some(false)) => return Err(Ended::Removed),
                Ok(None) => return Err(Ended::Halted),
                Err(why) => self.wait_for(why, since)?,
            }
        }
        inner.waits(self.id, None);
        Ok(())
    }

    /// Adds the rows of `ready` and writes the notes as `change` makes them. False when the camera was removed, `None`
    /// when what was added is to be taken away.
    fn note(
        &self,
        ready: Option<&mut Ready>,
        change: &impl Fn(&mut Notes),
    ) -> std::result::Result<Option<bool>, NotWritten> {
        let (inner, id) = (self.inner, self.id);
        let mut store = lock(&inner.store);
        let there = lock(&inner.jobs).find(id).map(|j| j.notes.clone());
        let Some(mut notes) = there.filter(|n| n.phase != Phase::TakingAway) else {
            return Ok(None);
        };
        change(&mut notes);
        let doc = serde_json::to_string(&notes).map_err(|e| NotWritten::Failed(e.to_string()))?;
        let (run, now) = (self.run.clone(), sw_ingest::wall_clock_us());
        let added = inner.write_with(&mut store, |s| match ready {
            Some(ready) => s.add_found(id, &doc, run, ready, now),
            None => s.put_look(id, &doc).map(|()| true),
        })?;
        if added && let Some(job) = lock(&inner.jobs).find(id) {
            job.notes = notes;
            job.ahead_us = 0;
        }
        Ok(Some(added))
    }

    /// Waits before it tries again what it began `since`, with checks going first. An error when it isn't to.
    fn wait_for(&self, why: NotWritten, since: Instant) -> std::result::Result<(), Ended> {
        let rest = match why {
            NotWritten::Failed(why) => return Err(Ended::Failed(why)),
            NotWritten::Busy if since.elapsed() < DRIVE => MOMENT,
            NotWritten::Busy => {
                self.inner.waits(self.id, Some(Waits::Disk));
                MOMENT
            }
            NotWritten::Away => {
                self.inner.waits(self.id, Some(Waits::Disk));
                RETRY
            }
        };
        let until = Instant::now() + rest;
        while Instant::now() < until {
            if !self.inner.rest(self.id, MOMENT) {
                // Paused or ended while only others were writing, it still keeps what it has: that takes a moment.
                if rest > MOMENT || since.elapsed() > LAST || lock(&self.inner.jobs).stopped {
                    return Err(Ended::Halted);
                }
                std::thread::sleep(MOMENT);
            }
            self.inner.checks_first();
        }
        Ok(())
    }
}

impl Host for Eye<'_> {
    fn go_on(&mut self) -> std::result::Result<(), Halt> {
        self.may_go_on()?;
        let every = self
            .inner
            .measured
            .as_ref()
            .map_or(ADD_EVERY, |_| MEASURED_EVERY);
        if self.added_at.elapsed() >= every {
            self.add(self.settled_us()).map_err(|why| {
                self.not_added = Some(why);
                Halt::Stopped
            })?;
        }
        Ok(())
    }

    fn detect(&mut self, _detector: usize, picture: &Picture) -> std::result::Result<Boxes, Halt> {
        let turn = self.turn()?;
        let Some((_, loaded)) = &mut self.kit.loaded else {
            return Err(Halt::Failed("no detector is loaded".into()));
        };
        let began = Instant::now();
        let raw = loaded.detector.detect(picture);
        drop(turn);
        if let Some(measured) = &self.inner.measured {
            let mut seen = lock(&measured.seen);
            (seen.pictures, seen.detecting) = (seen.pictures + 1, seen.detecting + began.elapsed());
        }
        let raw = raw.map_err(|e| Halt::Failed(format!("the detector failed: {e}")))?;
        Ok(loaded.classes.apply(&raw, 0.0))
    }

    fn looked(&mut self, at_us: Us, _after_us: Option<Us>) {
        self.at_us = at_us;
        if let Some(measured) = &self.inner.measured {
            lock(&measured.seen).looked_us = length(&self.kept, (self.day.at_us, at_us));
        }
        if let Some(job) = lock(&self.inner.jobs).find(self.id) {
            let done = length(&self.kept, (self.day.from_us, at_us));
            job.ahead_us = (done - job.notes.days[self.n].done_us).max(0);
        }
    }

    fn picture(&mut self, _side: usize, ask: &SnapshotAsk, picture: &Picture) {
        // Most of what is found is there already and needs none.
        if !is_there((ask.at_us, ask.at_us), &self.there) {
            self.gather.picture(ask, picture, &mut self.encoder);
        }
    }

    fn told(&mut self, _side: usize, report: &ReportOut) {
        self.gather.told(report);
    }

    fn opened(&mut self, _side: usize, start_us: Us) {
        self.gather.opened(start_us);
    }

    fn found(&mut self, _side: usize, event: IncidentState) {
        self.gather.found(event);
    }
}

impl Between for LookAgain {
    fn work(&self, checks: &Checks) {
        let mut kit = Kit::default();
        while self.0.began.elapsed() < SETTLE && !lock(&self.0.jobs).stopped {
            checks.first();
            std::thread::sleep(Duration::from_millis(50));
        }
        while let Some(next) = self.0.next() {
            match next {
                Next::TakeAway(id) => self.0.take_away(id),
                Next::Look(id, n) => self.0.look(id, n, &mut kit),
            }
            checks.first();
        }
    }

    fn stop(&self) {
        let trial = lock(&self.0.trial).upgrade();
        for inner in std::iter::once(self.0.clone()).chain(trial) {
            lock(&inner.jobs).stopped = true;
            inner.wake.notify_all();
        }
    }
}

fn uuid(id: &Id) -> Result<Uuid> {
    Uuid::parse_str(id.as_str()).map_err(|_| Error::Rule("malformed"))
}

impl RerunMaker for LookAgain {
    fn video(&self, a: &mut Authorized<'_>, camera: Option<&Id>) -> Result<Later<RerunVideo>> {
        let looks = self.0.maker.as_saved(a, camera)?;
        if camera.is_some() && looks.is_empty() {
            return Err(Error::Rule("not_found"));
        }
        let look = self.clone();
        Ok(Box::new(move || {
            let speed = speed(&lock(&look.0.jobs));
            let days = look.0.days(&looks)?.into_iter().map(|(day, span, videos)| {
                let video_us = videos.iter().map(|(_, us)| us).sum();
                Ok(RerunDay {
                    day,
                    start_us: TimeUs::try_from(span.0)?,
                    end_us: TimeUs::try_from(span.1)?,
                    video_us: uint(video_us)?,
                    takes_s: uint(takes_s(video_us, speed))?,
                })
            });
            Ok(RerunVideo {
                days: days.collect::<Result<_>>()?,
            })
        }))
    }

    fn start(&self, a: &mut Authorized<'_>, new: &NewRerun) -> Result<Later<Rerun>> {
        if new.camera_ids.is_empty() || new.start_us >= new.end_us {
            return Err(Error::Rule("invalid_value"));
        }
        let mut looks: HashMap<Id, Look> = self
            .0
            .maker
            .as_saved(a, None)?
            .into_iter()
            .map(|l| (l.camera().clone(), l))
            .collect();
        let mut asked = Vec::new();
        for id in &new.camera_ids {
            asked.push(looks.remove(id).ok_or(Error::Rule("not_found"))?);
        }
        let (look, new) = (self.clone(), new.clone());
        Ok(Box::new(move || look.0.begin(&asked, &new)))
    }

    fn all(&self) -> Result<Reruns> {
        Ok(Reruns {
            items: self.0.every()?,
            offer: self.0.offer()?,
        })
    }

    fn pause(&self, id: &Id, paused: bool) -> Result<Rerun> {
        let id = uuid(id)?;
        self.0.change(id, |notes| {
            if notes.phase != Phase::Going {
                return Err(Error::Rule("conflict"));
            }
            notes.paused = paused;
            Ok(())
        })?;
        self.0.one(id)
    }

    fn stop(&self, id: &Id) -> Result<Rerun> {
        let id = uuid(id)?;
        self.0.change(id, |notes| {
            if notes.phase == Phase::Going {
                notes.phase = Phase::Stopped;
                notes.ended_us = Some(sw_control::now_us()?);
            }
            Ok(())
        })?;
        self.0.one(id)
    }

    fn take_away(&self, id: &Id) -> Result<()> {
        self.0.change(uuid(id)?, |notes| {
            notes.phase = Phase::TakingAway;
            let ended = notes.ended_us.map_or_else(sw_control::now_us, Ok)?;
            notes.ended_us = Some(ended);
            Ok(())
        })
    }

    fn decline(&self, model: &str) -> Result<()> {
        let written = self.0.write(|s| s.offered(model));
        written.map_err(|_| Error::Unavailable)
    }
}

/// How often one that is measured adds what it found: more often than any other, so that the minute has all it does in it.
const MEASURED_EVERY: Duration = Duration::from_secs(3);
/// The folder a look that is measured has for its store, in the data directory, and for its pictures, where those are.
const SCRATCH: &str = "check-speed";

/// What measuring asks of a look, and learns.
struct Measured {
    held: AtomicBool,
    seen: Mutex<Progress>,
    /// The hand of the live pictures.
    live: ImagesHand,
}

/// Deletes both when it is dropped.
struct Folders([PathBuf; 2]);

impl Drop for Folders {
    fn drop(&mut self) {
        for folder in self.0.iter().filter(|f| f.exists()) {
            if let Err(error) = std::fs::remove_dir_all(folder) {
                eprintln!("{} can't be deleted: {error}", folder.display());
            }
        }
    }
}

/// A look again to measure ([`crate::check_speed`]): the same work at one stretch of video, as if nothing had been found
/// of it, with a store and pictures of its own beside the real ones. They are deleted with it.
pub(crate) struct Trial {
    inner: Arc<Inner>,
    measured: Arc<Measured>,
    id: Uuid,
    /// Dropped after the thread ended.
    _folders: Folders,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl LookAgain {
    /// Whether a look goes on, or is taken away.
    pub(crate) fn busy(&self) -> bool {
        self.0.next().is_some()
    }

    /// Live pictures and other calls that weren't let to the pictures' drive since the start.
    pub(crate) fn pictures_refused(&self) -> u64 {
        self.0.hand.not_answered()
    }

    /// Begins a look at `span` of the video of `camera` that is only measured.
    pub(crate) fn measure(&self, camera: Id, span: Span) -> anyhow::Result<Trial> {
        use anyhow::Context;
        let pictures = self.0.hand.images().dir.join(SCRATCH);
        let kept = Folders([self.0.data.join(SCRATCH), pictures]);
        let folders = &kept.0;
        for folder in folders {
            // Of one that was killed.
            let _ = std::fs::remove_dir_all(folder);
            // Only where the folder around it is: a disk that is away isn't written to.
            std::fs::create_dir(folder).with_context(|| format!("making {}", folder.display()))?;
        }
        let measured = Arc::new(Measured {
            held: AtomicBool::new(false),
            seen: Mutex::default(),
            live: self.0.hand.clone(),
        });
        let images = sw_analysis_store::ImageRoot::data(&folders[1]);
        let id = Uuid::new_v4();
        let day = Day::new(camera.clone(), span, span.1 - span.0);
        let notes = Notes::new(vec![camera], vec![day], span, sw_ingest::wall_clock_us());
        let inner = Arc::new(Inner {
            data: self.0.data.clone(),
            hand: ImagesHand::spawn(&folders[0], &images)?,
            kept_in: folders[0].clone(),
            measured: Some(measured.clone()),
            maker: self.0.maker.clone(),
            checks: self.0.checks.clone(),
            recorder: self.0.recorder.clone(),
            jobs: Mutex::new(Jobs {
                list: vec![Job::new(id, notes)],
                stopped: false,
            }),
            wake: Condvar::new(),
            store: Mutex::new(None),
            trial: Mutex::default(),
            began: Instant::now(),
        });
        *lock(&self.0.trial) = Arc::downgrade(&inner);
        let mut trial = Trial {
            inner: inner.clone(),
            measured: measured.clone(),
            id,
            _folders: kept,
            thread: None,
        };
        let work = move || {
            crate::frames::giving_way(|| inner.look(id, 0, &mut Kit::default()));
            lock(&measured.seen).over = true;
        };
        let thread = std::thread::Builder::new().name("look again, measured".into());
        trial.thread = Some(thread.spawn(work)?);
        Ok(trial)
    }
}

impl Trial {
    /// Has it wait, or go on.
    pub(crate) fn hold(&self, held: bool) {
        self.measured.held.store(held, Ordering::Release);
    }

    /// How far it is.
    pub(crate) fn progress(&self) -> Progress {
        let waits = lock(&self.inner.jobs).find(self.id).and_then(|j| j.waits);
        Progress {
            waits: waits.map(|(_, since)| since.elapsed()).unwrap_or_default(),
            ..*lock(&self.measured.seen)
        }
    }

    /// How many events it has added.
    pub(crate) fn added(&self) -> u64 {
        let mut jobs = lock(&self.inner.jobs);
        jobs.find(self.id).map_or(0, |j| j.notes.added)
    }

    /// Ends it, takes away what it added, and gives how long that took; `None` when it couldn't.
    pub(crate) fn take_away(&mut self) -> Option<Duration> {
        self.end();
        let began = Instant::now();
        let id = self.id;
        while began.elapsed() < DRIVE {
            match self.inner.on_drive(move |s| s.take_away(id)) {
                Ok(false) => return Some(began.elapsed()),
                Ok(true) | Err(NotWritten::Busy) => std::thread::sleep(MOMENT),
                Err(_) => return None,
            }
        }
        None
    }

    fn end(&mut self) {
        lock(&self.inner.jobs).stopped = true;
        self.inner.wake.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Trial {
    fn drop(&mut self) {
        self.end();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY_US: Us = 86_400_000_000;

    fn notes(days: &[Us]) -> Notes {
        let camera: Id = "00000000-0000-4000-8000-0000000000c1"
            .to_owned()
            .try_into()
            .unwrap();
        let day = |n: &Us| Day::new(camera.clone(), (n * DAY_US, (n + 1) * DAY_US), 60);
        let days: Vec<Day> = days.iter().map(day).collect();
        let span = (days.last().unwrap().from_us, days[0].to_us);
        Notes::new(vec![camera.clone()], days, span, 0)
    }

    #[test]
    fn what_was_asked_for_as_it_ended_stands() {
        for phase in [Phase::Stopped, Phase::TakingAway] {
            let mut now = notes(&[2]);
            (now.phase, now.ended_us) = (phase, Some(5));
            now.day_done(0, false);
            now.end(Phase::NoModel);
            assert_eq!((now.phase, now.ended_us), (phase, Some(5)));
        }
        let mut now = notes(&[2, 1]);
        now.day_done(0, false);
        assert_eq!(now.phase, Phase::Going);
        now.day_done(1, true);
        assert_eq!(now.phase, Phase::Finished);
        assert!(now.ended_us.is_some());
    }

    #[test]
    fn the_same_look_is_of_the_same_days() {
        let now = notes(&[3, 2, 1]);
        // Asked again a little later, today goes on a little longer.
        let mut again = now.clone();
        (again.end_us, again.days[0].to_us) = (again.end_us + 9, again.end_us + 9);
        assert!(now.same(&again));
        assert!(!now.same(&notes(&[2, 1])));
        assert!(!now.same(&notes(&[3, 2])));
    }
}
