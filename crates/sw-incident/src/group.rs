//! Grouping of active tracks into object incidents, recording cues, and motion-only incidents.

use crate::RecordClasses;
use sw_geom::{ANIMAL, CellMask, ClassCode, PERSON, Rect, Us, VEHICLE, is_rider, parent};
use uuid::Uuid;

/// Minimum merge gap between active periods in microseconds (2 s).
const MERGE_GAP_FLOOR_US: Us = 2_000_000;

/// Width of a motion incident's bin grid.
const MOTION_GRID_COLS: u16 = 20;

/// Height of a motion incident's bin grid.
const MOTION_GRID_ROWS: u16 = 12;

/// Timing parameters for object incidents, recording cues, and motion-only incidents.
///
/// Negative durations are clamped to `0` when applied. Non-positive `max_len_us` or
/// `motion_max_us` disables automatic splitting for object or motion incidents respectively.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IncidentSettings {
    /// Lead-in subtracted from `activity_start_us` for non-split incidents.
    pub pre_roll_us: Us,
    /// Trail-out added to `activity_end_us` for every close other than [`CloseReason::Split`].
    pub post_roll_us: Us,
    /// Maximum length of an open object incident from `start_us` before splitting (default 30 min).
    pub max_len_us: Us,
    /// Quiet gap after the last picture with motion regions before a motion interval closes (default 3 s).
    pub motion_gap_us: Us,
    /// Minimum duration from first to last active picture for a motion interval to publish (default 2 s).
    pub motion_min_us: Us,
    /// Maximum duration of a single motion interval before splitting into the next (default 10 min).
    pub motion_max_us: Us,
    /// Maximum age of a track's last measured sample while it still counts as active (default 2 s).
    pub activity_hold_us: Us,
    /// Whether plain motion drives recording (the camera's `motion_records` setting, default false): a motion
    /// interval that has lasted `motion_min_us` wants recording until it closes, as an active object does. Off, motion
    /// never touches the recording cues.
    pub motion_records: bool,
    /// Which object incidents start a recording (the camera's `record_classes` setting, default any): an open object
    /// incident wants recording while it is active only once its classes include one this records. Events, snapshots
    /// and notifications see every incident whatever it says.
    pub record_classes: RecordClasses,
}

impl IncidentSettings {
    /// Quiet gap required before an open object incident closes: `max(post_roll_us, 2 s)`.
    pub fn merge_gap_us(&self) -> Us {
        self.post_roll_us.max(MERGE_GAP_FLOOR_US)
    }
}

/// A sent track as the incident grouping step sees it at a detector run.
#[derive(Clone, Debug, PartialEq)]
pub struct Member {
    /// Track identifier.
    pub id: Uuid,
    /// Current object class code.
    pub class: ClassCode,
    /// Time of the track's last measured sample.
    pub last_us: Us,
    /// Confirmed, moved, not stationary, not ended. At a run at `at_us` the member counts as active
    /// when this is true and `at_us - last_us <= activity_hold_us`.
    pub active: bool,
    /// Zone identifiers entered by this track.
    pub zones: Vec<Uuid>,
    /// The classes the detector gave the track's samples at this run, other than `class`; for an animal, whose `class` is
    /// a name that takes some sightings, all of them, its first one always. Only the recording rule (`record_classes`)
    /// reads them, gathered for the open incident while it is open, so they count only for the incident they were seen
    /// in; the incident's classes, and so its events, keep `class`.
    pub seen: Vec<ClassCode>,
}

/// Source kind of an incident.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Incident backed by moving confirmed object tracks.
    Object,
    /// Incident backed by motion regions.
    ///
    /// A motion incident does not overlap the span (`activity_start_us` to
    /// `activity_end_us + merge_gap`) of any object incident that was open, or closed and still
    /// kept, when the motion incident was published.
    Motion,
    /// Something appeared in a watched zone and stayed steady for the hold.
    LeftObject,
    /// A remembered left object was taken away from a watched zone.
    ObjectRemoved,
}

impl Kind {
    /// Wire name of this incident kind (`"object"`, `"motion"`, `"left_object"`, or `"object_removed"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Object => "object",
            Kind::Motion => "motion",
            Kind::LeftObject => "left_object",
            Kind::ObjectRemoved => "object_removed",
        }
    }
}

/// Reason an incident closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseReason {
    /// Activity stopped and the merge gap or motion gap elapsed.
    Ended,
    /// Incident reached its maximum length and split cleanly.
    Split,
    /// Camera stream stalled.
    Stalled,
    /// Camera or analysis settings changed.
    SettingsChanged,
    /// Detector or analysis failed.
    AnalysisFailed,
    /// Server is restarting or shutting down.
    ServerRestart,
}

/// Snapshot of an incident's state emitted in lifecycle events.
#[derive(Clone, Debug, PartialEq)]
pub struct IncidentState {
    /// Unique incident identifier.
    pub id: Uuid,
    /// Source kind of the incident.
    pub kind: Kind,
    /// Range start time (`activity_start_us - pre_roll_us`, or `activity_start_us` after a split).
    pub start_us: Us,
    /// Range end time once closed (`activity_end_us + post_roll_us`, or `activity_end_us` on a split), with the
    /// post-roll in force when the recording's end was decided ([`Incidents::set_settings`]).
    pub end_us: Option<Us>,
    /// Earliest activity timestamp of this incident.
    pub activity_start_us: Us,
    /// Latest measured activity timestamp of this incident.
    pub activity_end_us: Us,
    /// Member track identifiers in join order.
    pub tracks: Vec<Uuid>,
    /// Distinct class codes across members, sorted ascending: what each is now, so an animal that turned out to be
    /// another, or none that is known, leaves no trace of its earlier name.
    pub classes: Vec<ClassCode>,
    /// Distinct zone identifiers across members, sorted ascending.
    pub zones: Vec<Uuid>,
    /// Which classes have entered which zones: distinct (class, zone) pairs, sorted ascending. Not stored: only an alert
    /// asks who it was that reached a zone.
    pub entered: Vec<(ClassCode, Uuid)>,
    /// The members that were vehicles in this incident and turned out to be animals, with what each is now. Not stored:
    /// only an alert asks.
    pub turned: Vec<(Uuid, ClassCode)>,
    /// Most recent stored snapshot identifier, if any.
    pub snapshot: Option<Uuid>,
    /// Peak motion score across a motion incident's active pictures.
    pub motion_peak: Option<f32>,
    /// 20×12 motion bin union; bins follow the motion grid and must never be mapped with `CellMask::cell_rect`.
    pub motion_grid: Option<CellMask>,
    /// Whether a detector run looked at the camera while the activity lasted: always true for an object incident; for
    /// a motion incident, whether a run completed for a picture of the interval within its activity bounds
    /// ([`Incidents::detector_ran`]). False
    /// means the motion is unclassified because the detector was not running (no model, a failed or stopped detector,
    /// or every run dropped under load), not because it recognised nothing.
    pub detector_ran: bool,
    /// Close reason once closed.
    pub close: Option<CloseReason>,
    /// Subject region in picture fractions for `left_object` and `object_removed` incidents.
    pub region: Option<Rect>,
    /// Whether a person track was in the zone in the 2 minutes before appearance (`left_object` and `object_removed`).
    pub with_person: Option<bool>,
}

impl IncidentState {
    /// The (class, zone) entries that `told` doesn't have: who has reached a zone since. An animal's name comes and may go
    /// again after it entered, which is no arrival: an animal in a zone that one was told to be in isn't new.
    pub fn entered_since(&self, told: &[(ClassCode, Uuid)]) -> Vec<(ClassCode, Uuid)> {
        self.entered
            .iter()
            .filter(|&&(class, zone)| {
                !told.iter().any(|&(known, there)| {
                    there == zone
                        && (known == class || parent(known) == ANIMAL && parent(class) == ANIMAL)
                })
            })
            .copied()
            .collect()
    }
}

/// Signal to start or stop incident-mode main-stream recording.
///
/// Each cue carries the edge of the recording window it stands for, on the picture time axis, so the recording
/// matches the ranges incidents advertise rather than the moment the cue was decided (a motion cue is decided only
/// once the motion has lasted `motion_min_us`, an object's at a detector run).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordingCue {
    /// Activity began or resumed; start or keep recording.
    Start {
        /// Picture or run time at which activity resumed.
        at_us: Us,
        /// Where the recording starts: the earliest range start (`start_us`) of what wants recording now, an object
        /// incident's or a motion interval's (its activity start less the pre-roll, or a split continuation's start).
        from_us: Us,
    },
    /// Active count dropped to zero; begin recording post-roll.
    End {
        /// Picture, run, or watchdog time at which activity ended.
        at_us: Us,
        /// Where the recording ends: the latest activity end plus post-roll of what wanted recording since the
        /// matching `Start`, each with the post-roll in force when that activity last ended, as its incident's
        /// `end_us` takes it; never earlier than the previous `End`'s.
        until_us: Us,
    },
}

/// Event emitted by [`Incidents`].
#[derive(Clone, Debug, PartialEq)]
pub enum IncidentEvent {
    /// A new object incident opened.
    Opened(IncidentState),
    /// An open object incident gained a track, class, zone, or snapshot.
    Changed(IncidentState),
    /// The open object incident closed.
    Closed(IncidentState),
    /// A motion incident, published once, already closed.
    Motion(IncidentState),
    /// A `left_object` or `object_removed` incident, published once, already closed.
    LeftObject(IncidentState),
    /// A motion interval that ended as no incident (shorter than `motion_min_us`, or overlapping an object incident's
    /// span): its id, which [`Incidents::motion_interval`] gave while it ran, is never published, and whatever was
    /// asked for it (its snapshots) is discarded.
    MotionDropped(Uuid),
    /// A recording start or end cue.
    Cue(RecordingCue),
}

/// Retained span of a closed object incident for suppressing overlapping motion intervals.
#[derive(Clone, Copy, Debug)]
struct ClosedObjectSpan {
    start_us: Us,
    end_us: Us,
    keep_from_us: Us,
}

/// Active motion interval accumulated across decoded pictures.
#[derive(Clone, Debug)]
struct MotionInterval {
    id: Uuid,
    start_us: Us,
    last_us: Us,
    peak: f32,
    grid: CellMask,
    from_split: bool,
    /// The earliest picture of the interval's own ([`Incidents::picture_interval`] named it) for which a detector run
    /// completed while the interval was open. The incident says a detector looked when this is within its activity
    /// bounds when it closes.
    earliest_run_us: Option<Us>,
    /// The post-roll its last want of recording took (`motion_records`), which its incident ends by.
    post_us: Option<Us>,
}

impl MotionInterval {
    /// A detector run looked at a picture within the activity bounds (`start_us` to `last_us`).
    fn detector_ran(&self) -> bool {
        self.earliest_run_us.is_some_and(|t| t <= self.last_us)
    }
}

/// Per-camera incident grouper tracking at most one open object incident, recording cues, and
/// motion-only intervals.
///
/// A motion incident does not overlap the span (`activity_start_us` to
/// `activity_end_us + merge_gap`) of any object incident that was open, or closed and still kept,
/// when the motion incident was published.
pub struct Incidents {
    settings: IncidentSettings,
    open: Option<IncidentState>,
    /// A `Cue::Start` was sent and no `Cue::End` after it: recording is wanted by an active object, by motion
    /// (`motion_records`), or both.
    cue_active: bool,
    /// The open object incident wants recording: a member is active and its classes include one `record_classes` records.
    object_cue: bool,
    /// The other classes the open object incident's members have been seen as while it was open ([`Member::seen`] at
    /// each run), ascending and distinct, for the recording rule only; they only grow while it is open. A 30-minute
    /// split keeps them, as recording carries on through it; an incident opened by rule 1 starts with none but the
    /// run's own.
    open_seen: Vec<ClassCode>,
    /// The members of the open object incident that are no people: what each one is as last seen, and the zones it entered.
    open_things: Vec<Thing>,
    /// The members of the open object incident that are plain people, as last seen: when the last of them turns out to be
    /// riding, person leaves the incident's classes, as the rider's class says it.
    open_people: Vec<Uuid>,
    /// A motion interval wants recording (`motion_records` only).
    motion_cue: bool,
    /// While recording is wanted: the latest range end (activity end plus post-roll) of what wanted it, the
    /// `until_us` of the coming `Cue::End`.
    cue_until: Option<Us>,
    /// What the open object incident wants recorded while its object cue is on (its activity end plus the post-roll
    /// now), replaced as it changes and added to `cue_until` when its activity ends, with the post-roll its end takes,
    /// so the `Cue::End` and the incident's `end_us` take the same post-roll.
    object_until: Option<Us>,
    /// What the motion interval wants recorded (`motion_records`), likewise: its last want, added when it stops.
    motion_until: Option<Us>,
    /// The window end of the last `Cue::End`: the next `Cue::End` never ends before it, so a window starting while
    /// the previous one's post-roll is still to be recorded does not cut it short.
    last_until: Option<Us>,
    /// The post-roll in force when the open object incident's activity last ended (no member active), which its end
    /// takes, whatever its recording cue did: a recorded incident's recording
    /// was told to stop there with it, and one that isn't recorded ends the same way. Cleared when activity resumes.
    open_post_us: Option<Us>,
    last_active_member_us: Option<Us>,
    last_at_us: Option<Us>,
    last_cue_at_us: Option<Us>,
    closed_spans: Vec<ClosedObjectSpan>,
    motion: Option<MotionInterval>,
    /// `(cap_us, published)` recorded when a motion interval closes on `motion_max_us`.
    last_motion_split: Option<(Us, bool)>,
    /// The last picture of the latest motion interval that closed or was capped: a new interval never starts at or
    /// before it.
    motion_closed_us: Option<Us>,
    /// The motion interval the last picture given to [`Incidents::picture`] belongs to.
    picture_interval: Option<Uuid>,
}

impl Incidents {
    /// Creates a new incident grouper with the given timing settings.
    pub fn new(settings: IncidentSettings) -> Incidents {
        Incidents {
            settings,
            open: None,
            open_seen: Vec::new(),
            open_things: Vec::new(),
            open_people: Vec::new(),
            cue_active: false,
            object_cue: false,
            motion_cue: false,
            cue_until: None,
            object_until: None,
            motion_until: None,
            last_until: None,
            open_post_us: None,
            last_active_member_us: None,
            last_at_us: None,
            last_cue_at_us: None,
            closed_spans: Vec::new(),
            motion: None,
            last_motion_split: None,
            motion_closed_us: None,
            picture_interval: None,
        }
    }

    /// Replaces the timing settings for subsequent checks and events without mutating an already
    /// open incident's `start_us`.
    ///
    /// A new post-roll applies to recording ends decided after it: an incident
    /// whose activity has ended, and with it the recording's end been decided, ends by the post-roll
    /// in force then, whatever the post-roll becomes before it closes, so its range never reaches
    /// past what was recorded nor stops short of it; one still active ends by the post-roll in force
    /// when its activity ends.
    pub fn set_settings(&mut self, settings: IncidentSettings) {
        self.settings = settings;
    }

    /// Processes a detector run at `at_us` with every live sent track.
    ///
    /// Duplicate member IDs in `members` are deduplicated while keeping join order. When an
    /// incident opens other than by a split, `activity_start_us` and `activity_end_us` both equal
    /// the latest `last_us` among the members that count as active at that run, and
    /// `start_us = activity_start_us - pre_roll_us`. Already-joined members still contribute any
    /// newly observed classes or zones, while `activity_end_us` advances only to `max(last_us)` of
    /// members currently counted as active. On a split at `t`, the new incident's
    /// `activity_end_us` starts at the split time `t`, so if activity stops straight after a split
    /// the incident ends at `t + post_roll_us`.
    pub fn observe(
        &mut self,
        at_us: Us,
        members: &[Member],
        new_id: &mut dyn FnMut() -> Uuid,
    ) -> Vec<IncidentEvent> {
        self.advance_clock(at_us);
        let mut events = Vec::new();

        let prev_active = self.any_active(at_us);
        self.last_active_member_us = members.iter().filter(|m| m.active).map(|m| m.last_us).max();

        let hold = self.activity_hold_us();
        let active_members: Vec<&Member> = members
            .iter()
            .filter(|m| m.active && at_us.saturating_sub(m.last_us) <= hold)
            .collect();
        let has_active = !active_members.is_empty();

        // Close an open object incident if its merge gap has already elapsed without activity.
        if let Some(ref open) = self.open {
            let merge_end = open
                .activity_end_us
                .saturating_add(self.settings.merge_gap_us());
            if (!prev_active || !has_active) && at_us >= merge_end {
                self.activity_off(at_us, &mut events);
                self.close_open_object(at_us, CloseReason::Ended, &mut events);
            }
        }

        // Handle an open object incident that has reached `max_len_us` from its `start_us`.
        if let Some(ref open) = self.open
            && self.settings.max_len_us > 0
            && at_us.saturating_sub(open.start_us) >= self.settings.max_len_us
        {
            let member_still_active = active_members.iter().any(|m| open.tracks.contains(&m.id));
            if member_still_active {
                self.close_open_object_split(at_us, &mut events);
                if let Some(mut new_state) = open_from_split(at_us, &active_members, new_id()) {
                    self.open_people.clear();
                    self.open_things.clear();
                    drop_ridden_person(&mut new_state, &mut self.open_people, members);
                    drop_old_names(&mut new_state, &mut self.open_things, members);
                    events.push(IncidentEvent::Opened(new_state.clone()));
                    self.open = Some(new_state);
                    // A split is the same continuous activity (7.1 rule 5): the evidence carries over.
                    self.note_seen(members);
                    self.object_cue_open(at_us, &mut events);
                }
                self.prune_closed_spans(at_us);
                return events;
            }
            // No member of the open incident counts as active: close plainly as at the merge gap,
            // and let any newly active non-member open a new incident by rule 1 below.
            self.activity_off(at_us, &mut events);
            self.close_open_object(at_us, CloseReason::Ended, &mut events);
        }

        if has_active {
            if self.open.is_some() {
                // Activity goes on, or resumes: the end it keeps is decided at its next end.
                self.open_post_us = None;
            }
            if let Some(ref mut open) = self.open {
                let mut changed = false;
                let mut active_max_last = i64::MIN;
                for m in &active_members {
                    active_max_last = active_max_last.max(m.last_us);
                    if add_member_to_incident(open, m) {
                        changed = true;
                    }
                }
                for m in members {
                    if open.tracks.contains(&m.id) && add_classes_and_zones(open, m) {
                        changed = true;
                    }
                }
                if drop_ridden_person(open, &mut self.open_people, members) {
                    changed = true;
                }
                if drop_old_names(open, &mut self.open_things, members) {
                    changed = true;
                }
                open.activity_end_us = open.activity_end_us.max(active_max_last);
                if changed {
                    events.push(IncidentEvent::Changed(open.clone()));
                }
                self.note_seen(members);
                self.object_cue_open(at_us, &mut events);
            } else if let Some(mut new_state) = self.open_new_object(&active_members, new_id()) {
                self.open_people.clear();
                self.open_things.clear();
                drop_ridden_person(&mut new_state, &mut self.open_people, members);
                drop_old_names(&mut new_state, &mut self.open_things, members);
                events.push(IncidentEvent::Opened(new_state.clone()));
                self.open = Some(new_state);
                // A new incident (rule 1) starts with the run's own evidence only.
                self.open_seen.clear();
                self.note_seen(members);
                self.object_cue_open(at_us, &mut events);
            }
        } else {
            if let Some(ref mut open) = self.open {
                let mut changed = false;
                for m in members {
                    if open.tracks.contains(&m.id) && add_classes_and_zones(open, m) {
                        changed = true;
                    }
                }
                if drop_ridden_person(open, &mut self.open_people, members) {
                    changed = true;
                }
                if drop_old_names(open, &mut self.open_things, members) {
                    changed = true;
                }
                if changed {
                    events.push(IncidentEvent::Changed(open.clone()));
                }
            }
            self.note_seen(members);
            self.activity_off(at_us, &mut events);
        }

        self.prune_closed_spans(at_us);
        events
    }

