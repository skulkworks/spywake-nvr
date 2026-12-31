//! Recording cues to incident-mode recording: one task per stream of a camera that records in incident
//! mode, main and sub alike, turning the camera's [`CueState`] watch into `Recording::cue` calls, each with the
//! edge of the window the cue stands for, so every incident-mode stream's footage covers the range the incidents
//! advertise. Each stream's recording finds its own last key at or before the edge.
use super::CameraLanes;
use crate::record::{Handoff, Recording, Trigger};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use sw_analysis::runtime::CueState;
use sw_geom::Us;
use sw_media::StreamKind;
use tokio::sync::watch;

/// The camera's lanes that take cues: every stream that records in incident mode, main and sub. A continuous
/// stream beside an incident-mode one takes none.
pub fn incident_lanes(lanes: &CameraLanes) -> Vec<(StreamKind, Arc<Mutex<Recording>>)> {
    [
        (StreamKind::Main, lanes.main.as_ref()),
        (StreamKind::Sub, lanes.sub.as_ref()),
    ]
    .into_iter()
    .filter_map(|(kind, lane)| {
        lane.filter(|l| l.incidents)
            .map(|l| (kind, l.recording.clone()))
    })
    .collect()
}

/// What a cue task triggers: an incident-mode stream's [`Recording`], or a stand-in in tests.
pub trait Triggered: Send + 'static {
    /// `Recording::cue`: `edge_us` is the window start of a `Start`, the window end of an `End`, on the pictures'
    /// time axis; `None` keeps the recording's own pre-roll and post-roll.
    fn trigger(&mut self, action: Trigger, edge_us: Option<Us>) -> anyhow::Result<()>;
}

/// A stream's recording as a cue task made for one of its mode generations sees it: its cues do nothing once the mode
/// has changed since, checked under the recording's lock.
#[derive(Clone)]
pub struct Target {
    pub recording: Arc<Mutex<Recording>>,
    pub generation: u64,
}

impl Triggered for Target {
    fn trigger(&mut self, action: Trigger, edge_us: Option<Us>) -> anyhow::Result<()> {
        self.recording
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cue_in(self.generation, action, edge_us)
    }
}

/// The task's memory: whether it has started recording, and the `starts` it last saw.
#[derive(Default)]
pub(crate) struct Follow {
    recording: bool,
    starts: Option<u64>,
    /// The window start of the activity that was on when the task subscribed, until the task has started recording
    /// it: it is recorded even if it has ended by the first state the task looks at.
    open_from: Option<Option<Us>>,
}

impl Follow {
    /// A task's memory from the state read when it subscribed: the `starts` it has seen, so a window that starts
    /// after it (even one that also ends before the task's first look) counts as one that grew, and the activity on
    /// at subscription, which it records whether or not it is still on at the first look.
    fn starting(state: CueState) -> Self {
        Self {
            recording: false,
            starts: Some(state.starts),
            open_from: state.active.then_some(state.from_us),
        }
    }

    /// A task's memory from a change into incident mode: the recording already acted on the
    /// window open at the change, so the task counts the starts from there (a window that starts after the change,
    /// even one that ends before the task subscribes, counts as one that grew) and ends what the change started.
    pub(crate) fn from_start(start: Start) -> Self {
        match start {
            Start::Subscribed(state) => Self::starting(state),
            Start::Handed(handoff) => Self::handed(handoff),
        }
    }

    fn handed(handoff: Handoff) -> Self {
        Self {
            recording: handoff.recording,
            starts: Some(handoff.starts),
            open_from: None,
        }
    }

