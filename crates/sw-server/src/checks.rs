//! Video checks: a day's kept video looked at again, for what the stored tracks can't tell of a change that is being tried
//! ([`crate::trials`]).
//!
//! - **The cameras come first.** A check has a thread of its own at utility priority and detectors of its own, and takes a
//!   turn for every picture it gives them ([`crate::background`]). While it waits for a turn it reads and decodes nothing.
//! - **One at a time**, with [`WAITING`] behind it. Between two pictures it looks whether it is cancelled or paused. One
//!   that is paused keeps its models and its place, so after [`PAUSED_FOR`] it ends.
//! - **Nothing is written.** What it finds, with small pictures of what isn't stored, is in memory until its trial is
//!   forgotten: a few hundred events. Of the video it holds one segment's place and the pictures being decoded. A restart
//!   of the server forgets it all, and it has to be asked for again.

use crate::analysis::equipment::Equipment;
use crate::background::{Room, Who, wait};
use crate::kept_video::KeptVideo;
use anyhow::Context;
use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use sw_analysis::camera::{CameraConfig, SnapshotAsk};
use sw_analysis::replay::check::{Boxes, Halt, Host, Side, check, still};
use sw_analysis::runtime::LoadedDetector;
use sw_api::{Compute, TimeUs, TrialCheck, TrialCheckState, TrialSpan, Uint};
use sw_cadence::GiveWay;
use sw_control::{Error, Result};
use sw_geom::Us;
use sw_incident::{IncidentState, Kind};
use sw_replay::video::{Found, Span, closest, length};
use sw_serve::{TrialResult, VideoCheck};
use sw_vision::{Picture, WebpEncoder};
use uuid::Uuid;

/// The most checks waiting behind the one under way.
const WAITING: usize = 4;
/// How long a check can be paused before it ends: those behind it wait as long.
const PAUSED_FOR: Duration = Duration::from_secs(600);
/// The most pictures kept of one check's events, at about 10 kB each.
const PICTURES: usize = 400;
/// The most of them from the look with everything as saved: what is new comes from the other.
const PICTURES_AS_SAVED: usize = PICTURES / 4;
/// Stretches of video this close are drawn as one.
const TOGETHER_US: Us = 10_000_000;
/// A check that waits for a turn longer than this says so.
const SAY_AFTER: Duration = Duration::from_secs(3);
/// How long it runs before it says how long it will take.
const TELL_AFTER: Duration = Duration::from_secs(5);
/// How long the server's stop waits for a detection to end.
const STOP_WAIT: Duration = Duration::from_secs(1);

/// What to look at, and how.
pub(crate) struct Plan {
    /// The camera.
    pub(crate) camera: String,
    /// Its picture's width over its height, 16:9 when `None`.
    pub(crate) aspect: Option<f32>,
    /// Where the video is.
    pub(crate) video: KeptVideo,
    /// The day.
    pub(crate) day: Span,
    /// The video there is of it.
    pub(crate) kept: Vec<Span>,
    /// What is looked at, in order and apart. Each begins cold.
    pub(crate) stretches: Vec<Span>,
    /// Whether that is the whole day.
    pub(crate) whole_day: bool,
    /// The settings as saved and with the change, each with its model.
    pub(crate) sides: [(CameraConfig, String); 2],
    /// Where models run.
    pub(crate) compute: Compute,
    /// Whether the events it lists are those with only motion.
    pub(crate) motion: bool,
    /// The stored events of that sort, which have their pictures.
    pub(crate) stored: Vec<Span>,
    /// The camera takes close-up looks too, which a check doesn't.
    pub(crate) no_close_up: bool,
}