    /// Processes a decoded picture at `at_us` with its motion result.
    ///
    /// `RecordingCue::End` comes only from [`Incidents::observe`], [`Incidents::tick`], and
    /// [`Incidents::close_all`] (except as a fallback if `picture` itself closes an incident after
    /// its merge gap has elapsed), so a caller whose detector runs have stopped while pictures
    /// continue must call `tick` or `close_all`. Non-finite `motion_score` values are treated as
    /// `0.0`. Every motion interval starts from an empty 20×12 grid and unions only 20×12 grids; a
    /// grid of any other size is skipped, including on the first picture of the interval. Motion
    /// intervals reaching `motion_max_us` close with [`CloseReason::Split`]
    /// (`end_us = activity_end_us`), and a continuation picture within `motion_gap_us` opens the
    /// next interval from that cap timestamp; pre-roll is omitted only when the capped interval was
    /// published.
    pub fn picture(
        &mut self,
        at_us: Us,
        motion_score: f32,
        has_regions: bool,
        grid: &CellMask,
        new_id: &mut dyn FnMut() -> Uuid,
    ) -> Vec<IncidentEvent> {
        self.picture_since(
            at_us,
            motion_score,
            has_regions.then_some(at_us),
            grid,
            new_id,
        )
    }

    /// As [`Incidents::picture`], with when the picture's motion was first seen: `motion_since` is `Some` when the
    /// picture has motion, holding the time its subject was first seen (the clutter filter becomes sure of a
    /// subject a little after it appears, and its start may go back to the start of the unfiltered motion it belongs
    /// to). A motion interval this picture opens starts there rather than at `at_us`, so waiting to be sure never
    /// shortens it, but always after the last picture of the latest interval that closed or was capped: a new one
    /// never reaches back into it. A time after `at_us` counts as `at_us`; an interval continuing from a split starts
    /// at the split as before.
    pub fn picture_since(
        &mut self,
        at_us: Us,
        motion_score: f32,
        motion_since: Option<Us>,
        grid: &CellMask,
        new_id: &mut dyn FnMut() -> Uuid,
    ) -> Vec<IncidentEvent> {
        let has_regions = motion_since.is_some();
        self.advance_clock(at_us);
        let mut events = Vec::new();
        let mut capped = None;

        // Close an open motion interval if the quiet gap has elapsed (checked before closing any
        // open object incident so earlier motion stays in time order while still tested against
        // the open object span).
        let motion_gap = self.motion_gap_us();
        if self
            .motion
            .as_ref()
            .is_some_and(|m| at_us.saturating_sub(m.last_us) >= motion_gap)
        {
            if let Some(motion) = self.motion.take() {
                self.motion_closed_us = Some(motion.last_us);
                events.push(self.finalize_motion(motion, CloseReason::Ended, false));
            }
            self.last_motion_split = None;
            self.motion_cue(false, at_us, &mut events);
        }
        // A capped interval that no picture continued within the gap: its motion is over, whatever this picture holds
        // (a picture with motion after the gap starts a new interval, which wants recording only once it has lasted
        // `motion_min_us`).
        if self.motion.is_none()
            && let Some((split_us, _)) = self.last_motion_split
            && at_us.saturating_sub(split_us) >= motion_gap
        {
            self.last_motion_split = None;
            self.motion_cue(false, at_us, &mut events);
        }

        // Close an open object incident once no member counts as active and merge gap has elapsed.
        if let Some(ref open) = self.open {
            let merge_end = open
                .activity_end_us
                .saturating_add(self.settings.merge_gap_us());
            if !self.any_active(at_us) && at_us >= merge_end {
                self.activity_off(at_us, &mut events);
                self.close_open_object(at_us, CloseReason::Ended, &mut events);
            }
        }

        if has_regions {
            let score = if motion_score.is_finite() {
                motion_score
            } else {
                0.0
            };
            if let Some(ref mut m) = self.motion {
                m.last_us = m.last_us.max(at_us);
                m.peak = m.peak.max(score);
                union_motion_grid(&mut m.grid, grid);
            } else {
                let (start_us, from_split) = match self.last_motion_split.take() {
                    Some((split_us, published))
                        if at_us >= split_us && at_us.saturating_sub(split_us) < motion_gap =>
                    {
                        (split_us, published)
                    }
                    _ => {
                        let earliest = self
                            .motion_closed_us
                            .map_or(Us::MIN, |last| last.saturating_add(1))
                            .min(at_us);
                        let since = motion_since.unwrap_or(at_us).clamp(earliest, at_us);
                        (since, false)
                    }
                };
                let mut interval_grid = CellMask::empty(MOTION_GRID_COLS, MOTION_GRID_ROWS);
                union_motion_grid(&mut interval_grid, grid);
                self.motion = Some(MotionInterval {
                    id: new_id(),
                    start_us,
                    last_us: at_us,
                    peak: score,
                    grid: interval_grid,
                    from_split,
                    earliest_run_us: None,
                    post_us: None,
                });
            }

            // With `motion_records`, motion that has lasted `motion_min_us` wants recording (an interval continued
            // from a cap already does: its cue was kept through the split).
            let min = self.motion_min_us();
            if self
                .motion
                .as_ref()
                .is_some_and(|m| m.from_split || m.last_us.saturating_sub(m.start_us) >= min)
            {
                self.motion_cue(true, at_us, &mut events);
            }

            if self.settings.motion_max_us > 0
                && self.motion.as_ref().is_some_and(|m| {
                    m.last_us.saturating_sub(m.start_us) >= self.settings.motion_max_us
                })
                && let Some(motion) = self.motion.take()
            {
                let split_us = motion.last_us;
                self.motion_closed_us = Some(split_us);
                capped = Some(motion.id);
                let ev = self.finalize_motion(motion, CloseReason::Split, false);
                let published = matches!(ev, IncidentEvent::Motion(_));
                events.push(ev);
                self.last_motion_split = Some((split_us, published));
            }
        }

        // The cap picture is the capped interval's last, never its continuation's.
        self.picture_interval = capped.or_else(|| self.motion.as_ref().map(|m| m.id));
        self.prune_closed_spans(at_us);
        events
    }

    /// Advances time on a server-clock stall tick while no picture arrives.
    ///
    /// `at_us` must lie on the same time axis as picture times (the server timeline), not a
    /// separate clock. Emits `Cue::End` if a recording cue is active and no member counts as
    /// active at `at_us`, closes the open object incident with [`CloseReason::Ended`] once its
    /// merge gap elapses, and closes any open motion interval whose quiet gap has elapsed.
    pub fn tick(&mut self, at_us: Us) -> Vec<IncidentEvent> {
        self.advance_clock(at_us);
        let mut events = Vec::new();

        let motion_gap = self.motion_gap_us();
        if self
            .motion
            .as_ref()
            .is_some_and(|m| at_us.saturating_sub(m.last_us) >= motion_gap)
        {
            if let Some(motion) = self.motion.take() {
                self.motion_closed_us = Some(motion.last_us);
                events.push(self.finalize_motion(motion, CloseReason::Ended, false));
            }
            self.last_motion_split = None;
            self.motion_cue(false, at_us, &mut events);
        } else if let Some((split_us, _)) = self.last_motion_split
            && at_us.saturating_sub(split_us) >= motion_gap
        {
            self.last_motion_split = None;
            self.motion_cue(false, at_us, &mut events);
        }

        if !self.any_active(at_us) {
            self.activity_off(at_us, &mut events);
            if let Some(ref open) = self.open {
                let merge_end = open
                    .activity_end_us
                    .saturating_add(self.settings.merge_gap_us());
                if at_us >= merge_end {
                    self.close_open_object(at_us, CloseReason::Ended, &mut events);
                }
            }
        }

        self.prune_closed_spans(at_us);
        events
    }

    /// Records the newest snapshot for the open object incident and returns
    /// [`IncidentEvent::Changed`].
    ///
    /// Returns `None` if `incident` does not match the currently open object incident or if
    /// `snapshot` is already recorded on it.
    pub fn set_snapshot(&mut self, incident: Uuid, snapshot: Uuid) -> Option<IncidentEvent> {
        let open = self.open.as_mut()?;
        if open.id != incident || open.snapshot == Some(snapshot) {
            return None;
        }
        open.snapshot = Some(snapshot);
        Some(IncidentEvent::Changed(open.clone()))
    }

    /// Closes the open object incident at `activity_end_us + post_roll_us`, emits `Cue::End` if a
    /// recording cue is active, and closes any open motion interval.
    ///
    /// Because `close_all` takes no wall-clock timestamp, any emitted `Cue::End` uses the latest
    /// timestamp seen by `observe`, `picture`, or `tick` (at least the last cue timestamp and the
    /// open incident's `activity_end_us`). An open motion interval that meets `motion_min_us` and
    /// does not overlap any object span is published with `reason` and `activity_end_us +
    /// post_roll_us`; otherwise it is discarded. Clears cached active-member state so `any_active`
    /// returns `false` until the next `observe`.
    pub fn close_all(&mut self, reason: CloseReason) -> Vec<IncidentEvent> {
        let mut events = Vec::new();
        let close_at = self
            .last_at_us
            .unwrap_or_else(|| self.open.as_ref().map_or(0, |o| o.activity_end_us));

        if let Some(motion) = self.motion.take() {
            self.motion_closed_us = Some(motion.last_us);
            events.push(self.finalize_motion(motion, reason, true));
        }
        self.last_motion_split = None;

        if self.cue_active {
            let mut cue_at = close_at;
            if let Some(last_cue) = self.last_cue_at_us {
                cue_at = cue_at.max(last_cue);
            }
            if let Some(ref open) = self.open {
                cue_at = cue_at.max(open.activity_end_us);
            }
            self.motion_cue = false;
            self.object_cue_off(cue_at, &mut events);
        }
        self.object_cue = false;
        self.motion_cue = false;
        self.cue_until = None;
        self.object_until = None;
        self.motion_until = None;

        self.close_open_object(close_at, reason, &mut events);
        self.last_active_member_us = None;
        events
    }

    /// Closes the open object incident as [`Incidents::close_all`] does, with `reason`, and ends what an object wanted
    /// of the recording, leaving any motion interval, and the recording it wants (`motion_records`), running: a
    /// detector failure ends what the detector found, not the motion, which the pictures still give. Clears cached
    /// active-member state so `any_active` returns `false` until the next `observe`.
    pub fn close_objects(&mut self, reason: CloseReason) -> Vec<IncidentEvent> {
        let mut events = Vec::new();
        let close_at = self
            .last_at_us
            .unwrap_or_else(|| self.open.as_ref().map_or(0, |o| o.activity_end_us));
        if self.object_cue {
            let mut cue_at = close_at;
            if let Some(last_cue) = self.last_cue_at_us {
                cue_at = cue_at.max(last_cue);
            }
            if let Some(ref open) = self.open {
                cue_at = cue_at.max(open.activity_end_us);
            }
            self.object_cue_off(cue_at, &mut events);
        }
        self.close_open_object(close_at, reason, &mut events);
        self.last_active_member_us = None;
        events
    }

    /// Returns the currently open object incident, if any.
    pub fn open(&self) -> Option<&IncidentState> {
        self.open.as_ref()
    }

    /// Whether any member passed to the last [`Incidents::observe`] counts as active at `at_us`
    /// (the preview cadence's "busy"; an incident in its merge gap with nothing active is not
    /// busy).
    pub fn any_active(&self, at_us: Us) -> bool {
        let hold = self.activity_hold_us();
        self.last_active_member_us
            .is_some_and(|last_us| at_us.saturating_sub(last_us) <= hold)
    }

    /// The id of the open motion interval, which its incident is published under ([`IncidentEvent::Motion`]) or
    /// dropped under ([`IncidentEvent::MotionDropped`]); `None` while no interval is open.
    pub fn motion_interval(&self) -> Option<Uuid> {
        self.motion.as_ref().map(|m| m.id)
    }

    /// The motion interval the last picture given to [`Incidents::picture`] belongs to: the open interval after it,
    /// or the interval it capped (the cap picture is the capped interval's last, never its continuation's); `None`
    /// when no interval was open after it. A caller keeps it with the detector ticket issued for that picture and
    /// gives it back to [`Incidents::detector_ran`].
    pub fn picture_interval(&self) -> Option<Uuid> {
        self.picture_interval
    }

    /// When the open motion interval's activity started, if one is open.
    pub fn motion_started(&self) -> Option<Us> {
        self.motion.as_ref().map(|m| m.start_us)
    }

    /// A detector run completed for the picture at `at_us`, which belongs to `interval` (its
    /// [`Incidents::picture_interval`]). It counts only for that interval while it is open, and only if, when the
    /// interval closes, the picture lies within its activity bounds: a run of the quiet picture after the last motion
    /// does not count. Then the incident is not marked as unclassified for want of a detector
    /// ([`IncidentState::detector_ran`]). A run whose interval has already closed (the capped interval's last picture,
    /// completed after the cap) is dropped: it counts for no interval, its continuation included, and nothing waits
    /// for it. Call it for every run whose results reached the step, never for a stall tick.
    pub fn detector_ran(&mut self, interval: Uuid, at_us: Us) {
        if let Some(m) = self.motion.as_mut()
            && m.id == interval
            && m.start_us <= at_us
        {
            m.earliest_run_us = Some(m.earliest_run_us.map_or(at_us, |t| t.min(at_us)));
        }
    }

    fn pre_roll_us(&self) -> Us {
        self.settings.pre_roll_us.max(0)
    }

    fn post_roll_us(&self) -> Us {
        self.settings.post_roll_us.max(0)
    }

    fn activity_hold_us(&self) -> Us {
        self.settings.activity_hold_us.max(0)
    }

    fn motion_gap_us(&self) -> Us {
        self.settings.motion_gap_us.max(0)
    }

    fn motion_min_us(&self) -> Us {
        self.settings.motion_min_us.max(0)
    }

    fn span_retention_us(&self) -> Us {
        self.settings
            .motion_max_us
            .max(0)
            .saturating_add(self.motion_gap_us())
    }

    fn advance_clock(&mut self, at_us: Us) {
        self.last_at_us = Some(self.last_at_us.map_or(at_us, |prev| prev.max(at_us)));
    }

    /// While a member of the open object incident is active: it wants recording when its classes include one the camera
    /// records (`record_classes`), an animal's being what the detector called it ([`Member::seen`]) and not its name,
    /// which comes later; counted as they are now, so a class that becomes known or changes later starts the
    /// recording then, from the incident's start (its pre-roll included); otherwise it wants none, which also ends a
    /// recording a new list no longer wants.
    fn object_cue_open(&mut self, at_us: Us, events: &mut Vec<IncidentEvent>) {
        let record = &self.settings.record_classes;
        let records = self.open.as_ref().is_some_and(|o| {
            let named = |class: &ClassCode| parent(*class) == ANIMAL;
            o.classes.iter().any(|c| !named(c) && record.records(*c))
                || record.records_any(&self.open_seen)
        });
        if records {
            self.object_cue_on(at_us, events);
        } else {
            self.object_cue_off(at_us, events);
        }
    }

    /// Adds the other classes the open object incident's members have been seen as to `open_seen`.
    fn note_seen(&mut self, members: &[Member]) {
        let Some(open) = self.open.as_ref() else {
            return;
        };
        for m in members.iter().filter(|m| open.tracks.contains(&m.id)) {
            // An animal nobody says the labels of is what its class says.
            let own = (parent(m.class) == ANIMAL && m.seen.is_empty()).then_some(&m.class);
            for &class in m.seen.iter().chain(own) {
                if let Err(at) = self.open_seen.binary_search(&class) {
                    self.open_seen.insert(at, class);
                }
            }
        }
    }

    fn object_cue_on(&mut self, at_us: Us, events: &mut Vec<IncidentEvent>) {
        self.object_cue = true;
        self.emit_cues(at_us, events);
        self.want_open_object_until();
    }

    /// The open object incident's activity has ended (no member active): it keeps the post-roll in force now, unless
    /// it kept one at an earlier end not resumed since, and its object cue goes off.
    fn activity_off(&mut self, at_us: Us, events: &mut Vec<IncidentEvent>) {
        if self.open.is_some() && self.open_post_us.is_none() {
            self.open_post_us = Some(self.post_roll_us());
        }
        self.object_cue_off(at_us, events);
    }

    fn object_cue_off(&mut self, at_us: Us, events: &mut Vec<IncidentEvent>) {
        if self.object_cue {
            self.want_open_object_until();
            if let Some(until) = self.object_until.take() {
                self.want_until(until);
            }
        }
        self.object_cue = false;
        self.emit_cues(at_us, events);
    }

    /// The open object incident's range end (activity end plus post-roll) is wanted recorded.
    fn want_open_object_until(&mut self) {
        if let Some(until) = self
            .open
            .as_ref()
            .map(|o| o.activity_end_us.saturating_add(self.post_roll_us()))
        {
            self.object_until = Some(until);
        }
    }

    fn want_until(&mut self, until_us: Us) {
        self.cue_until = Some(self.cue_until.map_or(until_us, |u| u.max(until_us)));
    }

    fn motion_cue(&mut self, wanted: bool, at_us: Us, events: &mut Vec<IncidentEvent>) {
        self.motion_cue = wanted && self.settings.motion_records;
        if !self.motion_cue
            && let Some(until) = self.motion_until.take()
        {
            self.want_until(until);
        }
        self.emit_cues(at_us, events);
        let post = self.post_roll_us();
        if self.motion_cue
            && let Some(m) = self.motion.as_mut()
        {
            m.post_us = Some(post);
            self.motion_until = Some(m.last_us.saturating_add(post));
        }
    }