    /// The triggers one new cue state calls for: `Start` when `starts` grew or `active` is true while not recording,
    /// then `End` when `active` is false while recording, each with its window edge (`until_us`; for a `Start`, the
    /// earliest window start of the starts it missed, [`CueState::from_after`]). So an `End` is never lost or sent
    /// with nothing started, an activity that started and ended between two wake-ups still records its whole window,
    /// and so does one followed by the start of another. Windows the task did not see apart are
    /// recorded as one, with the time between them: more footage than advertised, never less.
    pub(crate) fn next(&mut self, state: CueState) -> Vec<(Trigger, Option<Us>)> {
        let mut out = vec![];
        let grew = self.starts.is_some_and(|seen| state.starts > seen);
        let open = self.open_from.take();
        if !self.recording && (grew || state.active || open.is_some()) {
            let after = match self.starts {
                Some(seen) if grew => Some(state.from_after(seen)),
                _ => None,
            };
            let from = match (open, after) {
                // The activity on at subscription and the starts since: the earliest window start of them, as a start
                // since may reach back further than the open one (a longer pre-roll).
                (Some(open), Some(after)) => earliest(open, after),
                (Some(from), None) | (None, Some(from)) => from,
                (None, None) => state.from_us,
            };
            out.push((Trigger::Start, from));
            self.recording = true;
        }
        if self.recording && !state.active {
            out.push((Trigger::End, state.until_us));
            self.recording = false;
        }
        self.starts = Some(state.starts);
        out
    }
}

/// The earlier of two window starts, either of which may be unknown.
fn earliest(a: Option<Us>, b: Option<Us>) -> Option<Us> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// Follows `cues` until the camera's analysis goes (its sender is dropped), then ends a recording it started. `start`
/// is the state read when the task subscribed ([`subscribe_to`]), which it counts from, so nothing that happens before
/// its first look is lost, or the change into incident mode it takes over. A
/// task that subscribes while the camera's activity is on records it (its stream's lane was replaced, or the camera
/// was just added); one that subscribes after an older activity does not record that again.
pub async fn follow(
    mut cues: watch::Receiver<CueState>,
    start: Start,
    mut target: impl Triggered,
    camera: String,
) {
    let mut follow = Follow::from_start(start);
    let mut logged = false;
    loop {
        let state = *cues.borrow_and_update();
        for (action, edge_us) in follow.next(state) {
            if let Err(error) = target.trigger(action, edge_us)
                && !logged
            {
                logged = true;
                eprintln!("camera {camera}: incident recording did not follow analysis: {error:#}");
            }
        }
        if cues.changed().await.is_err() {
            break;
        }
    }
    if follow.recording {
        let _ = target.trigger(Trigger::End, None);
    }
}

/// Whether a cue task made for `target` is still the one for its recording: the mode has not changed since it was made.
pub fn current(target: &Target) -> bool {
    target
        .recording
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .generation()
        == target.generation
}

/// Where a cue task starts from: the cue state read when it subscribed, or the change into incident mode it takes
/// over.
#[derive(Clone, Copy, Debug)]
pub enum Start {
    Subscribed(CueState),
    Handed(Handoff),
}

/// A receiver of the camera's cues and the state it starts from, read at once, for [`follow`].
#[cfg(test)]
pub fn subscribe(cues: watch::Receiver<CueState>) -> (watch::Receiver<CueState>, Start) {
    let start = *cues.borrow();
    (cues, Start::Subscribed(start))
}

/// [`subscribe`] for a stream's recording, read under its lock: the generation the task is made for, and where it
/// starts from, the change into incident mode of that generation when no task has taken it over yet. `None` when the
/// recording is not in incident mode now, under the same lock: a lane analysis chose from an
/// older snapshot, whose mode changed since, gets no task, which would only have its cues refused.
pub fn subscribe_to(
    cues: watch::Receiver<CueState>,
    recording: &Arc<Mutex<Recording>>,
) -> Option<(watch::Receiver<CueState>, Start, Target)> {
    let mut r = recording.lock().unwrap_or_else(|e| e.into_inner());
    if !r.incident_mode() {
        return None;
    }
    let target = Target {
        recording: recording.clone(),
        generation: r.generation(),
    };
    let start = match r.handoff(&cues) {
        Some(handoff) => Start::Handed(handoff),
        None => Start::Subscribed(*cues.borrow()),
    };
    Some((cues, start, target))
}

/// Lets go of a camera's cue watch on the lanes it was given to, once its analysis has ended, or of any watch with
/// `None` ([`Recording::detach_cues`]). Takes each recording's lock alone, as attaching
/// does after reading the watch.
pub fn detach(cues: Option<&watch::Receiver<CueState>>, lanes: &[Arc<Mutex<Recording>>]) {
    for lane in lanes {
        lane.lock()
            .unwrap_or_else(|e| e.into_inner())
            .detach_cues(cues);
    }
}