/// What a check has found so far.
#[derive(Clone, Default)]
pub(crate) struct Seen {
    /// The events of the look with everything as saved, and with the change.
    pub(crate) found: [Vec<Found>; 2],
    /// What was looked at.
    pub(crate) looked: Vec<Span>,
    /// Where it is.
    pub(crate) at_us: Us,
    /// How many of the plan's stretches are done.
    pub(crate) done: usize,
    /// Small pictures of what isn't stored, by the event.
    pub(crate) pictures: HashMap<Uuid, Arc<Vec<u8>>>,
    /// Since when each look has had an event under way.
    pub(crate) open: [Option<Us>; 2],
}

impl Seen {
    /// Whether a picture of the event `id` at `at_us`, from the look `side`, is to be kept.
    fn wants(&self, plan: &Plan, side: usize, motion: bool, id: Uuid, at_us: Us) -> bool {
        let most = [PICTURES_AS_SAVED, PICTURES][side.min(1)];
        plan.whole_day
            && motion == plan.motion
            && (self.pictures.len() < most || self.pictures.contains_key(&id))
            && closest(plan.stored.iter().copied(), (at_us, at_us)).is_none()
    }

    /// Until when what was found can be told: before anything that isn't over yet, `slack_us` before where it is.
    pub(crate) fn settled_us(&self, plan: &Plan, slack_us: Us) -> Us {
        if self.done >= plan.stretches.len() {
            return Us::MAX;
        }
        let open = self.open.iter().flatten().copied().min();
        let at = self.at_us.saturating_sub(slack_us);
        open.map_or(at, |open| at.min(open.saturating_sub(slack_us)))
    }
}

/// How many of the events asked about it can't answer for, and why.
#[derive(Clone, Copy, Default)]
pub(crate) struct Unanswered {
    /// No video.
    pub(crate) no_video: usize,
    /// Not found with everything as saved.
    pub(crate) not_found: usize,
}

/// How far a check is, for measuring it.
#[derive(Clone, Copy, Default)]
pub(crate) struct Progress {
    /// The video looked at.
    pub(crate) looked_us: Us,
    /// Pictures a detector was given,
    pub(crate) pictures: u64,
    /// and how long that took.
    pub(crate) detecting: Duration,
    /// How long it has waited for the cameras by now.
    pub(crate) waits: Duration,
    /// It ended, by itself or not.
    pub(crate) over: bool,
}

/// Makes the trial's answer of what was found.
pub(crate) type Judge =
    Box<dyn Fn(&Plan, &Seen) -> Result<(TrialResult, Unanswered)> + Send + Sync>;

struct State {
    phase: Phase,
    /// Since when the cameras have had it wait.
    waits_since: Option<Instant>,
    paused: Option<Instant>,
    cancelled: bool,
    began: Option<Instant>,
    seen: Seen,
    /// How many pictures a detector was given, and how long that took.
    detected: (u64, Duration),
    /// The answer once nothing changes it any more.
    last: Option<Arc<TrialResult>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Queued,
    Running,
    Finished,
    Failed,
    /// Paused for too long.
    Stopped,
}

impl Phase {
    fn over(self) -> bool {
        matches!(self, Phase::Finished | Phase::Failed | Phase::Stopped)
    }
}

/// One check.
pub(crate) struct Job {
    plan: Plan,
    judge: Judge,
    state: Mutex<State>,
    wake: Condvar,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// `spans` with those close together made one, as they are drawn.
fn drawn(spans: &[Span], within: Span) -> Result<Vec<TrialSpan>> {
    let mut out: Vec<Span> = Vec::new();
    for s in spans {
        let s = (s.0.max(within.0), s.1.min(within.1));
        if s.0 >= s.1 {
            continue;
        }
        match out.last_mut() {
            Some(last) if s.0 - last.1 < TOGETHER_US => last.1 = last.1.max(s.1),
            _ => out.push(s),
        }
    }
    out.into_iter()
        .map(|(from, to)| {
            Ok(TrialSpan {
                start_us: TimeUs::try_from(from)?,
                end_us: TimeUs::try_from(to)?,
            })
        })
        .collect()
}

fn uint(n: impl TryInto<u64>) -> Result<Uint> {
    Ok(Uint::try_from(n.try_into().unwrap_or(0))?)
}

impl Job {
    fn new(plan: Plan, judge: Judge) -> Job {
        Job {
            plan,
            judge,
            state: Mutex::new(State {
                phase: Phase::Queued,
                waits_since: None,
                paused: None,
                cancelled: false,
                began: None,
                seen: Seen::default(),
                detected: Default::default(),
                last: None,
            }),
            wake: Condvar::new(),
        }
    }