    /// The range start of a motion interval: its activity start less the pre-roll, or a split continuation's start.
    fn motion_start_us(&self, m: &MotionInterval) -> Us {
        if m.from_split {
            m.start_us
        } else {
            m.start_us.saturating_sub(self.pre_roll_us())
        }
    }

    /// A `Cue::Start` when an object or motion starts wanting recording while nothing did, a `Cue::End` when the last
    /// of them stops; a cue's time never goes back. The start carries the earliest range start of what wants recording,
    /// the end the latest range end of what wanted it.
    fn emit_cues(&mut self, at_us: Us, events: &mut Vec<IncidentEvent>) {
        let wanted = self.object_cue || self.motion_cue;
        if wanted == self.cue_active {
            return;
        }
        let at_us = self.last_cue_at_us.map_or(at_us, |prev| at_us.max(prev));
        self.cue_active = wanted;
        self.last_cue_at_us = Some(at_us);
        events.push(IncidentEvent::Cue(if wanted {
            let object = self
                .object_cue
                .then(|| self.open.as_ref().map(|o| o.start_us))
                .flatten();
            let motion = self
                .motion_cue
                .then(|| self.motion.as_ref().map(|m| self.motion_start_us(m)))
                .flatten();
            let from_us = object.into_iter().chain(motion).min().unwrap_or(at_us);
            RecordingCue::Start { at_us, from_us }
        } else {
            let until_us = [
                self.cue_until.take(),
                self.object_until.take(),
                self.motion_until.take(),
                self.last_until,
            ]
            .into_iter()
            .flatten()
            .max()
            .unwrap_or(at_us);
            self.last_until = Some(until_us);
            RecordingCue::End { at_us, until_us }
        }));
    }

    fn open_new_object(&self, active_members: &[&Member], id: Uuid) -> Option<IncidentState> {
        let first = *active_members.first()?;
        let mut latest_last_us = first.last_us;
        for m in active_members {
            latest_last_us = latest_last_us.max(m.last_us);
        }
        let mut state = IncidentState {
            id,
            kind: Kind::Object,
            start_us: latest_last_us.saturating_sub(self.pre_roll_us()),
            end_us: None,
            activity_start_us: latest_last_us,
            activity_end_us: latest_last_us,
            tracks: Vec::new(),
            classes: Vec::new(),
            zones: Vec::new(),
            entered: Vec::new(),
            turned: Vec::new(),
            snapshot: None,
            motion_peak: None,
            motion_grid: None,
            detector_ran: true,
            close: None,
            region: None,
            with_person: None,
        };
        for m in active_members {
            add_member_to_incident(&mut state, m);
        }
        Some(state)
    }

    fn close_open_object(
        &mut self,
        closed_at_us: Us,
        reason: CloseReason,
        events: &mut Vec<IncidentEvent>,
    ) {
        if let Some(mut open) = self.open.take() {
            let post = self
                .open_post_us
                .take()
                .unwrap_or_else(|| self.post_roll_us());
            open.end_us = Some(open.activity_end_us.saturating_add(post));
            open.close = Some(reason);
            self.record_closed_span(&open, closed_at_us);
            events.push(IncidentEvent::Closed(open));
        }
    }

    fn close_open_object_split(&mut self, at_us: Us, events: &mut Vec<IncidentEvent>) {
        self.open_post_us = None;
        if let Some(mut open) = self.open.take() {
            open.activity_end_us = at_us;
            open.end_us = Some(at_us);
            open.close = Some(CloseReason::Split);
            self.record_closed_span(&open, at_us);
            events.push(IncidentEvent::Closed(open));
        }
    }

    fn record_closed_span(&mut self, closed: &IncidentState, closed_at_us: Us) {
        let span_end = closed
            .activity_end_us
            .saturating_add(self.settings.merge_gap_us());
        let keep_from_us = closed_at_us.max(span_end);
        self.closed_spans.push(ClosedObjectSpan {
            start_us: closed.activity_start_us,
            end_us: span_end,
            keep_from_us,
        });
    }

    fn prune_closed_spans(&mut self, at_us: Us) {
        let retention = self.span_retention_us();
        let active_motion_start = self.motion.as_ref().map(|m| m.start_us);
        self.closed_spans.retain(|span| {
            at_us <= span.keep_from_us.saturating_add(retention)
                || active_motion_start.is_some_and(|m_start| m_start <= span.end_us)
        });
    }

    fn overlaps_any_object(&self, start_us: Us, end_us: Us) -> bool {
        if let Some(ref open) = self.open {
            let open_end = open
                .activity_end_us
                .saturating_add(self.settings.merge_gap_us());
            if start_us <= open_end && end_us >= open.activity_start_us {
                return true;
            }
        }
        self.closed_spans
            .iter()
            .any(|span| start_us <= span.end_us && end_us >= span.start_us)
    }

    /// The closed interval as a motion incident, or [`IncidentEvent::MotionDropped`] when it is no incident.
    fn finalize_motion(
        &self,
        motion: MotionInterval,
        reason: CloseReason,
        from_close_all: bool,
    ) -> IncidentEvent {
        let duration = motion.last_us.saturating_sub(motion.start_us);
        if duration < self.motion_min_us()
            || self.overlaps_any_object(motion.start_us, motion.last_us)
        {
            return IncidentEvent::MotionDropped(motion.id);
        }
        let start_us = self.motion_start_us(&motion);
        let detector_ran = motion.detector_ran();
        let end_us = if reason == CloseReason::Split && !from_close_all {
            motion.last_us
        } else {
            motion
                .last_us
                .saturating_add(motion.post_us.unwrap_or_else(|| self.post_roll_us()))
        };
        IncidentEvent::Motion(IncidentState {
            id: motion.id,
            kind: Kind::Motion,
            start_us,
            end_us: Some(end_us),
            activity_start_us: motion.start_us,
            activity_end_us: motion.last_us,
            tracks: Vec::new(),
            classes: Vec::new(),
            zones: Vec::new(),
            entered: Vec::new(),
            turned: Vec::new(),
            snapshot: None,
            motion_peak: Some(motion.peak),
            motion_grid: Some(motion.grid),
            detector_ran,
            close: Some(reason),
            region: None,
            with_person: None,
        })
    }
}

fn union_motion_grid(dst: &mut CellMask, src: &CellMask) {
    if src.cols() == MOTION_GRID_COLS && src.rows() == MOTION_GRID_ROWS {
        dst.union_with(src);
    }
}

fn open_from_split(at_us: Us, active_members: &[&Member], id: Uuid) -> Option<IncidentState> {
    if active_members.is_empty() {
        return None;
    }
    let mut activity_end_us = at_us;
    for m in active_members {
        activity_end_us = activity_end_us.max(m.last_us);
    }
    let mut state = IncidentState {
        id,
        kind: Kind::Object,
        start_us: at_us,
        end_us: None,
        activity_start_us: at_us,
        activity_end_us,
        tracks: Vec::new(),
        classes: Vec::new(),
        zones: Vec::new(),
        entered: Vec::new(),
        turned: Vec::new(),
        snapshot: None,
        motion_peak: None,
        motion_grid: None,
        detector_ran: true,
        close: None,
        region: None,
        with_person: None,
    };
    for m in active_members {
        add_member_to_incident(&mut state, m);
    }
    Some(state)
}

fn add_classes_and_zones(state: &mut IncidentState, member: &Member) -> bool {
    let mut changed = false;
    if let Err(pos) = state.classes.binary_search(&member.class) {
        state.classes.insert(pos, member.class);
        changed = true;
    }
    for &zone in &member.zones {
        if let Err(pos) = state.zones.binary_search(&zone) {
            state.zones.insert(pos, zone);
            changed = true;
        }
        if let Err(pos) = state.entered.binary_search(&(member.class, zone)) {
            state.entered.insert(pos, (member.class, zone));
            changed = true;
        }
    }
    changed
}

/// An animal or a vehicle of the open object incident (see [`Incidents::open_things`]).
struct Thing {
    track: Uuid,
    class: ClassCode,
    zones: Vec<Uuid>,
}

/// Notes in `things` what the incident's members are now, and takes the classes none of them has any more out of its
/// classes and of who entered which zone: an animal gets or loses its name, and a car may turn out to be one. People are
/// [`drop_ridden_person`]'s. Returns whether it took one out, or a vehicle turned out to be an animal.
fn drop_old_names(state: &mut IncidentState, things: &mut Vec<Thing>, members: &[Member]) -> bool {
    let turned = state.turned.len();
    for m in members
        .iter()
        .filter(|m| parent(m.class) != PERSON && state.tracks.contains(&m.id))
    {
        let now = Thing {
            track: m.id,
            class: m.class,
            zones: m.zones.clone(),
        };
        match things.iter_mut().find(|t| t.track == m.id) {
            Some(known) => {
                if parent(known.class) == VEHICLE && parent(m.class) == ANIMAL {
                    state.turned.push((m.id, m.class));
                } else if let Some(turned) = state.turned.iter_mut().find(|t| t.0 == m.id) {
                    turned.1 = m.class;
                }
                *known = now;
            }
            None => things.push(now),
        }
    }
    let left = (state.classes.len(), state.entered.len());
    state
        .classes
        .retain(|&class| parent(class) == PERSON || things.iter().any(|t| t.class == class));
    state.entered.retain(|&(class, zone)| {
        parent(class) == PERSON
            || things
                .iter()
                .any(|t| t.class == class && t.zones.contains(&zone))
    });
    (state.classes.len(), state.entered.len()) != left || state.turned.len() != turned
}

/// Notes in `people` the members that are plain people, and takes person out of the incident's classes when one of them
/// turned out to be riding and no other member is or was a plain person (see [`Incidents::open_people`]). Returns whether
/// it did.
fn drop_ridden_person(
    state: &mut IncidentState,
    people: &mut Vec<Uuid>,
    members: &[Member],
) -> bool {
    let mut rides = false;
    for m in members.iter().filter(|m| state.tracks.contains(&m.id)) {
        let known = people.iter().position(|id| *id == m.id);
        match known {
            Some(at) if is_rider(m.class) => {
                people.remove(at);
                rides = true;
            }
            None if m.class == PERSON => people.push(m.id),
            _ => {}
        }
    }
    if !rides || !people.is_empty() {
        return false;
    }
    let before = state.classes.len();
    state.classes.retain(|&class| class != PERSON);
    state.entered.retain(|&(class, _)| class != PERSON);
    state.classes.len() < before
}