/// Ends a cue task that [`crate::analysis`] no longer keeps. A task whose lane was replaced, or whose stream left
/// incident mode on a kept lane, is aborted with no `End`: its recording is gone with the lane, or applies the mode
/// change itself (`Recording::reconfigure`). Any other (its camera was removed from the analysis runtime, or its add replaced) is retired
/// with [`retire`], so it never outlives its camera or holds the recording, even when the camera's thread, stuck in a
/// decode, still holds the watch's sender.
pub fn stop(
    task: tokio::task::JoinHandle<()>,
    target: impl Triggered,
    lane_replaced: bool,
    wait: Duration,
) {
    if lane_replaced {
        task.abort();
    } else {
        retire(task, target, wait);
    }
}

/// Stops a cue task before another starts on the same recording, so its trailing `End` can never end the new task's
/// incident. Its watch is already closed (its camera was removed from the runtime), so it normally ends at once,
/// ending what it recorded; one still running after `wait` is aborted, waited for, and the recording ended here (an
/// `End` with nothing recording is refused, harmlessly). Blocks: called from the analysis thread.
///
/// Not fenced: a task still running after both waits (a worker held for longer than `wait` between two of its
/// synchronous `trigger` calls, which do not await) could still send its `End` after a successor has started on the
/// same recording, ending the successor's incident early. The calls are short and lock-bound, so this needs a worker
/// stalled for over a second in the middle of one; a fence isn't worth its parts.
pub fn retire(task: tokio::task::JoinHandle<()>, mut target: impl Triggered, wait: Duration) {
    if finished(&task, wait) {
        return;
    }
    task.abort();
    // An aborted task stops at its next await; wait for it, so nothing of it runs after its successor starts.
    finished(&task, wait);
    let _ = target.trigger(Trigger::End, None);
}