    /// The kept video in the plan's stretches, up to `until`.
    fn video_until(&self, until: Us) -> Us {
        let stretches = self.plan.stretches.iter();
        stretches
            .map(|s| length(&self.plan.kept, (s.0, s.1.min(until))))
            .sum()
    }

    fn said(&self, state: &State, unanswered: Unanswered) -> Result<TrialCheck> {
        let plan = &self.plan;
        let total = self.video_until(Us::MAX);
        let done = match state.phase {
            Phase::Finished => total,
            _ => self.video_until(state.seen.at_us),
        };
        let looked: Us = {
            let within = plan.stretches.iter();
            within.map(|s| length(&state.seen.looked, *s)).sum()
        };
        let took = state.began.map(|b| b.elapsed()).unwrap_or_default();
        let left = (state.phase == Phase::Running && took >= TELL_AFTER && done > 0)
            .then(|| (took.as_secs_f64() * (total - done) as f64 / done as f64).ceil() as u64);
        let waits = |since: Instant| since.elapsed() >= SAY_AFTER;
        Ok(TrialCheck {
            state: match state.phase {
                Phase::Finished => TrialCheckState::Finished,
                Phase::Failed => TrialCheckState::Failed,
                Phase::Stopped => TrialCheckState::Stopped,
                _ if state.paused.is_some() => TrialCheckState::Paused,
                Phase::Queued => TrialCheckState::Queued,
                Phase::Running if state.waits_since.is_some_and(waits) => TrialCheckState::Waiting,
                Phase::Running => TrialCheckState::Running,
            },
            whole_day: plan.whole_day,
            kept: drawn(&plan.kept, plan.day)?,
            looked: drawn(&state.seen.looked, plan.day)?,
            kept_us: uint(length(&plan.kept, plan.day))?,
            total_us: uint(total)?,
            done_us: uint(done)?,
            unread_us: uint((done - looked).max(0))?,
            left_s: left.map(uint).transpose()?,
            no_video: uint(unanswered.no_video)?,
            not_found: uint(unanswered.not_found)?,
            no_close_up: plan.no_close_up,
        })
    }

    /// How far it is.
    pub(crate) fn progress(&self) -> Progress {
        let state = lock(&self.state);
        Progress {
            looked_us: state.seen.looked.iter().map(|s| s.1 - s.0).sum(),
            pictures: state.detected.0,
            detecting: state.detected.1,
            waits: state.waits_since.map(|s| s.elapsed()).unwrap_or_default(),
            over: state.phase.over(),
        }
    }

    fn change(&self, change: impl FnOnce(&mut State)) {
        change(&mut lock(&self.state));
        self.wake.notify_all();
    }

    /// Waits up to `rest`, or until it is cancelled, paused or let go on.
    fn rest(&self, rest: Duration) {
        let state = lock(&self.state);
        let was = (state.cancelled, state.paused);
        let same = |s: &mut State| (s.cancelled, s.paused) == was;
        drop(self.wake.wait_timeout_while(state, rest, same));
    }