fn add_member_to_incident(state: &mut IncidentState, member: &Member) -> bool {
    let mut changed = false;
    if !state.tracks.contains(&member.id) {
        state.tracks.push(member.id);
        changed = true;
    }
    if add_classes_and_zones(state, member) {
        changed = true;
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEC: Us = 1_000_000;
    const MS: Us = 1_000;

    fn default_settings() -> IncidentSettings {
        IncidentSettings {
            pre_roll_us: 5 * SEC,
            post_roll_us: 10 * SEC,
            max_len_us: 1_800 * SEC,
            motion_gap_us: 3 * SEC,
            motion_min_us: 2 * SEC,
            motion_max_us: 600 * SEC,
            activity_hold_us: 2 * SEC,
            motion_records: false,
            record_classes: RecordClasses::ANY,
        }
    }

    fn id_gen() -> impl FnMut() -> Uuid {
        let mut next = 1_u128;
        move || {
            let id = Uuid::from_u128(next);
            next += 1;
            id
        }
    }

    fn track_id(n: u128) -> Uuid {
        Uuid::from_u128(0x1000 + n)
    }

    fn zone_id(n: u128) -> Uuid {
        Uuid::from_u128(0x2000 + n)
    }

    fn member(id: Uuid, class: ClassCode, last_us: Us, active: bool) -> Member {
        Member {
            id,
            class,
            last_us,
            active,
            zones: Vec::new(),
            seen: Vec::new(),
        }
    }

    fn empty_grid() -> CellMask {
        CellMask::empty(20, 12)
    }

    #[test]
    fn inactive_members_open_nothing() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let a = track_id(1);
        for step in 0..=600 {
            let t = step * 100 * MS;
            let events = inc.observe(t, &[member(a, 1, t, false)], &mut new_id);
            assert!(events.is_empty(), "unexpected events at {t}: {events:?}");
        }
        assert!(inc.open().is_none());
    }

    #[test]
    fn active_member_opens() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let a = track_id(1);
        let events = inc.observe(10 * SEC, &[member(a, 1, 10 * SEC, true)], &mut new_id);
        assert_eq!(events.len(), 2);
        match &events[0] {
            IncidentEvent::Opened(state) => {
                assert_eq!(state.kind, Kind::Object);
                assert_eq!(state.activity_start_us, 10 * SEC);
                assert_eq!(state.start_us, 5 * SEC);
                assert_eq!(state.activity_end_us, 10 * SEC);
                assert_eq!(state.end_us, None);
                assert_eq!(state.tracks, vec![a]);
                assert_eq!(state.classes, vec![1]);
                assert!(state.zones.is_empty());
                assert_eq!(state.close, None);
            }
            other => panic!("expected Opened, got {other:?}"),
        }
        assert_eq!(
            events[1],
            IncidentEvent::Cue(RecordingCue::Start {
                at_us: 10 * SEC,
                from_us: 5 * SEC
            })
        );
    }

    #[test]
    fn close_after_merge_gap() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let a = track_id(1);
        let grid = empty_grid();

        let mut cue_ends = Vec::new();
        let mut closed_at = Vec::new();

        for pic_step in 200..=620 {
            let t = pic_step * 50 * MS;
            for ev in inc.picture(t, 0.0, false, &grid, &mut new_id) {
                match ev {
                    IncidentEvent::Closed(state) => closed_at.push((t, state)),
                    IncidentEvent::Cue(RecordingCue::End { at_us, .. }) => cue_ends.push(at_us),
                    _ => {}
                }
            }
            if pic_step % 2 == 0 {
                let active = t <= 20 * SEC;
                let last_us = t.min(20 * SEC);
                for ev in inc.observe(t, &[member(a, 1, last_us, active)], &mut new_id) {
                    match ev {
                        IncidentEvent::Closed(state) => closed_at.push((t, state)),
                        IncidentEvent::Cue(RecordingCue::End { at_us, .. }) => cue_ends.push(at_us),
                        _ => {}
                    }
                }
            }
        }

        assert_eq!(cue_ends, vec![20_100 * MS]);
        assert_eq!(closed_at.len(), 1);
        assert_eq!(closed_at[0].0, 30 * SEC);
        assert_eq!(closed_at[0].1.activity_end_us, 20 * SEC);
        assert_eq!(closed_at[0].1.end_us, Some(30 * SEC));
        assert_eq!(closed_at[0].1.close, Some(CloseReason::Ended));
        assert!(inc.open().is_none());
    }

    #[test]
    fn rejoin_within_gap_keeps_one_incident() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let a = track_id(1);
        let b = track_id(2);
        let grid = empty_grid();

        let mut opened = Vec::new();
        let mut closed = Vec::new();
        let mut cues = Vec::new();

        for pic_step in 200..=760 {
            let t = pic_step * 50 * MS;
            for ev in inc.picture(t, 0.0, false, &grid, &mut new_id) {
                match ev {
                    IncidentEvent::Closed(s) => closed.push((t, s)),
                    IncidentEvent::Cue(c) => cues.push(c),
                    _ => {}
                }
            }
            if pic_step % 2 == 0 {
                let mut members = Vec::new();
                if t <= 20 * SEC {
                    members.push(member(a, 1, t, true));
                }
                if (25 * SEC..=26 * SEC).contains(&t) {
                    members.push(member(b, 1, t, true));
                }
                for ev in inc.observe(t, &members, &mut new_id) {
                    match ev {
                        IncidentEvent::Opened(s) => opened.push(s),
                        IncidentEvent::Closed(s) => closed.push((t, s)),
                        IncidentEvent::Cue(c) => cues.push(c),
                        _ => {}
                    }
                }
            }
        }

        assert_eq!(opened.len(), 1);
        assert_eq!(closed.len(), 1);
        assert_eq!(closed[0].0, 36 * SEC);
        assert_eq!(closed[0].1.id, opened[0].id);
        assert_eq!(closed[0].1.tracks, vec![a, b]);
        assert_eq!(closed[0].1.activity_end_us, 26 * SEC);
        assert_eq!(closed[0].1.end_us, Some(36 * SEC));
        assert_eq!(
            cues,
            vec![
                RecordingCue::Start {
                    at_us: 10 * SEC,
                    from_us: 5 * SEC
                },
                RecordingCue::End {
                    at_us: 20_100 * MS,
                    until_us: 30 * SEC
                },
                // The same incident again: its range still starts at 5 s.
                RecordingCue::Start {
                    at_us: 25 * SEC,
                    from_us: 5 * SEC
                },
                RecordingCue::End {
                    at_us: 26_100 * MS,
                    until_us: 36 * SEC
                },
            ]
        );
    }

    #[test]
    fn after_gap_a_new_incident() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let a = track_id(1);
        let b = track_id(2);
        let grid = empty_grid();

        let mut opened = Vec::new();
        let mut closed = Vec::new();

        for pic_step in 200..=860 {
            let t = pic_step * 50 * MS;
            for ev in inc.picture(t, 0.0, false, &grid, &mut new_id) {
                if let IncidentEvent::Closed(s) = ev {
                    closed.push(s);
                }
            }
            if pic_step % 2 == 0 {
                let mut members = Vec::new();
                if t <= 20 * SEC {
                    members.push(member(a, 1, t, true));
                }
                if t == 31 * SEC {
                    members.push(member(b, 1, t, true));
                }
                for ev in inc.observe(t, &members, &mut new_id) {
                    match ev {
                        IncidentEvent::Opened(s) => opened.push(s),
                        IncidentEvent::Closed(s) => closed.push(s),
                        _ => {}
                    }
                }
            }
        }

        assert_eq!(opened.len(), 2);
        assert_eq!(closed.len(), 2);
        assert_ne!(opened[0].id, opened[1].id);
        assert_eq!(closed[0].tracks, vec![a]);
        assert_eq!(closed[0].end_us, Some(30 * SEC));
        assert_eq!(closed[1].tracks, vec![b]);
    }

    #[test]
    fn merge_gap_floor() {
        let mut settings = default_settings();
        settings.post_roll_us = 0;
        assert_eq!(settings.merge_gap_us(), 2 * SEC);

        let run_case = |b_at: Us| -> (usize, Option<Us>) {
            let mut inc = Incidents::new(settings);
            let mut new_id = id_gen();
            let a = track_id(1);
            let b = track_id(2);
            let grid = empty_grid();
            let mut opened = 0;
            let mut first_closed_end = None;

            for pic_step in 200..=320 {
                let t = pic_step * 50 * MS;
                for ev in inc.picture(t, 0.0, false, &grid, &mut new_id) {
                    if let IncidentEvent::Closed(s) = ev
                        && first_closed_end.is_none()
                    {
                        first_closed_end = s.end_us;
                    }
                }
                if pic_step % 2 == 0 {
                    let mut members = Vec::new();
                    if t <= 11 * SEC {
                        members.push(member(a, 1, t, true));
                    }
                    if t == b_at {
                        members.push(member(b, 1, t, true));
                    }
                    for ev in inc.observe(t, &members, &mut new_id) {
                        match ev {
                            IncidentEvent::Opened(_) => opened += 1,
                            IncidentEvent::Closed(s) if first_closed_end.is_none() => {
                                first_closed_end = s.end_us;
                            }
                            _ => {}
                        }
                    }
                }
            }
            (opened, first_closed_end)
        };

        assert_eq!(run_case(13_100 * MS), (2, Some(11 * SEC)));
        assert_eq!(run_case(13_000 * MS), (2, Some(11 * SEC)));
        assert_eq!(run_case(12_900 * MS), (1, Some(12_900 * MS)));
    }

    #[test]
    fn split_at_thirty_minutes() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let a = track_id(1);
        let split_target = (29 * 60 + 55) * SEC;
        let end_time = 40 * 60 * SEC;

        let mut first_open = None;
        let mut splits = Vec::new();

        for step in 0..=(end_time / (100 * MS)) {
            let t = step * 100 * MS;
            let events = inc.observe(t, &[member(a, 1, t, true)], &mut new_id);
            if t == 0 {
                assert_eq!(events.len(), 2);
                if let IncidentEvent::Opened(s) = &events[0] {
                    assert_eq!(s.start_us, -5 * SEC);
                    assert_eq!(s.activity_start_us, 0);
                    first_open = Some(s.clone());
                } else {
                    panic!("expected Opened at t=0, got {events:?}");
                }
            } else if !events.is_empty() {
                splits.push((t, events));
            }
        }

        let first = first_open.expect("first incident should have opened");
        assert_eq!(splits.len(), 1);
        let (split_at, ref split_events) = splits[0];
        assert_eq!(split_at, split_target);
        assert_eq!(split_events.len(), 2);

        match &split_events[0] {
            IncidentEvent::Closed(s) => {
                assert_eq!(s.id, first.id);
                assert_eq!(s.close, Some(CloseReason::Split));
                assert_eq!(s.end_us, Some(split_target));
                assert_eq!(s.activity_end_us, split_target);
            }
            other => panic!("expected Closed(Split), got {other:?}"),
        }
        match &split_events[1] {
            IncidentEvent::Opened(s) => {
                assert_ne!(s.id, first.id);
                assert_eq!(s.tracks, vec![a]);
                assert_eq!(s.start_us, split_target);
                assert_eq!(s.activity_start_us, split_target);
                assert_eq!(s.activity_end_us, split_target);
            }
            other => panic!("expected Opened after split, got {other:?}"),
        }
        assert!(
            !split_events
                .iter()
                .any(|e| matches!(e, IncidentEvent::Cue(_))),
            "no Cue should be emitted on split"
        );
    }

    #[test]
    fn activity_end_never_passes_last_sample() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let a = track_id(1);
        let grid = empty_grid();

        let mut cue_ends = Vec::new();
        let mut closed_at = Vec::new();

        for pic_step in 200..=520 {
            let t = pic_step * 50 * MS;
            for ev in inc.picture(t, 0.0, false, &grid, &mut new_id) {
                if let IncidentEvent::Closed(s) = ev {
                    closed_at.push((t, s));
                }
            }
            if pic_step % 2 == 0 {
                let active_flag = t <= 15_900 * MS;
                let last_us = t.min(15 * SEC);
                for ev in inc.observe(t, &[member(a, 1, last_us, active_flag)], &mut new_id) {
                    if let IncidentEvent::Cue(RecordingCue::End { at_us, .. }) = ev {
                        cue_ends.push(at_us);
                    }
                }
                if t >= 15 * SEC
                    && let Some(open) = inc.open()
                {
                    assert_eq!(open.activity_end_us, 15 * SEC);
                }
            }
        }

        assert_eq!(cue_ends, vec![16 * SEC]);
        assert_eq!(closed_at.len(), 1);
        assert_eq!(closed_at[0].0, 25 * SEC);
        assert_eq!(closed_at[0].1.activity_end_us, 15 * SEC);
        assert_eq!(closed_at[0].1.end_us, Some(25 * SEC));
    }

    #[test]
    fn hold_ends_activity_on_a_lingering_track() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let a = track_id(1);

        let mut cue_ends = Vec::new();
        let mut closed_at = Vec::new();

        for sec in 10..=30 {
            let t = sec * SEC;
            let last_us = t.min(15 * SEC);
            for ev in inc.observe(t, &[member(a, 1, last_us, true)], &mut new_id) {
                match ev {
                    IncidentEvent::Cue(RecordingCue::End { at_us, .. }) => cue_ends.push(at_us),
                    IncidentEvent::Closed(s) => closed_at.push((t, s)),
                    _ => {}
                }
            }
        }

        assert_eq!(cue_ends, vec![18 * SEC]);
        assert_eq!(closed_at.len(), 1);
        assert_eq!(closed_at[0].0, 25 * SEC);
        assert_eq!(closed_at[0].1.activity_end_us, 15 * SEC);
        assert_eq!(closed_at[0].1.end_us, Some(25 * SEC));
    }

    /// A person found to be riding is a cyclist in the incident too, not a person and a cyclist, unless somebody else in
    /// it is a person, and the change says so to clients once.
    #[test]
    fn a_member_whose_class_changes_changes_the_incidents_class() {
        let (a, b) = (track_id(1), track_id(2));
        for (other, want) in [
            (None, vec![101]),
            (Some(1), vec![1, 101]),
            (Some(2), vec![2, 101]),
        ] {
            let mut inc = Incidents::new(default_settings());
            let mut new_id = id_gen();
            let mut changed = 0;
            for (sec, class) in [(10, 1), (11, 1), (12, 101), (13, 101)] {
                let t = sec * SEC;
                let mut members = vec![member(a, class, t, true)];
                members.extend(other.map(|class| member(b, class, t, true)));
                let events = inc.observe(t, &members, &mut new_id);
                changed += events
                    .iter()
                    .filter(|e| matches!(e, IncidentEvent::Changed(_)))
                    .count();
            }
            assert_eq!(inc.open().unwrap().classes, want, "{other:?}");
            assert_eq!(changed, 1, "{other:?}");
            // Someone who has left the picture still counts.
            inc.observe(14 * SEC, &[member(a, 101, 14 * SEC, true)], &mut new_id);
            assert_eq!(inc.open().unwrap().classes, want, "{other:?}");
        }
    }

    #[test]
    fn classes_and_zones_union() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let a = track_id(1);
        let b = track_id(2);
        let z1 = zone_id(1);
        let z2 = zone_id(2);

        let mut ma = member(a, 1, 10 * SEC, true);
        ma.zones = vec![z1];
        inc.observe(10 * SEC, &[ma.clone()], &mut new_id);

        let mut mb = member(b, 302, 11 * SEC, true);
        mb.zones = vec![z2];
        ma.last_us = 11 * SEC;
        let events = inc.observe(11 * SEC, &[ma, mb], &mut new_id);

        assert!(
            events
                .iter()
                .any(|e| matches!(e, IncidentEvent::Changed(_)))
        );
        let open = inc.open().expect("incident should be open");
        assert_eq!(open.tracks, vec![a, b]);
        assert_eq!(open.classes, vec![1, 302]);
        assert_eq!(open.zones, vec![z1, z2]);
    }

    #[test]
    fn motion_without_objects() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();

        let mut grid_a = empty_grid();
        grid_a.set(1, 2, true);
        let mut grid_b = empty_grid();
        grid_b.set(19, 11, true);
        let empty = empty_grid();

        let mut expected_union = grid_a.clone();
        expected_union.union_with(&grid_b);

        let mut motions = Vec::new();
        for step in 2000..=2160 {
            let t = step * 50 * MS;
            let (score, has_regions, grid) = if t < 102 * SEC {
                (0.25, true, &grid_a)
            } else if t <= 104 * SEC {
                let s = if t == 103 * SEC { 0.85 } else { 0.40 };
                (s, true, &grid_b)
            } else {
                (0.0, false, &empty)
            };
            for ev in inc.picture(t, score, has_regions, grid, &mut new_id) {
                if let IncidentEvent::Motion(s) = ev {
                    motions.push((t, s));
                }
            }
        }

        assert_eq!(motions.len(), 1);
        let (emitted_at, ref m) = motions[0];
        assert_eq!(emitted_at, 107 * SEC);
        assert_eq!(m.kind, Kind::Motion);
        assert_eq!(m.activity_start_us, 100 * SEC);
        assert_eq!(m.activity_end_us, 104 * SEC);
        assert_eq!(m.start_us, 95 * SEC);
        assert_eq!(m.end_us, Some(114 * SEC));
        assert_eq!(m.motion_peak, Some(0.85));
        assert_eq!(m.motion_grid.as_ref(), Some(&expected_union));
        assert_eq!(m.close, Some(CloseReason::Ended));
    }

    #[test]
    fn short_motion_dropped() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let mut g = empty_grid();
        g.set(0, 0, true);
        let empty = empty_grid();

        for step in 2000..=2120 {
            let t = step * 50 * MS;
            let has_regions = t <= 101_500 * MS;
            let interval = inc.motion_interval();
            let events = inc.picture(
                t,
                if has_regions { 0.3 } else { 0.0 },
                has_regions,
                if has_regions { &g } else { &empty },
                &mut new_id,
            );
            // Closed 3 s after its last picture as no incident: dropped under the id it ran under, nothing else.
            if t == 104_500 * MS {
                assert_eq!(
                    events,
                    vec![IncidentEvent::MotionDropped(interval.unwrap())]
                );
            } else {
                assert!(events.is_empty(), "unexpected events at {t}: {events:?}");
            }
        }
        assert_eq!(inc.motion_interval(), None);
    }

    #[test]
    fn motion_overlapping_object_dropped() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let a = track_id(1);
        let mut g = empty_grid();
        g.set(3, 3, true);
        let empty = empty_grid();

        let mut motions = Vec::new();
        for step in 2000..=2500 {
            let t = step * 50 * MS;
            let has_regions = (112 * SEC..=116 * SEC).contains(&t);
            for ev in inc.picture(
                t,
                if has_regions { 0.5 } else { 0.0 },
                has_regions,
                if has_regions { &g } else { &empty },
                &mut new_id,
            ) {
                if let IncidentEvent::Motion(s) = ev {
                    motions.push(s);
                }
            }
            if step % 2 == 0 {
                let members = if t <= 110 * SEC {
                    vec![member(a, 1, t, true)]
                } else {
                    Vec::new()
                };
                inc.observe(t, &members, &mut new_id);
            }
        }

        assert!(motions.is_empty(), "expected no Motion, got {motions:?}");
    }

    #[test]
    fn motion_capped_at_ten_minutes() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let mut g = empty_grid();
        g.set(5, 5, true);
        let empty = empty_grid();

        let mut motions = Vec::new();
        let twenty_five_min = 25 * 60 * SEC;
        let stop_at = twenty_five_min + 4 * SEC;

        let mut t = 0;
        while t <= stop_at {
            let has_regions = t <= twenty_five_min;
            for ev in inc.picture(
                t,
                if has_regions { 0.4 } else { 0.0 },
                has_regions,
                if has_regions { &g } else { &empty },
                &mut new_id,
            ) {
                if let IncidentEvent::Motion(s) = ev {
                    motions.push(s);
                }
            }
            t += 50 * MS;
        }

        assert_eq!(motions.len(), 3);
        let durations: Vec<Us> = motions
            .iter()
            .map(|m| m.activity_end_us - m.activity_start_us)
            .collect();
        assert_eq!(durations, vec![600 * SEC, 600 * SEC, 300 * SEC]);

        assert_eq!(motions[0].start_us, -5 * SEC);
        assert_eq!(motions[0].activity_start_us, 0);
        assert_eq!(motions[0].activity_end_us, 600 * SEC);
        assert_eq!(motions[0].end_us, Some(600 * SEC));
        assert_eq!(motions[0].close, Some(CloseReason::Split));

        assert_eq!(motions[1].start_us, 600 * SEC);
        assert_eq!(motions[1].activity_start_us, 600 * SEC);
        assert_eq!(motions[1].activity_end_us, 1200 * SEC);
        assert_eq!(motions[1].end_us, Some(1200 * SEC));
        assert_eq!(motions[1].close, Some(CloseReason::Split));

        assert_eq!(motions[2].start_us, 1200 * SEC);
        assert_eq!(motions[2].activity_start_us, 1200 * SEC);
        assert_eq!(motions[2].activity_end_us, 1500 * SEC);
        assert_eq!(motions[2].end_us, Some(1510 * SEC));
        assert_eq!(motions[2].close, Some(CloseReason::Ended));
    }

    #[test]
    fn stall_closes_on_tick() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let a = track_id(1);

        for sec in 10..=20 {
            let t = sec * SEC;
            inc.observe(t, &[member(a, 1, t, true)], &mut new_id);
        }

        let events = inc.tick(31 * SEC);
        let closed: Vec<&IncidentState> = events
            .iter()
            .filter_map(|e| match e {
                IncidentEvent::Closed(s) => Some(s),
                _ => None,
            })
            .collect();
        assert_eq!(closed.len(), 1);
        assert_eq!(closed[0].end_us, Some(30 * SEC));
        assert_eq!(closed[0].activity_end_us, 20 * SEC);
        assert_eq!(closed[0].close, Some(CloseReason::Ended));
        assert!(events.iter().any(
            |e| matches!(e, IncidentEvent::Cue(RecordingCue::End { at_us, .. }) if *at_us == 31 * SEC)
        ));
        assert!(inc.open().is_none());
    }

    #[test]
    fn close_all_on_settings_change() {
        // Case 1: member was active -> Closed + Cue::End.
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let a = track_id(1);
        inc.observe(50 * SEC, &[member(a, 1, 50 * SEC, true)], &mut new_id);

        let events = inc.close_all(CloseReason::SettingsChanged);
        assert!(
            events
                .iter()
                .any(|e| matches!(e, IncidentEvent::Cue(RecordingCue::End { .. })))
        );
        let closed: Vec<&IncidentState> = events
            .iter()
            .filter_map(|e| match e {
                IncidentEvent::Closed(s) => Some(s),
                _ => None,
            })
            .collect();
        assert_eq!(closed.len(), 1);
        assert_eq!(closed[0].end_us, Some(60 * SEC));
        assert_eq!(closed[0].activity_end_us, 50 * SEC);
        assert_eq!(closed[0].close, Some(CloseReason::SettingsChanged));
        assert!(inc.open().is_none());

        // Case 2: incident in merge gap (no member active) -> Closed without Cue::End.
        let mut inc2 = Incidents::new(default_settings());
        let mut new_id2 = id_gen();
        inc2.observe(50 * SEC, &[member(a, 1, 50 * SEC, true)], &mut new_id2);
        let end_events = inc2.observe(51 * SEC, &[], &mut new_id2);
        assert_eq!(
            end_events,
            vec![IncidentEvent::Cue(RecordingCue::End {
                at_us: 51 * SEC,
                until_us: 60 * SEC
            })]
        );

        let events2 = inc2.close_all(CloseReason::SettingsChanged);
        assert_eq!(events2.len(), 1);
        match &events2[0] {
            IncidentEvent::Closed(s) => {
                assert_eq!(s.end_us, Some(60 * SEC));
                assert_eq!(s.activity_end_us, 50 * SEC);
                assert_eq!(s.close, Some(CloseReason::SettingsChanged));
            }
            other => panic!("expected Closed only, got {other:?}"),
        }
    }

    /// A post-roll change while an object incident is in its merge gap, after its activity ended
    /// and the recording's end was decided (`Cue::End` until 60 s), leaves its end at that edge, raised or lowered;
    /// the next incident's end, decided after the change, takes the new post-roll.
    #[test]
    fn review140_item4_an_armed_end_is_the_incidents_end_whatever_the_post_roll_becomes() {
        for post in [20 * SEC, 0] {
            let mut inc = Incidents::new(default_settings());
            let mut new_id = id_gen();
            let a = track_id(1);
            inc.observe(50 * SEC, &[member(a, 1, 50 * SEC, true)], &mut new_id);
            assert_eq!(
                inc.observe(51 * SEC, &[], &mut new_id),
                vec![IncidentEvent::Cue(RecordingCue::End {
                    at_us: 51 * SEC,
                    until_us: 60 * SEC
                })]
            );
            inc.set_settings(IncidentSettings {
                post_roll_us: post,
                ..default_settings()
            });
            let closed: Vec<IncidentState> = (52..=80)
                .flat_map(|sec| inc.tick(sec * SEC))
                .filter_map(|e| match e {
                    IncidentEvent::Closed(s) => Some(s),
                    _ => None,
                })
                .collect();
            assert_eq!(closed.len(), 1, "post-roll {post}");
            assert_eq!(closed[0].end_us, Some(60 * SEC), "post-roll {post}");

            let b = track_id(2);
            let events: Vec<IncidentEvent> = [
                inc.observe(100 * SEC, &[member(b, 1, 100 * SEC, true)], &mut new_id),
                inc.observe(101 * SEC, &[], &mut new_id),
            ]
            .concat();
            assert!(events.contains(&IncidentEvent::Cue(RecordingCue::End {
                at_us: 101 * SEC,
                until_us: 100 * SEC + post
            })));
            let closed: Vec<IncidentState> = inc
                .close_all(CloseReason::Ended)
                .into_iter()
                .filter_map(|e| match e {
                    IncidentEvent::Closed(s) => Some(s),
                    _ => None,
                })
                .collect();
            assert_eq!(closed[0].end_us, Some(100 * SEC + post));
        }
    }

    /// The object incidents `events` closed: `(start_us, activity_end_us, end_us)` of each.
    fn ranges(events: &[IncidentEvent]) -> Vec<(Us, Us, Option<Us>)> {
        events
            .iter()
            .filter_map(|e| match e {
                IncidentEvent::Closed(s) => Some((s.start_us, s.activity_end_us, s.end_us)),
                _ => None,
            })
            .collect()
    }

    /// The same detections give the same incident whether its class is recorded or not. A person's
    /// activity ends at 50 s with a 10 s post-roll, which is raised to 20 s during the merge gap: the incident keeps
    /// the post-roll in force when its activity ended, so it ends at 60 s both ways.
    #[test]
    fn review184_item1_an_incidents_range_is_the_same_whether_it_records_or_not() {
        let mut published = Vec::new();
        for record in [RecordClasses::ANY, RecordClasses::only(&[2]).unwrap()] {
            let settings = IncidentSettings {
                record_classes: record,
                ..default_settings()
            };
            let mut inc = Incidents::new(settings);
            let mut new_id = id_gen();
            let a = track_id(1);
            let mut events = inc.observe(50 * SEC, &[member(a, 1, 50 * SEC, true)], &mut new_id);
            events.extend(inc.observe(51 * SEC, &[], &mut new_id));
            inc.set_settings(IncidentSettings {
                post_roll_us: 20 * SEC,
                ..settings
            });
            for sec in 52..=90 {
                events.extend(inc.tick(sec * SEC));
            }
            let closed = ranges(&events);
            assert_eq!(closed.len(), 1, "{record:?}");
            published.push(closed[0]);
        }
        assert_eq!(published[0], published[1]);
        assert_eq!(published[0].2, Some(60 * SEC));
    }

    /// A list that stops wanting the incident's class while its member is still active ends the
    /// recording but not the incident's activity. The post-roll then changes, still while it is active, and the
    /// incident ends by the post-roll in force when its activity ends (53 s + 20 s), not the one when the cue went off.
    #[test]
    fn review184_item1_a_list_change_while_active_leaves_the_post_roll_to_the_activity_end() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let a = track_id(1);
        let mut events = inc.observe(50 * SEC, &[member(a, 1, 50 * SEC, true)], &mut new_id);
        inc.set_settings(IncidentSettings {
            record_classes: RecordClasses::only(&[2]).unwrap(),
            ..default_settings()
        });
        events.extend(inc.observe(51 * SEC, &[member(a, 1, 51 * SEC, true)], &mut new_id));
        events.extend(inc.observe(52 * SEC, &[member(a, 1, 52 * SEC, true)], &mut new_id));
        inc.set_settings(IncidentSettings {
            record_classes: RecordClasses::only(&[2]).unwrap(),
            post_roll_us: 20 * SEC,
            ..default_settings()
        });
        events.extend(inc.observe(53 * SEC, &[member(a, 1, 53 * SEC, true)], &mut new_id));
        events.extend(inc.observe(54 * SEC, &[], &mut new_id));
        for sec in 55..=100 {
            events.extend(inc.tick(sec * SEC));
        }
        // The recording ended at the list change; the incident ends at its activity end with the post-roll then.
        assert_eq!(ranges(&events), vec![(45 * SEC, 53 * SEC, Some(73 * SEC))]);
    }

    /// An animal can pass for a cat at one moment and a bird at the next. An event keeps no name from a
    /// moment when an animal was thought to be one.
    #[test]
    fn an_animals_earlier_name_leaves_the_event_with_it() {
        const CAT: ClassCode = 302;
        const DOG: ClassCode = 303;
        let (deer, dog) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let zone = Uuid::from_u128(9);
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let mut run = |s: Us, classes: &[(Uuid, ClassCode)]| {
            let members: Vec<Member> = classes
                .iter()
                .map(|&(id, class)| Member {
                    zones: vec![zone],
                    ..member(id, class, s * SEC, true)
                })
                .collect();
            let events = inc.observe(s * SEC, &members, &mut new_id);
            let told = events
                .iter()
                .any(|e| matches!(e, IncidentEvent::Opened(_) | IncidentEvent::Changed(_)));
            let open = inc.open().unwrap();
            let entered: Vec<ClassCode> = open.entered.iter().map(|e| e.0).collect();
            (told, open.classes.clone(), entered)
        };
        let both = |classes: &[ClassCode], told| (told, classes.to_vec(), classes.to_vec());
        assert_eq!(run(1, &[(deer, ANIMAL)]), both(&[ANIMAL], true));
        assert_eq!(run(2, &[(deer, CAT)]), both(&[CAT], true));
        assert_eq!(run(3, &[(deer, CAT)]), both(&[CAT], false));
        assert_eq!(run(4, &[(deer, ANIMAL)]), both(&[ANIMAL], true));
        // A dog beside it has a name of its own, which stays when its track has ended.
        assert_eq!(run(5, &[(deer, CAT), (dog, DOG)]), both(&[CAT, DOG], true));
        assert_eq!(run(6, &[(deer, ANIMAL)]), both(&[ANIMAL, DOG], true));
        // And a car that was a dog all along is none in the end.
        let car = Uuid::from_u128(3);
        assert_eq!(run(7, &[(car, 201)]), both(&[ANIMAL, 201, DOG], true));
        assert_eq!(run(8, &[(car, ANIMAL)]), both(&[ANIMAL, DOG], true));
        assert_eq!(run(9, &[(car, DOG)]), both(&[ANIMAL, DOG], false));
        assert_eq!(inc.open().unwrap().turned, [(car, DOG)]);
        let closed = inc.close_all(CloseReason::Ended);
        assert!(
            closed
                .iter()
                .any(|e| matches!(e, IncidentEvent::Closed(s) if s.classes == [ANIMAL, DOG]))
        );
    }

    /// The name takes a few sightings; what a camera records goes by what the detector says at once, as it always did.
    #[test]
    fn a_recording_waits_for_no_name_and_starts_for_no_missing_one() {
        // 300: other animals, those with no kind.
        for (list, seen, records) in [
            (vec![303], vec![303], true),
            (vec![300], vec![303], false),
            (vec![300], vec![ANIMAL], true),
            (vec![ANIMAL], vec![303], true),
            (vec![302], vec![303], false),
        ] {
            let mut inc = Incidents::new(IncidentSettings {
                record_classes: RecordClasses::only(&list).unwrap(),
                ..default_settings()
            });
            let mut m = member(Uuid::from_u128(1), ANIMAL, SEC, true);
            m.seen = seen.clone();
            let events = inc.observe(SEC, &[m], &mut id_gen());
            let cue = events.iter().any(|e| matches!(e, IncidentEvent::Cue(_)));
            assert_eq!(cue, records, "{list:?} {seen:?}");
        }
    }

    /// A later class counts only for the incident it was seen in. One live
    /// track, sent as Animal, moves from 10 s to 20 s and is labelled Cat from 12 s to 15 s, so its incident records
    /// with Cats listed. It then stands still with no sample for 16 s, longer than the merge gap (the 10 s post-roll),
    /// so its incident closes at 30 s while the track stays live. When it moves again from 36 s, labelled only Animal,
    /// the same track opens a second incident by rule 1, and that one records nothing. (`Member::seen` is set by hand:
    /// on a real camera a live track standing still keeps its samples, so it counts as active until it is stationary
    /// and is then sent again as a new track.)
    #[test]
    fn review184_item2_a_cat_seen_in_an_earlier_incident_does_not_record_a_later_one() {
        const ANIMAL: ClassCode = 3;
        const CAT: ClassCode = 302;
        let mut inc = Incidents::new(IncidentSettings {
            record_classes: RecordClasses::only(&[CAT]).unwrap(),
            ..default_settings()
        });
        let mut new_id = id_gen();
        let a = track_id(1);
        let mut events = Vec::new();
        for step in 20..=100 {
            let t = step * 500 * MS;
            let mut m = member(a, ANIMAL, t, true);
            if (12 * SEC..15 * SEC).contains(&t) {
                m.seen = vec![CAT];
            }
            if (20 * SEC..36 * SEC).contains(&t) {
                // Standing still: no new sample since 20 s.
                m.last_us = 20 * SEC;
            }
            events.extend(inc.observe(t, &[m], &mut new_id));
        }
        let opened: Vec<&IncidentState> = events
            .iter()
            .filter_map(|e| match e {
                IncidentEvent::Opened(s) => Some(s),
                _ => None,
            })
            .collect();
        assert_eq!(opened.len(), 2, "two incidents: {events:?}");
        assert_eq!(opened[0].tracks, vec![a]);
        assert_eq!(opened[1].tracks, vec![a], "the same live track");
        assert_eq!(opened[1].activity_start_us, 36 * SEC);
        assert_eq!(ranges(&events), vec![(5 * SEC, 20 * SEC, Some(30 * SEC))]);
        let cues: Vec<RecordingCue> = events
            .iter()
            .filter_map(|e| match e {
                IncidentEvent::Cue(cue) => Some(*cue),
                _ => None,
            })
            .collect();
        assert_eq!(
            cues,
            vec![
                RecordingCue::Start {
                    at_us: 12 * SEC,
                    from_us: 5 * SEC,
                },
                RecordingCue::End {
                    at_us: 22_500 * MS,
                    until_us: 30 * SEC,
                },
            ],
            "only the first incident records"
        );
    }

    /// For motion that records (`motion_records`): an interval whose last want of recording took a
    /// 10 s post-roll ends by it when the post-roll changes before its quiet gap closes it.
    #[test]
    fn review140_item4_a_recording_motion_interval_ends_by_the_post_roll_its_end_took() {
        for post in [20 * SEC, 0] {
            let mut inc = Incidents::new(IncidentSettings {
                motion_records: true,
                record_classes: RecordClasses::ANY,
                ..default_settings()
            });
            let mut new_id = id_gen();
            let mut g = empty_grid();
            g.set(0, 0, true);
            let empty = empty_grid();
            let mut events = vec![];
            for step in 200..=210 {
                let t = step * 500 * MS;
                events.extend(inc.picture(t, 0.5, true, &g, &mut new_id));
            }
            inc.set_settings(IncidentSettings {
                motion_records: true,
                record_classes: RecordClasses::ANY,
                post_roll_us: post,
                ..default_settings()
            });
            for step in 211..=220 {
                let t = step * 500 * MS;
                events.extend(inc.picture(t, 0.0, false, &empty, &mut new_id));
            }
            let until = events.iter().find_map(|e| match e {
                IncidentEvent::Cue(RecordingCue::End { until_us, .. }) => Some(*until_us),
                _ => None,
            });
            let motion = events.iter().find_map(|e| match e {
                IncidentEvent::Motion(s) => Some(s.end_us),
                _ => None,
            });
            assert_eq!(until, Some(115 * SEC), "post-roll {post}");
            assert_eq!(motion, Some(Some(115 * SEC)), "post-roll {post}");
        }
    }

    /// The window end of every `Cue::End` and the `end_us` of every closed object incident in `events`.
    fn ends(events: &[IncidentEvent]) -> (Vec<Us>, Vec<Us>) {
        let cues = events
            .iter()
            .filter_map(|e| match e {
                IncidentEvent::Cue(RecordingCue::End { until_us, .. }) => Some(*until_us),
                _ => None,
            })
            .collect();
        let closed = events
            .iter()
            .filter_map(|e| match e {
                IncidentEvent::Closed(s) => s.end_us,
                _ => None,
            })
            .collect();
        (cues, closed)
    }

    /// A post-roll edit just before the observation that finds the activity over, raised or
    /// lowered, and one just after it. The incident's `end_us` and its `Cue::End` take the same post-roll: the one in
    /// force when the activity ended. Before, a lowering before the inactive observation still sent the end the
    /// active samples had asked for (60 s) and published 50 s.
    #[test]
    fn review143_finding6_the_incidents_end_and_its_cue_take_the_same_post_roll() {
        for post in [0, 20 * SEC] {
            for before_inactive in [true, false] {
                let mut inc = Incidents::new(default_settings());
                let mut new_id = id_gen();
                let a = track_id(1);
                let mut events =
                    inc.observe(50 * SEC, &[member(a, 1, 50 * SEC, true)], &mut new_id);
                let edit = |inc: &mut Incidents| {
                    inc.set_settings(IncidentSettings {
                        post_roll_us: post,
                        ..default_settings()
                    })
                };
                if before_inactive {
                    edit(&mut inc);
                }
                events.extend(inc.observe(51 * SEC, &[], &mut new_id));
                if !before_inactive {
                    edit(&mut inc);
                }
                for sec in 52..=80 {
                    events.extend(inc.tick(sec * SEC));
                }
                let expected = if before_inactive {
                    50 * SEC + post
                } else {
                    60 * SEC
                };
                assert_eq!(
                    ends(&events),
                    (vec![expected], vec![expected]),
                    "post-roll {post}, edited before the inactive observation: {before_inactive}"
                );
            }
        }
    }

    /// In the grouper: incident A's activity ends at 50 s and its `Cue::End` asks for 60 s; the
    /// post-roll is lowered to none, so A closes with `end_us = 60 s` and B, active from 54 s to 55 s, wants only to
    /// 55 s. B's `Cue::End` still asks for 60 s, so a recording that took B's `Start` (or saw A's end and B's start in
    /// one look, with only B's end left in the cue state) records A's whole range.
    #[test]
    fn review143_finding1_a_successors_end_never_comes_before_the_previous_end() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let (a, b) = (track_id(1), track_id(2));
        let mut events = inc.observe(50 * SEC, &[member(a, 1, 50 * SEC, true)], &mut new_id);
        events.extend(inc.observe(51 * SEC, &[], &mut new_id));
        inc.set_settings(IncidentSettings {
            post_roll_us: 0,
            ..default_settings()
        });
        events.extend(inc.tick(53 * SEC));
        for sec in 54..=55 {
            events.extend(inc.observe(sec * SEC, &[member(b, 1, sec * SEC, true)], &mut new_id));
        }
        events.extend(inc.observe(56 * SEC, &[], &mut new_id));
        for sec in 57..=70 {
            events.extend(inc.tick(sec * SEC));
        }
        let (cues, closed) = ends(&events);
        assert_eq!(
            closed,
            [60 * SEC, 55 * SEC],
            "A keeps its end, B ends with no post-roll"
        );
        assert_eq!(
            cues,
            [60 * SEC, 60 * SEC],
            "B's end does not come before A's"
        );
    }

    #[test]
    fn kind_as_str_and_root_reexports() {
        assert_eq!(crate::Kind::Object.as_str(), "object");
        assert_eq!(crate::Kind::Motion.as_str(), "motion");
        assert_eq!(crate::Kind::LeftObject.as_str(), "left_object");
        assert_eq!(crate::Kind::ObjectRemoved.as_str(), "object_removed");
        let inc: crate::Incidents = crate::group::Incidents::new(default_settings());
        assert!(inc.open().is_none());
    }

    #[test]
    fn set_snapshot_and_any_active() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let a = track_id(1);
        let snap1 = Uuid::from_u128(0x5001);
        let snap2 = Uuid::from_u128(0x5002);

        assert!(!inc.any_active(10 * SEC));
        assert_eq!(inc.set_snapshot(Uuid::from_u128(99), snap1), None);

        let opened = inc.observe(10 * SEC, &[member(a, 1, 10 * SEC, true)], &mut new_id);
        let inc_id = match &opened[0] {
            IncidentEvent::Opened(s) => s.id,
            other => panic!("expected Opened, got {other:?}"),
        };

        assert!(inc.any_active(10 * SEC));
        assert!(inc.any_active(12 * SEC));
        assert!(!inc.any_active(12 * SEC + 1));

        assert_eq!(inc.set_snapshot(Uuid::from_u128(999), snap1), None);
        let ev1 = inc.set_snapshot(inc_id, snap1);
        assert!(matches!(
            ev1,
            Some(IncidentEvent::Changed(ref s)) if s.snapshot == Some(snap1)
        ));
        // Repeating the same snapshot ID is a no-op.
        assert_eq!(inc.set_snapshot(inc_id, snap1), None);
        // Newer snapshot replaces and emits Changed.
        let ev2 = inc.set_snapshot(inc_id, snap2);
        assert!(matches!(
            ev2,
            Some(IncidentEvent::Changed(ref s)) if s.snapshot == Some(snap2)
        ));

        // Incident in merge gap: not busy.
        inc.observe(11 * SEC, &[], &mut new_id);
        assert!(!inc.any_active(11 * SEC));
        assert!(inc.open().is_some());

        // Closing clears open incident; set_snapshot returns None after close.
        inc.close_all(CloseReason::ServerRestart);
        assert!(!inc.any_active(11 * SEC));
        assert_eq!(inc.set_snapshot(inc_id, Uuid::from_u128(0x5003)), None);
    }

    #[test]
    fn classes_zones_sorting_dedup_and_activity_monotonicity() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let a = track_id(1);
        let b = track_id(2);
        let z_low = zone_id(1);
        let z_high = zone_id(9);

        // Higher class/zone joins first; duplicate member in slice is deduplicated.
        let mut ma = member(a, 302, 20 * SEC, true);
        ma.zones = vec![z_high, z_high];
        inc.observe(20 * SEC, &[ma.clone(), ma.clone()], &mut new_id);

        // Second member with lower class/zone and older last_us joins:
        // activity_end_us must stay 20 s, classes/zones must be ascending and distinct.
        let mut mb = member(b, 1, 19 * SEC, true);
        mb.zones = vec![z_low, z_high];
        let events = inc.observe(20_500 * MS, &[mb], &mut new_id);
        assert!(
            events
                .iter()
                .any(|e| matches!(e, IncidentEvent::Changed(_)))
        );

        let open = inc.open().expect("incident open");
        assert_eq!(open.tracks, vec![a, b]);
        assert_eq!(open.classes, vec![1, 302]);
        assert_eq!(open.zones, vec![z_low, z_high]);
        assert_eq!(open.activity_end_us, 20 * SEC);
    }

    #[test]
    fn closed_object_span_retained_for_motion_max_plus_gap() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let a = track_id(1);
        let mut g = empty_grid();
        g.set(1, 1, true);
        let empty = empty_grid();

        // Object incident activity 100..110 s, closes at 120 s (span 100..120 s).
        inc.observe(100 * SEC, &[member(a, 1, 100 * SEC, true)], &mut new_id);
        inc.observe(110 * SEC, &[member(a, 1, 110 * SEC, true)], &mut new_id);
        inc.observe(111 * SEC, &[], &mut new_id);
        let close_ev = inc.picture(120 * SEC, 0.0, false, &empty, &mut new_id);
        assert!(
            close_ev
                .iter()
                .any(|e| matches!(e, IncidentEvent::Closed(_)))
        );

        // Motion starts right at 120 s (touching the closed span), lasts 599 s, closes at 722 s
        // (602 s after object close, within motion_max + motion_gap = 603 s): must be dropped.
        let mut motions = Vec::new();
        for sec in 120..=723 {
            let t = sec * SEC;
            let has_regions = sec <= 719;
            for ev in inc.picture(
                t,
                if has_regions { 0.5 } else { 0.0 },
                has_regions,
                if has_regions { &g } else { &empty },
                &mut new_id,
            ) {
                if let IncidentEvent::Motion(s) = ev {
                    motions.push(s);
                }
            }
        }
        assert!(
            motions.is_empty(),
            "expected motion suppressed: {motions:?}"
        );

        // Motion starting after the merge gap (at 725 s) publishes normally.
        for sec in 725..=731 {
            let t = sec * SEC;
            let has_regions = sec <= 727;
            for ev in inc.picture(
                t,
                if has_regions { 0.6 } else { 0.0 },
                has_regions,
                if has_regions { &g } else { &empty },
                &mut new_id,
            ) {
                if let IncidentEvent::Motion(s) = ev {
                    motions.push(s);
                }
            }
        }
        assert_eq!(motions.len(), 1);
        assert_eq!(motions[0].activity_start_us, 725 * SEC);
        assert_eq!(motions[0].activity_end_us, 727 * SEC);
    }

    #[test]
    fn motion_handles_nan_score_mismatched_grid_tick_and_close_all() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let mut g_main = empty_grid();
        g_main.set(2, 3, true);
        let mut g_wrong = CellMask::empty(10, 6);
        g_wrong.set(0, 0, true);

        inc.picture(100 * SEC, f32::NAN, true, &g_main, &mut new_id);
        inc.picture(101 * SEC, 0.3, true, &g_wrong, &mut new_id);
        inc.picture(103 * SEC, f32::INFINITY, true, &g_main, &mut new_id);

        // Tick 3 s later closes the motion interval.
        let events = inc.tick(106 * SEC);
        assert_eq!(events.len(), 1);
        match &events[0] {
            IncidentEvent::Motion(s) => {
                assert_eq!(s.motion_peak, Some(0.3));
                assert_eq!(s.motion_grid.as_ref(), Some(&g_main));
                assert_eq!(s.close, Some(CloseReason::Ended));
            }
            other => panic!("expected Motion on tick, got {other:?}"),
        }

        // Open another motion interval (pictures < 3 s apart) and close via close_all.
        inc.picture(200 * SEC, 0.4, true, &g_main, &mut new_id);
        inc.picture(202 * SEC, 0.5, true, &g_main, &mut new_id);
        inc.picture(203 * SEC, 0.7, true, &g_main, &mut new_id);
        let close_events = inc.close_all(CloseReason::AnalysisFailed);
        assert_eq!(close_events.len(), 1);
        match &close_events[0] {
            IncidentEvent::Motion(s) => {
                assert_eq!(s.start_us, 195 * SEC);
                assert_eq!(s.end_us, Some(213 * SEC));
                assert_eq!(s.motion_peak, Some(0.7));
                assert_eq!(s.close, Some(CloseReason::AnalysisFailed));
            }
            other => panic!("expected Motion on close_all, got {other:?}"),
        }
    }

    #[test]
    fn split_during_merge_gap_and_settings_update() {
        let mut settings = default_settings();
        settings.max_len_us = 20 * SEC;
        let mut inc = Incidents::new(settings);
        let mut new_id = id_gen();
        let a = track_id(1);

        // Open at 10 s (start_us = 5 s), stop at 12 s, post_roll = 20 s (merge gap reaches 32 s).
        // Reaching max_len_us at 25 s while no member is active closes plainly as Ended.
        settings.post_roll_us = 20 * SEC;
        inc.set_settings(settings);

        inc.observe(10 * SEC, &[member(a, 1, 10 * SEC, true)], &mut new_id);
        inc.observe(12 * SEC, &[member(a, 1, 12 * SEC, true)], &mut new_id);
        inc.observe(13 * SEC, &[], &mut new_id);

        let close_events = inc.observe(25 * SEC, &[], &mut new_id);
        assert_eq!(close_events.len(), 1);
        match &close_events[0] {
            IncidentEvent::Closed(s) => {
                assert_eq!(s.close, Some(CloseReason::Ended));
                assert_eq!(s.activity_end_us, 12 * SEC);
                assert_eq!(s.end_us, Some(32 * SEC));
            }
            other => panic!("expected Closed(Ended), got {other:?}"),
        }
        assert!(inc.open().is_none());
    }

    #[test]
    fn extreme_timestamps_and_non_positive_settings_never_panic() {
        let settings = IncidentSettings {
            pre_roll_us: -5 * SEC,
            post_roll_us: -10 * SEC,
            max_len_us: 0,
            motion_gap_us: -1,
            motion_min_us: -1,
            motion_max_us: 0,
            activity_hold_us: -1,
            motion_records: true,
            record_classes: RecordClasses::ANY,
        };
        assert_eq!(settings.merge_gap_us(), 2 * SEC);
        let mut inc = Incidents::new(settings);
        let mut new_id = id_gen();
        let a = track_id(1);
        let g = empty_grid();

        inc.observe(
            i64::MIN + 10,
            &[member(a, 1, i64::MIN + 10, true)],
            &mut new_id,
        );
        inc.picture(i64::MAX - 10, 0.5, true, &g, &mut new_id);
        inc.tick(i64::MAX);
        inc.close_all(CloseReason::Ended);
    }

    #[test]
    fn randomized_invariants_hold() {
        // Deterministic SplitMix64 generator.
        struct Rng(u64);
        impl Rng {
            fn next_u64(&mut self) -> u64 {
                self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
                let mut z = self.0;
                z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                z ^ (z >> 31)
            }
            fn next_usize(&mut self, bound: usize) -> usize {
                (self.next_u64() as usize) % bound
            }
        }

        let mut rng = Rng(0xDEAD_BEEF_CAFE_0007);
        let mut settings = default_settings();
        settings.max_len_us = 120 * SEC;
        settings.motion_max_us = 40 * SEC;

        let mut inc = Incidents::new(settings);
        let mut new_id = id_gen();
        let mut t: Us = 100 * SEC;

        struct OpenTracker {
            id: Uuid,
            from_split: bool,
            tracks: Vec<Uuid>,
            classes: Vec<ClassCode>,
            zones: Vec<Uuid>,
        }

        let mut open_tracker: Option<OpenTracker> = None;
        let mut cue_is_start = false;
        let mut last_cue_us: Option<Us> = None;
        let mut all_object_spans: Vec<(Us, Us)> = Vec::new();
        let mut all_motions: Vec<IncidentState> = Vec::new();
        let mut active_tracks: Vec<(Uuid, ClassCode, Us)> = Vec::new();

        for _ in 0..4_000 {
            t += ((rng.next_usize(15) as Us) + 1) * 100 * MS;
            let action = rng.next_usize(100);
            let mut events = Vec::new();

            if action < 45 {
                // Picture
                let has_regions = rng.next_usize(100) < 35;
                let mut grid = empty_grid();
                if has_regions {
                    grid.set(rng.next_usize(20) as u16, rng.next_usize(12) as u16, true);
                }
                let score = (rng.next_usize(100) as f32) / 100.0;
                events = inc.picture(t, score, has_regions, &grid, &mut new_id);
            } else if action < 85 {
                // Observe
                if rng.next_usize(100) < 15 && active_tracks.len() < 4 {
                    let id = track_id(rng.next_u64() as u128 % 20 + 1);
                    let cls = [1, 2, 302][rng.next_usize(3)];
                    active_tracks.push((id, cls, t));
                }
                if rng.next_usize(100) < 20 && !active_tracks.is_empty() {
                    let idx = rng.next_usize(active_tracks.len());
                    active_tracks.remove(idx);
                }
                let mut members = Vec::new();
                for tr in &mut active_tracks {
                    if rng.next_usize(100) < 70 {
                        tr.2 = t;
                    }
                    let mut m = member(tr.0, tr.1, tr.2, rng.next_usize(100) < 80);
                    if rng.next_usize(100) < 40 {
                        m.zones.push(zone_id((rng.next_usize(4) + 1) as u128));
                    }
                    members.push(m);
                }
                events = inc.observe(t, &members, &mut new_id);
            } else if action < 93 {
                events = inc.tick(t);
            } else if action < 97 {
                if let Some(open) = inc.open() {
                    let id = open.id;
                    if let Some(ev) = inc.set_snapshot(id, new_id()) {
                        events.push(ev);
                    }
                }
            } else {
                events = inc.close_all(CloseReason::SettingsChanged);
                active_tracks.clear();
            }

            for ev in events {
                match ev {
                    IncidentEvent::Opened(s) => {
                        assert!(open_tracker.is_none(), "opened while already open");
                        let from_split = s.start_us == s.activity_start_us;
                        if !from_split {
                            assert_eq!(s.start_us, s.activity_start_us - settings.pre_roll_us);
                        }
                        assert_eq!(s.end_us, None);
                        assert_eq!(s.close, None);
                        assert!(s.classes.windows(2).all(|w| w[0] < w[1]));
                        assert!(s.zones.windows(2).all(|w| w[0] < w[1]));
                        open_tracker = Some(OpenTracker {
                            id: s.id,
                            from_split,
                            tracks: s.tracks,
                            classes: s.classes,
                            zones: s.zones,
                        });
                    }
                    IncidentEvent::Changed(s) => {
                        let open = open_tracker.as_mut().expect("changed without open");
                        assert_eq!(s.id, open.id);
                        assert!(s.tracks.starts_with(&open.tracks));
                        // A class goes only when none of the members is that any more (a name, or a car that was a
                        // dog); people, none of whom ride here, stay.
                        assert!(!s.classes.is_empty());
                        assert!(!open.classes.contains(&PERSON) || s.classes.contains(&PERSON));
                        assert!(open.zones.iter().all(|z| s.zones.contains(z)));
                        assert!(s.classes.windows(2).all(|w| w[0] < w[1]));
                        assert!(s.zones.windows(2).all(|w| w[0] < w[1]));
                        open.tracks = s.tracks;
                        open.classes = s.classes;
                        open.zones = s.zones;
                    }
                    IncidentEvent::Closed(s) => {
                        let open = open_tracker.take().expect("closed without open");
                        assert_eq!(s.id, open.id);
                        if !open.from_split {
                            assert_eq!(s.start_us, s.activity_start_us - settings.pre_roll_us);
                        } else {
                            assert_eq!(s.start_us, s.activity_start_us);
                        }
                        if s.close == Some(CloseReason::Split) {
                            assert_eq!(s.end_us, Some(s.activity_end_us));
                        } else {
                            assert_eq!(s.end_us, Some(s.activity_end_us + settings.post_roll_us));
                        }
                        all_object_spans.push((
                            s.activity_start_us,
                            s.activity_end_us + settings.merge_gap_us(),
                        ));
                    }
                    IncidentEvent::Motion(s) => {
                        assert_eq!(s.kind, Kind::Motion);
                        assert!(s.activity_end_us - s.activity_start_us >= settings.motion_min_us);
                        assert!(s.end_us.is_some());
                        assert!(s.close.is_some());
                        all_motions.push(s);
                    }
                    IncidentEvent::Cue(RecordingCue::Start { at_us, .. }) => {
                        assert!(!cue_is_start, "two Cue::Start in a row");
                        if let Some(prev) = last_cue_us {
                            assert!(at_us >= prev, "cues out of order: {at_us} < {prev}");
                        }
                        cue_is_start = true;
                        last_cue_us = Some(at_us);
                    }
                    IncidentEvent::Cue(RecordingCue::End { at_us, .. }) => {
                        assert!(cue_is_start, "Cue::End without Cue::Start");
                        if let Some(prev) = last_cue_us {
                            assert!(at_us >= prev, "cues out of order: {at_us} < {prev}");
                        }
                        cue_is_start = false;
                        last_cue_us = Some(at_us);
                    }
                    IncidentEvent::MotionDropped(_) | IncidentEvent::LeftObject(_) => {}
                }
            }
        }

        // Verify no emitted motion incident overlaps any object incident span.
        if let Some(open) = inc.open() {
            all_object_spans.push((
                open.activity_start_us,
                open.activity_end_us + settings.merge_gap_us(),
            ));
        }
        for m in &all_motions {
            for &(obj_start, obj_end) in &all_object_spans {
                assert!(
                    !(m.activity_start_us <= obj_end && m.activity_end_us >= obj_start),
                    "motion {:?}..{:?} overlaps object {:?}..{:?}",
                    m.activity_start_us,
                    m.activity_end_us,
                    obj_start,
                    obj_end
                );
            }
        }
    }

    #[test]
    fn opening_does_not_reach_back() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let a = track_id(1);

        for sec in 0..10_800 {
            let t = sec * SEC;
            let events = inc.observe(t, &[member(a, 2, t, false)], &mut new_id);
            assert!(events.is_empty(), "unexpected events at {t}: {events:?}");
        }

        let open_at = 10_800 * SEC;
        let open_events = inc.observe(open_at, &[member(a, 2, open_at, true)], &mut new_id);
        assert_eq!(open_events.len(), 2);
        match &open_events[0] {
            IncidentEvent::Opened(s) => {
                assert_eq!(s.activity_start_us, 10_800 * SEC);
                assert_eq!(s.activity_end_us, 10_800 * SEC);
                assert_eq!(s.start_us, 10_795 * SEC);
            }
            other => panic!("expected Opened, got {other:?}"),
        }

        for step in 1..=20 {
            let t = open_at + step * 100 * MS;
            let events = inc.observe(t, &[member(a, 2, t, true)], &mut new_id);
            assert!(
                !events.iter().any(
                    |e| matches!(e, IncidentEvent::Closed(s) if s.close == Some(CloseReason::Split))
                ),
                "unexpected Split at {t}: {events:?}"
            );
        }
    }

    #[test]
    fn several_members_open_with_the_latest_sample() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let a = track_id(1);
        let b = track_id(2);

        let events = inc.observe(
            10 * SEC,
            &[member(a, 1, 9_800 * MS, true), member(b, 2, 10 * SEC, true)],
            &mut new_id,
        );
        assert_eq!(events.len(), 2);
        match &events[0] {
            IncidentEvent::Opened(s) => {
                assert_eq!(s.tracks, vec![a, b]);
                assert_eq!(s.activity_start_us, 10 * SEC);
                assert_eq!(s.activity_end_us, 10 * SEC);
                assert_eq!(s.start_us, 5 * SEC);
            }
            other => panic!("expected Opened, got {other:?}"),
        }
    }

    #[test]
    fn reopening_after_close_all_does_not_overlap() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let a = track_id(1);

        for sec in 10..=50 {
            let t = sec * SEC;
            inc.observe(t, &[member(a, 1, t, true)], &mut new_id);
        }
        let close_events = inc.close_all(CloseReason::SettingsChanged);
        let closed = close_events
            .iter()
            .find_map(|e| match e {
                IncidentEvent::Closed(s) => Some(s),
                _ => None,
            })
            .expect("expected Closed");
        assert_eq!(closed.activity_start_us, 10 * SEC);
        assert_eq!(closed.activity_end_us, 50 * SEC);

        let reopen_events = inc.observe(51 * SEC, &[member(a, 1, 51 * SEC, true)], &mut new_id);
        match &reopen_events[0] {
            IncidentEvent::Opened(s) => {
                assert_eq!(s.activity_start_us, 51 * SEC);
                assert_eq!(s.activity_end_us, 51 * SEC);
                assert_eq!(s.start_us, 46 * SEC);
            }
            other => panic!("expected Opened, got {other:?}"),
        }
    }

    #[test]
    fn object_after_published_motion() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let a = track_id(1);
        let mut g = empty_grid();
        g.set(1, 1, true);
        let empty = empty_grid();

        let mut motion = None;
        for step in 2000..=2140 {
            let t = step * 50 * MS;
            let has_regions = t <= 104 * SEC;
            for ev in inc.picture(
                t,
                if has_regions { 0.4 } else { 0.0 },
                has_regions,
                if has_regions { &g } else { &empty },
                &mut new_id,
            ) {
                if let IncidentEvent::Motion(s) = ev {
                    motion = Some((t, s));
                }
            }
        }
        let (published_at, m) = motion.expect("expected Motion");
        assert_eq!(published_at, 107 * SEC);
        assert_eq!(m.activity_start_us, 100 * SEC);
        assert_eq!(m.activity_end_us, 104 * SEC);

        let open_events = inc.observe(109 * SEC, &[member(a, 1, 109 * SEC, true)], &mut new_id);
        match &open_events[0] {
            IncidentEvent::Opened(s) => {
                assert_eq!(s.activity_start_us, 109 * SEC);
                assert!(m.activity_end_us < s.activity_start_us);
            }
            other => panic!("expected Opened, got {other:?}"),
        }
    }

    #[test]
    fn wrong_size_first_grid_is_skipped() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();

        let bad_first = CellMask::empty(0, 0);
        let mut g1 = empty_grid();
        g1.set(0, 0, true);
        let mut g2 = empty_grid();
        g2.set(19, 11, true);
        let empty = empty_grid();

        let mut expected = g1.clone();
        expected.union_with(&g2);

        let mut motions = Vec::new();
        for step in 2000..=2160 {
            let t = step * 50 * MS;
            let (has_regions, grid) = if step == 2000 {
                (true, &bad_first)
            } else if t < 102 * SEC {
                (true, &g1)
            } else if t <= 104 * SEC {
                (true, &g2)
            } else {
                (false, &empty)
            };
            for ev in inc.picture(
                t,
                if has_regions { 0.5 } else { 0.0 },
                has_regions,
                grid,
                &mut new_id,
            ) {
                if let IncidentEvent::Motion(s) = ev {
                    motions.push(s);
                }
            }
        }

        assert_eq!(motions.len(), 1);
        let grid = motions[0]
            .motion_grid
            .as_ref()
            .expect("expected motion_grid");
        assert_eq!((grid.cols(), grid.rows()), (20, 12));
        assert_eq!(grid, &expected);
    }

    #[test]
    fn cue_times_never_go_back() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let a = track_id(1);

        for sec in 10..=20 {
            let t = sec * SEC;
            inc.observe(t, &[member(a, 1, t, true)], &mut new_id);
        }

        let tick_events = inc.tick(25 * SEC);
        assert_eq!(
            tick_events,
            vec![IncidentEvent::Cue(RecordingCue::End {
                at_us: 25 * SEC,
                until_us: 30 * SEC
            })]
        );

        let obs_events = inc.observe(21 * SEC, &[member(a, 1, 21 * SEC, true)], &mut new_id);
        assert_eq!(
            obs_events,
            vec![IncidentEvent::Cue(RecordingCue::Start {
                at_us: 25 * SEC,
                from_us: 5 * SEC
            })]
        );
    }

    #[test]
    fn long_incident_with_nobody_active_ends_plainly() {
        let mut settings = default_settings();
        settings.max_len_us = 30 * SEC;

        // Case 1: A active 0.0 to 20.0 s, nobody active afterwards -> closes Ended at 25.0 s.
        let mut inc = Incidents::new(settings);
        let mut new_id = id_gen();
        let a = track_id(1);
        let b = track_id(2);

        let mut closed_at = Vec::new();
        for step in 0..=260 {
            let t = step * 100 * MS;
            let members = if t <= 20 * SEC {
                vec![member(a, 1, t, true)]
            } else {
                Vec::new()
            };
            for ev in inc.observe(t, &members, &mut new_id) {
                if let IncidentEvent::Closed(s) = ev {
                    closed_at.push((t, s));
                }
            }
        }
        assert_eq!(closed_at.len(), 1);
        assert_eq!(closed_at[0].0, 25 * SEC);
        assert_eq!(closed_at[0].1.close, Some(CloseReason::Ended));
        assert_eq!(closed_at[0].1.activity_end_us, 20 * SEC);
        assert_eq!(closed_at[0].1.end_us, Some(30 * SEC));
        assert!(inc.open().is_none());

        // Case 2: same, with B becoming active at exactly 25.0 s (last_us 25.0 s).
        let mut inc2 = Incidents::new(settings);
        let mut new_id2 = id_gen();
        let mut events_at_25 = Vec::new();
        for step in 0..=250 {
            let t = step * 100 * MS;
            let members = if t <= 20 * SEC {
                vec![member(a, 1, t, true)]
            } else if t == 25 * SEC {
                vec![member(b, 1, 25 * SEC, true)]
            } else {
                Vec::new()
            };
            let evs = inc2.observe(t, &members, &mut new_id2);
            if t == 25 * SEC {
                events_at_25 = evs;
            }
        }
        assert_eq!(events_at_25.len(), 3);
        match &events_at_25[0] {
            IncidentEvent::Closed(s) => {
                assert_eq!(s.close, Some(CloseReason::Ended));
                assert_eq!(s.activity_end_us, 20 * SEC);
                assert_eq!(s.end_us, Some(30 * SEC));
            }
            other => panic!("expected Closed(Ended), got {other:?}"),
        }
        match &events_at_25[1] {
            IncidentEvent::Opened(s) => {
                assert_eq!(s.tracks, vec![b]);
                assert_eq!(s.activity_start_us, 25 * SEC);
                assert_eq!(s.activity_end_us, 25 * SEC);
                assert_eq!(s.start_us, 20 * SEC);
            }
            other => panic!("expected Opened for B, got {other:?}"),
        }
        assert_eq!(
            events_at_25[2],
            IncidentEvent::Cue(RecordingCue::Start {
                at_us: 25 * SEC,
                from_us: 20 * SEC
            })
        );
    }

    #[test]
    fn pre_roll_returns_after_an_unpublished_cap() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let a = track_id(1);
        let mut g = empty_grid();
        g.set(4, 4, true);
        let empty = empty_grid();

        let mut motions = Vec::new();
        for step in 2000..=18_200 {
            let t = step * 50 * MS;
            let has_regions = (105 * SEC..=905 * SEC).contains(&t);
            for ev in inc.picture(
                t,
                if has_regions { 0.4 } else { 0.0 },
                has_regions,
                if has_regions { &g } else { &empty },
                &mut new_id,
            ) {
                if let IncidentEvent::Motion(s) = ev {
                    motions.push(s);
                }
            }
            if step % 2 == 0 && (100 * SEC..=111 * SEC).contains(&t) {
                let members = if t <= 110 * SEC {
                    vec![member(a, 1, t, true)]
                } else {
                    Vec::new()
                };
                inc.observe(t, &members, &mut new_id);
            }
        }

        assert_eq!(motions.len(), 1);
        assert_eq!(motions[0].activity_start_us, 705 * SEC);
        assert_eq!(motions[0].activity_end_us, 905 * SEC);
        assert_eq!(motions[0].start_us, 700 * SEC);
        assert_eq!(motions[0].end_us, Some(915 * SEC));
        assert_eq!(motions[0].close, Some(CloseReason::Ended));
    }

    #[test]
    fn motion_outlasting_an_object_is_dropped() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let a = track_id(1);
        let mut g = empty_grid();
        g.set(2, 2, true);
        let empty = empty_grid();

        let mut motions = Vec::new();
        for step in 1900..=2700 {
            let t = step * 50 * MS;
            let has_regions = (95 * SEC..=130 * SEC).contains(&t);
            for ev in inc.picture(
                t,
                if has_regions { 0.5 } else { 0.0 },
                has_regions,
                if has_regions { &g } else { &empty },
                &mut new_id,
            ) {
                if let IncidentEvent::Motion(s) = ev {
                    motions.push(s);
                }
            }
            if step % 2 == 0 {
                let members = if (100 * SEC..=110 * SEC).contains(&t) {
                    vec![member(a, 1, t, true)]
                } else {
                    Vec::new()
                };
                inc.observe(t, &members, &mut new_id);
            }
        }

        assert!(motions.is_empty(), "expected no Motion, got {motions:?}");
    }

    /// The merge gap in force when the incident would close applies; its end stays where the recording's end was
    /// decided, at 51 s with the old 10 s post-roll.
    #[test]
    fn settings_in_force_at_close_apply() {
        let mut settings = default_settings();
        let mut inc = Incidents::new(settings);
        let mut new_id = id_gen();
        let a = track_id(1);
        let empty = empty_grid();

        inc.observe(50 * SEC, &[member(a, 1, 50 * SEC, true)], &mut new_id);
        inc.observe(51 * SEC, &[], &mut new_id);

        settings.post_roll_us = 20 * SEC;
        inc.set_settings(settings);

        // Old 10 s merge gap at 60 s no longer closes it.
        assert!(
            inc.picture(60 * SEC, 0.0, false, &empty, &mut new_id)
                .is_empty()
        );
        let events = inc.picture(70 * SEC, 0.0, false, &empty, &mut new_id);
        assert_eq!(events.len(), 1);
        match &events[0] {
            IncidentEvent::Closed(s) => {
                assert_eq!(s.activity_end_us, 50 * SEC);
                assert_eq!(s.end_us, Some(60 * SEC));
                assert_eq!(s.close, Some(CloseReason::Ended));
            }
            other => panic!("expected Closed at 70 s, got {other:?}"),
        }
    }

    /// Runs pictures every 50 ms from `from_us` to `to_us`, with motion in `[on_from, on_to]`, returning every event
    /// with its picture time.
    fn run_motion(
        inc: &mut Incidents,
        new_id: &mut dyn FnMut() -> Uuid,
        from_us: Us,
        to_us: Us,
        on: std::ops::RangeInclusive<Us>,
    ) -> Vec<(Us, IncidentEvent)> {
        let mut g = empty_grid();
        g.set(2, 2, true);
        let empty = empty_grid();
        let mut out = Vec::new();
        let mut t = from_us;
        while t <= to_us {
            let has = on.contains(&t);
            for ev in inc.picture(
                t,
                if has { 0.4 } else { 0.0 },
                has,
                if has { &g } else { &empty },
                new_id,
            ) {
                out.push((t, ev));
            }
            t += 50 * MS;
        }
        out
    }

    fn cues(events: &[(Us, IncidentEvent)]) -> Vec<RecordingCue> {
        events
            .iter()
            .filter_map(|(_, e)| match e {
                IncidentEvent::Cue(c) => Some(*c),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn plain_motion_never_cues_with_the_defaults() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        // A 20 s interval, a 12-minute one (split at the 10-minute cap), then a close_all mid-interval.
        let mut events = run_motion(
            &mut inc,
            &mut new_id,
            100 * SEC,
            130 * SEC,
            100 * SEC..=120 * SEC,
        );
        events.extend(run_motion(
            &mut inc,
            &mut new_id,
            200 * SEC,
            940 * SEC,
            200 * SEC..=920 * SEC,
        ));
        events.extend(run_motion(
            &mut inc,
            &mut new_id,
            1000 * SEC,
            1010 * SEC,
            1000 * SEC..=1010 * SEC,
        ));
        events.extend(
            inc.close_all(CloseReason::ServerRestart)
                .into_iter()
                .map(|e| (0, e)),
        );
        assert!(
            cues(&events).is_empty(),
            "plain motion cued: {:?}",
            cues(&events)
        );
        let published = events
            .iter()
            .filter(|(_, e)| matches!(e, IncidentEvent::Motion(_)))
            .count();
        assert_eq!(
            published, 4,
            "20 s, split 10 min + 2 min, and the restart's interval"
        );
    }

    #[test]
    fn with_the_defaults_motion_running_into_an_object_neither_starts_nor_extends_its_recording() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let a = track_id(1);
        // Motion from 100 s, an object seen from 106 s to 108 s, motion on until 130 s.
        let mut events = run_motion(
            &mut inc,
            &mut new_id,
            100 * SEC,
            105_950 * MS,
            100 * SEC..=130 * SEC,
        );
        for t in [106 * SEC, 107 * SEC, 108 * SEC, 111 * SEC] {
            let last = t.min(108 * SEC);
            events.extend(
                inc.observe(t, &[member(a, 1, last, true)], &mut new_id)
                    .into_iter()
                    .map(|e| (t, e)),
            );
        }
        events.extend(run_motion(
            &mut inc,
            &mut new_id,
            111 * SEC,
            160 * SEC,
            100 * SEC..=130 * SEC,
        ));
        // The recording is the object's alone: from its first run to the run where it stopped counting as active.
        assert_eq!(
            cues(&events),
            vec![
                RecordingCue::Start {
                    at_us: 106 * SEC,
                    from_us: 101 * SEC
                },
                RecordingCue::End {
                    at_us: 111 * SEC,
                    until_us: 118 * SEC
                },
            ]
        );
    }

    #[test]
    fn motion_records_cues_from_motion_min_to_the_close() {
        let mut inc = Incidents::new(IncidentSettings {
            motion_records: true,
            record_classes: RecordClasses::ANY,
            ..default_settings()
        });
        let mut new_id = id_gen();
        let events = run_motion(
            &mut inc,
            &mut new_id,
            100 * SEC,
            130 * SEC,
            100 * SEC..=120 * SEC,
        );
        assert_eq!(
            cues(&events),
            vec![
                RecordingCue::Start {
                    at_us: 102 * SEC,
                    from_us: 95 * SEC
                },
                RecordingCue::End {
                    at_us: 123 * SEC,
                    until_us: 130 * SEC
                },
            ]
        );
        // The end cue and the incident come from the same picture.
        let motion_at = events
            .iter()
            .find(|(_, e)| matches!(e, IncidentEvent::Motion(_)))
            .map(|(t, _)| *t);
        assert_eq!(motion_at, Some(123 * SEC));
    }

    /// Motion confirmed 0.35 s after its subject appeared starts where the subject did, so an interval of 2.15 s
    /// is published and asks for recording at 2 s, where one started at the confirmation (1.8 s) would be dropped.
    #[test]
    fn a_motion_interval_starts_where_its_subject_was_first_seen() {
        let g = {
            let mut g = empty_grid();
            g.set(3, 3, true);
            g
        };
        let empty = empty_grid();
        let run = |since: bool| {
            let mut inc = Incidents::new(IncidentSettings {
                motion_records: true,
                record_classes: RecordClasses::ANY,
                ..default_settings()
            });
            let mut new_id = id_gen();
            let mut events = Vec::new();
            for step in 2000..=2200 {
                let t = step * 50 * MS;
                let moving = (100_350 * MS..=102_150 * MS).contains(&t);
                let first_seen = moving.then_some(if since { 100 * SEC } else { t });
                let grid = if moving { &g } else { &empty };
                events.extend(inc.picture_since(t, 0.3, first_seen, grid, &mut new_id));
            }
            events
        };
        let published = run(true);
        let motion: Vec<&IncidentState> = published
            .iter()
            .filter_map(|e| match e {
                IncidentEvent::Motion(m) => Some(m),
                _ => None,
            })
            .collect();
        assert_eq!(motion.len(), 1, "{published:?}");
        assert_eq!(motion[0].activity_start_us, 100 * SEC);
        assert_eq!(motion[0].activity_end_us, 102_150 * MS);
        assert!(published.contains(&IncidentEvent::Cue(RecordingCue::Start {
            at_us: 102 * SEC,
            from_us: 95 * SEC
        })));
        let confirmed = run(false);
        assert!(
            confirmed
                .iter()
                .all(|e| !matches!(e, IncidentEvent::Motion(_))),
            "{confirmed:?}"
        );

        // A first sighting further back than the motion gap starts the interval there; one before an interval that
        // closed starts it just after that interval's last picture; one after the picture starts it at the picture.
        for (since, start) in [
            (90 * SEC, 90 * SEC),
            (80 * SEC, 95 * SEC + 1),
            (101 * SEC, 100 * SEC),
        ] {
            let mut inc = Incidents::new(default_settings());
            let mut new_id = id_gen();
            let mut events = Vec::new();
            if since == 80 * SEC {
                // An interval from 93 s to 95 s, closed by the gap before 100 s.
                for step in 1860..2000 {
                    let t = step * 50 * MS;
                    let grid = if t <= 95 * SEC { &g } else { &empty };
                    let ev =
                        inc.picture_since(t, 0.3, (t <= 95 * SEC).then_some(t), grid, &mut new_id);
                    events.extend(
                        ev.into_iter()
                            .filter(|e| !matches!(e, IncidentEvent::Motion(_))),
                    );
                }
            }
            for step in 2000..=2200 {
                let t = step * 50 * MS;
                let moving = t <= 104 * SEC;
                let grid = if moving { &g } else { &empty };
                events.extend(inc.picture_since(
                    t,
                    0.3,
                    moving.then_some(since),
                    grid,
                    &mut new_id,
                ));
            }
            let starts: Vec<Us> = events
                .iter()
                .filter_map(|e| match e {
                    IncidentEvent::Motion(m) => Some(m.activity_start_us),
                    _ => None,
                })
                .collect();
            assert_eq!(starts, vec![start]);
        }
    }

    #[test]
    fn motion_records_ignores_motion_shorter_than_motion_min() {
        let mut inc = Incidents::new(IncidentSettings {
            motion_records: true,
            record_classes: RecordClasses::ANY,
            ..default_settings()
        });
        let mut new_id = id_gen();
        let events = run_motion(
            &mut inc,
            &mut new_id,
            100 * SEC,
            110 * SEC,
            100 * SEC..=101_500 * MS,
        );
        assert!(cues(&events).is_empty());
        assert!(
            matches!(events.as_slice(), [(_, IncidentEvent::MotionDropped(_))]),
            "{events:?}"
        );
    }

    #[test]
    fn motion_records_keeps_the_cue_through_a_split() {
        let mut inc = Incidents::new(IncidentSettings {
            motion_records: true,
            record_classes: RecordClasses::ANY,
            ..default_settings()
        });
        let mut new_id = id_gen();
        let events = run_motion(
            &mut inc,
            &mut new_id,
            100 * SEC,
            830 * SEC,
            100 * SEC..=800 * SEC,
        );
        assert_eq!(
            cues(&events),
            vec![
                RecordingCue::Start {
                    at_us: 102 * SEC,
                    from_us: 95 * SEC
                },
                RecordingCue::End {
                    at_us: 803 * SEC,
                    until_us: 810 * SEC
                },
            ]
        );
        let published = events
            .iter()
            .filter(|(_, e)| matches!(e, IncidentEvent::Motion(_)))
            .count();
        assert_eq!(published, 2);
    }

    #[test]
    fn motion_records_ends_when_no_picture_continues_a_split() {
        let mut inc = Incidents::new(IncidentSettings {
            motion_records: true,
            record_classes: RecordClasses::ANY,
            ..default_settings()
        });
        let mut new_id = id_gen();
        // The interval reaches its cap at 700 s, and the motion stops on that picture.
        let mut events = run_motion(
            &mut inc,
            &mut new_id,
            100 * SEC,
            700 * SEC,
            100 * SEC..=700 * SEC,
        );
        assert!(events.iter().any(
            |(_, e)| matches!(e, IncidentEvent::Motion(s) if s.close == Some(CloseReason::Split))
        ));
        events.extend(inc.tick(702 * SEC).into_iter().map(|e| (702 * SEC, e)));
        assert_eq!(
            cues(&events),
            vec![RecordingCue::Start {
                at_us: 102 * SEC,
                from_us: 95 * SEC
            }]
        );
        events.extend(inc.tick(703 * SEC).into_iter().map(|e| (703 * SEC, e)));
        assert_eq!(
            cues(&events),
            vec![
                RecordingCue::Start {
                    at_us: 102 * SEC,
                    from_us: 95 * SEC
                },
                RecordingCue::End {
                    at_us: 703 * SEC,
                    until_us: 710 * SEC
                },
            ]
        );

        // No tick in between: the next picture, 4 s after the cap, has motion again. The capped interval's cue ends
        // first, then the new motion wants recording of its own once it has lasted `motion_min_us`.
        let mut inc = Incidents::new(IncidentSettings {
            motion_records: true,
            record_classes: RecordClasses::ANY,
            ..default_settings()
        });
        let mut events = run_motion(
            &mut inc,
            &mut new_id,
            100 * SEC,
            700 * SEC,
            100 * SEC..=700 * SEC,
        );
        events.extend(run_motion(
            &mut inc,
            &mut new_id,
            704 * SEC,
            714 * SEC,
            704 * SEC..=710 * SEC,
        ));
        assert_eq!(
            cues(&events),
            vec![
                RecordingCue::Start {
                    at_us: 102 * SEC,
                    from_us: 95 * SEC
                },
                RecordingCue::End {
                    at_us: 704 * SEC,
                    until_us: 710 * SEC
                },
                RecordingCue::Start {
                    at_us: 706 * SEC,
                    from_us: 699 * SEC
                },
                RecordingCue::End {
                    at_us: 713 * SEC,
                    until_us: 720 * SEC
                },
            ]
        );
        let fresh = events
            .iter()
            .filter_map(|(_, e)| match e {
                IncidentEvent::Motion(s) if s.close == Some(CloseReason::Ended) => Some(s.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(fresh.len(), 1);
        assert_eq!(
            (fresh[0].start_us, fresh[0].activity_start_us),
            (699 * SEC, 704 * SEC)
        );
    }

    #[test]
    fn the_cue_window_is_the_advertised_range() {
        // Motion alone, with `motion_records`: the recording asked for is the incident's range.
        let mut inc = Incidents::new(IncidentSettings {
            motion_records: true,
            record_classes: RecordClasses::ANY,
            ..default_settings()
        });
        let mut new_id = id_gen();
        let events = run_motion(
            &mut inc,
            &mut new_id,
            100 * SEC,
            130 * SEC,
            100 * SEC..=120 * SEC,
        );
        let motion = events
            .iter()
            .find_map(|(_, e)| match e {
                IncidentEvent::Motion(s) => Some(s.clone()),
                _ => None,
            })
            .expect("published");
        assert_eq!(
            cues(&events),
            vec![
                RecordingCue::Start {
                    at_us: 102 * SEC,
                    from_us: motion.start_us
                },
                RecordingCue::End {
                    at_us: 123 * SEC,
                    until_us: motion.end_us.expect("closed")
                },
            ]
        );

        // An object alone: the cue starts on the detector's run, after the activity began, and ends once the object
        // stops counting as active, yet the window is the incident's range, as advertised.
        let mut inc = Incidents::new(default_settings());
        let a = track_id(1);
        let mut events = Vec::new();
        for sec in 10..=40 {
            let t = sec * SEC;
            let members = if sec <= 20 {
                vec![member(a, 1, t.min(20 * SEC), true)]
            } else {
                Vec::new()
            };
            events.extend(inc.observe(t, &members, &mut new_id));
        }
        let opened = events
            .iter()
            .find_map(|e| match e {
                IncidentEvent::Opened(s) => Some(s.clone()),
                _ => None,
            })
            .expect("opened");
        let closed = events
            .iter()
            .find_map(|e| match e {
                IncidentEvent::Closed(s) => Some(s.clone()),
                _ => None,
            })
            .expect("closed");
        let window: Vec<(Us, Us)> = events
            .iter()
            .filter_map(|e| match e {
                IncidentEvent::Cue(RecordingCue::Start { from_us, .. }) => Some((0, *from_us)),
                IncidentEvent::Cue(RecordingCue::End { until_us, .. }) => Some((1, *until_us)),
                _ => None,
            })
            .collect();
        assert_eq!(
            window,
            vec![(0, opened.start_us), (1, closed.end_us.expect("closed"))]
        );
    }

    #[test]
    fn a_detector_failure_closes_the_object_and_leaves_motion_running() {
        let mut inc = Incidents::new(IncidentSettings {
            motion_records: true,
            record_classes: RecordClasses::ANY,
            ..default_settings()
        });
        let mut new_id = id_gen();
        let a = track_id(1);
        // Motion from 100 s; an object seen at 101 s; the detector fails at 103 s.
        let mut events = run_motion(
            &mut inc,
            &mut new_id,
            100 * SEC,
            100_950 * MS,
            100 * SEC..=110 * SEC,
        );
        events.extend(
            inc.observe(101 * SEC, &[member(a, 1, 101 * SEC, true)], &mut new_id)
                .into_iter()
                .map(|e| (101 * SEC, e)),
        );
        events.extend(run_motion(
            &mut inc,
            &mut new_id,
            101 * SEC,
            103 * SEC,
            100 * SEC..=110 * SEC,
        ));
        let id = inc.motion_interval().expect("an interval is open");
        let failed = inc.close_objects(CloseReason::AnalysisFailed);
        assert!(
            matches!(failed.as_slice(), [IncidentEvent::Closed(s)] if s.close == Some(CloseReason::AnalysisFailed)),
            "the object closes, the motion's cue keeps the recording on: {failed:?}"
        );
        assert!(inc.open().is_none());
        assert_eq!(inc.motion_interval(), Some(id));
        events.extend(failed.into_iter().map(|e| (103 * SEC, e)));
        events.extend(run_motion(
            &mut inc,
            &mut new_id,
            103_050 * MS,
            120 * SEC,
            100 * SEC..=110 * SEC,
        ));
        assert_eq!(
            cues(&events),
            vec![
                // The object turned recording on first, from its own range start.
                RecordingCue::Start {
                    at_us: 101 * SEC,
                    from_us: 96 * SEC
                },
                RecordingCue::End {
                    at_us: 113 * SEC,
                    until_us: 120 * SEC
                },
            ]
        );
        // The interval ran to its own close; it overlapped the object, so it is no incident of its own.
        assert!(
            events
                .iter()
                .any(|(_, e)| matches!(e, IncidentEvent::MotionDropped(d) if *d == id))
        );

        // Motion with no object: the failure ends nothing, and the motion is published as usual.
        let mut inc = Incidents::new(default_settings());
        let mut events = run_motion(
            &mut inc,
            &mut new_id,
            200 * SEC,
            202 * SEC,
            200 * SEC..=205 * SEC,
        );
        assert!(inc.close_objects(CloseReason::AnalysisFailed).is_empty());
        events.extend(run_motion(
            &mut inc,
            &mut new_id,
            202_050 * MS,
            210 * SEC,
            200 * SEC..=205 * SEC,
        ));
        assert!(events.iter().any(
            |(_, e)| matches!(e, IncidentEvent::Motion(s) if s.close == Some(CloseReason::Ended) && !s.detector_ran)
        ));
    }

    #[test]
    fn a_run_counts_only_inside_its_own_interval() {
        // A run of the quiet picture after the motion does not mark it.
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let mut events = run_motion(
            &mut inc,
            &mut new_id,
            100 * SEC,
            106 * SEC,
            100 * SEC..=105 * SEC,
        );
        let open = inc
            .picture_interval()
            .expect("the quiet picture is the open interval's");
        inc.detector_ran(open, 105_500 * MS);
        events.extend(run_motion(
            &mut inc,
            &mut new_id,
            106_050 * MS,
            110 * SEC,
            100 * SEC..=105 * SEC,
        ));
        let quiet = events
            .iter()
            .find_map(|(_, e)| match e {
                IncidentEvent::Motion(s) => Some(s.clone()),
                _ => None,
            })
            .expect("published");
        assert!(!quiet.detector_ran);

        // A capped interval and its continuation: the run of the cap picture, completed after the cap, marks neither
        // (its interval is already published); a run inside the continuation marks the continuation alone.
        let mut inc = Incidents::new(default_settings());
        let mut events = run_motion(
            &mut inc,
            &mut new_id,
            100 * SEC,
            700 * SEC,
            100 * SEC..=760 * SEC,
        );
        let capped = inc.picture_interval().expect("the cap picture's interval");
        assert_eq!(inc.motion_interval(), None, "capped");
        inc.detector_ran(capped, 700 * SEC);
        events.extend(run_motion(
            &mut inc,
            &mut new_id,
            700_050 * MS,
            720 * SEC,
            100 * SEC..=760 * SEC,
        ));
        let marks = |events: &[(Us, IncidentEvent)]| {
            events
                .iter()
                .filter_map(|(_, e)| match e {
                    IncidentEvent::Motion(s) => Some((s.close, s.detector_ran)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(marks(&events), vec![(Some(CloseReason::Split), false)]);
        let mut continued = run_motion(
            &mut inc,
            &mut new_id,
            720_050 * MS,
            730 * SEC,
            100 * SEC..=760 * SEC,
        );
        let continuation = inc.picture_interval().expect("the continuation");
        assert_ne!(continuation, capped);
        inc.detector_ran(continuation, 730 * SEC);
        continued.extend(run_motion(
            &mut inc,
            &mut new_id,
            730_050 * MS,
            770 * SEC,
            100 * SEC..=760 * SEC,
        ));
        assert_eq!(marks(&continued), vec![(Some(CloseReason::Ended), true)]);
    }

    #[test]
    fn motion_and_object_cues_combine_into_one_recording() {
        let mut inc = Incidents::new(IncidentSettings {
            motion_records: true,
            record_classes: RecordClasses::ANY,
            ..default_settings()
        });
        let mut new_id = id_gen();
        let a = track_id(1);
        // Motion from 100 s turns recording on at 102 s; an object at 105 s adds nothing; the object stops wanting
        // recording at once (hold 2 s, last seen at 105 s) but the motion keeps it on until it closes.
        let mut events = run_motion(
            &mut inc,
            &mut new_id,
            100 * SEC,
            104_950 * MS,
            100 * SEC..=110 * SEC,
        );
        events.extend(
            inc.observe(105 * SEC, &[member(a, 1, 105 * SEC, true)], &mut new_id)
                .into_iter()
                .map(|e| (105 * SEC, e)),
        );
        events.extend(
            inc.observe(108 * SEC, &[member(a, 1, 105 * SEC, true)], &mut new_id)
                .into_iter()
                .map(|e| (108 * SEC, e)),
        );
        events.extend(run_motion(
            &mut inc,
            &mut new_id,
            105 * SEC,
            116 * SEC,
            100 * SEC..=110 * SEC,
        ));
        assert_eq!(
            cues(&events),
            vec![
                RecordingCue::Start {
                    at_us: 102 * SEC,
                    from_us: 95 * SEC
                },
                RecordingCue::End {
                    at_us: 113 * SEC,
                    until_us: 120 * SEC
                },
            ]
        );
        // The motion overlapped the object, so it is no incident of its own.
        assert!(
            events
                .iter()
                .any(|(_, e)| matches!(e, IncidentEvent::MotionDropped(_)))
        );
        assert!(
            !events
                .iter()
                .any(|(_, e)| matches!(e, IncidentEvent::Motion(_)))
        );
    }

    #[test]
    fn close_all_ends_a_motion_cue() {
        let mut inc = Incidents::new(IncidentSettings {
            motion_records: true,
            record_classes: RecordClasses::ANY,
            ..default_settings()
        });
        let mut new_id = id_gen();
        let events = run_motion(
            &mut inc,
            &mut new_id,
            100 * SEC,
            105 * SEC,
            100 * SEC..=105 * SEC,
        );
        assert_eq!(
            cues(&events),
            vec![RecordingCue::Start {
                at_us: 102 * SEC,
                from_us: 95 * SEC
            }]
        );
        let closed = inc.close_all(CloseReason::ServerRestart);
        assert!(
            matches!(&closed[0], IncidentEvent::Motion(s) if s.close == Some(CloseReason::ServerRestart))
        );
        assert_eq!(
            closed[1],
            IncidentEvent::Cue(RecordingCue::End {
                at_us: 105 * SEC,
                until_us: 115 * SEC
            })
        );
        assert_eq!(closed.len(), 2);
    }

    #[test]
    fn motion_incidents_say_whether_a_detector_looked() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        // No run at all: the incident says no detector ran.
        let events = run_motion(
            &mut inc,
            &mut new_id,
            100 * SEC,
            110 * SEC,
            100 * SEC..=105 * SEC,
        );
        let first = events.iter().find_map(|(_, e)| match e {
            IncidentEvent::Motion(s) => Some(s.clone()),
            _ => None,
        });
        assert!(!first.expect("published").detector_ran);

        // A picture before the interval belongs to none, so its run is given to none; a run for a picture before the
        // interval does not count; one inside it does.
        assert_eq!(inc.picture_interval(), None);
        let mut events = run_motion(
            &mut inc,
            &mut new_id,
            120 * SEC,
            122 * SEC,
            120 * SEC..=125 * SEC,
        );
        let id = inc.motion_interval().expect("an interval is open");
        inc.detector_ran(id, 119_950 * MS);
        events.extend(run_motion(
            &mut inc,
            &mut new_id,
            122_050 * MS,
            124 * SEC,
            120 * SEC..=125 * SEC,
        ));
        inc.detector_ran(id, 124 * SEC);
        events.extend(run_motion(
            &mut inc,
            &mut new_id,
            124_050 * MS,
            130 * SEC,
            120 * SEC..=125 * SEC,
        ));
        let second = events.iter().find_map(|(_, e)| match e {
            IncidentEvent::Motion(s) => Some(s.clone()),
            _ => None,
        });
        let second = second.expect("published");
        assert_eq!(second.id, id);
        assert!(second.detector_ran);
        assert_eq!(inc.motion_interval(), None);
    }

    #[test]
    fn a_published_motion_incident_keeps_the_id_it_ran_under() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let mut events = run_motion(
            &mut inc,
            &mut new_id,
            100 * SEC,
            101 * SEC,
            100 * SEC..=104 * SEC,
        );
        let id = inc.motion_interval().expect("an interval is open");
        events.extend(run_motion(
            &mut inc,
            &mut new_id,
            101_050 * MS,
            110 * SEC,
            100 * SEC..=104 * SEC,
        ));
        let published: Vec<Uuid> = events
            .iter()
            .filter_map(|(_, e)| match e {
                IncidentEvent::Motion(s) => Some(s.id),
                _ => None,
            })
            .collect();
        assert_eq!(published, vec![id]);
    }

    /// `record_classes` set to `classes`, everything else as [`default_settings`].
    fn recording(classes: &[ClassCode]) -> IncidentSettings {
        IncidentSettings {
            record_classes: RecordClasses::only(classes).unwrap(),
            ..default_settings()
        }
    }

    /// One track seen at every second from `from_s` to `to_s` with the class `class_at` gives for that second, then
    /// nothing until 60 s: every event in order with the run time it came at.
    fn one_track(
        inc: &mut Incidents,
        from_s: Us,
        to_s: Us,
        class_at: impl Fn(Us) -> ClassCode,
    ) -> Vec<(Us, IncidentEvent)> {
        let mut new_id = id_gen();
        let a = track_id(1);
        let mut events = Vec::new();
        for s in from_s..=60 {
            let t = s * SEC;
            let members = if s <= to_s {
                vec![member(a, class_at(s), t, true)]
            } else {
                vec![]
            };
            events.extend(
                inc.observe(t, &members, &mut new_id)
                    .into_iter()
                    .map(|e| (t, e)),
            );
        }
        events
    }

    /// The incident's own events whatever is recorded: opened, then closed with its usual range.
    fn assert_opened_and_closed(events: &[(Us, IncidentEvent)]) {
        let opened = events
            .iter()
            .filter(|(_, e)| matches!(e, IncidentEvent::Opened(_)))
            .count();
        let closed: Vec<&IncidentState> = events
            .iter()
            .filter_map(|(_, e)| match e {
                IncidentEvent::Closed(s) => Some(s),
                _ => None,
            })
            .collect();
        assert_eq!(opened, 1, "{events:?}");
        assert_eq!(closed.len(), 1, "{events:?}");
        assert_eq!(closed[0].start_us, 5 * SEC);
        assert_eq!(closed[0].end_us, Some(30 * SEC));
    }

    /// With a list, an object incident records only when its class or its class's parent is listed; a parent
    /// covers its children, a species only itself, and an empty list records nothing. The incident's events are the
    /// same whether it records or not.
    #[test]
    fn record_classes_records_only_a_listed_class_or_its_parent() {
        const CAT: ClassCode = 302;
        const DOG: ClassCode = 303;
        let recorded = vec![
            RecordingCue::Start {
                at_us: 10 * SEC,
                from_us: 5 * SEC,
            },
            RecordingCue::End {
                at_us: 21 * SEC,
                until_us: 30 * SEC,
            },
        ];
        for (list, class, records) in [
            (vec![sw_geom::PERSON], CAT, false),
            (vec![sw_geom::ANIMAL], CAT, true),
            (vec![sw_geom::PERSON, sw_geom::ANIMAL], DOG, true),
            (vec![CAT], CAT, true),
            (vec![CAT], DOG, false),
            (vec![CAT], sw_geom::ANIMAL, false),
            (vec![], sw_geom::PERSON, false),
            (vec![sw_geom::PERSON], sw_geom::UNKNOWN, false),
        ] {
            let mut inc = Incidents::new(recording(&list));
            let events = one_track(&mut inc, 10, 20, |_| class);
            let want = if records { recorded.clone() } else { vec![] };
            assert_eq!(cues(&events), want, "{list:?} with {class}");
            assert_opened_and_closed(&events);
        }
        // Any (the default) records everything, unknown included, as before.
        let mut inc = Incidents::new(default_settings());
        let events = one_track(&mut inc, 10, 20, |_| sw_geom::UNKNOWN);
        assert_eq!(cues(&events), recorded);
    }

    /// A track first seen as unknown and classed as a person later starts the recording when its class becomes
    /// one the camera records, from the incident's start: the pre-roll it would have had.
    #[test]
    fn a_class_known_later_starts_the_recording_with_the_incident_pre_roll() {
        let mut inc = Incidents::new(recording(&[sw_geom::PERSON]));
        let events = one_track(&mut inc, 10, 20, |s| {
            if s < 13 {
                sw_geom::UNKNOWN
            } else {
                sw_geom::PERSON
            }
        });
        assert_eq!(
            cues(&events),
            vec![
                RecordingCue::Start {
                    at_us: 13 * SEC,
                    from_us: 5 * SEC,
                },
                RecordingCue::End {
                    at_us: 21 * SEC,
                    until_us: 30 * SEC,
                },
            ]
        );
        assert_opened_and_closed(&events);
        // A class that changes to one not listed (a person seen as a cat for a moment) keeps the recording going: the
        // incident still has the listed class.
        let mut inc = Incidents::new(recording(&[sw_geom::PERSON]));
        let events = one_track(&mut inc, 10, 20, |s| {
            if s == 15 { 302 } else { sw_geom::PERSON }
        });
        assert_eq!(cues(&events).len(), 2, "{events:?}");
    }

    /// A new list applies from the next detector run, without closing the incident: a recording the incident no
    /// longer wants ends there with its post-roll, and one it now wants starts with its pre-roll.
    #[test]
    fn a_new_record_classes_applies_at_the_next_run() {
        let mut inc = Incidents::new(default_settings());
        let mut new_id = id_gen();
        let a = track_id(1);
        let mut events = Vec::new();
        for s in 10..=60 {
            let t = s * SEC;
            if s == 15 {
                inc.set_settings(recording(&[sw_geom::VEHICLE]));
            }
            if s == 18 {
                inc.set_settings(recording(&[sw_geom::PERSON]));
            }
            let members = if s <= 20 {
                vec![member(a, sw_geom::PERSON, t, true)]
            } else {
                vec![]
            };
            events.extend(
                inc.observe(t, &members, &mut new_id)
                    .into_iter()
                    .map(|e| (t, e)),
            );
        }
        assert_eq!(
            cues(&events),
            vec![
                RecordingCue::Start {
                    at_us: 10 * SEC,
                    from_us: 5 * SEC,
                },
                RecordingCue::End {
                    at_us: 15 * SEC,
                    until_us: 25 * SEC,
                },
                RecordingCue::Start {
                    at_us: 18 * SEC,
                    from_us: 5 * SEC,
                },
                RecordingCue::End {
                    at_us: 21 * SEC,
                    until_us: 30 * SEC,
                },
            ]
        );
        assert_opened_and_closed(&events);
    }

    /// With no recognised thing recording, plain motion still follows `motion_records`.
    #[test]
    fn an_empty_list_leaves_plain_motion_to_motion_records() {
        let mut inc = Incidents::new(IncidentSettings {
            motion_records: true,
            ..recording(&[])
        });
        let mut new_id = id_gen();
        let grid = empty_grid();
        let mut started = false;
        for step in 0..=100 {
            let t = 10 * SEC + step * 100 * MS;
            for e in inc.picture(t, 1.0, step <= 50, &grid, &mut new_id) {
                started |= matches!(e, IncidentEvent::Cue(RecordingCue::Start { .. }));
            }
        }
        assert!(started);
    }
}