/// Whether `task` finished within `wait`.
fn finished(task: &tokio::task::JoinHandle<()>, wait: Duration) -> bool {
    let deadline = Instant::now() + wait;
    while !task.is_finished() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(active: bool, starts: u64) -> CueState {
        CueState {
            active,
            starts,
            ..CueState::default()
        }
    }
    fn names(t: Vec<(Trigger, Option<Us>)>) -> Vec<&'static str> {
        t.into_iter()
            .map(|(t, _)| match t {
                Trigger::Start => "start",
                Trigger::Extend => "extend",
                Trigger::End => "end",
            })
            .collect()
    }

    #[test]
    fn starts_and_ends_follow_the_cues_without_losing_a_short_activity() {
        let mut f = Follow::default();
        assert!(
            names(f.next(state(false, 3))).is_empty(),
            "an old count records nothing"
        );
        assert_eq!(names(f.next(state(true, 4))), ["start"]);
        assert!(names(f.next(state(true, 4))).is_empty());
        assert_eq!(names(f.next(state(false, 4))), ["end"]);
        // A start and an end between two wake-ups.
        assert_eq!(names(f.next(state(false, 5))), ["start", "end"]);
        assert!(names(f.next(state(false, 5))).is_empty());
        // A new task while the activity is on records at once.
        assert_eq!(names(Follow::default().next(state(true, 9))), ["start"]);
    }

    #[test]
    fn each_trigger_carries_its_window_edge() {
        let mut f = Follow::default();
        let window = |active, starts: u64, from_us, until_us| {
            let mut recent_from_us = [None; sw_analysis::runtime::CUE_STARTS_KEPT];
            recent_from_us[starts as usize % recent_from_us.len()] = from_us;
            CueState {
                active,
                starts,
                from_us,
                until_us,
                recent_from_us,
            }
        };
        assert!(f.next(window(false, 0, None, None)).is_empty());
        assert!(matches!(
            f.next(window(true, 1, Some(95), None)).as_slice(),
            [(Trigger::Start, Some(95))]
        ));
        assert!(matches!(
            f.next(window(false, 1, Some(95), Some(130))).as_slice(),
            [(Trigger::End, Some(130))]
        ));
        // A start and an end between two wake-ups: the whole window.
        assert!(matches!(
            f.next(window(false, 2, Some(200), Some(240))).as_slice(),
            [(Trigger::Start, Some(200)), (Trigger::End, Some(240))]
        ));
    }

    /// A cue state after `windows` (`(from_us, until_us)` each, in order), with the last still running if `active`.
    fn after(windows: &[(Us, Us)], active: bool) -> CueState {
        let mut state = CueState::default();
        for (n, &(from_us, until_us)) in windows.iter().enumerate() {
            state.starts += 1;
            state.from_us = Some(from_us);
            state.recent_from_us[state.starts as usize % sw_analysis::runtime::CUE_STARTS_KEPT] =
                Some(from_us);
            if n + 1 < windows.len() || !active {
                state.until_us = Some(until_us);
            }
        }
        state.active = active;
        state
    }

    /// A task not recording that missed a whole window A (its start and its end) and the start of
    /// B starts from A's window start, so A is recorded (and the time up to B with it), whether B is still running or
    /// has ended too; one that missed more starts than are kept starts from the oldest kept.
    #[test]
    fn item4_a_task_that_missed_a_whole_window_starts_from_it() {
        let (a, b) = ((100, 140), (300, 340));
        let mut f = Follow::default();
        assert!(f.next(CueState::default()).is_empty());
        assert!(matches!(
            f.next(after(&[a, b], true)).as_slice(),
            [(Trigger::Start, Some(100))]
        ));
        assert!(matches!(
            f.next(after(&[a, b], false)).as_slice(),
            [(Trigger::End, Some(340))]
        ));

        let mut f = Follow::default();
        assert!(f.next(CueState::default()).is_empty());
        assert!(matches!(
            f.next(after(&[a, b], false)).as_slice(),
            [(Trigger::Start, Some(100)), (Trigger::End, Some(340))]
        ));

        // Only the starts it missed count: one seen already is not recorded again.
        let mut f = Follow::default();
        assert!(f.next(after(&[a], false)).is_empty());
        assert!(matches!(
            f.next(after(&[a, b], true)).as_slice(),
            [(Trigger::Start, Some(300))]
        ));

        // Six windows missed: the oldest of the four kept.
        let six: Vec<(Us, Us)> = (0..6).map(|n| (1_000 + n * 100, 1_040 + n * 100)).collect();
        let mut f = Follow::default();
        assert!(f.next(CueState::default()).is_empty());
        assert!(matches!(
            f.next(after(&six, true)).as_slice(),
            [(Trigger::Start, Some(1_200))]
        ));
    }

    /// On the recording: two disjoint windows, A (sequences 201 to 260) and B (301 to 380). The
    /// task woke late both ways: recording A, it missed A's end and B's start; not recording, it missed all of A and
    /// B's start. Either way both windows are wholly recorded, with the time between them.
    #[test]
    fn item4_disjoint_windows_seen_late_are_both_wholly_recorded() {
        use crate::config::{Mode, Policy};
        use sw_ingest::Event;
        use sw_media::{AccessUnit, Codec, Parameters, StreamKey, StreamKind};
        for followed_a in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let index = dir.path().join("index.db");
            let mut archive = sw_store::Archive::open(sw_store::Config {
                root: dir.path().into(),
                volume: Some(sw_store::initialize(dir.path()).unwrap()),
                index: index.clone(),
                segment_seconds: 60,
                quota_bytes: None,
                retention: Default::default(),
                removing: Default::default(),
            })
            .unwrap();
            let key = StreamKey::new("incident", StreamKind::Main).unwrap();
            let mut recording = Recording::new(
                archive.writer(&key, true).unwrap(),
                Policy {
                    mode: Some(Mode::IncidentsOnly),
                    pre_seconds: Some(5),
                    post_seconds: Some(10),
                    ..Default::default()
                },
            );
            let init = include_bytes!("../../../sw-store/tests/synthetic-avc.init");
            let at = init.windows(4).rposition(|p| p == b"avc1").unwrap() - 4;
            let size = u32::from_be_bytes(init[at..at + 4].try_into().unwrap()) as usize;
            let config = Arc::new(Parameters {
                codec: Codec::H264,
                width: 640,
                height: 360,
                sample_entry: init[at..at + size].to_vec().into(),
            });
            // 20 pictures a second, a key every second (sequences 1, 21, 41, ...).
            let wall = |seq: u64| 1_000_000 + seq as i64 * 50_000;
            let picture = |seq: u64| {
                Event::Picture(AccessUnit {
                    key: seq % 20 == 1,
                    sequence: seq,
                    camera_tick: seq as i64 * 4500,
                    nominal_ticks: 4500,
                    wall_us: wall(seq),
                    arrival_us: wall(seq),
                    parameters: config.clone(),
                    data: seq.to_be_bytes().to_vec().into(),
                })
            };
            let (a, b) = ((wall(201), wall(260)), (wall(301), wall(380)));
            let mut f = Follow::default();
            let mut cue = |recording: &mut Recording, state: CueState| {
                for (action, edge_us) in f.next(state) {
                    recording.cue(action, edge_us).unwrap();
                }
            };
            cue(&mut recording, CueState::default());
            for seq in 1..=220 {
                recording.event(picture(seq)).unwrap();
            }
            if followed_a {
                cue(&mut recording, after(&[a], true));
            }
            for seq in 221..=330 {
                recording.event(picture(seq)).unwrap();
            }
            cue(&mut recording, after(&[a, b], true));
            for seq in 331..=360 {
                recording.event(picture(seq)).unwrap();
            }
            // B's end is decided before its window end (the post-roll is still ahead): recording stops at it.
            cue(&mut recording, after(&[a, b], false));
            for seq in 361..=500 {
                recording.event(picture(seq)).unwrap();
            }
            archive.shutdown().unwrap();
            let db = rusqlite::Connection::open(index).unwrap();
            let rows = db
                .prepare("SELECT seq FROM frames ORDER BY wall,off")
                .unwrap()
                .query_map([], |r| r.get::<_, i64>(0))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            assert_eq!(
                rows,
                (201..=380).collect::<Vec<_>>(),
                "followed A: {followed_a}"
            );
        }
    }

    /// The lanes that take cues are every incident-mode stream of the camera, main and sub; a continuous stream
    /// beside an incident-mode one, either way round, takes none.
    #[test]
    fn j27_every_incident_mode_stream_takes_cues_and_a_continuous_one_none() {
        use crate::config::Mode;
        let lane = |mode: Mode| {
            Some(super::super::LaneRef {
                recording: Arc::new(Mutex::new(Recording::configured(
                    None, mode, 5_000_000, 10_000_000, 5_000_000,
                ))),
                incidents: mode == Mode::IncidentsOnly,
            })
        };
        let kinds = |main: Option<Mode>, sub: Option<Mode>| {
            incident_lanes(&CameraLanes {
                main: main.and_then(lane),
                sub: sub.and_then(lane),
                feed: None,
            })
            .into_iter()
            .map(|(kind, _)| kind)
            .collect::<Vec<_>>()
        };
        let (i, c) = (Some(Mode::IncidentsOnly), Some(Mode::Continuous));
        assert_eq!(kinds(i, i), [StreamKind::Main, StreamKind::Sub]);
        assert_eq!(kinds(c, i), [StreamKind::Sub]);
        assert_eq!(kinds(i, c), [StreamKind::Main]);
        assert_eq!(kinds(i, None), [StreamKind::Main]);
        assert_eq!(kinds(None, i), [StreamKind::Sub]);
        assert!(kinds(c, c).is_empty());
    }

    /// One camera's cues, a `Start` and an `End`, drive both its incident-mode streams with the same window
    /// edges. Each stream records from its own last key at or before the window start (the main stream's keys come
    /// every second at 20 pictures a second, the sub stream's every 2 s at 10 a second) to its last picture at or
    /// before the window end; the continuous stream beside them records everything and takes no cue.
    #[test]
    fn j27_a_start_and_end_drive_both_streams_each_from_its_own_key() {
        use crate::config::Mode;
        use sw_ingest::Event;
        use sw_media::{AccessUnit, Codec, Parameters, StreamKey};
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("index.db");
        let mut archive = sw_store::Archive::open(sw_store::Config {
            root: dir.path().into(),
            volume: Some(sw_store::initialize(dir.path()).unwrap()),
            index: index.clone(),
            segment_seconds: 60,
            quota_bytes: None,
            retention: Default::default(),
            removing: Default::default(),
        })
        .unwrap();
        let init = include_bytes!("../../../sw-store/tests/synthetic-avc.init");
        let at = init.windows(4).rposition(|p| p == b"avc1").unwrap() - 4;
        let size = u32::from_be_bytes(init[at..at + 4].try_into().unwrap()) as usize;
        let config = Arc::new(Parameters {
            codec: Codec::H264,
            width: 640,
            height: 360,
            sample_entry: init[at..at + size].to_vec().into(),
        });
        // Each stream: its picture interval and key interval (in pictures), its pre-roll and post-roll.
        let streams = [
            ("both", StreamKind::Main, 50_000, 20, Mode::IncidentsOnly),
            ("both", StreamKind::Sub, 100_000, 20, Mode::IncidentsOnly),
            ("mixed", StreamKind::Main, 50_000, 20, Mode::Continuous),
            ("mixed", StreamKind::Sub, 100_000, 20, Mode::IncidentsOnly),
        ];
        let lanes: Vec<_> = streams
            .iter()
            .map(|&(camera, kind, _, _, mode)| {
                let key = StreamKey::new(camera, kind).unwrap();
                super::super::LaneRef {
                    recording: Arc::new(Mutex::new(Recording::configured(
                        Some(archive.writer(&key, mode == Mode::IncidentsOnly).unwrap()),
                        mode,
                        5_000_000,
                        10_000_000,
                        5_000_000,
                    ))),
                    incidents: mode == Mode::IncidentsOnly,
                }
            })
            .collect();
        let cameras = [
            CameraLanes {
                main: Some(lanes[0].clone()),
                sub: Some(lanes[1].clone()),
                feed: None,
            },
            CameraLanes {
                main: Some(lanes[2].clone()),
                sub: Some(lanes[3].clone()),
                feed: None,
            },
        ];
        // What each camera's cue tasks trigger: every incident-mode lane, each followed on its own.
        let mut targets: Vec<(Follow, Arc<Mutex<Recording>>)> = cameras
            .iter()
            .flat_map(incident_lanes)
            .map(|(_, recording)| (Follow::default(), recording))
            .collect();
        assert_eq!(targets.len(), 3, "the continuous main stream takes no cue");
        let mut cue = |state: CueState| {
            for (follow, recording) in &mut targets {
                for (action, edge_us) in follow.next(state) {
                    recording.lock().unwrap().cue(action, edge_us).unwrap();
                }
            }
        };
        let picture = |n: u64, every: i64, keys: u64| {
            Event::Picture(AccessUnit {
                key: n % keys == 1,
                sequence: n,
                camera_tick: n as i64 * 90 * every / 1_000,
                nominal_ticks: (90 * every / 1_000) as u32,
                wall_us: n as i64 * every,
                arrival_us: n as i64 * every,
                parameters: config.clone(),
                data: n.to_be_bytes().to_vec().into(),
            })
        };
        // The pictures of every stream up to `until_us`, in time order, from where each left off.
        let mut next = [1u64; 4];
        let mut run = |until_us: i64| loop {
            let due = (0..4)
                .map(|i| (next[i] as i64 * streams[i].2, i))
                .filter(|&(wall, _)| wall <= until_us)
                .min();
            let Some((_, i)) = due else { break };
            let (_, _, every, keys, _) = streams[i];
            lanes[i]
                .recording
                .lock()
                .unwrap()
                .event(picture(next[i], every, keys))
                .unwrap();
            next[i] += 1;
        };
        cue(CueState::default());
        run(12_000_000);
        // The window from 7.3 s, cued at 12 s; its end, 15.2 s, cued at 13 s.
        let (from_us, until_us) = (7_300_000, 15_200_000);
        let mut state = CueState {
            active: true,
            starts: 1,
            from_us: Some(from_us),
            ..CueState::default()
        };
        state.recent_from_us[1] = Some(from_us);
        cue(state);
        run(13_000_000);
        cue(CueState {
            active: false,
            until_us: Some(until_us),
            ..state
        });
        run(40_000_000);
        archive.shutdown().unwrap();
        let db = rusqlite::Connection::open(index).unwrap();
        let walls = |stream: &str| {
            db.prepare(
                "SELECT f.wall FROM frames f JOIN segments s ON s.id = f.segment WHERE s.stream = ?1 ORDER BY f.wall",
            )
            .unwrap()
            .query_map([stream], |r| r.get::<_, i64>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
        };
        let span = |stream: &str| {
            let w = walls(stream);
            (w.len(), w.first().copied(), w.last().copied())
        };
        // Main: keys at 1.05 s, 2.05 s, ...: from 7.05 s to 15.2 s, every 50 ms.
        assert_eq!(span("both/main"), (164, Some(7_050_000), Some(15_200_000)));
        // Sub: keys at 0.1 s, 2.1 s, 4.1 s, 6.1 s, ...: from 6.1 s to 15.2 s, every 100 ms.
        assert_eq!(span("both/sub"), (92, Some(6_100_000), Some(15_200_000)));
        assert_eq!(span("mixed/sub"), (92, Some(6_100_000), Some(15_200_000)));
        // The continuous main stream recorded every picture, from its first key at 50 ms.
        assert_eq!(span("mixed/main"), (800, Some(50_000), Some(40_000_000)));
    }

    struct Log(Arc<Mutex<Vec<&'static str>>>);
    impl Triggered for Log {
        fn trigger(&mut self, action: Trigger, edge_us: Option<Us>) -> anyhow::Result<()> {
            self.0
                .lock()
                .unwrap()
                .extend(names(vec![(action, edge_us)]));
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_removed_camera_ends_the_recording_it_started() {
        let (tx, rx) = watch::channel(state(false, 0));
        let log = Arc::new(Mutex::new(vec![]));
        let task = tokio::spawn(follow(
            rx,
            Start::Subscribed(CueState::default()),
            Log(log.clone()),
            "c".into(),
        ));
        tx.send(state(true, 1)).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        drop(tx);
        task.await.unwrap();
        assert_eq!(*log.lock().unwrap(), ["start", "end"]);
    }

    /// A trigger's name and edge.
    type Edge = (&'static str, Option<Us>);
    /// Each trigger with its edge.
    struct Edges(Arc<Mutex<Vec<Edge>>>);
    impl Triggered for Edges {
        fn trigger(&mut self, action: Trigger, edge_us: Option<Us>) -> anyhow::Result<()> {
            let name = names(vec![(action, edge_us)])[0];
            self.0.lock().unwrap().push((name, edge_us));
            Ok(())
        }
    }

    /// A state after one window from 100 to 200 (`starts` 1), open if `active`.
    fn one_window(active: bool) -> CueState {
        let mut state = after(&[(100, 200)], active);
        state.until_us = (!active).then_some(200);
        state
    }

    /// What a follower subscribed at `first` records when the watch moves on to `then` before its first look, the
    /// sender then dropped.
    async fn first_look(first: CueState, then: CueState) -> Vec<Edge> {
        let (tx, rx) = watch::channel(first);
        let (rx, start) = subscribe(rx);
        // Both changes come before the task first looks: it is spawned only after them.
        tx.send(then).unwrap();
        let log = Arc::new(Mutex::new(vec![]));
        let task = tokio::spawn(follow(rx, start, Edges(log.clone()), "c".into()));
        drop(tx);
        task.await.unwrap();
        log.lock().unwrap().clone()
    }

    /// A follower subscribed while the watch was idle that first looks only after a whole window
    /// (its start and its end) records it, from its start to its end.
    #[tokio::test]
    async fn item3_a_window_wholly_before_the_first_look_is_recorded() {
        assert_eq!(
            first_look(CueState::default(), one_window(false)).await,
            [("start", Some(100)), ("end", Some(200))]
        );
    }

    /// A follower subscribed during an open window that first looks only after it closed records
    /// it, from its start to its end; one subscribed after it closed records nothing.
    #[tokio::test]
    async fn item3_a_window_open_at_subscription_and_closed_before_the_first_look_is_recorded() {
        assert_eq!(
            first_look(one_window(true), one_window(false)).await,
            [("start", Some(100)), ("end", Some(200))]
        );
        assert!(
            first_look(one_window(false), one_window(false))
                .await
                .is_empty()
        );
    }

    /// A follower subscribed during window A (from 98) that first looks after A ended and B started
    /// with an earlier window start (95, the pre-roll having grown) starts from the earlier of the two.
    #[tokio::test]
    async fn item2_the_first_look_starts_from_the_earliest_of_the_open_window_and_later_starts() {
        assert_eq!(
            first_look(
                after(&[(98, 120)], true),
                after(&[(98, 120), (95, 130)], true)
            )
            .await,
            [("start", Some(95)), ("end", None)]
        );
        // And the open window when it is the earlier.
        assert_eq!(
            first_look(
                after(&[(90, 120)], true),
                after(&[(90, 120), (95, 130)], true)
            )
            .await,
            [("start", Some(90)), ("end", None)]
        );
    }

    /// A removed camera's follower whose watch sender is still held (its camera thread stuck) is
    /// stopped, and the recording it started is ended, within the wait; a follower whose lane was replaced is only
    /// aborted.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn item4_a_removed_cameras_follower_ends_its_recording_though_its_sender_lives() {
        for replaced in [false, true] {
            let (tx, rx) = watch::channel(state(false, 0));
            let (rx, start) = subscribe(rx);
            let log = Arc::new(Mutex::new(vec![]));
            let task = tokio::spawn(follow(rx, start, Log(log.clone()), "c".into()));
            tx.send(state(true, 1)).unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
            let target = Log(log.clone());
            let began = Instant::now();
            let finished = tokio::task::spawn_blocking(move || {
                stop(task, target, replaced, Duration::from_millis(50));
            });
            finished.await.unwrap();
            assert!(began.elapsed() < Duration::from_secs(1));
            let expected: &[&str] = if replaced {
                &["start"]
            } else {
                &["start", "end"]
            };
            assert_eq!(*log.lock().unwrap(), expected, "replaced: {replaced}");
            drop(tx);
        }
    }

    /// A follower that delivered an edged `End` and then waits on a watch whose sender is still held
    /// is stopped by `retire`, whose fallback `End` follows the edged one (the recording keeps the edged end: see
    /// `record.rs`), and the follower has exited when `retire` returns.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn item3_a_follower_held_after_an_edged_end_exits_on_retire() {
        let (tx, rx) = watch::channel(CueState::default());
        let (rx, start) = subscribe(rx);
        let log = Arc::new(Mutex::new(vec![]));
        let task = tokio::spawn(follow(rx, start, Edges(log.clone()), "c".into()));
        tx.send(one_window(true)).unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        tx.send(one_window(false)).unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        let target = Edges(log.clone());
        tokio::task::spawn_blocking(move || retire(task, target, Duration::from_millis(50)))
            .await
            .unwrap();
        assert_eq!(
            *log.lock().unwrap(),
            [("start", Some(100)), ("end", Some(200)), ("end", None)]
        );
        assert_eq!(Arc::strong_count(&log), 1, "the follower has exited");
        drop(tx);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_retired_task_has_ended_its_recording_before_retire_returns() {
        // A task whose camera was removed: its trailing end is in before retire returns, and retire adds nothing.
        let (tx, rx) = watch::channel(state(false, 0));
        let log = Arc::new(Mutex::new(vec![]));
        let task = tokio::spawn(follow(
            rx,
            Start::Subscribed(CueState::default()),
            Log(log.clone()),
            "c".into(),
        ));
        tx.send(state(true, 1)).unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(tx);
        let (kept, retired) = (log.clone(), Log(log.clone()));
        tokio::task::spawn_blocking(move || retire(task, retired, Duration::from_secs(1)))
            .await
            .unwrap();
        assert_eq!(*kept.lock().unwrap(), ["start", "end"]);
        // A task that does not end: aborted, then the recording ended directly.
        let stuck = tokio::spawn(std::future::pending::<()>());
        let log = Arc::new(Mutex::new(vec![]));
        let target = Log(log.clone());
        tokio::task::spawn_blocking(move || retire(stuck, target, Duration::from_millis(50)))
            .await
            .unwrap();
        assert_eq!(*log.lock().unwrap(), ["end"]);
    }
}