    /// Waits while it is paused; an error when it is to end, paused for too long included.
    fn go_on(&self) -> std::result::Result<(), Halt> {
        loop {
            let left = {
                let state = lock(&self.state);
                let Some(paused) = state.paused.filter(|_| !state.cancelled) else {
                    return if state.cancelled {
                        Err(Halt::Stopped)
                    } else {
                        Ok(())
                    };
                };
                PAUSED_FOR.saturating_sub(paused.elapsed())
            };
            if left.is_zero() {
                return Err(Halt::Stopped);
            }
            self.rest(left);
        }
    }
}

impl VideoCheck for Job {
    fn now(&self) -> Result<Arc<TrialResult>> {
        let state = lock(&self.state);
        if let Some(last) = &state.last {
            return Ok(last.clone());
        }
        let over = state.phase.over();
        let seen = state.seen.clone();
        drop(state);
        let (mut result, unanswered) = (self.judge)(&self.plan, &seen)?;
        let mut state = lock(&self.state);
        result.trial.check = Some(self.said(&state, unanswered)?);
        let result = Arc::new(result);
        if over {
            state.last = Some(result.clone());
        }
        Ok(result)
    }

    fn pause(&self, paused: bool) {
        // Paused again while it is paused is still the first pause.
        self.change(|s| s.paused = paused.then(|| s.paused.unwrap_or_else(Instant::now)));
    }

    fn cancel(&self) {
        self.change(|s| s.cancelled = true);
    }

    fn picture(&self, id: Uuid) -> Option<Arc<Vec<u8>>> {
        lock(&self.state).seen.pictures.get(&id).cloned()
    }
}

/// Work of the checks' thread for when no check waits: the looks again ([`crate::look_again`]). It is given up to a check
/// between two pictures ([`Checks::first`]).
pub(crate) trait Between: Send + Sync {
    /// Goes on until there is nothing to do, or the server stops.
    fn work(&self, checks: &Checks);
    /// The server stops.
    fn stop(&self);
}

/// The checks of the server.
#[derive(Clone)]
pub(crate) struct Checks {
    equipment: Equipment,
    queue: Arc<Mutex<Queue>>,
    between: Arc<std::sync::OnceLock<Arc<dyn Between>>>,
}

#[derive(Default)]
struct Queue {
    waiting: VecDeque<Arc<Job>>,
    under_way: Option<Arc<Job>>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// There is something to do between checks.
    between: bool,
    stopped: bool,
}

impl Checks {
    /// Checks beside the analysis `equipment` is of.
    pub(crate) fn new(equipment: Equipment) -> Checks {
        Checks {
            equipment,
            queue: Arc::default(),
            between: Arc::default(),
        }
    }

    /// Gives the thread its work between checks.
    pub(crate) fn set_between(&self, work: Arc<dyn Between>) {
        if self.between.set(work).is_ok() {
            self.wake();
        }
    }

    /// Has the thread look for work between checks.
    pub(crate) fn wake(&self) {
        let mut queue = lock(&self.queue);
        queue.between = true;
        // It says so itself when it can't: the next wake tries again.
        let _ = self.spawn(&mut queue);
    }

    /// Starts the thread unless it runs.
    fn spawn(&self, queue: &mut Queue) -> std::io::Result<()> {
        if queue.stopped || queue.thread.as_ref().is_some_and(|t| !t.is_finished()) {
            return Ok(());
        }
        let checks = self.clone();
        let spawned = std::thread::Builder::new()
            .name("video check".into())
            .spawn(move || crate::frames::giving_way(|| checks.work()));
        queue.thread = Some(spawned.inspect_err(|e| {
            eprintln!("the video checks' thread can't be started: {e}");
        })?);
        Ok(())
    }

    /// Runs the checks that wait, before the work between them goes on. True when there were any.
    pub(crate) fn first(&self) -> bool {
        let mut any = false;
        while let Some(job) = self.next() {
            any = true;
            self.look(&job);
        }
        any
    }

    /// Whether a check waits.
    pub(crate) fn waiting(&self) -> bool {
        !lock(&self.queue).waiting.is_empty()
    }

    /// The next check, now the one under way.
    fn next(&self) -> Option<Arc<Job>> {
        let mut queue = lock(&self.queue);
        queue.under_way = queue.waiting.pop_front();
        queue.under_way.clone()
    }

    /// What they borrow.
    pub(crate) fn equipment(&self) -> &Equipment {
        &self.equipment
    }

    /// Whether one is under way or waits.
    pub(crate) fn busy(&self) -> bool {
        let queue = lock(&self.queue);
        queue.under_way.is_some() || !queue.waiting.is_empty()
    }

    /// Queues a check. `conflict` with too many before it.
    pub(crate) fn add(&self, plan: Plan, judge: Judge) -> Result<Arc<Job>> {
        let job = Arc::new(Job::new(plan, judge));
        let mut queue = lock(&self.queue);
        queue.waiting.retain(|job| !lock(&job.state).cancelled);
        if queue.stopped {
            return Err(Error::Unavailable);
        }
        if queue.waiting.len() >= WAITING {
            return Err(Error::Rule("conflict"));
        }
        queue.waiting.push_back(job.clone());
        if self.spawn(&mut queue).is_err() {
            queue.waiting.pop_back();
            return Err(Error::Unavailable);
        }
        Ok(job)
    }

    /// Ends every check, waiting up to a second for the detection under way.
    pub(crate) fn stop(&self) {
        if let Some(between) = self.between.get() {
            between.stop();
        }
        let thread = {
            let mut queue = lock(&self.queue);
            queue.stopped = true;
            let under_way = queue.under_way.take();
            for job in queue.waiting.drain(..).chain(under_way) {
                job.cancel();
            }
            queue.thread.take()
        };
        let until = Instant::now() + STOP_WAIT;
        while thread.as_ref().is_some_and(|t| !t.is_finished()) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The thread: one check after another, and the work between them, until there is neither.
    fn work(&self) {
        loop {
            self.first();
            {
                let mut queue = lock(&self.queue);
                if !queue.waiting.is_empty() {
                    continue;
                }
                if queue.stopped || !std::mem::take(&mut queue.between) {
                    // Said under the lock, so what is queued from here on starts a new thread.
                    queue.thread = None;
                    return;
                }
            }
            if let Some(between) = self.between.get() {
                between.work(self);
            }
        }
    }

    /// Looks at one check's video.
    fn look(&self, job: &Job) {
        let ended = job.go_on().and_then(|()| {
            job.change(|s| (s.phase, s.began) = (Phase::Running, Some(Instant::now())));
            catch_unwind(AssertUnwindSafe(|| self.run(job)))
                .unwrap_or_else(|_| Err(Halt::Failed("it failed unexpectedly".into())))
        });
        let phase = match ended {
            Ok(()) => Phase::Finished,
            Err(Halt::Stopped) => Phase::Stopped,
            Err(Halt::Failed(why)) => {
                eprintln!("a video check of camera {} failed: {why}", job.plan.camera);
                Phase::Failed
            }
        };
        job.change(|s| s.phase = phase);
    }

    fn run(&self, job: &Job) -> std::result::Result<(), Halt> {
        let plan = &job.plan;
        let failed = |e: anyhow::Error| Halt::Failed(format!("{e:#}"));
        let mut eye = Eye {
            job,
            room: self.equipment.room(),
            detectors: Vec::new(),
            encoder: WebpEncoder::new(),
        };
        let mut models: Vec<&str> = Vec::new();
        for (_, model) in &plan.sides {
            if models.contains(&model.as_str()) {
                continue;
            }
            // Not begun while the cameras need the engine. A load can't be broken off, and holds no turn.
            drop(eye.turn()?);
            let make = self
                .equipment
                .detector(model, plan.compute)
                .map_err(failed)?;
            let loaded = make().with_context(|| format!("loading {model}"));
            eye.detectors.push(loaded.map_err(failed)?);
            models.push(model);
        }
        for (n, stretch) in plan.stretches.iter().enumerate() {
            let footage = plan.video.footage(stretch.0, stretch.1).map_err(failed)?;
            // Gone since it was planned, when there is none: nothing of it is looked at, which is what is said then.
            if footage.has_footage() {
                let sides = plan.sides.iter().map(|(config, model)| Side {
                    config: config.clone(),
                    detector: models.iter().position(|m| m == model).unwrap_or(0),
                });
                let decoder = self.equipment.decoder(&plan.camera, plan.aspect);
                let decoder = decoder.map_err(|e| Halt::Failed(format!("no decoder: {e}")))?;
                check(
                    Box::new(footage),
                    decoder,
                    *stretch,
                    sides.collect(),
                    &mut eye,
                )?;
            }
            job.change(|s| {
                s.seen.at_us = stretch.1;
                s.seen.done = n + 1;
                s.seen.open = [None; 2];
            });
        }
        Ok(())
    }
}

/// The look itself: takes the turns and notes what is found.
struct Eye<'a> {
    job: &'a Job,
    room: Arc<Room>,
    detectors: Vec<LoadedDetector>,
    encoder: WebpEncoder,
}

impl Eye<'_> {
    /// Leave to use what the detector runs on, however long that takes.
    fn turn(&self) -> std::result::Result<crate::background::Turn, Halt> {
        loop {
            self.job.go_on()?;
            match self.room.turn(Who::Check) {
                Ok(turn) => {
                    lock(&self.job.state).waits_since = None;
                    return Ok(turn);
                }
                Err(why) => {
                    lock(&self.job.state)
                        .waits_since
                        .get_or_insert_with(Instant::now);
                    match why {
                        GiveWay::Moment => std::thread::sleep(wait(why)),
                        GiveWay::Cameras => self.job.rest(wait(why)),
                    }
                }
            }
        }
    }
}

impl Host for Eye<'_> {
    fn go_on(&mut self) -> std::result::Result<(), Halt> {
        self.job.go_on()
    }

    fn detect(&mut self, detector: usize, picture: &Picture) -> std::result::Result<Boxes, Halt> {
        let turn = self.turn()?;
        let loaded = &mut self.detectors[detector];
        let began = Instant::now();
        let raw = loaded.detector.detect(picture);
        drop(turn);
        {
            let detected = &mut lock(&self.job.state).detected;
            *detected = (detected.0 + 1, detected.1 + began.elapsed());
        }
        let raw = raw.map_err(|e| Halt::Failed(format!("the detector failed: {e}")))?;
        Ok(loaded.classes.apply(&raw, 0.0))
    }

    fn looked(&mut self, at_us: Us, after_us: Option<Us>) {
        let seen = &mut lock(&self.job.state).seen;
        seen.at_us = at_us;
        match (after_us, seen.looked.last_mut()) {
            (Some(_), Some(last)) => last.1 = at_us,
            _ => seen.looked.push((at_us, at_us)),
        }
    }

    fn picture(&mut self, side: usize, ask: &SnapshotAsk, picture: &Picture) {
        let (plan, motion) = (&self.job.plan, ask.motion.is_some());
        let wanted = {
            let seen = &lock(&self.job.state).seen;
            seen.wants(plan, side, motion, ask.incident, ask.at_us)
        };
        if !wanted {
            return;
        }
        if let Some(still) = still(ask, picture, &mut self.encoder) {
            let still = Arc::new(still.bytes);
            let seen = &mut lock(&self.job.state).seen;
            seen.pictures.insert(ask.incident, still);
        }
    }

    fn opened(&mut self, side: usize, start_us: Us) {
        lock(&self.job.state).seen.open[side] = Some(start_us);
    }

    fn found(&mut self, side: usize, event: IncidentState) {
        let seen = &mut lock(&self.job.state).seen;
        let motion = event.kind == Kind::Motion;
        if !motion {
            seen.open[side] = None;
        }
        seen.found[side].push(Found {
            id: event.id,
            motion,
            start_us: event.activity_start_us,
            end_us: event.activity_end_us,
            classes: event.classes,
        });
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::analysis_config::{CameraAnalysis, Overrides, Streams, camera_config};
    use sw_media::{StreamKey, StreamKind};

    const SEC: Us = 1_000_000;

    /// A plan of a look at `stretches`, for what is worked out of one without looking.
    pub(crate) fn plan(stretches: Vec<Span>, whole_day: bool, stored: Vec<Span>) -> Plan {
        const CAMERA: &str = "00000000-0000-4000-8000-0000000000c1";
        let camera = CameraAnalysis {
            osd: vec![],
            id: CAMERA.to_owned().try_into().unwrap(),
            values: sw_api::CameraAnalysisValues::default(),
            aspect: None,
            zones: vec![],
            masks: vec![],
            kind: StreamKind::Sub,
            tiles: 0,
            has: Streams {
                main: true,
                sub: true,
            },
            pre_us: 0,
            post_us: 0,
            index: 0,
            cameras: 1,
        };
        let config = camera_config(&camera, &Overrides::default()).unwrap();
        let side = (config, "fake@1".to_owned());
        Plan {
            camera: CAMERA.into(),
            aspect: None,
            video: KeptVideo {
                camera: CAMERA.into(),
                stream: StreamKey::new(CAMERA, StreamKind::Sub).unwrap(),
                archive: sw_store::Config {
                    root: "/nowhere".into(),
                    index: "/nowhere/index.db".into(),
                    volume: None,
                    quota_bytes: None,
                    segment_seconds: 60,
                    retention: Default::default(),
                    removing: Default::default(),
                },
                index_volume: None,
            },
            day: (0, 1000 * SEC),
            kept: stretches.clone(),
            stretches,
            whole_day,
            sides: [side.clone(), side],
            compute: Compute::Gpu,
            motion: false,
            stored,
            no_close_up: false,
        }
    }

    #[test]
    fn a_check_paused_for_too_long_ends_and_the_next_can_begin() {
        let judge = Box::new(|_: &_, _: &_| Err(Error::Unavailable));
        let job = Job::new(plan(vec![(0, SEC)], true, vec![]), judge);
        let state = |job: &Job| {
            let said = job.said(&lock(&job.state), Unanswered::default());
            said.unwrap().state
        };
        job.pause(true);
        assert_eq!(state(&job), TrialCheckState::Paused);
        let long_ago = Instant::now().checked_sub(PAUSED_FOR).unwrap();
        lock(&job.state).paused = Some(long_ago);
        // Asked to pause once more it doesn't begin anew.
        job.pause(true);
        assert!(matches!(job.go_on(), Err(Halt::Stopped)));
        job.pause(false);
        assert!(job.go_on().is_ok());
        lock(&job.state).phase = Phase::Stopped;
        assert_eq!(state(&job), TrialCheckState::Stopped);
    }

    #[test]
    fn pictures_are_kept_of_what_is_listed_and_not_stored_what_is_new_first() {
        let plan_of = |whole_day| plan(vec![(0, 900 * SEC)], whole_day, vec![(0, 10 * SEC)]);
        let (day, mut seen) = (plan_of(true), Seen::default());
        let wants = |seen: &Seen, side, motion, at| {
            seen.wants(&day, side, motion, Uuid::new_v4(), at * SEC)
        };
        // The plan has the stored events of the sort it lists alone: movement stored then is no reason to have none.
        assert!(wants(&seen, 1, false, 100));
        assert!(!wants(&seen, 1, false, 5));
        assert!(!wants(&seen, 1, true, 100));
        assert!(!seen.wants(&plan_of(false), 1, false, Uuid::new_v4(), 100 * SEC));
        for _ in 0..PICTURES_AS_SAVED {
            seen.pictures.insert(Uuid::new_v4(), Arc::default());
        }
        assert!(!wants(&seen, 0, false, 100) && wants(&seen, 1, false, 100));
    }
}
