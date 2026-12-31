//! Synchronous per-camera analysis step and detection core.

use std::collections::VecDeque;

use sw_cadence::{Cadence, FrameOutcome, Schedule, Ticket};
use sw_geom::{CellMask, ClassCode, Polygon, Rect, Us, is_rider};
use sw_incident::{
    CloseReason, IncidentEvent, IncidentSettings, IncidentState, Incidents, Kind, Member,
    PreviewCadence, PreviewPolicy, SnapshotChooser, SnapshotPolicy, snapshot_score,
};
use sw_motion::{
    LeftObjectDetector, LeftObjectKind, LeftObjectParams, Luma, MotionDetector, MotionError,
    MotionFrame, MotionParams, SavedPresentObject, SavedZoneState, WatchedZone, ZoneKey,
    ZoneLeftStats,
};
use sw_track::{
    OneObject,
    report::{EndReason, Op, Report, ReportOut, ReportSettings, TrackState, ZoneRule},
    rider::{RiderSettings, Riders},
    tracker::{Detection, Lifetime, TrackKey, Tracker, TrackerSettings, TrackerUpdate},
};
use uuid::Uuid;

use crate::tiles::{self, Stirs, TilePlacement};

/// The longest gap the epoch, the tracks and the motion background are carried across when its pictures were lost to our
/// own decoder ([`CameraStep::pictures_lost`]): several keyframe intervals of a camera that sends a key every 2 to 4 s,
/// since a refused unit costs every picture up to the next key, and that key can be refused too.
pub const LOST_GAP_US: Us = 10_000_000;

/// Static and initial dynamic configuration for one camera's analysis step.
#[derive(Clone, Debug)]
pub struct CameraConfig {
    /// Zero-based index of this camera within the analysed set (used to stagger steady schedules).
    pub camera_index: usize,
    /// Total number of analysed cameras (used to stagger steady schedules).
    pub cameras: usize,
    /// Detector scheduling policy for this camera.
    pub schedule: Schedule,
    /// Picture width divided by height, used for aspect-scaled distance and movement thresholds.
    pub aspect: f32,
    /// Motion detector parameters.
    pub motion: MotionParams,
    /// 80×45 motion exclusion mask, from [`sw_motion::build_mask`].
    pub motion_mask: CellMask,
    /// Polygons with `applies_to = motion_and_detection` that filter detections by bottom-centre.
    pub detection_masks: Vec<Polygon>,
    /// Initial polygon zone rules for track labelling.
    pub zones: Vec<ZoneRule>,
    /// Native-resolution tiles looked at besides the full picture in each detector run, 0 to
    /// [`crate::tiles::MAX_TILES`]; 0 looks at the full picture alone and asks the decoder for nothing more. Tiles need
    /// pictures larger than the analysis picture, so the camera's main stream.
    pub tiles: u8,
    /// Multi-object tracker settings.
    pub tracker: TrackerSettings,
    /// The rider rule: a person on a bicycle or a motorcycle as one track.
    pub riders: RiderSettings,
    /// Track reporting settings.
    pub report: ReportSettings,
    /// Incident grouping and recording-cue settings.
    pub incidents: IncidentSettings,
    /// Snapshot selection policy for open object incidents.
    pub snapshot: SnapshotPolicy,
    /// Preview strip cadence policy; `None` stores no preview pictures at all.
    pub preview: Option<PreviewPolicy>,
    /// Watched zones configured with `left_objects = true`.
    pub left_zones: Vec<WatchedZone>,
    /// Left-object detection parameters (constants in live analysis; overridable in replay with `--left`).
    pub left_params: LeftObjectParams,
    /// Previously persisted watched-zone states loaded at startup (restored when their config hash matches).
    pub saved_left_states: Vec<sw_analysis_store::LeftZoneStateRow>,
}

/// Cadence and tracker joined as the prototype's `Scheduler` joined them; public so the ported
/// prototype's scheduler tests can drive it directly.
pub struct DetectCore {
    cadence: Cadence,
    tracker: Tracker,
    riders: Riders,
    one: OneObject,
    last_completed_us: Option<Us>,
}

impl DetectCore {
    /// Builds a detection core pairing a cadence and tracker for `schedule`.
    pub fn new(
        schedule: Schedule,
        camera: usize,
        cameras: usize,
        tracker: TrackerSettings,
    ) -> DetectCore {
        let lifetime = if schedule.gate_lifetime() {
            Lifetime::Gate
        } else {
            Lifetime::Steady
        };
        DetectCore {
            cadence: Cadence::new(schedule, camera, cameras),
            tracker: Tracker::new(lifetime, tracker),
            riders: Riders::new(RiderSettings::default(), 16.0 / 9.0),
            one: OneObject::default(),
            last_completed_us: None,
        }
    }

    /// Advances the cadence by one picture at `at_us` with motion `regions`.
    ///
    /// Resets the tracker before querying `busy_class` whenever `at_us` starts a new epoch.
    pub fn frame(&mut self, at_us: Us, regions: &[Rect]) -> FrameOutcome {
        if self.cadence.starts_epoch(at_us) {
            self.tracker.reset();
            self.riders.reset();
            self.one.reset();
            self.last_completed_us = None;
        }
        let busy_class = self.tracker.busy_class(at_us);
        self.cadence.set_boost(self.tracker.look_every(at_us));
        self.cadence.frame(at_us, regions, busy_class)
    }

    /// The pictures missing before the next one were lost, not left unsent: it continues the epoch across a gap of at
    /// most `limit_us` ([`Cadence::bridge_gap`]), and the tracker's own rules decide which tracks last.
    pub fn bridge_gap(&mut self, limit_us: Us) {
        self.cadence.bridge_gap(limit_us);
    }

    /// Replays the ticket's motion history, updates the tracker, and feeds the cadence.
    ///
    /// Returns `None` without mutating state when `ticket.epoch` does not match the current epoch
    /// or when `ticket.at_us` is at or before the last ticket completed in this epoch (within one
    /// epoch every later ticket carries a strictly later `at_us`, merged tickets included, so no
    /// valid ticket is rejected).
    pub fn complete(
        &mut self,
        ticket: &Ticket,
        mut detections: Vec<Detection>,
    ) -> Option<TrackerUpdate> {
        if self.cadence.epoch() != ticket.epoch
            || self
                .last_completed_us
                .is_some_and(|last| ticket.at_us <= last)
        {
            return None;
        }
        self.last_completed_us = Some(ticket.at_us);
        for (at_us, regions) in &ticket.history {
            self.tracker.pixel_motion(*at_us, regions);
        }
        self.tracker.set_pace(ticket.pace_us);
        self.tracker.set_moving(&ticket.regions);
        self.riders.set_pace(ticket.pace_us);
        // What the detector calls an animal and a car in one box is one object.
        let places = self.tracker.places(ticket.at_us);
        for key in self.one.settle(&places, &mut detections) {
            self.tracker.turn_to_animal(key);
        }
        let update = self
            .tracker
            .update(ticket.at_us, detections, ticket.refresh);
        let followup_needed = self
            .tracker
            .followup_needed(ticket.in_burst(), ticket.at_us);
        self.cadence.complete(ticket, followup_needed);
        Some(update)
    }

    /// Confirmed tracks at `at_us`: buffered motion up to `at_us + 1 µs` applied and parking
    /// settled. Returns empty when `at_us` would start a new epoch.
    pub fn confirmed_at(&mut self, at_us: Us) -> Vec<(TrackKey, Rect)> {
        if self.cadence.starts_epoch(at_us) {
            return Vec::new();
        }
        let limit = i128::from(at_us) + 1;
        for (time, regions) in self.cadence.pending_history() {
            if i128::from(*time) <= limit {
                self.tracker.pixel_motion(*time, regions);
            }
        }
        self.tracker.settle(at_us);
        self.tracker.confirmed_at(at_us)
    }

    /// Replaces the rider rule: its settings, and the picture's width over its height.
    pub fn set_riders(&mut self, settings: RiderSettings, aspect: f32) {
        self.riders.configure(settings, aspect);
    }

    /// Makes one object of each person riding a two-wheeler in a run's update, for the report ([`Riders::pair`]).
    /// `sent` says whether the report has sent a track for a key. The report's keys stand for the tracker tracks behind
    /// them in the three functions below.
    pub fn pair_riders(
        &mut self,
        update: TrackerUpdate,
        sent: impl Fn(TrackKey) -> bool,
    ) -> TrackerUpdate {
        self.riders.pair(update, sent)
    }

    /// The class of the two-wheeler under the rider known by `key` ([`Riders::wheels_of`]).
    pub fn wheels_of(&self, key: TrackKey) -> Option<ClassCode> {
        self.riders.wheels_of(key)
    }

    /// Marks the tracker's still tracks for its still gate and hold ([`Tracker::mark_still`]).
    pub fn mark_still(&mut self, still: &[(TrackKey, Rect)]) {
        let still: Vec<(TrackKey, Rect)> = still
            .iter()
            .flat_map(|&(key, rect)| {
                let members = self.riders.members(key);
                members.into_iter().map(move |k| (k, rect))
            })
            .collect();
        self.tracker.mark_still(&still);
    }

    /// Marks the tracker tracks behind `keys` as known ([`Tracker::mark_known`]), but for those that may yet be a rider's.
    pub fn mark_known(&mut self, keys: &[TrackKey]) {
        let known: Vec<TrackKey> = keys
            .iter()
            .flat_map(|&key| self.riders.members(key))
            .filter(|&key| !self.riders.judging(key))
            .collect();
        self.tracker.mark_known(&known);
    }

    /// The tracks, by the report's keys, only the still hold keeps at `at_us` ([`Tracker::waiting`]).
    pub fn waiting(&self, at_us: Us) -> Vec<TrackKey> {
        self.riders.waiting(&self.tracker.waiting(at_us))
    }

    /// Lets the tracker tracks behind `keys` go without an end ([`Tracker::release`]).
    pub fn release(&mut self, keys: &[TrackKey]) {
        self.tracker.release(&self.riders.release(keys));
    }

    /// Resets the tracker and cadence: every track ends, and the next picture starts a new epoch.
    pub fn reset(&mut self) {
        self.tracker.reset();
        self.riders.reset();
        self.one.reset();
        self.cadence.reset();
        self.last_completed_us = None;
    }

    /// Records a wake hint from a camera-side event at `at_us` arriving at `now_us`, returning
    /// `false` without applying it if already past the boost window.
    pub fn hint(&mut self, at_us: Us, now_us: Us) -> bool {
        self.cadence.hint(at_us, now_us)
    }

    /// Keeps at least `interval_us` between the camera's detector runs from the next picture on ([`Cadence::set_pace`]).
    /// The tracker and the report learn of it with each run, by its ticket: one under way was asked for at the old pace.
    pub fn set_pace(&mut self, interval_us: Us) {
        self.cadence.set_pace(interval_us);
    }

    fn starts_epoch(&self, at_us: Us) -> bool {
        self.cadence.starts_epoch(at_us)
    }

    fn epoch(&self) -> u64 {
        self.cadence.epoch()
    }

    fn discarded(&mut self, ticket: &Ticket) {
        self.cadence.discarded(ticket);
    }
}

/// Request to capture and store a snapshot image for an open object incident, or for a running motion interval.
#[derive(Clone, Debug, PartialEq)]
pub struct SnapshotAsk {
    /// Identifier of the open object incident, or of the motion interval ([`Incidents::motion_interval`]), requesting
    /// the snapshot.
    pub incident: Uuid,
    /// Picture timestamp of the analysed picture, in microseconds.
    pub at_us: Us,
    /// Boxes of every incident member measured at this run, in the tracker's report order; empty for motion.
    pub boxes: Vec<SnapshotBox>,
    /// For a motion interval's snapshot, the bounding box of the picture's motion regions, which frames its subject
    /// crop in place of member boxes; `None` for an object incident's.
    pub motion: Option<Rect>,
    /// For a `left_object` or `object_removed` incident's snapshot, the blob's region framing its subject crop.
    pub region: Option<Rect>,
}

/// One incident member's box at a snapshot's detector run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SnapshotBox {
    /// The member's track.
    pub track: Uuid,
    /// Its class.
    pub class: ClassCode,
    /// Its measured box.
    pub rect: Rect,
    /// Whether the member counted as active at this run (confirmed, moved, not stationary).
    pub active: bool,
}

/// Outputs produced by a detector run, stall tick, epoch reset, or explicit end.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StepOut {
    /// Track live-lane operations, lifecycle transitions, and stored samples.
    pub report: ReportOut,
    /// Incident lifecycle events and recording cues.
    pub incidents: Vec<IncidentEvent>,
    /// Snapshot capture request if the open object incident wants this picture.
    pub snapshot: Option<SnapshotAsk>,
    /// Additional snapshot capture requests on the same picture (for `left_object` and `object_removed` incidents).
    pub extra_snapshots: Vec<SnapshotAsk>,
    /// Updated persisted watched-zone states to write when due (event, object end, every 5 min, or shutdown).
    pub left_states: Option<Vec<sw_analysis_store::LeftZoneStateRow>>,
}

/// Outputs produced by feeding one decoded picture into [`CameraStep::picture`].
#[derive(Clone, Debug, PartialEq)]
pub struct PictureOut {
    /// Motion detection output for this picture.
    pub motion: MotionFrame,
    /// Detector ticket scheduled for this picture, if any.
    pub ticket: Option<Ticket>,
    /// The picture would have had a ticket, but the detector is behind and the cameras are slowed down
    /// ([`CameraStep::set_pace`]).
    pub held: bool,
    /// Whether a preview picture should be captured from this frame.
    pub preview_due: bool,
    /// Tracks ended by a new epoch, and incident events from this picture.
    pub step: StepOut,
}

/// Detector tickets whose motion interval a camera step remembers at most: far more than are ever in flight (one
/// pending and one in detection per camera), so only a ticket never answered at all is let go.
const TICKET_INTERVALS: usize = 32;

/// A tracked person or animal no longer than this in either direction, as a share of the picture's width (64 pixels of
/// the 640-wide analysis picture), is small enough to be looked at in a native tile; a larger one the full picture shows
/// well.
const SMALL_TRACK: f32 = 0.1;

/// Periodic persistence interval for watched-zone left-object state (5 minutes).
const LEFT_STATE_SAVE_EVERY_US: Us = 300_000_000;

/// Binary format version for persisted [`SavedZoneState`] blobs in `left_object_zones.state`.
/// Version 2 omits the stored rectangle and derives object bounds strictly from `cells`.
/// Legacy version 1 blobs are still decoded with their stored rectangle ignored.
const LEFT_STATE_BLOB_VERSION: u8 = 2;

const LEFT_GRID_CELLS: usize = 80 * 45;

struct DecodedZoneState {
    state: SavedZoneState,
    rejected_objects: u64,
}

fn encode_left_zone_state(state: &SavedZoneState) -> Vec<u8> {
    let mut out =
        Vec::with_capacity(1 + 4 + 4 + state.reference.len() * 6 + 4 + state.present.len() * 48);
    out.push(LEFT_STATE_BLOB_VERSION);
    out.extend_from_slice(&state.ref_pic_mean.to_le_bytes());
    out.extend_from_slice(&(state.reference.len() as u32).to_le_bytes());
    for &(idx, luma) in &state.reference {
        out.extend_from_slice(&idx.to_le_bytes());
        out.extend_from_slice(&luma.to_le_bytes());
    }
    out.extend_from_slice(&(state.present.len() as u32).to_le_bytes());
    for obj in &state.present {
        out.extend_from_slice(&obj.created_us.to_le_bytes());
        out.push(u8::from(obj.uncertain));
        let n = obj
            .cells
            .len()
            .min(obj.before_patch.len())
            .min(obj.object_luma.len());
        out.extend_from_slice(&(n as u32).to_le_bytes());
        for i in 0..n {
            out.extend_from_slice(&obj.cells[i].to_le_bytes());
            out.extend_from_slice(&obj.before_patch[i].to_le_bytes());
            out.extend_from_slice(&obj.object_luma[i].to_le_bytes());
        }
    }
    out
}

fn decode_left_zone_state(zone: ZoneKey, data: &[u8]) -> Option<DecodedZoneState> {
    let mut pos = 0_usize;
    let take = |pos: &mut usize, n: usize| -> Option<&[u8]> {
        let end = pos.checked_add(n)?;
        let slice = data.get(*pos..end)?;
        *pos = end;
        Some(slice)
    };
    let read_u8 = |pos: &mut usize| -> Option<u8> { Some(take(pos, 1)?[0]) };
    let read_u16 = |pos: &mut usize| -> Option<u16> {
        Some(u16::from_le_bytes(take(pos, 2)?.try_into().ok()?))
    };
    let read_u32 = |pos: &mut usize| -> Option<u32> {
        Some(u32::from_le_bytes(take(pos, 4)?.try_into().ok()?))
    };
    let read_i64 = |pos: &mut usize| -> Option<i64> {
        Some(i64::from_le_bytes(take(pos, 8)?.try_into().ok()?))
    };
    let read_raw_f32 = |pos: &mut usize| -> Option<f32> {
        Some(f32::from_le_bytes(take(pos, 4)?.try_into().ok()?))
    };
    let read_f32 = |pos: &mut usize| -> Option<f32> {
        let v = read_raw_f32(pos)?;
        v.is_finite().then_some(v)
    };

    let version = read_u8(&mut pos)?;
    if version != 1 && version != LEFT_STATE_BLOB_VERSION {
        return None;
    }
    let ref_pic_mean = read_f32(&mut pos)?;
    let ref_len = usize::try_from(read_u32(&mut pos)?).ok()?;
    if ref_len > LEFT_GRID_CELLS {
        return None;
    }
    let mut reference = Vec::with_capacity(ref_len);
    for _ in 0..ref_len {
        let idx = read_u16(&mut pos)?;
        if usize::from(idx) >= LEFT_GRID_CELLS {
            return None;
        }
        let luma = read_f32(&mut pos)?;
        reference.push((idx, luma));
    }
    let present_len = usize::try_from(read_u32(&mut pos)?).ok()?;
    if present_len > sw_motion::MAX_PRESENT_PER_ZONE {
        return None;
    }
    let mut present = Vec::with_capacity(present_len);
    let mut owned = [false; LEFT_GRID_CELLS];
    let mut seen_in_obj = [false; LEFT_GRID_CELLS];
    let mut rejected_objects = 0u64;
    for _ in 0..present_len {
        let created_us = read_i64(&mut pos)?;
        let uncertain = match read_u8(&mut pos)? {
            0 => false,
            1 => true,
            _ => return None,
        };
        if version == 1 {
            // Legacy v1 stored a 16-byte rectangle; skip and ignore it (bounds derive from `cells`).
            let _ = take(&mut pos, 16)?;
        }
        let cell_len = usize::try_from(read_u32(&mut pos)?).ok()?;
        if cell_len > LEFT_GRID_CELLS {
            return None;
        }
        let mut cells = Vec::with_capacity(cell_len);
        let mut before_patch = Vec::with_capacity(cell_len);
        let mut object_luma = Vec::with_capacity(cell_len);
        let mut valid_obj = cell_len > 0;
        for _ in 0..cell_len {
            let idx = read_u16(&mut pos)?;
            let before = read_raw_f32(&mut pos)?;
            let luma = read_raw_f32(&mut pos)?;
            let i = usize::from(idx);
            if i >= LEFT_GRID_CELLS
                || !before.is_finite()
                || !luma.is_finite()
                || seen_in_obj[i]
                || owned[i]
            {
                valid_obj = false;
            } else {
                seen_in_obj[i] = true;
            }
            cells.push(idx);
            before_patch.push(before);
            object_luma.push(luma);
        }
        for &idx in &cells {
            let i = usize::from(idx);
            if i < LEFT_GRID_CELLS {
                seen_in_obj[i] = false;
            }
        }
        if !valid_obj {
            rejected_objects = rejected_objects.saturating_add(1);
            continue;
        }
        for &idx in &cells {
            owned[usize::from(idx)] = true;
        }
        present.push(SavedPresentObject {
            cells,
            before_patch,
            object_luma,
            uncertain,
            created_us,
        });
    }
    if pos != data.len() {
        return None;
    }
    Some(DecodedZoneState {
        state: SavedZoneState {
            zone,
            reference,
            ref_pic_mean,
            present,
        },
        rejected_objects,
    })
}

fn close_reason(reason: EndReason) -> CloseReason {
    match reason {
        EndReason::Stalled => CloseReason::Stalled,
        EndReason::SettingsChanged => CloseReason::SettingsChanged,
        EndReason::AnalysisFailed => CloseReason::AnalysisFailed,
        EndReason::ServerRestart => CloseReason::ServerRestart,
        EndReason::Lost | EndReason::Expired | EndReason::SourceReset => CloseReason::Ended,
    }
}

/// How the incident grouping sees a sent track at a detector run: it counts as active when it
/// is confirmed, has moved, is not stationary and has not ended; [`Incidents::observe`] applies the hold on `last_us`.
/// `seen`: the classes the detector gave its samples at this run ([`Report::seen`]), for the recording rule.
pub fn member(track: &TrackState, seen: &[ClassCode]) -> Member {
    Member {
        id: track.id,
        class: track.class,
        last_us: track.last_us,
        active: track.confirmed_us.is_some()
            && track.moved_us.is_some()
            && track.stationary_since_us.is_none()
            && track.end.is_none(),
        zones: track.zones.iter().map(|&(zone_id, _)| zone_id).collect(),
        seen: seen.to_vec(),
    }
}

/// Synchronous per-camera analysis state combining motion, cadence, tracking, reporting,
/// incidents, snapshot selection, and preview cadence.
pub struct CameraStep {
    motion: MotionDetector,
    left: LeftObjectDetector,
    left_zones: Vec<WatchedZone>,
    last_left_save_us: Option<Us>,
    detection_masks: Vec<Polygon>,
    core: DetectCore,
    report: Report,
    incidents: Incidents,
    snapshot_policy: SnapshotPolicy,
    snapshot_chooser: Option<(Uuid, SnapshotChooser)>,
    /// The running motion interval's snapshot chooser, by the same rule as an object incident's, fed the motion
    /// score, and how many of its asks are not lost (made, less those the sink reported lost).
    motion_chooser: Option<(Uuid, SnapshotChooser, u32)>,
    /// The motion interval each issued detector ticket's picture belongs to (`None`: none was open), by the ticket's
    /// picture time, oldest first: a run's result counts for that interval alone. Pruned as tickets
    /// complete or are discarded, cleared at a new epoch, and bounded by [`TICKET_INTERVALS`].
    ticket_intervals: VecDeque<(Us, Option<Uuid>)>,
    /// The picture times of completed detector runs whose pictures belonged to no motion interval while none has
    /// opened since: the clutter filter may open one later that starts before them, and they
    /// count for it. Cleared when one opens and at a new epoch, and bounded by [`TICKET_INTERVALS`].
    early_runs: Vec<Us>,
    preview: PreviewCadence,
    last_picture_us: Option<Us>,
    /// See [`CameraStep::pictures_lost`]; taken by the next picture.
    pictures_lost: bool,
    stalled: bool,
    /// The incident settings in force, for the unfiltered grouping.
    incident_settings: IncidentSettings,
    /// The incident grouping run again on the unfiltered motion: whenever the clutter filter is on, for the
    /// recording cues, and for the replay's count ([`CameraStep::count_unfiltered_motion`]).
    unfiltered: Option<Box<Unfiltered>>,
    /// See [`CameraConfig::tiles`].
    tiles: u8,
    /// Where the picture changed a little of late, for the tiles a run has to spare; kept only with `tiles`.
    stirs: Stirs,
    /// See [`CameraConfig::aspect`].
    aspect: f32,
}

/// The incidents the step would make with the clutter filter off: a second [`Incidents`] fed every call the step's own
/// is fed, but with a picture's motion regions in place of the filter's subjects. Object incidents are the same in
/// both (the filter changes nothing the detector or the tracks see), so its recording cues are exactly those that
/// motion recording sends with the filter off, and they replace the step's own: recording follows the raw motion
/// whatever the filter keeps, and the filter decides only which plain motion intervals are published. Its other events
/// go nowhere; when counting, the activity start of each motion incident it publishes is kept, until taken.
struct Unfiltered {
    incidents: Incidents,
    /// Its own incident ids, so it never draws from the caller's.
    next_id: u128,
    /// The starts of the motion incidents it published, while counting.
    starts: Option<Vec<Us>>,
}

impl Unfiltered {
    fn new(settings: IncidentSettings) -> Unfiltered {
        Unfiltered {
            incidents: Incidents::new(settings),
            next_id: 0,
            starts: None,
        }
    }

    /// Its recording cues among `events`, keeping the start of each motion incident while counting.
    fn keep(&mut self, events: Vec<IncidentEvent>) -> Vec<IncidentEvent> {
        let mut cues = Vec::new();
        for event in events {
            match event {
                IncidentEvent::Cue(_) => cues.push(event),
                IncidentEvent::Motion(incident) => {
                    if let Some(starts) = self.starts.as_mut() {
                        starts.push(incident.activity_start_us);
                    }
                }
                _ => {}
            }
        }
        cues
    }

    fn picture(
        &mut self,
        at_us: Us,
        score: f32,
        has_regions: bool,
        grid: &CellMask,
    ) -> Vec<IncidentEvent> {
        let mut next = self.next_id;
        let mut new_id = || {
            next = next.wrapping_add(1);
            Uuid::from_u128(next)
        };
        let events = self
            .incidents
            .picture(at_us, score, has_regions, grid, &mut new_id);
        self.next_id = next;
        self.keep(events)
    }

    fn observe(&mut self, at_us: Us, members: &[Member]) -> Vec<IncidentEvent> {
        let mut next = self.next_id;
        let mut new_id = || {
            next = next.wrapping_add(1);
            Uuid::from_u128(next)
        };
        let events = self.incidents.observe(at_us, members, &mut new_id);
        self.next_id = next;
        self.keep(events)
    }
}

/// The step's own incident `events` with their recording cues replaced by the unfiltered grouping's `raw` ones, when
/// it runs one.
fn raw_cues(mut events: Vec<IncidentEvent>, raw: Option<Vec<IncidentEvent>>) -> Vec<IncidentEvent> {
    if let Some(raw) = raw {
        events.retain(|e| !matches!(e, IncidentEvent::Cue(_)));
        events.extend(raw);
    }
    events
}

impl CameraStep {
    /// Builds a per-camera analysis step after validating motion parameters and the 80×45 mask.
    pub fn new(config: CameraConfig) -> Result<CameraStep, MotionError> {
        let mut motion = MotionDetector::new(config.motion)?;
        motion.set_mask(config.motion_mask.clone())?;
        let mut left = LeftObjectDetector::new(
            config.left_params,
            config.left_zones.clone(),
            config.motion_mask.clone(),
        )?;
        if !config.saved_left_states.is_empty() {
            for z in &config.left_zones {
                let zone_id = Uuid::from_bytes(z.id).to_string();
                if let Some(row) = config.saved_left_states.iter().find(|r| r.zone == zone_id)
                    && let Some(decoded) = decode_left_zone_state(z.id, &row.state)
                {
                    left.record_rejected_saved_objects(decoded.rejected_objects);
                    let _ = left.restore_state(&decoded.state);
                }
            }
            let _ = left.take_state_dirty();
        }
        let mut core = DetectCore::new(
            config.schedule,
            config.camera_index,
            config.cameras,
            config.tracker,
        );
        core.set_riders(config.riders, config.aspect);
        let report = Report::new(config.report, config.aspect, config.zones);
        let incident_settings = config.incidents;
        let incidents = Incidents::new(incident_settings);
        let unfiltered = (config.motion.clutter != sw_motion::Clutter::Off)
            .then(|| Box::new(Unfiltered::new(incident_settings)));
        let preview = PreviewCadence::new(config.preview);
        Ok(CameraStep {
            motion,
            left,
            left_zones: config.left_zones,
            last_left_save_us: None,
            detection_masks: config.detection_masks,
            core,
            report,
            incidents,
            snapshot_policy: config.snapshot,
            snapshot_chooser: None,
            motion_chooser: None,
            ticket_intervals: VecDeque::new(),
            early_runs: Vec::new(),
            preview,
            last_picture_us: None,
            pictures_lost: false,
            stalled: false,
            incident_settings,
            unfiltered,
            tiles: config.tiles,
            stirs: Stirs::default(),
            aspect: config.aspect,
        })
    }

    /// From now on, also counts the plain motion incidents of the unfiltered motion (every picture with motion regions,
    /// as with the clutter filter off), grouped beside the real ones: the replay's comparison of the filter on and off
    /// over the same footage. Call it before the first picture: the unfiltered grouping starts empty (with the
    /// filter on, the step already runs it, for the recording cues). The counted incidents are taken with
    /// [`CameraStep::take_unfiltered_motion`]. Object incidents are the same in both, since the filter changes nothing
    /// the detector or the tracks see, so the count is what the step would publish with the filter off.
    pub fn count_unfiltered_motion(&mut self) {
        let settings = self.incident_settings;
        let unfiltered = self
            .unfiltered
            .get_or_insert_with(|| Box::new(Unfiltered::new(settings)));
        unfiltered.starts.get_or_insert_with(Vec::new);
    }

    /// The activity start of each plain motion incident the unfiltered grouping published since the last call
    /// (none unless [`CameraStep::count_unfiltered_motion`] was called).
    pub fn take_unfiltered_motion(&mut self) -> Vec<Us> {
        self.unfiltered
            .as_mut()
            .and_then(|u| u.starts.as_mut())
            .map(std::mem::take)
            .unwrap_or_default()
    }

    /// Says that the pictures missing between the last one and the next were sent by the camera and lost to our own
    /// decoder. The next picture then continues the epoch, the tracks and the motion background across a gap of at most
    /// [`LOST_GAP_US`], as if the detector had missed the objects for that long. It holds for one picture, one that
    /// fails included; over the limit, or when time goes backwards, that picture resets as any other.
    pub fn pictures_lost(&mut self) {
        self.pictures_lost = true;
    }

    /// The motion model's [`MotionDetector::reference`], for the tests to see whether its background was kept.
    #[cfg(test)]
    pub(crate) fn motion_reference(&self) -> u64 {
        self.motion.reference()
    }

    /// Processes every decoded picture at `at_us` with its 8-bit luma plane.
    ///
    /// A picture whose `at_us` equals the previous picture's never reaches `DetectCore::frame`
    /// (so never `Cadence::frame`), returns the cached motion frame, and yields no ticket, even
    /// after [`CameraStep::stall`] or [`CameraStep::end`]; the new epoch starts at the next
    /// picture with a different timestamp. When a picture starts a new epoch, all reported tracks
    /// are ended with [`EndReason::SourceReset`] at the previous picture's time (or `at_us` if no
    /// previous picture existed) before the tracker resets, and the preview cadence resets.
    pub fn picture(
        &mut self,
        at_us: Us,
        luma: Luma<'_>,
        new_id: &mut dyn FnMut() -> Uuid,
    ) -> Result<PictureOut, MotionError> {
        // Taken before anything that can fail: a picture that fails takes the word with it.
        let lost = std::mem::take(&mut self.pictures_lost);
        if lost {
            self.motion.bridge_gap(LOST_GAP_US);
        }
        let motion = self.motion.update(at_us, luma)?;
        let prev_picture_us = self.last_picture_us;
        let duplicate = prev_picture_us == Some(at_us);

        let mut report_out = ReportOut::default();
        let (ticket, held) = if duplicate {
            (None, false)
        } else {
            if lost {
                self.core.bridge_gap(LOST_GAP_US);
            }
            if self.core.starts_epoch(at_us) {
                let end_at = prev_picture_us.unwrap_or(at_us);
                report_out = self.report.end_all(end_at, EndReason::SourceReset);
                self.stirs.clear();
            }
            // The vacated rule of a still track reads where the picture differs from the motion background.
            if self.report.watches_motion() {
                self.report.motion(
                    at_us,
                    self.motion.foreground(),
                    self.motion.slight(),
                    self.motion.mask(),
                    self.motion.reference(),
                );
            }
            if self.tiles > 0 {
                self.stirs
                    .saw(at_us, self.motion.slight(), self.motion.reference());
            }
            let outcome = self.core.frame(at_us, &motion.regions);
            if outcome.new_epoch {
                self.preview.reset();
                self.ticket_intervals.clear();
                self.early_runs.clear();
            }
            self.stalled = false;
            (outcome.ticket, outcome.held)
        };

        self.last_picture_us = Some(at_us);

        let has_regions = !motion.regions.is_empty();
        let raw = self
            .unfiltered
            .as_mut()
            .map(|u| u.picture(at_us, motion.score, has_regions, &motion.grid));
        // Plain motion is what the clutter filter keeps (the regions themselves with the filter off), from when its
        // subject was first seen, or from the start of the unfiltered motion interval it belongs to (which may
        // have bridged a gap the filter's own sighting did not, such as the subject passing behind a post). An
        // unfiltered interval that started more than a motion gap before the filter first saw the subject was started
        // by other motion (foliage swaying all along), and the subject starts where the filter saw it.
        let raw_start = self
            .unfiltered
            .as_ref()
            .and_then(|u| u.incidents.motion_started());
        let back = self.incident_settings.motion_gap_us.max(0);
        let since = motion.subjects_since.map(|first| match raw_start {
            Some(raw) if raw >= first.saturating_sub(back) => raw.min(first),
            _ => first,
        });
        let open_before = self.incidents.motion_interval();
        let incidents =
            self.incidents
                .picture_since(at_us, motion.score, since, &motion.grid, new_id);
        // A motion interval that opened now counts the detector runs of pictures it starts before.
        if let Some(open) = self.incidents.motion_interval()
            && open_before != Some(open)
        {
            for t in self.early_runs.drain(..) {
                self.incidents.detector_ran(open, t);
            }
        }
        let mut incidents = raw_cues(incidents, raw);
        let mut extra_snapshots = Vec::new();
        let mut left_states = None;
        if !duplicate && self.left.has_zones() {
            let track_boxes: Vec<Rect> = self
                .report
                .live()
                .into_iter()
                .map(|t| t.last_rect)
                .collect();
            let left_events = self.left.step(
                at_us,
                self.motion.means(),
                &self.motion.foreground(),
                &track_boxes,
            )?;
            let pre_roll = self.incident_settings.pre_roll_us.max(0);
            let post_roll = self.incident_settings.post_roll_us.max(0);
            for ev in left_events {
                let incident = new_id();
                let kind = match ev.kind {
                    LeftObjectKind::LeftObject => Kind::LeftObject,
                    LeftObjectKind::ObjectRemoved => Kind::ObjectRemoved,
                };
                incidents.push(IncidentEvent::LeftObject(IncidentState {
                    id: incident,
                    kind,
                    start_us: ev.appeared_us.saturating_sub(pre_roll),
                    end_us: Some(ev.at_us.saturating_add(post_roll)),
                    activity_start_us: ev.appeared_us,
                    activity_end_us: ev.at_us,
                    tracks: Vec::new(),
                    classes: Vec::new(),
                    zones: vec![Uuid::from_bytes(ev.zone)],
                    entered: Vec::new(),
                    turned: Vec::new(),
                    snapshot: None,
                    motion_peak: None,
                    motion_grid: None,
                    detector_ran: false,
                    close: Some(CloseReason::Ended),
                    region: Some(ev.region),
                    with_person: Some(ev.with_person),
                }));
                extra_snapshots.push(SnapshotAsk {
                    incident,
                    at_us: ev.at_us,
                    boxes: Vec::new(),
                    motion: None,
                    region: Some(ev.region),
                });
            }
            let dirty = self.left.take_state_dirty();
            let periodic = self
                .last_left_save_us
                .is_some_and(|last| at_us.saturating_sub(last) >= LEFT_STATE_SAVE_EVERY_US);
            if self.last_left_save_us.is_none() {
                self.last_left_save_us = Some(at_us);
            }
            if dirty || periodic {
                left_states = Some(self.snapshot_left_states(at_us));
                self.last_left_save_us = Some(at_us);
            }
        }
        if let Some(ticket) = &ticket {
            if self.ticket_intervals.len() >= TICKET_INTERVALS {
                self.ticket_intervals.pop_front();
            }
            self.ticket_intervals
                .push_back((ticket.at_us, self.incidents.picture_interval()));
        }
        self.sync_snapshot_chooser();
        let snapshot = self.maybe_motion_snapshot(at_us, &motion);

        let busy = has_regions || self.incidents.any_active(at_us);
        let preview_due = self.preview.due(at_us, busy);

        Ok(PictureOut {
            motion,
            ticket,
            held,
            preview_due,
            step: StepOut {
                report: report_out,
                incidents,
                snapshot,
                extra_snapshots,
                left_states,
            },
        })
    }

    /// Keeps at least `interval_us` between the camera's detector runs from the next picture on, for a detector that
    /// can't keep up with every camera ([`sw_cadence::Pace`]). Tracks, incidents and motion carry on.
    pub fn set_pace(&mut self, interval_us: Us) {
        self.core.set_pace(interval_us);
    }

    /// Processes a finished detector run for `ticket` with class-mapped `(rect, confidence, class)`
    /// detections.
    ///
    /// Returns [`StepOut::default`] without mutating state when `ticket` belongs to a stale epoch
    /// or has `at_us` at or before the last ticket completed in the current epoch (so completing
    /// any ticket more than once, or out of order within an epoch, is a no-op).
    pub fn detections(
        &mut self,
        ticket: &Ticket,
        detections: Vec<(Rect, f32, ClassCode)>,
        new_id: &mut dyn FnMut() -> Uuid,
    ) -> StepOut {
        let tracker_dets: Vec<Detection> = detections
            .into_iter()
            .filter(|(rect, _, _)| {
                let bc = rect.bottom_centre();
                !self.detection_masks.iter().any(|poly| poly.contains(bc))
            })
            .map(|(rect, confidence, class)| Detection {
                rect,
                confidence,
                class,
            })
            .collect();

        let interval = self.take_ticket_interval(ticket);
        let animals: Vec<Detection> = tracker_dets
            .iter()
            .filter(|d| sw_geom::parent(d.class) == sw_geom::ANIMAL)
            .copied()
            .collect();
        let Some(update) = self.core.complete(ticket, tracker_dets) else {
            return StepOut::default();
        };

        // The detector looked at this picture: the motion interval it belonged to when the ticket was issued is not
        // "detector not running" (none, if that interval has closed since). A picture that belonged to none counts for
        // the interval open now, or for the next to open, if it starts before the picture (the clutter filter opens an
        // interval only once it is sure of the subject, from when the subject was first seen).
        match interval {
            Some(Some(interval)) => self.incidents.detector_ran(interval, ticket.at_us),
            Some(None) => match self.incidents.motion_interval() {
                Some(open) => self.incidents.detector_ran(open, ticket.at_us),
                None => {
                    if self.early_runs.len() >= TICKET_INTERVALS {
                        self.early_runs.remove(0);
                    }
                    self.early_runs.push(ticket.at_us);
                }
            },
            None => {}
        }
        // A person riding a two-wheeler is one object from here on.
        let update = self
            .core
            .pair_riders(update, |key| self.report.track_of(key).is_some());
        // The still hold and gate (STILLKEEP): the report learns which tracker tracks only the hold keeps, so its vacated
        // rule may end their track, hands back the ones it ended, and marks the still ones for the next run.
        self.report.set_waiting(&self.core.waiting(ticket.at_us));
        self.report.set_pace(ticket.pace_us);
        self.report.set_animals(animals);
        let report = self.report.step(&update, new_id);
        self.core.release(&self.report.take_released());
        self.core.mark_still(&self.report.still_keys());
        self.core.mark_known(&self.report.known_keys());
        if self.left.has_zones() {
            self.left.clear_stale_tracks();
            for track in self.report.live() {
                if sw_geom::parent(track.class) == sw_geom::PERSON && track.last_us == ticket.at_us
                {
                    self.left
                        .note_person(track.last_us, track.last_rect.bottom_centre());
                }
            }
        }
        let members: Vec<Member> = self
            .report
            .live()
            .into_iter()
            .map(|track| {
                let mut member = member(track, self.report.seen(track.id));
                // What a rider rides counts for the recording rule, as when it was a track of its own.
                if is_rider(track.class)
                    && let Some(wheels) = self
                        .report
                        .keys_of(track.id)
                        .iter()
                        .find_map(|&key| self.core.wheels_of(key))
                    && let Err(at) = member.seen.binary_search(&wheels)
                {
                    member.seen.insert(at, wheels);
                }
                member
            })
            .collect();

        let incidents = self.incidents.observe(ticket.at_us, &members, new_id);
        let raw = self
            .unfiltered
            .as_mut()
            .map(|u| u.observe(ticket.at_us, &members));
        let incidents = raw_cues(incidents, raw);
        self.sync_snapshot_chooser();

        let snapshot = self.maybe_snapshot(ticket.at_us, &report, &members);

        StepOut {
            report,
            incidents,
            snapshot,
            extra_snapshots: Vec::new(),
            left_states: None,
        }
    }

    /// Where the native tiles of `ticket`'s run go on a `native_width`×`native_height` picture ([`CameraConfig::tiles`],
    /// [`crate::tiles`]): the small people and animals tracked now, then the motion since the last ticket, then, for the tiles
    /// left over, the changes too small to count as motion. Vehicles are
    /// left to motion: a street has many parked at once, and the still hold keeps their tracks. For a run that has its
    /// tiles only: it remembers where they went, so the last kind take turns.
    pub fn plan_tiles(
        &mut self,
        ticket: &Ticket,
        native_width: u16,
        native_height: u16,
    ) -> Vec<TilePlacement> {
        let mut tiles = self.asked_tiles(ticket, native_width, native_height);
        self.stirs.look(
            ticket.at_us,
            native_width,
            native_height,
            self.tiles,
            &mut tiles,
        );
        tiles
    }

    /// The tiles of [`CameraStep::plan_tiles`] something asked for: a tracked person or animal, or motion. A run that leaves
    /// its tiles out loses nothing without them. Changes nothing.
    pub fn asked_tiles(
        &self,
        ticket: &Ticket,
        native_width: u16,
        native_height: u16,
    ) -> Vec<TilePlacement> {
        let tracked: Vec<Rect> = self
            .core
            .tracker
            .places(ticket.at_us)
            .into_iter()
            .filter(|p| {
                sw_geom::parent(p.class) != sw_geom::VEHICLE
                    && p.rect.w <= SMALL_TRACK
                    && p.rect.h / self.aspect <= SMALL_TRACK
            })
            .map(|p| p.rect)
            .collect();
        tiles::plan_tiles(
            native_width,
            native_height,
            self.tiles,
            &tracked,
            &ticket.regions,
        )
    }

    /// Records a ticket discarded unrun by the detector queue without changing tracks or bursts.
    pub fn discarded(&mut self, ticket: &Ticket) {
        self.take_ticket_interval(ticket);
        self.core.discarded(ticket);
    }

    /// An explicit source boundary (a source reset): the vacated rule's counts start again from the next picture,
    /// and the clutter filter forgets what it learned, since the new source's view may not be
    /// the one it learned. Nothing else changes: the decoder's reset is the caller's.
    pub fn source_boundary(&mut self) {
        self.report.source_boundary();
        self.motion.forget_clutter();
        self.stirs.clear();
        self.left.source_boundary();
    }

    /// The motion interval `ticket` was issued under (`Some(None)`: none was open), or `None` for a ticket not known;
    /// its entry and older ones (tickets merged into a later one, or never answered) are let go. A ticket of an earlier
    /// epoch is not known (its entries went with the epoch).
    fn take_ticket_interval(&mut self, ticket: &Ticket) -> Option<Option<Uuid>> {
        if ticket.epoch != self.core.epoch() {
            return None;
        }
        let at_us = ticket.at_us;
        let mut found = None;
        while let Some(&(t, interval)) = self.ticket_intervals.front()
            && t <= at_us
        {
            self.ticket_intervals.pop_front();
            if t == at_us {
                found = Some(interval);
            }
        }
        found
    }

    /// Handles a camera stall (no picture for 2 s by server clock).
    ///
    /// On the first call of a stall, ends reported tracks with [`EndReason::Stalled`] at the last
    /// picture time (or `now_us` if no picture has arrived yet), resets [`DetectCore`], and calls
    /// [`Incidents::observe`] with no live members. Later calls during the same stall only call
    /// [`Incidents::tick`].
    pub fn stall(&mut self, now_us: Us) -> StepOut {
        if self.stalled {
            let incidents = self.incidents.tick(now_us);
            let raw = self.unfiltered.as_mut().map(|u| {
                let events = u.incidents.tick(now_us);
                u.keep(events)
            });
            let incidents = raw_cues(incidents, raw);
            self.sync_snapshot_chooser();
            return StepOut {
                report: ReportOut::default(),
                incidents,
                snapshot: None,
                extra_snapshots: Vec::new(),
                left_states: None,
            };
        }
        self.stalled = true;
        let end_at = self.last_picture_us.unwrap_or(now_us);
        let report = self.report.end_all(end_at, EndReason::Stalled);
        self.core.reset();
        self.stirs.clear();
        // Never called: with no members, Incidents::observe cannot open an incident or draw an id.
        let mut unused_id = || Uuid::nil();
        let incidents = self.incidents.observe(now_us, &[], &mut unused_id);
        let raw = self.unfiltered.as_mut().map(|u| u.observe(now_us, &[]));
        let incidents = raw_cues(incidents, raw);
        self.sync_snapshot_chooser();
        StepOut {
            report,
            incidents,
            snapshot: None,
            extra_snapshots: Vec::new(),
            left_states: None,
        }
    }

    /// Ends all tracks with `reason` (ending reported tracks before resetting [`DetectCore`]) and
    /// closes open incidents with [`Incidents::close_all`] under the settings currently in force.
    ///
    /// [`EndReason::Stalled`], [`EndReason::SettingsChanged`], [`EndReason::AnalysisFailed`], and
    /// [`EndReason::ServerRestart`] map to the matching [`CloseReason`] variants; all other
    /// [`EndReason`] variants map to [`CloseReason::Ended`].
    pub fn end(&mut self, at_us: Us, reason: EndReason) -> StepOut {
        let report = self.report.end_all(at_us, reason);
        self.core.reset();
        let incidents = self.incidents.close_all(close_reason(reason));
        let raw = self.unfiltered.as_mut().map(|u| {
            let events = u.incidents.close_all(close_reason(reason));
            u.keep(events)
        });
        let incidents = raw_cues(incidents, raw);
        self.sync_snapshot_chooser();
        let left_states = self
            .left
            .has_zones()
            .then(|| self.snapshot_left_states(at_us));
        self.left.finish();
        self.stalled = false;
        StepOut {
            report,
            incidents,
            snapshot: None,
            extra_snapshots: Vec::new(),
            left_states,
        }
    }

    /// The detector failed: ends all tracks with [`EndReason::AnalysisFailed`] (ending reported tracks before
    /// resetting [`DetectCore`]) and closes the open object incident with [`CloseReason::AnalysisFailed`] through
    /// [`Incidents::close_objects`], leaving the motion interval, its snapshot choice and the recording it wants
    /// running: the pictures still give the motion while the detector is down.
    pub fn detector_failed(&mut self, at_us: Us) -> StepOut {
        if self.left.has_zones() {
            let stale: Vec<Rect> = self
                .report
                .live()
                .into_iter()
                .map(|t| t.last_rect)
                .collect();
            self.left.set_stale_tracks(&stale);
        }
        let report = self.report.end_all(at_us, EndReason::AnalysisFailed);
        self.core.reset();
        let incidents = self.incidents.close_objects(CloseReason::AnalysisFailed);
        let raw = self.unfiltered.as_mut().map(|u| {
            let events = u.incidents.close_objects(CloseReason::AnalysisFailed);
            u.keep(events)
        });
        let incidents = raw_cues(incidents, raw);
        self.sync_snapshot_chooser();
        self.stalled = false;
        StepOut {
            report,
            incidents,
            snapshot: None,
            extra_snapshots: Vec::new(),
            left_states: None,
        }
    }

    /// One of the motion interval's snapshot asks came to nothing ([`crate::runtime::Sink::take_lost_snapshots`]:
    /// refused, displaced by an object's job, replaced, or failed). When none of its asks is left, its chooser starts
    /// again, so a later picture asks again (the 4-request cap counts the asks from then on); while one is left (one
    /// waiting to be encoded, or encoded), a lost ask is not made again.
    pub fn motion_snapshot_lost(&mut self, interval: Uuid) {
        let policy = self.snapshot_policy;
        if let Some((id, chooser, left)) = self.motion_chooser.as_mut()
            && *id == interval
        {
            *left = left.saturating_sub(1);
            if *left == 0 {
                *chooser = SnapshotChooser::new(policy);
            }
        }
    }

    /// Records that `snapshot` was stored for `incident`, returning any resulting incident events.
    pub fn snapshot_stored(&mut self, incident: Uuid, snapshot: Uuid) -> Vec<IncidentEvent> {
        self.incidents
            .set_snapshot(incident, snapshot)
            .into_iter()
            .collect()
    }

    /// Records a wake hint from a camera-side event at `at_us` arriving at `now_us`. Returns
    /// `false` if already past the boost window and not applied.
    pub fn hint(&mut self, at_us: Us, now_us: Us) -> bool {
        self.core.hint(at_us, now_us)
    }

    /// Replaces the active zone rules for future track samples.
    pub fn set_zones(&mut self, zones: Vec<ZoneRule>) {
        self.report.set_zones(zones);
    }

    /// Replaces the watched left-object zones without rebuilding the step.
    pub fn set_left_zones(&mut self, zones: Vec<WatchedZone>) {
        self.left_zones = zones.clone();
        self.left.set_zones(zones);
    }

    /// Per-watched-zone left-object counters for the replay summary.
    pub fn left_object_stats(&self) -> Vec<(Uuid, ZoneLeftStats)> {
        self.left
            .stats()
            .into_iter()
            .map(|(k, s)| (Uuid::from_bytes(k), s))
            .collect()
    }

    /// Exports persisted rows for all currently initialized watched zones with their current config hash.
    pub(crate) fn snapshot_left_states(
        &self,
        at_us: Us,
    ) -> Vec<sw_analysis_store::LeftZoneStateRow> {
        let motion_mask = self.motion.mask();
        let mut rows = Vec::new();
        for saved in self.left.export_states() {
            let Some(wz) = self.left_zones.iter().find(|z| z.id == saved.zone) else {
                continue;
            };
            let config_hash = sw_analysis_store::left_zone_config_hash(
                &wz.polygon,
                motion_mask,
                &self.detection_masks,
            );
            rows.push(sw_analysis_store::LeftZoneStateRow {
                zone: Uuid::from_bytes(saved.zone).to_string(),
                config_hash,
                updated_us: at_us,
                state: encode_left_zone_state(&saved),
            });
        }
        rows
    }

    /// Replaces zones, watched left-object zones, motion mask, and detection masks atomically.
    pub fn set_zones_and_masks(
        &mut self,
        zones: Vec<ZoneRule>,
        left_zones: Vec<WatchedZone>,
        motion_mask: CellMask,
        detection_masks: Vec<Polygon>,
    ) -> StepOut {
        let had_left = self.left.has_zones();
        self.report.set_zones(zones);
        let _ = self.motion.set_mask(motion_mask.clone());
        self.stirs.clear();
        let mask_ok = self
            .left
            .set_zones_and_mask(left_zones.clone(), motion_mask)
            .is_ok();
        if !mask_ok {
            self.left.set_zones(left_zones.clone());
        }
        self.left_zones = left_zones;
        self.detection_masks = detection_masks;
        let dirty = self.left.take_state_dirty();
        if had_left || self.left.has_zones() || dirty {
            let at_us = self.last_picture_us.unwrap_or(0);
            self.last_left_save_us = Some(at_us);
            return StepOut {
                left_states: Some(self.snapshot_left_states(at_us)),
                ..StepOut::default()
            };
        }
        StepOut::default()
    }

    /// Replaces the 80×45 motion mask and detection mask polygons.
    ///
    /// If `motion_mask` is not 80×45, the existing valid motion mask is kept unchanged;
    /// `detection_masks` is always updated.
    pub fn set_masks(&mut self, motion_mask: CellMask, detection_masks: Vec<Polygon>) {
        let _ = self.left.set_mask(motion_mask.clone());
        let _ = self.motion.set_mask(motion_mask);
        self.stirs.clear();
        self.detection_masks = detection_masks;
    }

    /// Updates incident timing settings (such as recording pre-roll and post-roll) without
    /// rebuilding the step; an open incident whose activity has ended keeps the post-roll its end
    /// took ([`sw_incident::Incidents::set_settings`]).
    pub fn set_incident_settings(&mut self, settings: IncidentSettings) {
        if let Some(unfiltered) = self.unfiltered.as_mut() {
            unfiltered.incidents.set_settings(settings);
        }
        self.incident_settings = settings;
        self.incidents.set_settings(settings);
    }

    /// Replaces the preview cadence without rebuilding the step, `None` turning stills off: tracks and incidents are
    /// untouched, and the next still follows the new interval from the last one taken
    /// ([`PreviewCadence::set_policy`]).
    pub fn set_preview(&mut self, policy: Option<PreviewPolicy>) {
        self.preview.set_policy(policy);
    }

    /// Returns live sent tracks ordered by track identifier.
    pub fn live_tracks(&self) -> Vec<&TrackState> {
        self.report.live()
    }

    fn sync_snapshot_chooser(&mut self) {
        match self.incidents.open() {
            Some(open) => {
                let open_id = open.id;
                let needs_new = self
                    .snapshot_chooser
                    .as_ref()
                    .is_none_or(|(id, _)| *id != open_id);
                if needs_new {
                    self.snapshot_chooser =
                        Some((open_id, SnapshotChooser::new(self.snapshot_policy)));
                }
            }
            None => {
                self.snapshot_chooser = None;
            }
        }
    }

    /// The snapshot to ask for at this run, if the chooser takes it: the boxes of the open incident's members measured
    /// at the run, each with whether the member is active (`members`: every live track at the run; a member measured
    /// now has `last_us == at_us`, so the activity hold does not come into it).
    fn maybe_snapshot(
        &mut self,
        at_us: Us,
        report: &ReportOut,
        members: &[Member],
    ) -> Option<SnapshotAsk> {
        let open = self.incidents.open()?;
        let open_id = open.id;
        let mut best_score: Option<f32> = None;
        let mut boxes = Vec::new();
        for op in &report.ops {
            if let Op::Measured {
                id,
                class,
                rect,
                confidence,
            } = *op
                && open.tracks.contains(&id)
            {
                let score = snapshot_score(class, confidence, rect);
                best_score = Some(best_score.map_or(score, |prev| prev.max(score)));
                boxes.push(SnapshotBox {
                    track: id,
                    class,
                    rect,
                    active: members.iter().any(|m| m.id == id && m.active),
                });
            }
        }
        let score = best_score?;
        let (chooser_id, chooser) = self.snapshot_chooser.as_mut()?;
        if *chooser_id != open_id {
            return None;
        }
        if chooser.consider(at_us, score) {
            Some(SnapshotAsk {
                incident: open_id,
                at_us,
                boxes,
                motion: None,
                region: None,
            })
        } else {
            None
        }
    }

    /// The snapshot to ask for at this picture for the running motion interval, if its chooser takes it: the
    /// best-snapshot rule with the picture's motion score in place of a member's score, so the stillest
    /// moments are passed over and at most 4 pictures are asked for, each 2 s after the last and 1.25 times its score.
    /// None while an object incident is open: an interval that overlaps one is never published.
    fn maybe_motion_snapshot(&mut self, at_us: Us, motion: &MotionFrame) -> Option<SnapshotAsk> {
        let Some(interval) = self.incidents.motion_interval() else {
            self.motion_chooser = None;
            return None;
        };
        if self
            .motion_chooser
            .as_ref()
            .is_none_or(|(id, _, _)| *id != interval)
        {
            self.motion_chooser = Some((interval, SnapshotChooser::new(self.snapshot_policy), 0));
        }
        if self.incidents.open().is_some() {
            return None;
        }
        // Framed by the motion the clutter filter keeps, not the clutter around it.
        let bounds = bounding_box(&motion.subjects)?;
        let (_, chooser, left) = self.motion_chooser.as_mut()?;
        if !chooser.consider(at_us, motion.score) {
            return None;
        }
        *left = left.saturating_add(1);
        Some(SnapshotAsk {
            incident: interval,
            at_us,
            boxes: Vec::new(),
            motion: Some(bounds),
            region: None,
        })
    }
}

/// The smallest box holding every one of `rects`, or `None` when there are none.
fn bounding_box(rects: &[Rect]) -> Option<Rect> {
    let first = rects.first()?;
    let (mut left, mut top, mut right, mut bottom) =
        (first.x, first.y, first.right(), first.bottom());
    for r in &rects[1..] {
        left = left.min(r.x);
        top = top.min(r.y);
        right = right.max(r.right());
        bottom = bottom.max(r.bottom());
    }
    Rect::from_corners(left, top, right, bottom).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sw_cadence::{BaseRate, Cause};
    use sw_geom::{PERSON, Point, VEHICLE};
    use sw_incident::{IncidentState, RecordingCue};
    use sw_motion::{GRID_H, GRID_W, build_mask};
    use sw_track::report::Lifecycle;

    const SEC: Us = 1_000_000;
    const MS: Us = 1_000;
    const ASPECT_16_9: f32 = 16.0 / 9.0;

    fn us(seconds: f64) -> Us {
        (seconds * 1e6).round() as Us
    }

    fn rect_corners(left: f32, top: f32, right: f32, bottom: f32) -> Rect {
        Rect::from_corners(left, top, right, bottom).unwrap()
    }

    fn det_at(x: f32, class: ClassCode) -> Detection {
        Detection {
            rect: rect_corners(x, 0.3, x + 0.1, 0.5),
            confidence: 0.8,
            class,
        }
    }

    fn det_conf(x: f32, confidence: f32, class: ClassCode) -> Detection {
        Detection {
            rect: rect_corners(x, 0.3, x + 0.1, 0.5),
            confidence,
            class,
        }
    }

    fn coco_to_class(coco: usize) -> Option<ClassCode> {
        match coco {
            1 => Some(PERSON),
            3 | 8 => Some(VEHICLE),
            _ => None,
        }
    }

    fn run_core(
        core: &mut DetectCore,
        at_us: Us,
        regions: &[Rect],
        detections: Vec<Detection>,
    ) -> Option<TrackerUpdate> {
        let job = core.frame(at_us, regions).ticket?;
        core.complete(&job, detections)
    }

    // A refresh at 0 s with follow-ups confirms one stationary track, which then parks.
    fn parked_gate() -> DetectCore {
        let mut s = DetectCore::new(Schedule::Gate, 0, 1, TrackerSettings::prototype());
        for n in 0..=20 {
            let t = us(f64::from(n) / 10.0);
            run_core(
                &mut s,
                t,
                &[],
                if n < 3 {
                    vec![det_at(0.2, PERSON)]
                } else {
                    vec![]
                },
            );
        }
        s
    }

    // --- The prototype's scheduler tests (17) + tracker test (1), ported ---

    #[test]
    fn resets_on_backwards_frames_and_gaps_and_discards_inflight_feedback() {
        let mut s = DetectCore::new(Schedule::Gate, 0, 1, TrackerSettings::prototype());
        let stale = s.frame(us(8.0), &[]).ticket.unwrap();
        let fresh_out = s.frame(us(0.0), &[]);
        assert!(fresh_out.new_epoch);
        let fresh = fresh_out.ticket.unwrap();
        assert!(s.complete(&stale, vec![det_at(0.2, PERSON)]).is_none());
        assert!(s.complete(&fresh, vec![]).is_some());
        assert!(s.frame(us(0.1), &[]).ticket.is_none());
        let after_gap = s.frame(us(2.2), &[]);
        assert!(after_gap.new_epoch);
        assert!(after_gap.ticket.is_some());
    }

    #[test]
    fn unrelated_motion_cannot_defer_the_refresh_that_retires_a_departed_track() {
        let mut s = parked_gate();
        assert!(
            s.confirmed_at(us(2.0))
                .iter()
                .any(|(key, _)| *key == TrackKey(1))
        );
        let far = rect_corners(0.8, 0.8, 0.9, 0.9);
        let mut refreshes = 0;
        for n in 21..=200 {
            let t = us(f64::from(n) / 10.0);
            let job = s.frame(t, &[far]).ticket.unwrap();
            assert_eq!(job.cause, Cause::Motion);
            refreshes += usize::from(job.refresh);
            s.complete(&job, vec![]).unwrap();
        }
        assert!(refreshes >= 3);
        assert!(
            !s.tracker
                .confirmed_at(us(20.0))
                .iter()
                .any(|(key, _)| *key == TrackKey(1))
        );
    }

    #[test]
    fn a_tentative_hit_in_brief_motion_gets_follow_ups() {
        let mut s = DetectCore::new(Schedule::Gate, 0, 1, TrackerSettings::prototype());
        run_core(&mut s, us(0.0), &[], vec![]);
        let region = rect_corners(0.2, 0.3, 0.3, 0.5);
        let mut confirmed = false;
        for n in 10..=16 {
            let t = us(f64::from(n) / 10.0);
            let regions: &[Rect] = if n < 12 { &[region] } else { &[] };
            if let Some(u) = run_core(&mut s, t, regions, vec![det_at(0.2, PERSON)]) {
                confirmed |= u.matched.iter().any(|m| m.hits >= 3);
            }
        }
        assert!(confirmed);
    }

    /// The pace the cameras are slowed to, on every schedule: someone walking past is one confirmed track until they are
    /// gone. The pictures come 15 a second and never quite on time.
    #[test]
    fn a_walker_is_one_confirmed_track_at_every_pace() {
        for name in [
            "gate",
            "gate-floor-1",
            "steady-1",
            "steady-1-gate",
            "steady-2",
            "always-10",
        ] {
            for pace_ms in [100, 500, 950, 1_000, 1_200] {
                let schedule = Schedule::named(name).unwrap();
                let mut s = DetectCore::new(schedule, 0, 1, TrackerSettings::default());
                s.set_pace(pace_ms * 1_000);
                let (mut keys, mut confirmed_us) = (std::collections::BTreeSet::new(), None);
                for n in 0..300_i64 {
                    let t = n * 66_667 + [0, 9_000, 4_000, 13_000, 2_000][n as usize % 5];
                    let walker = det_at(0.1 + 0.03 * t as f32 / 1e6, PERSON);
                    if let Some(update) = run_core(&mut s, t, &[walker.rect], vec![walker]) {
                        keys.extend(update.matched.iter().map(|m| m.key));
                        assert!(update.ended.is_empty(), "{name} {pace_ms}: {update:?}");
                    }
                    if confirmed_us.is_none() && !s.confirmed_at(t).is_empty() {
                        confirmed_us = Some(t);
                    }
                }
                let after =
                    confirmed_us.unwrap_or_else(|| panic!("{name} {pace_ms}: never confirmed"));
                assert_eq!(keys.len(), 1, "{name} {pace_ms}");
                // Three looks, a base rate's phase and a late picture.
                assert!(
                    after <= 2_000 * pace_ms + 1_100_000,
                    "{name} {pace_ms}: after {after}"
                );
            }
        }
    }

    /// A slowed gate camera with a car that arrives at 12 s, stops at 15 s and is gone from `gone_ms` on, `leaves`
    /// moving off or simply not there. Motion shows in two pictures of three. The keys confirmed at each look.
    fn gate_visit(pace_ms: i64, gone_ms: i64, leaves: bool) -> Vec<(Us, Vec<TrackKey>)> {
        let mut s = DetectCore::new(Schedule::Gate, 0, 1, TrackerSettings::default());
        s.set_pace(pace_ms * 1_000);
        let mut looks = Vec::new();
        for n in 0..900_i64 {
            let ms = n * 200 / 3;
            let t = ms * 1_000;
            let x = 0.2 + 0.05 * (ms.clamp(12_000, 15_000) - 12_000) as f32 / 1_000.0;
            let (there, moving) = (
                (12_000..gone_ms).contains(&ms),
                (12_000..15_000).contains(&ms)
                    || (leaves && (gone_ms..gone_ms + 3_000).contains(&ms)),
            );
            let car = det_at(x, VEHICLE);
            let regions = if moving && n % 3 != 0 {
                vec![car.rect]
            } else {
                vec![]
            };
            if run_core(&mut s, t, &regions, if there { vec![car] } else { vec![] }).is_some() {
                let keys = s
                    .tracker
                    .confirmed_at(t)
                    .into_iter()
                    .map(|(k, _)| k)
                    .collect();
                looks.push((t, keys));
            }
        }
        looks
    }

    /// The gate schedule's own life, at every pace: follow-ups confirm, the end of the motion parks, the refreshes 5 s
    /// apart find it again, and once it has gone nothing is left after two of them.
    #[test]
    fn a_gate_track_parks_and_goes_at_every_pace() {
        for pace_ms in [100, 500, 1_000] {
            for leaves in [false, true] {
                let looks = gate_visit(pace_ms, 40_000, leaves);
                let mut keys = std::collections::BTreeSet::new();
                for (t, confirmed) in &looks {
                    let ms = t / 1_000;
                    keys.extend(confirmed.iter().copied());
                    if (16_000..40_000).contains(&ms) {
                        assert_eq!(confirmed.len(), 1, "{pace_ms} {leaves} at {ms}");
                    }
                    if !(12_000..=52_000).contains(&ms) {
                        assert!(confirmed.is_empty(), "{pace_ms} {leaves} at {ms}");
                    }
                }
                assert_eq!(keys.len(), 1, "{pace_ms} {leaves}");
            }
        }
    }

    /// Something seen once starts a gate camera's follow-ups, and a box shows in another place at the `nth` of them only,
    /// so that few looks or none are left for it. Then something moves there `after` it, the pictures between lost or
    /// not, and a box is seen where the other was. Whether it is taken for the same one.
    fn taken_for_a_false_box(pace_us: Us, nth: usize, after: Us, lost: bool) -> bool {
        let mut s = DetectCore::new(Schedule::Gate, 0, 1, TrackerSettings::default());
        s.set_pace(pace_us);
        let (first, person) = (det_at(0.6, PERSON), det_at(0.2, PERSON));
        run_core(&mut s, 0, &[first.rect], vec![first]).unwrap();
        let (mut looks, mut false_box) = (0, None);
        for t in (1..200).map(|n| n * 100_000) {
            let again = false_box.is_some_and(|(at, _)| t >= at + after);
            if lost && false_box.is_some() && !again {
                s.bridge_gap(LOST_GAP_US);
                continue;
            }
            let regions = if again { vec![person.rect] } else { vec![] };
            let Some(job) = s.frame(t, &regions).ticket else {
                continue;
            };
            looks += 1;
            let boxes = if again || looks == nth {
                vec![person]
            } else {
                vec![]
            };
            let update = s.complete(&job, boxes).unwrap();
            match false_box {
                Some((_, key)) if again => return update.matched[0].key == key,
                None if looks == nth => false_box = Some((t, update.matched[0].key)),
                _ => {}
            }
        }
        panic!("pace {pace_us}, look {nth}: never seen again");
    }

    /// A false box at any follow-up of a burst is gone when something else is seen in its place: at full pace 2 to 3.5 s
    /// later, with next to no look between, and at the slowest pace across 3 s of lost pictures.
    #[test]
    fn a_box_seen_once_in_a_gate_burst_is_never_confirmed_by_a_later_one() {
        for nth in 1..=4 {
            for after in [2_000_000, 2_400_000, 3_000_000, 3_500_000] {
                assert!(
                    !taken_for_a_false_box(100_000, nth, after, false),
                    "{nth}, {after}"
                );
            }
            assert!(
                !taken_for_a_false_box(1_000_000, nth, 3_000_000, true),
                "{nth}"
            );
            // The slowest pace itself, a look late: this is what the limits stretch for.
            assert!(
                taken_for_a_false_box(1_000_000, nth, 1_200_000, true),
                "{nth}"
            );
        }
    }

    /// Someone walks past while the pace falls from a second to full, at any moment of their first seconds: one track, on
    /// every schedule. A run issued at the old pace may finish after the new one was set.
    #[test]
    fn a_walker_is_one_track_while_the_pace_returns_to_full() {
        for name in [
            "gate",
            "gate-floor-1",
            "steady-1",
            "steady-2",
            "steady-2-gate",
            "always-10",
        ] {
            for back in (0..60).map(|n| n * 100_000) {
                let schedule = Schedule::named(name).unwrap();
                let mut s = DetectCore::new(schedule, 0, 1, TrackerSettings::default());
                s.set_pace(1_000_000);
                let mut keys = std::collections::BTreeSet::new();
                for t in (0..100).map(|n| n * 100_000) {
                    let walker = det_at(0.1 + 0.03 * t as f32 / 1e6, PERSON);
                    let ticket = s.frame(t, &[walker.rect]).ticket;
                    if t == back {
                        s.set_pace(100_000);
                    }
                    if let Some(ticket) = ticket {
                        let update = s.complete(&ticket, vec![walker]).unwrap();
                        assert!(
                            update.ended.is_empty(),
                            "{name}, back at {back}: {update:?}"
                        );
                        keys.extend(update.matched.iter().map(|m| m.key));
                    }
                }
                assert_eq!(keys.len(), 1, "{name}, back at {back}");
            }
        }
    }

    /// A run is judged by the pace its ticket was issued at, whatever the pace is by the time the detector is done.
    #[test]
    fn a_run_is_judged_by_the_pace_it_was_asked_for_at() {
        let person = det_at(0.2, PERSON);
        for (issued, then, ends) in [(100_000, 1_000_000, 1), (1_000_000, 100_000, 0)] {
            let mut s = DetectCore::new(Schedule::Gate, 0, 1, TrackerSettings::default());
            s.set_pace(issued);
            run_core(&mut s, 0, &[person.rect], vec![person]);
            let late = s.frame(1_600_000, &[person.rect]).ticket.unwrap();
            s.set_pace(then);
            assert_eq!(late.pace_us, issued);
            let update = s.complete(&late, vec![person]).unwrap();
            assert_eq!(update.ended.len(), ends, "{update:?}");
        }
    }

    /// A camera has just been slowed down, its first ticket at that pace is not run, and the pace snaps back: the only sign
    /// of why its look took so long is on the ticket that is run at last. The pictures between were held back, or, with
    /// the pace back at once, had tickets that waited and took in the one before. A moving gate track is there to be
    /// matched all the same.
    #[test]
    fn a_track_is_kept_when_the_pace_snaps_back_before_its_look() {
        for merged in [false, true] {
            let mut s = DetectCore::new(Schedule::Gate, 0, 1, TrackerSettings::default());
            let person = det_at(0.2, PERSON);
            let moving = [person.rect];
            for n in 0..=10 {
                run_core(&mut s, n * 100_000, &moving, vec![person]);
            }
            s.set_pace(1_000_000);
            let mut waiting = s.frame(1_100_000, &moving).ticket.unwrap();
            let last = if merged { 22 } else { 21 };
            for n in 12..=last {
                if merged || n == last {
                    s.set_pace(100_000);
                }
                let out = s.frame(n * 100_000, &moving);
                assert_eq!(out.held, !merged && n < 21, "{n}");
                if let Some(mut ticket) = out.ticket {
                    if merged {
                        ticket.absorb(waiting);
                    }
                    waiting = ticket;
                }
            }
            assert_eq!(waiting.at_us, last * 100_000);
            let update = s.complete(&waiting, vec![person]).unwrap();
            assert!(update.ended.is_empty(), "merged {merged}: {update:?}");
            assert_eq!(update.matched[0].key, TrackKey(1), "merged {merged}");
        }
    }

    /// A steady base rate isn't held back by the pace, so its looks come sooner than the pace says, and a box seen once is
    /// let go after three of them.
    #[test]
    fn a_base_rate_the_pace_leaves_alone_lets_go_as_soon_as_its_own_looks_allow() {
        for (name, latest) in [
            ("steady-2", 2_000_000),
            ("steady-2-gate", 2_000_000),
            ("steady-1", 4_000_000),
        ] {
            let schedule = Schedule::named(name).unwrap();
            let mut s = DetectCore::new(schedule, 0, 1, TrackerSettings::default());
            s.set_pace(1_000_000);
            let ended = (0..100).map(|n| n * 100_000).find(|&t| {
                let boxes = if t == 0 {
                    vec![det_at(0.2, PERSON)]
                } else {
                    vec![]
                };
                run_core(&mut s, t, &[], boxes).is_some_and(|u| !u.ended.is_empty())
            });
            assert!(ended.is_some_and(|at| at <= latest), "{name}: {ended:?}");
        }
    }

    #[test]
    fn confirmed_tracks_include_motion_buffered_since_the_last_offer() {
        let mut s = DetectCore::new(Schedule::Gate, 0, 1, TrackerSettings::prototype());
        for n in 0..=3 {
            let t = us(f64::from(n) / 10.0);
            run_core(
                &mut s,
                t,
                &[],
                if n < 3 {
                    vec![det_at(0.2, PERSON)]
                } else {
                    vec![]
                },
            );
        }
        for n in 4..=30 {
            assert!(s.frame(us(f64::from(n) / 10.0), &[]).ticket.is_none());
        }
        // The tracker alone has not yet seen the quiet frames that park the track.
        assert!(s.tracker.confirmed_at(us(3.0)).is_empty());
        assert_eq!(s.confirmed_at(us(3.0)).len(), 1);
        for n in 31..=49 {
            assert!(s.frame(us(f64::from(n) / 10.0), &[]).ticket.is_none());
        }
        // Follow-ups do not restart the refresh timer, so the refresh is due 5 s after the last one.
        let u = run_core(&mut s, us(5.0), &[], vec![det_at(0.2, PERSON)]).unwrap();
        assert_eq!(u.matched[0].key, TrackKey(1));
        assert!(u.matched[0].hits >= 3);
    }

    #[test]
    fn a_due_refresh_with_follow_ups_left_runs_as_a_refresh_and_counts_a_miss() {
        let mut s = parked_gate();
        for n in 21..48 {
            assert!(s.frame(us(f64::from(n) / 10.0), &[]).ticket.is_none());
        }
        // A tentative sighting in motion far from the parked track arms four follow-ups.
        let far = rect_corners(0.8, 0.3, 0.9, 0.5);
        run_core(&mut s, us(4.8), &[far], vec![det_at(0.8, PERSON)]).unwrap();
        let follow = s.frame(us(4.9), &[]).ticket.unwrap();
        assert!(!follow.refresh && follow.in_burst());
        s.complete(&follow, vec![]).unwrap();
        let due = s.frame(us(5.0), &[]).ticket.unwrap();
        assert!(due.refresh && due.in_burst());
        s.complete(&due, vec![]).unwrap();
        for n in 51..=100 {
            run_core(&mut s, us(f64::from(n) / 10.0), &[], vec![]);
        }
        // Two refreshes without a sighting, at 5 s and 10 s, retire it.
        assert!(
            !s.tracker
                .confirmed_at(us(10.0))
                .iter()
                .any(|(key, _)| *key == TrackKey(1))
        );
    }

    /// A gate detection core whose refresh ran at 0 s, with a tentative sighting at 4.8 s that
    /// arms four follow-ups (4.9, 5.0, 5.1, 5.2); the refresh falls due at 5.0 s, inside the burst.
    fn make_burst_before_refresh(hit_at_4_9: bool) -> DetectCore {
        let mut s = DetectCore::new(Schedule::Gate, 0, 1, TrackerSettings::prototype());
        run_core(&mut s, us(0.0), &[], vec![]).unwrap();
        for n in 1..48 {
            assert!(s.frame(us(f64::from(n) / 10.0), &[]).ticket.is_none());
        }
        let far = rect_corners(0.8, 0.3, 0.9, 0.5);
        run_core(&mut s, us(4.8), &[far], vec![det_at(0.8, PERSON)]).unwrap();
        let boxes = if hit_at_4_9 {
            vec![det_at(0.8, PERSON)]
        } else {
            vec![]
        };
        run_core(&mut s, us(4.9), &[], boxes).unwrap();
        s
    }

    #[test]
    fn burst_before_refresh() {
        let mut with_hit = make_burst_before_refresh(true);
        let due = with_hit.frame(us(5.0), &[]).ticket.unwrap();
        assert!(due.refresh && due.in_burst());

        let mut without_hit = make_burst_before_refresh(false);
        let due = without_hit.frame(us(5.0), &[]).ticket.unwrap();
        assert!(due.refresh && due.in_burst());
    }

    #[test]
    fn a_due_refresh_mid_burst_that_misses_once_leaves_the_follow_ups_in_place() {
        let mut s = make_burst_before_refresh(true);
        run_core(&mut s, us(5.0), &[], vec![]).unwrap();
        assert!(run_core(&mut s, us(5.1), &[], vec![]).is_some());
        assert!(run_core(&mut s, us(5.2), &[], vec![]).is_some());
        assert!(s.frame(us(5.3), &[]).ticket.is_none());
    }

    #[test]
    fn a_due_refresh_mid_burst_that_sees_the_tentative_track_does_not_lengthen_the_burst() {
        let mut s = make_burst_before_refresh(false);
        run_core(&mut s, us(5.0), &[], vec![det_at(0.8, PERSON)]).unwrap();
        assert!(run_core(&mut s, us(5.1), &[], vec![]).is_some());
        assert!(run_core(&mut s, us(5.2), &[], vec![]).is_some());
        assert!(s.frame(us(5.3), &[]).ticket.is_none());
    }

    /// The 5.0 s refresh is still in flight when the 5.1 s follow-up replaces it.
    fn merged_refresh(s: &mut DetectCore) -> Ticket {
        let due = s.frame(us(5.0), &[]).ticket.unwrap();
        let mut follow = s.frame(us(5.1), &[]).ticket.unwrap();
        follow.absorb(due);
        follow
    }

    #[test]
    fn a_merged_follow_up_and_refresh_that_misses_once_leaves_the_follow_ups_in_place() {
        let mut s = make_burst_before_refresh(true);
        let merged = merged_refresh(&mut s);
        s.complete(&merged, vec![]).unwrap();
        assert!(run_core(&mut s, us(5.2), &[], vec![]).is_some());
        assert!(s.frame(us(5.3), &[]).ticket.is_none());
        // The kept refresh is the ticket's cause.
        assert_eq!(merged.cause, Cause::Refresh);
    }

    #[test]
    fn a_merged_follow_up_and_refresh_that_sees_the_tentative_track_does_not_lengthen_the_burst() {
        let mut s = make_burst_before_refresh(false);
        let merged = merged_refresh(&mut s);
        s.complete(&merged, vec![det_at(0.8, PERSON)]).unwrap();
        assert!(run_core(&mut s, us(5.2), &[], vec![]).is_some());
        assert!(s.frame(us(5.3), &[]).ticket.is_none());
    }

    #[test]
    fn tentative_sightings_on_motion_every_two_seconds_cannot_starve_the_refresh() {
        let mut s = parked_gate();
        let far = rect_corners(0.8, 0.3, 0.9, 0.5);
        let mut refreshes = 0;
        for n in 21..=300 {
            let t = us(f64::from(n) / 10.0);
            let (regions, boxes): (&[Rect], _) = if n % 20 == 0 {
                (&[far], vec![det_at(0.8, PERSON)])
            } else {
                (&[], vec![])
            };
            if let Some(job) = s.frame(t, regions).ticket {
                refreshes += usize::from(job.refresh);
                s.complete(&job, boxes).unwrap();
            }
        }
        assert!(refreshes >= 5);
        assert!(
            !s.tracker
                .confirmed_at(us(30.0))
                .iter()
                .any(|(key, _)| *key == TrackKey(1))
        );
    }

    #[test]
    fn a_departed_parked_track_under_repeated_passing_motion_retires() {
        let mut s = parked_gate();
        let vacated = rect_corners(0.2, 0.3, 0.3, 0.5);
        let mut refreshes = 0;
        // Motion crosses the vacated box half a second before every refresh, for a minute.
        for n in 21..=620 {
            let t = us(f64::from(n) / 10.0);
            let regions: &[Rect] = if n % 50 == 45 { &[vacated] } else { &[] };
            if let Some(job) = s.frame(t, regions).ticket {
                refreshes += usize::from(job.refresh);
                s.complete(&job, vec![]).unwrap();
            }
        }
        assert!(refreshes >= 10);
        assert!(
            !s.tracker
                .confirmed_at(us(60.0))
                .iter()
                .any(|(key, _)| *key == TrackKey(1))
        );
        assert!(s.confirmed_at(us(62.0)).is_empty());
    }

    #[test]
    fn confirmed_tracks_are_empty_across_a_gap_the_next_frame_resets() {
        let mut s = parked_gate();
        assert_eq!(s.confirmed_at(us(2.0)).len(), 1);
        assert!(s.confirmed_at(us(4.5)).is_empty());
        let out = s.frame(us(4.5), &[]);
        assert!(out.new_epoch);
        assert!(out.ticket.is_some());
        assert!(s.tracker.confirmed_at(us(4.5)).is_empty());
    }

    #[test]
    fn confirmed_tracks_apply_parking_due_at_a_frame_after_a_drop() {
        let mut s = parked_gate();
        let vacated = rect_corners(0.2, 0.3, 0.3, 0.5);
        for n in 21..=43 {
            let t = us(f64::from(n) / 10.0);
            let regions: &[Rect] = if (30..=35).contains(&n) {
                &[vacated]
            } else {
                &[]
            };
            if let Some(job) = s.frame(t, regions).ticket {
                s.complete(&job, vec![]).unwrap();
            }
        }
        // The frame at 4.4 s is dropped; the track woken at 3 s re-parks at 4.5 s.
        assert_eq!(s.confirmed_at(us(4.5)).len(), 1);
    }

    #[test]
    fn confirmation_stationary_identity_and_departure() {
        for hz in [1, 2] {
            let mut s = DetectCore::new(
                Schedule::Steady {
                    base: BaseRate::new(hz).unwrap(),
                    gate_boost: false,
                },
                0,
                10,
                TrackerSettings::prototype(),
            );
            let mut last_id = None;
            let mut late_runs = 0;
            for i in 0..6000 {
                let t = us(i as f64 / 10.0);
                if let Some(job) = s.frame(t, &[]).ticket {
                    let u = s.complete(&job, vec![det_at(0.2, VEHICLE)]).unwrap();
                    if i == 2 {
                        assert_eq!(u.matched[0].key, TrackKey(1));
                        assert_eq!(u.matched[0].hits, 3);
                    }
                    if i >= 12 {
                        assert_eq!(job.cause, Cause::Base);
                        late_runs += 1;
                        last_id = Some(u.matched[0].key);
                    }
                }
            }
            assert!(late_runs > 590);
            assert_eq!(last_id, Some(TrackKey(1)));
            for n in 0..3 {
                let t = us(600.0 + f64::from(n) / f64::from(hz));
                let job = s.frame(t, &[]).ticket.unwrap();
                let u = s.complete(&job, vec![]).unwrap();
                assert_eq!(s.confirmed_at(t).is_empty(), n == 2);
                assert_eq!(u.ended.iter().any(|&(k, _)| k == TrackKey(1)), n == 2);
            }
        }
    }

    #[test]
    fn moving_track_boosts_and_chairs_do_not() {
        for coco_class in [1, 62, 15] {
            let mut s = DetectCore::new(
                Schedule::Steady {
                    base: BaseRate::new(1).unwrap(),
                    gate_boost: false,
                },
                0,
                1,
                TrackerSettings::prototype(),
            );
            let mut offered = 0;
            for i in 0..40 {
                if let Some(job) = s.frame(us(i as f64 / 10.0), &[]).ticket {
                    offered += 1;
                    let boxes = coco_to_class(coco_class)
                        .map(|code| vec![det_at(0.1 + i as f32 * 0.008, code)])
                        .unwrap_or_default();
                    s.complete(&job, boxes).unwrap();
                }
            }
            assert_eq!(offered, if coco_class == 1 { 40 } else { 4 });
        }
    }

    #[test]
    fn single_hit_and_intertick_gate_hold_are_bounded() {
        let mut s = DetectCore::new(
            Schedule::Steady {
                base: BaseRate::new(1).unwrap(),
                gate_boost: true,
            },
            0,
            1,
            TrackerSettings::prototype(),
        );
        let mut boosted = 0;
        for i in 0..100 {
            if let Some(job) = s.frame(us(i as f64 / 10.0), &[]).ticket {
                boosted += usize::from(job.busy_class.is_some());
                let boxes = if i % 50 == 0 {
                    vec![det_at(0.1, PERSON)]
                } else {
                    vec![]
                };
                s.complete(&job, boxes).unwrap();
            }
        }
        assert!((20..=30).contains(&boosted));
        s.frame(us(10.0), &[]);
        assert!(
            s.frame(us(10.05), &[rect_corners(0.0, 0.0, 1.0, 1.0)])
                .ticket
                .is_none()
        );
        let j = s.frame(us(10.1), &[]).ticket.unwrap();
        assert_eq!(j.cause, Cause::GateBoost);
        assert_eq!(j.regions.len(), 1);
    }

    #[test]
    fn refresh_burst_survives_one_miss_and_confirms() {
        let mut s = DetectCore::new(Schedule::Gate, 0, 1, TrackerSettings::prototype());
        let t0 = s.frame(us(0.0), &[]).ticket.unwrap();
        assert!(t0.refresh);
        let u0 = s.complete(&t0, vec![det_conf(0.3, 0.8, PERSON)]).unwrap();
        assert_eq!(u0.matched[0].hits, 1);

        let _replaced = s.frame(us(0.1), &[]).ticket.unwrap();
        let weak = s.frame(us(0.2), &[]).ticket.unwrap();
        assert!(weak.in_burst());
        s.complete(&weak, vec![det_conf(0.3, 0.2, PERSON)]).unwrap();

        for &t in &[0.3, 0.4] {
            let offered = s.frame(us(t), &[]).ticket.unwrap();
            assert!(offered.in_burst());
            let u = s
                .complete(&offered, vec![det_conf(0.3, 0.8, PERSON)])
                .unwrap();
            if t == 0.4 {
                assert_eq!(u.matched[0].key, TrackKey(1));
                assert_eq!(u.matched[0].hits, 3);
            }
        }
        assert!(s.frame(us(0.5), &[]).ticket.is_none());
    }

    // --- End-to-end CameraStep harness and acceptance tests (10) ---

    fn default_incident_settings() -> IncidentSettings {
        IncidentSettings {
            pre_roll_us: 5 * SEC,
            post_roll_us: 10 * SEC,
            max_len_us: 1_800 * SEC,
            motion_gap_us: 3 * SEC,
            motion_min_us: 2 * SEC,
            motion_max_us: 600 * SEC,
            activity_hold_us: 2 * SEC,
            motion_records: false,
            record_classes: sw_incident::RecordClasses::ANY,
        }
    }

    fn default_camera_config() -> CameraConfig {
        CameraConfig {
            camera_index: 0,
            cameras: 1,
            schedule: Schedule::named("steady-2").unwrap(),
            aspect: ASPECT_16_9,
            motion: MotionParams::default(),
            motion_mask: CellMask::empty(GRID_W, GRID_H),
            detection_masks: Vec::new(),
            zones: Vec::new(),
            tracker: TrackerSettings::default(),
            riders: RiderSettings::default(),
            report: ReportSettings::default(),
            incidents: default_incident_settings(),
            snapshot: SnapshotPolicy::default(),
            preview: Some(PreviewPolicy::default()),
            left_zones: Vec::new(),
            tiles: 0,
            left_params: LeftObjectParams::default(),
            saved_left_states: Vec::new(),
        }
    }

    fn id_source() -> impl FnMut() -> Uuid {
        let mut next = 1_u128;
        move || {
            let id = Uuid::from_u128(next);
            next += 1;
            id
        }
    }

    fn paint_rect(buf: &mut [u8], width: usize, height: usize, r: Rect, luma: u8) {
        let x0 = ((r.x * width as f32).floor() as isize).clamp(0, width as isize) as usize;
        let x1 = ((r.right() * width as f32).ceil() as isize).clamp(0, width as isize) as usize;
        let y0 = ((r.y * height as f32).floor() as isize).clamp(0, height as isize) as usize;
        let y1 = ((r.bottom() * height as f32).ceil() as isize).clamp(0, height as isize) as usize;
        for py in y0..y1 {
            let row = &mut buf[py * width..(py + 1) * width];
            row[x0..x1].fill(luma);
        }
    }

    fn paint_luma(buf: &mut [u8], width: usize, height: usize, box_rect: Option<Rect>) {
        buf.fill(80);
        if let Some(r) = box_rect {
            paint_rect(buf, width, height, r, 200);
        }
    }

    fn walking_person_box(at_us: Us, start_us: Us, end_us: Us) -> Option<Rect> {
        if at_us < start_us || at_us > end_us {
            return None;
        }
        let steps = (at_us - start_us) as f64 / 100_000.0;
        let x = (0.20 + 0.01 * steps) as f32;
        Some(Rect::new(x, 0.5, 0.05, 0.2).unwrap())
    }

    fn rect_polygon(x0: f32, y0: f32, x1: f32, y1: f32) -> Polygon {
        Polygon::new(vec![
            Point { x: x0, y: y0 },
            Point { x: x1, y: y0 },
            Point { x: x1, y: y1 },
            Point { x: x0, y: y1 },
        ])
        .unwrap()
    }

    /// A change too small to count as motion brings a quiet camera's spare tile to where it is, and only with tiles on: here
    /// 8 luma codes, under the 12 that make a cell foreground. A change of source or of masks forgets it, and a run that leaves
    /// its tiles out has lost nothing.
    #[test]
    fn a_spare_tile_goes_to_a_change_too_small_for_motion() {
        for (tiles, spare) in [(1, 1), (0, 0)] {
            let mut step = CameraStep::new(CameraConfig {
                tiles,
                ..default_camera_config()
            })
            .unwrap();
            let mut next_id = id_source();
            let mut last = None;
            let left = 520;
            for n in 0..40_u32 {
                let mut buf = vec![80_u8; 640 * 360];
                if n >= 30 {
                    // Two cells of the 80x45, one above the other.
                    for y in 240..256 {
                        buf[y * 640 + left..][..8].fill(88);
                    }
                }
                let luma = Luma {
                    data: &buf,
                    width: 640,
                    height: 360,
                    stride: 640,
                };
                let out = step
                    .picture(i64::from(n) * 100_000, luma, &mut next_id)
                    .unwrap();
                assert_eq!(out.motion.score, 0.0, "picture {n}: no cell is foreground");
                last = out.ticket.or(last);
            }
            let ticket = last.unwrap();
            assert!(step.asked_tiles(&ticket, 1920, 1080).is_empty());
            let found = step.plan_tiles(&ticket, 1920, 1080);
            assert_eq!(found.len(), spare);
            for t in &found {
                assert!(t.spare);
                // The cells at three times the analysis size, with room around them.
                assert!(u32::from(t.x) + 48 <= 1560 && u32::from(t.x) + 640 >= 1584 + 48);
                assert!(u32::from(t.y) + 48 <= 720 && u32::from(t.y) + 640 >= 768 + 48);
            }
            step.source_boundary();
            assert!(step.plan_tiles(&ticket, 1920, 1080).is_empty());
        }
    }

    /// A light that flickers all the time is learned and gets no spare tile; after a stall, a gap that starts a new epoch or a new
    /// picture size it is unknown again, and after a gap too short for any of that it isn't.
    #[test]
    fn what_the_spare_tiles_learned_goes_with_a_stall_a_gap_and_a_new_picture_size() {
        #[derive(Clone, Copy, Debug)]
        enum Break {
            Short,
            Stall,
            Gap,
            Size,
        }
        for (how, spare) in [
            (Break::Short, 0),
            (Break::Stall, 1),
            (Break::Gap, 1),
            (Break::Size, 1),
        ] {
            let mut step = CameraStep::new(CameraConfig {
                tiles: 1,
                ..default_camera_config()
            })
            .unwrap();
            let mut next_id = id_source();
            // Two pictures of every ten, too little for motion, in 640x360 or twice that.
            let mut show = |step: &mut CameraStep, n: i64, at_us: Us, times: usize| {
                let (width, height) = (640 * times, 360 * times);
                let mut buf = vec![80_u8; width * height];
                if n % 10 < 2 {
                    for y in 240 * times..256 * times {
                        buf[y * width + 520 * times..][..8 * times].fill(88);
                    }
                }
                let luma = Luma {
                    data: &buf,
                    width,
                    height,
                    stride: width,
                };
                step.picture(at_us, luma, &mut next_id).unwrap().ticket
            };
            let mut last = None;
            for n in 0..400 {
                last = show(&mut step, n, n * 100_000, 1).or(last);
            }
            let ticket = last.clone().unwrap();
            assert!(step.plan_tiles(&ticket, 1920, 1080).is_empty(), "{how:?}");
            let (gap, times) = match how {
                Break::Short => (1_000_000, 1),
                Break::Stall => {
                    step.stall(41_400_000);
                    (1_000_000, 1)
                }
                Break::Gap => (3_000_000, 1),
                Break::Size => (0, 2),
            };
            for n in 405..425 {
                last = show(&mut step, n, n * 100_000 + gap, times).or(last);
            }
            let ticket = last.unwrap();
            assert!(ticket.at_us > 41_000_000);
            let found = step.plan_tiles(&ticket, 1920, 1080);
            assert_eq!(found.len(), spare, "{how:?}");
        }
    }

    /// A run's tiles go to the small people tracked, whether or not the picture moves, then to motion; a large person and
    /// vehicles are left to the full picture and to motion.
    #[test]
    fn tiles_follow_a_small_person_and_motion_but_no_vehicle_or_large_person() {
        let mut step = CameraStep::new(CameraConfig {
            tiles: 4,
            ..default_camera_config()
        })
        .unwrap();
        let mut next_id = id_source();
        let buf = vec![80_u8; 640 * 360];
        let small = Rect::new(0.70, 0.20, 0.02, 0.06).unwrap();
        let seen = vec![
            (small, 0.8, PERSON),
            (Rect::new(0.10, 0.20, 0.10, 0.60).unwrap(), 0.8, PERSON),
            (Rect::new(0.40, 0.20, 0.03, 0.03).unwrap(), 0.8, VEHICLE),
        ];
        let mut last = None;
        for n in 0..6 {
            let luma = Luma {
                data: &buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let out = step.picture(n * 1_000_000, luma, &mut next_id).unwrap();
            let Some(ticket) = out.ticket else { continue };
            step.detections(&ticket, seen.clone(), &mut next_id);
            last = Some(ticket);
        }
        let mut ticket = last.unwrap();
        assert!(ticket.regions.is_empty());
        let holds = |t: &TilePlacement, r: Rect| {
            f32::from(t.x) <= r.x * 3840.0
                && f32::from(t.x + t.width) >= r.right() * 3840.0
                && f32::from(t.y) <= r.y * 2160.0
                && f32::from(t.y + t.height) >= r.bottom() * 2160.0
        };
        let tiles = step.plan_tiles(&ticket, 3840, 2160);
        assert_eq!(tiles.len(), 1, "{tiles:?}");
        assert!(holds(&tiles[0], small));
        let moved = Rect::new(0.40, 0.70, 0.05, 0.05).unwrap();
        ticket.regions = vec![moved];
        let tiles = step.plan_tiles(&ticket, 3840, 2160);
        assert_eq!(tiles.len(), 2, "{tiles:?}");
        assert!(holds(&tiles[0], small) && holds(&tiles[1], moved));
        // Off, there are none whatever moves.
        let mut off = CameraStep::new(default_camera_config()).unwrap();
        assert!(off.plan_tiles(&ticket, 3840, 2160).is_empty());
    }

    #[test]
    fn parked_car_never_opens_an_incident() {
        let mut step = CameraStep::new(default_camera_config()).unwrap();
        let mut next_id = id_source();
        let car = Rect::new(0.3, 0.5, 0.2, 0.15).unwrap();
        let luma_buf = vec![80_u8; 640 * 360];
        let luma = Luma {
            data: &luma_buf,
            width: 640,
            height: 360,
            stride: 640,
        };

        let mut runs = 0_usize;
        let mut started_run = None;
        let mut confirmed_run = None;
        let mut stationary_set_at = None;
        let mut stationary_since = None;
        let mut track_ids = Vec::new();
        let mut all_incidents = Vec::new();

        for i in 0..=2400 {
            let at_us = i * 50 * MS;
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            assert!(pic.motion.regions.is_empty());
            all_incidents.extend(pic.step.incidents);
            if let Some(ticket) = pic.ticket {
                runs += 1;
                let out = step.detections(&ticket, vec![(car, 0.8, VEHICLE)], &mut next_id);
                assert!(out.snapshot.is_none());
                all_incidents.extend(out.incidents);
                for ev in &out.report.lifecycle {
                    match ev {
                        Lifecycle::Started(st) => {
                            started_run = Some(runs);
                            track_ids.push(st.id);
                        }
                        Lifecycle::Confirmed(st) => {
                            confirmed_run = Some(runs);
                            assert_eq!(st.confirmed_us, Some(ticket.at_us));
                        }
                        Lifecycle::Changed(st)
                            if st.stationary_since_us.is_some() && stationary_set_at.is_none() =>
                        {
                            stationary_set_at = Some(ticket.at_us);
                            stationary_since = st.stationary_since_us;
                        }
                        _ => {}
                    }
                }
            }
        }

        assert_eq!(track_ids.len(), 1);
        assert_eq!(started_run, Some(2));
        assert_eq!(confirmed_run, Some(3));
        assert_eq!(stationary_since, Some(100 * MS));
        // On steady-2, runs after boost settle onto 0.5 s base ticks; 30 s after 0.1 s is first
        // reached at the 30.5 s run (30.4 s elapsed >= 30 s).
        assert_eq!(stationary_set_at, Some(30_500 * MS));
        assert!(all_incidents.is_empty());
    }

    /// The parked truck on Driveway: the detector reports its whole box, then its left or right part, and now and then
    /// misses it for long enough that the tracker ends its track and starts a new one on the next box; it drives off at
    /// 120 s. Returns the sent tracks, the operation 3 ends sent before 120 s, and the incidents opened.
    fn flipping_refound_truck(
        tracker: TrackerSettings,
        report: ReportSettings,
    ) -> (Vec<Uuid>, usize, Vec<IncidentState>) {
        let whole = Rect::new(0.716, 0.11, 0.107, 0.096).unwrap();
        let left = Rect::new(0.717, 0.11, 0.06, 0.096).unwrap();
        let right = Rect::new(0.776, 0.11, 0.046, 0.096).unwrap();
        let cycle = [whole, whole, left, left, whole, right, right, whole];
        let truck_at = |at_us: Us, run: usize| -> Option<Rect> {
            let t = at_us as f64 / SEC as f64;
            if (60.0..64.0).contains(&t) || (100.0..103.0).contains(&t) {
                None
            } else if t < 120.0 {
                Some(cycle[run % cycle.len()])
            } else {
                // Drives off to the left at 0.1 of the width a second.
                let x = 0.716 - 0.1 * (t - 120.0) as f32;
                (x > 0.0).then(|| Rect::new(x, 0.11, 0.107, 0.096).unwrap())
            }
        };

        let mut step = CameraStep::new(CameraConfig {
            tracker,
            report,
            ..default_camera_config()
        })
        .unwrap();
        let mut next_id = id_source();
        let luma_buf = vec![80_u8; 640 * 360];
        let luma = Luma {
            data: &luma_buf,
            width: 640,
            height: 360,
            stride: 640,
        };
        let mut runs = 0_usize;
        let mut tracks = Vec::new();
        let mut ends_parked = 0;
        let mut opened = Vec::new();
        for i in 0..=(130 * 20) {
            let at_us = i * 50 * MS;
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            opened.extend(pic.step.incidents.into_iter().filter_map(|e| match e {
                IncidentEvent::Opened(st) => Some(st),
                _ => None,
            }));
            if let Some(ticket) = pic.ticket {
                runs += 1;
                let dets = truck_at(ticket.at_us, runs)
                    .map(|r| vec![(r, 0.8, VEHICLE)])
                    .unwrap_or_default();
                let out = step.detections(&ticket, dets, &mut next_id);
                for ev in &out.report.lifecycle {
                    if let Lifecycle::Started(st) = ev {
                        tracks.push(st.id);
                    }
                }
                if ticket.at_us < 120 * SEC {
                    ends_parked += out
                        .report
                        .ops
                        .iter()
                        .filter(|op| matches!(op, Op::End { .. }))
                        .count();
                }
                opened.extend(out.incidents.into_iter().filter_map(|e| match e {
                    IncidentEvent::Opened(st) => Some(st),
                    _ => None,
                }));
            }
        }
        (tracks, ends_parked, opened)
    }

    #[test]
    fn a_flipping_refound_parked_truck_is_one_track_and_opens_no_incident_until_it_drives_off() {
        let tracker = default_camera_config().tracker;
        let (tracks, ends_parked, opened) =
            flipping_refound_truck(tracker, ReportSettings::default());
        // Found again after the 4 s and the 3 s gaps, it is still the one track, and no end reaches the lanes.
        assert_eq!(tracks.len(), 1, "{tracks:?}");
        assert_eq!(ends_parked, 0);
        // One incident, opened when the truck drives off, not before, with the truck's track.
        assert_eq!(opened.len(), 1, "{opened:?}");
        let activity = opened[0].activity_start_us;
        assert!(
            (120 * SEC..=121 * SEC).contains(&activity),
            "activity from {activity}"
        );
        assert_eq!(opened[0].tracks, tracks);

        // With every tracker track its own sent track, the tracker's hold on a still track alone keeps the truck
        // through both gaps; only the departure, which jumps out of the still gate, may start another track.
        let no_refind = ReportSettings {
            refind_us: 0,
            ..ReportSettings::default()
        };
        let (tracks, ends_parked, opened) = flipping_refound_truck(tracker, no_refind);
        assert!(tracks.len() <= 2, "{} tracks", tracks.len());
        assert_eq!(ends_parked, 0);
        assert_eq!(opened.len(), 1, "{opened:?}");

        // Without the hold as well, each gap ends the truck's track and starts another.
        let no_hold = TrackerSettings {
            still_lost_us: 0,
            ..tracker
        };
        let (tracks, ends_parked, opened) = flipping_refound_truck(no_hold, no_refind);
        assert!(tracks.len() >= 3, "{} tracks", tracks.len());
        assert!(ends_parked >= 2, "{ends_parked} ends");
        assert_eq!(opened.len(), 1, "{opened:?}");
    }

    #[test]
    fn a_parked_truck_found_again_driving_off_opens_an_incident_with_its_new_track() {
        // Parked and seen until 60 s, unseen for 3 s, and seen again at 63 s already pulling out to the left.
        let whole = Rect::new(0.716, 0.11, 0.107, 0.096).unwrap();
        let left = Rect::new(0.717, 0.11, 0.06, 0.096).unwrap();
        let cycle = [whole, whole, left, whole];
        let mut step = CameraStep::new(default_camera_config()).unwrap();
        let mut next_id = id_source();
        let luma_buf = vec![80_u8; 640 * 360];
        let luma = Luma {
            data: &luma_buf,
            width: 640,
            height: 360,
            stride: 640,
        };
        let mut runs = 0_usize;
        let mut started = Vec::new();
        let mut ended = Vec::new();
        let mut opened = Vec::new();
        for i in 0..=(75 * 20) {
            let at_us = i * 50 * MS;
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            opened.extend(pic.step.incidents.into_iter().filter_map(|e| match e {
                IncidentEvent::Opened(st) => Some(st),
                _ => None,
            }));
            if let Some(ticket) = pic.ticket {
                runs += 1;
                let t = ticket.at_us as f64 / SEC as f64;
                let truck = if t < 60.0 {
                    Some(cycle[runs % cycle.len()])
                } else if t < 63.0 {
                    None
                } else {
                    let x = 0.716 - 0.03 - 0.1 * (t - 63.0) as f32;
                    (x > 0.0).then(|| Rect::new(x, 0.11, 0.107, 0.096).unwrap())
                };
                let dets = truck.map(|r| vec![(r, 0.8, VEHICLE)]).unwrap_or_default();
                let out = step.detections(&ticket, dets, &mut next_id);
                for ev in &out.report.lifecycle {
                    match ev {
                        Lifecycle::Started(st) => started.push((st.id, ticket.at_us)),
                        Lifecycle::Ended(st) => ended.push((st.id, ticket.at_us, st.last_us)),
                        _ => {}
                    }
                }
                opened.extend(out.incidents.into_iter().filter_map(|e| match e {
                    IncidentEvent::Opened(st) => Some(st),
                    _ => None,
                }));
            }
        }

        let [(truck, _), (leaving, left_at)] = started[..] else {
            panic!("{started:?}");
        };
        // The truck's tracker track, still, is held through the gap. The box found at 63 s is 0.03 of the width from
        // the still box, inside the still gate, so the held track takes it (one strong box away does not end the still
        // period); the next, 0.08 away, is outside it and starts a new track. With no motion in these flat pictures to
        // show the place empty, the held track ends when the hold runs out, 10 s after its last box.
        assert!((63 * SEC..64 * SEC).contains(&left_at), "{left_at}");
        let (_, end_at, last_us) = ended.iter().find(|e| e.0 == truck).copied().unwrap();
        assert!(last_us < 64 * SEC, "{last_us}");
        assert!(end_at >= last_us + 10 * SEC, "{end_at}");
        // The departure opens an incident with the new track.
        assert_eq!(opened.len(), 1, "{opened:?}");
        assert_eq!(opened[0].tracks, vec![leaving]);
        let activity = opened[0].activity_start_us;
        assert!(
            (63 * SEC..=65 * SEC).contains(&activity),
            "activity from {activity}"
        );
    }

    /// The tracks first sent, by class and time in seconds, on a camera at the slowest pace.
    fn sent_at_the_slowest_pace(
        until: Us,
        dets: impl Fn(Us) -> Vec<(Rect, f32, ClassCode)>,
    ) -> Vec<(ClassCode, Us)> {
        let mut step = CameraStep::new(CameraConfig {
            schedule: Schedule::named("always-10").unwrap(),
            ..default_camera_config()
        })
        .unwrap();
        let mut next_id = id_source();
        let buf = vec![80_u8; 640 * 360];
        let (mut sent, mut known) = (Vec::new(), std::collections::BTreeSet::new());
        for at_us in (0..until).step_by(SEC as usize) {
            step.set_pace(1_000_000);
            let picture = Luma {
                data: &buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let ticket = step.picture(at_us, picture, &mut next_id).unwrap().ticket;
            // The pace is back by the time the detector is done; the run goes by its ticket.
            step.set_pace(100_000);
            let out = step.detections(&ticket.unwrap(), dets(at_us), &mut next_id);
            for event in &out.report.lifecycle {
                if let Lifecycle::Started(t) | Lifecycle::Confirmed(t) = event
                    && known.insert(t.id)
                {
                    sent.push((t.class, at_us / SEC));
                }
            }
        }
        sent
    }

    /// The report and the rider rule are given a slowed camera's time too: a van in front of a parked car, which joins
    /// its track on trial at its second look, is a track of its own four looks later, not two; and a bicycle someone
    /// stands over is held back for three looks after the first, not none.
    #[test]
    fn a_trial_and_a_held_bicycle_get_a_slowed_cameras_time() {
        let car = Rect::new(0.50, 0.30, 0.06, 0.10).unwrap();
        let van = Rect::new(0.40, 0.30, 0.16, 0.10).unwrap();
        let vans = sent_at_the_slowest_pace(60 * SEC, |t| {
            vec![(if t < 40 * SEC { car } else { van }, 0.8, VEHICLE)]
        });
        assert_eq!(vans[1..], [(VEHICLE, 45)], "{vans:?}");
        let person = Rect::new(0.215, 0.40, 0.03, 0.12).unwrap();
        let bicycle = Rect::new(0.20, 0.46, 0.06, 0.08).unwrap();
        let standing = sent_at_the_slowest_pace(8 * SEC, |_| {
            vec![(person, 0.8, PERSON), (bicycle, 0.8, sw_geom::BICYCLE)]
        });
        assert_eq!(standing, [(PERSON, 1), (sw_geom::BICYCLE, 4)]);
    }

    /// Paints the 640x360 picture: a ground of 80 with `boxes` over it in order, each at its own luma.
    fn paint_scene(buf: &mut [u8], boxes: &[(Rect, u8)]) {
        let (width, height) = (640_usize, 360_usize);
        buf.fill(80);
        for &(r, value) in boxes {
            let x0 = ((r.x * width as f32).floor() as usize).min(width);
            let x1 = ((r.right() * width as f32).ceil() as usize).min(width);
            let y0 = ((r.y * height as f32).floor() as usize).min(height);
            let y1 = ((r.bottom() * height as f32).ceil() as usize).min(height);
            for py in y0..y1 {
                buf[py * width + x0..py * width + x1].fill(value);
            }
        }
    }

    /// What one painted night gives: the tracks started (id, run time), the ends sent (id, run time, last sample) and the
    /// incidents opened.
    #[derive(Debug, Default)]
    struct Night {
        started: Vec<(Uuid, Us)>,
        ended: Vec<(Uuid, Us, Us)>,
        opened: Vec<IncidentState>,
    }

    /// Runs the step on `schedule` over painted pictures, 20 a second, to `until` seconds: `scene(t)` paints each
    /// picture and `dets(t, run)` gives each detector run's boxes.
    fn painted_night(
        schedule: &str,
        report: ReportSettings,
        until: f64,
        scene: &dyn Fn(f64) -> Vec<(Rect, u8)>,
        dets: &dyn Fn(f64, usize) -> Vec<(Rect, f32, ClassCode)>,
    ) -> Night {
        painted_night_with(schedule, report, until, scene, dets, &[])
    }

    /// As [`painted_night`], with a source boundary before the first picture at or after each of `boundaries` seconds.
    fn painted_night_with(
        schedule: &str,
        report: ReportSettings,
        until: f64,
        scene: &dyn Fn(f64) -> Vec<(Rect, u8)>,
        dets: &dyn Fn(f64, usize) -> Vec<(Rect, f32, ClassCode)>,
        boundaries: &[f64],
    ) -> Night {
        let mut boundaries = boundaries.iter().copied().peekable();
        let mut step = CameraStep::new(CameraConfig {
            schedule: Schedule::named(schedule).unwrap(),
            report,
            ..default_camera_config()
        })
        .unwrap();
        let mut next_id = id_source();
        let mut buf = vec![80_u8; 640 * 360];
        let mut night = Night::default();
        let mut runs = 0_usize;
        for i in 0..=((until * 20.0) as i64) {
            let at_us = i * 50 * MS;
            let t = at_us as f64 / SEC as f64;
            while boundaries.next_if(|&b| b <= t + 1e-9).is_some() {
                step.source_boundary();
            }
            paint_scene(&mut buf, &scene(t));
            let luma = Luma {
                data: &buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            night
                .opened
                .extend(pic.step.incidents.into_iter().filter_map(|e| match e {
                    IncidentEvent::Opened(st) => Some(st),
                    _ => None,
                }));
            if let Some(ticket) = pic.ticket {
                runs += 1;
                let tt = ticket.at_us as f64 / SEC as f64;
                let out = step.detections(&ticket, dets(tt, runs), &mut next_id);
                for ev in &out.report.lifecycle {
                    match ev {
                        Lifecycle::Started(st) => night.started.push((st.id, ticket.at_us)),
                        Lifecycle::Ended(st) => night.ended.push((st.id, ticket.at_us, st.last_us)),
                        _ => {}
                    }
                }
                night
                    .opened
                    .extend(out.incidents.into_iter().filter_map(|e| match e {
                        IncidentEvent::Opened(st) => Some(st),
                        _ => None,
                    }));
            }
        }
        night
    }

    const TRUCK_WHOLE: (f32, f32, f32, f32) = (0.716, 0.11, 0.107, 0.096);

    fn truck_rect(x: f32) -> Rect {
        Rect::new(x, TRUCK_WHOLE.1, TRUCK_WHOLE.2, TRUCK_WHOLE.3).unwrap()
    }

    /// The parked truck's boxes, whole and left part in turn, until 60 s; none from 60 s to `seen_again`, and from then
    /// the box `after(t)`.
    fn truck_boxes(
        t: f64,
        run: usize,
        seen_again: f64,
        after: &dyn Fn(f64) -> Option<Rect>,
    ) -> Vec<(Rect, f32, ClassCode)> {
        let left = Rect::new(0.717, 0.11, 0.06, 0.096).unwrap();
        let cycle = [
            truck_rect(0.716),
            truck_rect(0.716),
            left,
            truck_rect(0.716),
        ];
        let r = if t < 60.0 {
            Some(cycle[run % cycle.len()])
        } else if t < seen_again {
            None
        } else {
            after(t)
        };
        r.map(|r| vec![(r, 0.8, VEHICLE)]).unwrap_or_default()
    }

    #[test]
    fn a_parked_truck_missed_at_night_keeps_its_track_through_light_and_a_passer_by() {
        // Unseen from 60 s to 66 s: a person walks past in front of it from 61 s to 64 s, and a light comes on over it
        // and the drive around it from 64.5 s to 65.5 s. Found again at 66 s where it stood.
        let truck = truck_rect(0.716);
        let scene = move |t: f64| {
            let mut boxes = vec![(truck, 200)];
            if (61.0..64.0).contains(&t) {
                let x = 0.68 + 0.05 * (t - 61.0) as f32;
                boxes.push((Rect::new(x, 0.1, 0.025, 0.12).unwrap(), 30));
            }
            if (64.5..65.5).contains(&t) {
                boxes = vec![
                    (Rect::new(0.6, 0.0, 0.35, 0.35).unwrap(), 140),
                    (truck, 255),
                ];
            }
            boxes
        };
        let found = move |_t: f64| Some(truck);
        let night = painted_night(
            "steady-2",
            ReportSettings::default(),
            70.0,
            &scene,
            &|t, run| truck_boxes(t, run, 66.0, &found),
        );
        assert_eq!(night.started.len(), 1, "{night:?}");
        assert!(night.ended.is_empty(), "{night:?}");
        assert!(night.opened.is_empty(), "{night:?}");
    }

    #[test]
    fn a_parked_truck_that_drives_off_unseen_ends_within_two_seconds_and_its_departure_opens_an_incident()
     {
        // Unseen from 60 s. It pulls out to the left at 61.5 s at 0.1 of the width a second, and the detector finds it
        // again at 63 s, already clear of its place.
        let at = |t: f64| 0.716 - (0.1 * (t - 61.5)).max(0.0) as f32;
        let scene = move |t: f64| {
            let x = at(t);
            if x > 0.0 {
                vec![(truck_rect(x), 200)]
            } else {
                vec![]
            }
        };
        let after = move |t: f64| (at(t) > 0.0).then(|| truck_rect(at(t)));
        let dets = |t: f64, run: usize| truck_boxes(t, run, 63.0, &after);

        let night = painted_night("steady-2", ReportSettings::default(), 75.0, &scene, &dets);
        let [(truck, _), (leaving, left_at)] = night.started[..] else {
            panic!("{night:?}");
        };
        // The truck's track ends 1 s after half its place shows empty (about 62.05 s): at the 63 s run, 1.5 s after it
        // began to move and before the detector finds it again; its stored end is still its last box before 60 s.
        let (_, end_at, last_us) = night.ended.iter().find(|e| e.0 == truck).copied().unwrap();
        assert_eq!(end_at, 63 * SEC);
        assert!(last_us < 60 * SEC);
        // The departure opens an incident with the leaving track, as it did before.
        assert!((63 * SEC..64 * SEC).contains(&left_at), "{left_at}");
        assert_eq!(night.opened.len(), 1, "{:?}", night.opened);
        assert_eq!(night.opened[0].tracks, vec![leaving]);
        let activity = night.opened[0].activity_start_us;
        assert!(
            (63 * SEC..=65 * SEC).contains(&activity),
            "activity from {activity}"
        );

        // Without the rule the truck's faint box stays to 10 s after its last sample, and the incident is the same.
        let before = painted_night(
            "steady-2",
            ReportSettings {
                vacated_us: 0,
                ..ReportSettings::default()
            },
            75.0,
            &scene,
            &dets,
        );
        let [(truck, _), (leaving, _)] = before.started[..] else {
            panic!("{before:?}");
        };
        let (_, end_at, last_us) = before.ended.iter().find(|e| e.0 == truck).copied().unwrap();
        assert!(end_at >= last_us + 10 * SEC, "{end_at}");
        assert_eq!(before.opened.len(), 1, "{:?}", before.opened);
        assert_eq!(before.opened[0].tracks, vec![leaving]);

        // On the gate schedule the track is kept only once the tracker lets its key go, at the second refresh that
        // misses it (62.9 s here; up to two refresh periods after the car leaves); its place having shown empty for
        // 1 s by then, it ends at that run. Without the rule it is kept to 10 s after its last sample, at 55 s.
        let gate = painted_night("gate", ReportSettings::default(), 75.0, &scene, &dets);
        let gate_off = painted_night(
            "gate",
            ReportSettings {
                vacated_us: 0,
                ..ReportSettings::default()
            },
            75.0,
            &scene,
            &dets,
        );
        let (truck, _) = gate.started[0];
        let end = |n: &Night| n.ended.iter().find(|e| e.0 == truck).copied().unwrap();
        assert_eq!(end(&gate), (truck, 62_900 * MS, 55 * SEC));
        assert_eq!(end(&gate_off), (truck, 65 * SEC, 55 * SEC));
        assert_eq!(gate.opened.len(), 1, "{:?}", gate.opened);
        assert!(!gate.opened[0].tracks.contains(&truck));
        assert_eq!(gate.opened, gate_off.opened);
    }

    /// On `steady-2`: the truck, unseen from 60 s, is painted gone from 62 s, and a source reset comes
    /// at 62.45 s with the pictures going on at the same size, 20 a second. Its count starts again at the boundary, so
    /// its track ends half a second later than without it.
    #[test]
    fn review_122_item_2_a_source_reset_starts_the_vacated_count_again_in_the_step() {
        let scene = |t: f64| {
            if t < 62.0 {
                vec![(truck_rect(0.716), 200)]
            } else {
                vec![]
            }
        };
        let dets = |t: f64, run: usize| truck_boxes(t, run, 100.0, &|_| None);
        let end = |boundaries: &[f64]| {
            let night = painted_night_with(
                "steady-2",
                ReportSettings::default(),
                66.0,
                &scene,
                &dets,
                boundaries,
            );
            let (truck, _) = night.started[0];
            night.ended.iter().find(|e| e.0 == truck).map(|e| e.1)
        };
        assert_eq!(end(&[]), Some(63 * SEC));
        assert_eq!(end(&[62.45]), Some(63_500 * MS));
    }

    /// On `steady-1`: a parked car of 8 by 4 motion cells, last measured at 60 s, shifts five
    /// cells and stops at 60.5 s; the detector misses it at 61 and 62 s and finds it displaced from 63 s. The displaced
    /// box overlaps the still box by 0.23, under the still gate's 0.5, so it starts a new track; the car's own track is
    /// only being held, so the new track takes its still box as its origin, the displacement counts as movement and
    /// opens an incident, the same with the vacated rule as without it. The held track ends when its hold runs out.
    #[test]
    fn a_car_displaced_while_its_key_waits_opens_the_same_incident_with_the_rule_on() {
        let h = 4.0 / 45.0;
        let parked = Rect::new(0.4, 0.4, 0.1, h).unwrap();
        let displaced = Rect::new(0.4625, 0.4, 0.1, h).unwrap();
        let scene = move |t: f64| vec![(if t < 60.5 { parked } else { displaced }, 200)];
        let dets = move |t: f64, _run: usize| {
            let r = if t <= 60.0 {
                Some(parked)
            } else if t < 63.0 {
                None
            } else {
                Some(displaced)
            };
            r.map(|r| vec![(r, 0.8, VEHICLE)]).unwrap_or_default()
        };
        let on = painted_night("steady-1", ReportSettings::default(), 75.0, &scene, &dets);
        let off = painted_night(
            "steady-1",
            ReportSettings {
                vacated_us: 0,
                ..ReportSettings::default()
            },
            75.0,
            &scene,
            &dets,
        );
        let [(car, _), (displaced_car, _)] = on.started[..] else {
            panic!("{on:?}");
        };
        assert_eq!(on.opened.len(), 1, "{:?}", on.opened);
        assert_eq!(on.opened[0].tracks, vec![displaced_car]);
        let (_, end_at, last_us) = on.ended.iter().find(|e| e.0 == car).copied().unwrap();
        assert_eq!(last_us, 60 * SEC);
        assert_eq!(end_at, 70 * SEC);
        assert_eq!(on.opened, off.opened);
        assert_eq!(on.started, off.started);
        assert_eq!(on.ended, off.ended);
    }

    /// Review of the stillkeep package, 5.2, on `steady-1`: the parked car shifts five cells and stops at 60.5 s, and
    /// the detector finds it displaced at the very next run, before its tracker track has missed long enough to wait.
    /// The still gate refuses the displaced box (overlap 0.23), so it is a new track, which starts from the parked
    /// car's still box: the displacement counts, and it opens an incident, as when the car's own tracker track took
    /// the box before the still gate.
    #[test]
    fn a_car_displaced_between_two_runs_opens_an_incident() {
        let h = 4.0 / 45.0;
        let parked = Rect::new(0.4, 0.4, 0.1, h).unwrap();
        let displaced = Rect::new(0.4625, 0.4, 0.1, h).unwrap();
        let scene = move |t: f64| vec![(if t < 60.5 { parked } else { displaced }, 200)];
        let dets = move |t: f64, _run: usize| {
            vec![(if t <= 60.0 { parked } else { displaced }, 0.8, VEHICLE)]
        };
        let night = painted_night("steady-1", ReportSettings::default(), 75.0, &scene, &dets);
        let [(car, _), (moved, at)] = night.started[..] else {
            panic!("{night:?}");
        };
        assert!(at <= 62 * SEC, "{at}");
        assert_eq!(night.opened.len(), 1, "{:?}", night.opened);
        assert_eq!(night.opened[0].tracks, vec![moved]);
        assert!(!night.opened[0].tracks.contains(&car));
    }

    /// Review of the stillkeep package, 3, on `steady-2`: a passing car is first found merged with a parked truck, its
    /// box holding the truck's, and joins the truck's track on trial; three runs later it unmerges, the truck found
    /// again on its own box and the car on its own, past the truck. The car's tracker track is not still-gated or held,
    /// so it follows the car; its trial fails, and it goes on as its own track at once, the truck staying one still
    /// track. Returns the tracks started (by `Started` or `Confirmed`), the truck's track at the end and the incidents
    /// opened.
    fn car_unmerging_from_a_parked_truck() -> (Vec<TrackState>, TrackState, Vec<IncidentState>) {
        let truck = Rect::new(0.5, 0.3, 0.1, 0.1).unwrap();
        let mut step = CameraStep::new(default_camera_config()).unwrap();
        let mut next_id = id_source();
        let luma_buf = vec![80_u8; 640 * 360];
        let luma = Luma {
            data: &luma_buf,
            width: 640,
            height: 360,
            stride: 640,
        };
        let mut started: Vec<TrackState> = Vec::new();
        let mut opened = Vec::new();
        for i in 0..=(60 * 20) {
            let at_us = i * 50 * MS;
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            opened.extend(pic.step.incidents.into_iter().filter_map(|e| match e {
                IncidentEvent::Opened(st) => Some(st),
                _ => None,
            }));
            if let Some(ticket) = pic.ticket {
                let t = ticket.at_us as f64 / SEC as f64;
                let mut dets = Vec::new();
                if (40.0..40.3).contains(&t) {
                    let x = 0.35 + 0.1 * (t - 40.0) as f32;
                    dets.push((Rect::new(x, 0.3, 0.25, 0.1).unwrap(), 0.8, VEHICLE));
                } else {
                    dets.push((truck, 0.8, VEHICLE));
                    let x = 0.55 + 0.1 * (t - 40.3) as f32;
                    if t >= 40.3 && x < 0.85 {
                        dets.push((Rect::new(x, 0.3, 0.12, 0.1).unwrap(), 0.8, VEHICLE));
                    }
                }
                let out = step.detections(&ticket, dets, &mut next_id);
                for ev in &out.report.lifecycle {
                    if let Lifecycle::Started(st) | Lifecycle::Confirmed(st) = ev
                        && !started.iter().any(|s| s.id == st.id)
                    {
                        started.push(st.clone());
                    }
                }
                opened.extend(out.incidents.into_iter().filter_map(|e| match e {
                    IncidentEvent::Opened(st) => Some(st),
                    _ => None,
                }));
            }
        }
        let truck_now = step
            .report
            .live()
            .into_iter()
            .find(|s| s.last_rect.iou(truck) > 0.9)
            .cloned()
            .unwrap_or_else(|| panic!("no track on the truck: {:?}", step.report.live()));
        (started, truck_now, opened)
    }

    #[test]
    fn a_car_unmerging_from_a_parked_truck_goes_on_as_its_own_track_at_once() {
        let (started, truck, opened) = car_unmerging_from_a_parked_truck();
        let [first, car] = started.as_slice() else {
            panic!("{started:?}");
        };
        // The truck: one track, still from its first box, never moved.
        assert_eq!(truck.id, first.id);
        assert_eq!(truck.stationary_since_us, Some(100 * MS));
        assert_eq!(truck.moved_us, None);
        // The car: its own track from the run it unmerged, confirmed there (its tracker track has its hits).
        assert_eq!(car.start_us, 40_300 * MS, "{car:?}");
        assert_eq!(car.confirmed_us, Some(car.start_us));
        assert_eq!(opened.len(), 1, "{opened:?}");
        assert_eq!(opened[0].tracks, vec![car.id]);
    }

    #[test]
    fn a_car_passing_a_parked_truck_opens_an_incident() {
        let truck = Rect::new(0.716, 0.11, 0.107, 0.096).unwrap();
        let mut step = CameraStep::new(default_camera_config()).unwrap();
        let mut next_id = id_source();
        let luma_buf = vec![80_u8; 640 * 360];
        let luma = Luma {
            data: &luma_buf,
            width: 640,
            height: 360,
            stride: 640,
        };
        let mut opened = Vec::new();
        let mut truck_id = None;
        for i in 0..=(80 * 20) {
            let at_us = i * 50 * MS;
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            opened.extend(pic.step.incidents.into_iter().filter_map(|e| match e {
                IncidentEvent::Opened(st) => Some(st),
                _ => None,
            }));
            if let Some(ticket) = pic.ticket {
                let t = ticket.at_us as f64 / SEC as f64;
                let mut dets = vec![(truck, 0.8, VEHICLE)];
                if (50.0..55.0).contains(&t) {
                    // Along the street below the truck, right to left, at 0.16 of the width a second.
                    let x = 0.9 - 0.16 * (t - 50.0) as f32;
                    dets.push((Rect::new(x, 0.25, 0.09, 0.07).unwrap(), 0.8, VEHICLE));
                }
                let out = step.detections(&ticket, dets, &mut next_id);
                for ev in &out.report.lifecycle {
                    if let Lifecycle::Started(st) = ev {
                        truck_id.get_or_insert(st.id);
                    }
                }
                opened.extend(out.incidents.into_iter().filter_map(|e| match e {
                    IncidentEvent::Opened(st) => Some(st),
                    _ => None,
                }));
            }
        }

        assert_eq!(opened.len(), 1, "{opened:?}");
        let activity = opened[0].activity_start_us;
        assert!(
            (50 * SEC..=51 * SEC).contains(&activity),
            "activity from {activity}"
        );
        assert_eq!(opened[0].tracks.len(), 1);
        assert!(!opened[0].tracks.contains(&truck_id.unwrap()));
    }

    /// A truck parked at (0.5, 0.3) from the start; at 40 s the detector first finds a van passing in front of it, its
    /// box holding the truck's and sharing its right corners (an overlap of 0.4), driving right at 0.1 of the width a
    /// second, and misses the truck while the van covers half of it. Returns the tracks started, the track on the
    /// truck's place at 80 s and the incidents opened.
    fn van_passing_a_parked_truck(
        tracker: TrackerSettings,
        report: ReportSettings,
    ) -> (Vec<Uuid>, TrackState, Vec<IncidentState>) {
        let truck = Rect::new(0.5, 0.3, 0.1, 0.1).unwrap();
        let mut step = CameraStep::new(CameraConfig {
            tracker,
            report,
            ..default_camera_config()
        })
        .unwrap();
        let mut next_id = id_source();
        let luma_buf = vec![80_u8; 640 * 360];
        let luma = Luma {
            data: &luma_buf,
            width: 640,
            height: 360,
            stride: 640,
        };
        let mut started = Vec::new();
        let mut opened = Vec::new();
        for i in 0..=(80 * 20) {
            let at_us = i * 50 * MS;
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            opened.extend(pic.step.incidents.into_iter().filter_map(|e| match e {
                IncidentEvent::Opened(st) => Some(st),
                _ => None,
            }));
            if let Some(ticket) = pic.ticket {
                let t = ticket.at_us as f64 / SEC as f64;
                let x = 0.35 + 0.1 * (t - 40.0) as f32;
                let van = (t >= 40.0 && x < 0.75).then(|| Rect::new(x, 0.3, 0.25, 0.1).unwrap());
                let mut dets = Vec::new();
                if van.is_none_or(|v| truck.contained_fraction(v) < 0.5) {
                    dets.push((truck, 0.8, VEHICLE));
                }
                if let Some(v) = van {
                    dets.push((v, 0.8, VEHICLE));
                }
                let out = step.detections(&ticket, dets, &mut next_id);
                for ev in &out.report.lifecycle {
                    // A tracker track parting at its third hit starts its sent track confirmed.
                    if let Lifecycle::Started(st) | Lifecycle::Confirmed(st) = ev
                        && !started.contains(&st.id)
                    {
                        started.push(st.id);
                    }
                }
                opened.extend(out.incidents.into_iter().filter_map(|e| match e {
                    IncidentEvent::Opened(st) => Some(st),
                    _ => None,
                }));
            }
        }
        let truck_now = step
            .report
            .live()
            .into_iter()
            .find(|s| s.last_rect.iou(truck) > 0.9)
            .cloned()
            .unwrap_or_else(|| panic!("no track on the truck: {:?}", step.report.live()));
        (started, truck_now, opened)
    }

    #[test]
    fn a_van_passing_in_front_of_a_parked_truck_leaves_it_one_still_track() {
        let (started, truck, opened) =
            van_passing_a_parked_truck(default_camera_config().tracker, ReportSettings::default());
        // The truck keeps its track and its still period through the van's pass: the client keeps drawing it faint.
        assert_eq!(truck.id, started[0], "{started:?}");
        assert_eq!(truck.stationary_since_us, Some(100 * MS));
        assert_eq!(truck.moved_us, None);
        // The van is a track of its own, and the only incident is its.
        assert_eq!(started.len(), 2, "{started:?}");
        assert_eq!(opened.len(), 1, "{opened:?}");
        assert_eq!(opened[0].tracks, vec![started[1]]);

        // With the still gate, the hold, the trial and the second box away all off, as before them, the van takes the
        // truck's tracker track and drives off with its track, and the truck, found again, is a new track.
        let (started, truck, opened) = van_passing_a_parked_truck(
            TrackerSettings {
                still_iou: 0.0,
                still_lost_us: 0,
                ..default_camera_config().tracker
            },
            ReportSettings {
                join_trial: false,
                stationary_leave_samples: 1,
                ..ReportSettings::default()
            },
        );
        assert_ne!(truck.id, started[0], "{started:?}");
        assert_eq!(opened.len(), 1, "{opened:?}");
        assert_eq!(opened[0].tracks, vec![started[0]]);
    }

    /// What a stream break does to the Driveway truck: parked and seen from the start, pictures every 50 ms from
    /// `start` to 40 s after it; then, if `stall`, the watchdog calls a stall at 42 s; then pictures again from `resume`
    /// seconds (before the last picture: time went backwards) for `for_s` seconds, the truck still there. Returns the tracks started, the tracks ended,
    /// the incidents opened and the truck's live track at the end.
    struct Break {
        started: Vec<TrackState>,
        ended: Vec<TrackState>,
        opened: usize,
        live: TrackState,
    }

    fn truck_through_a_break(
        report: ReportSettings,
        start: f64,
        stall: bool,
        resume: f64,
        for_s: f64,
    ) -> Break {
        let truck = Rect::new(0.716, 0.11, 0.107, 0.096).unwrap();
        let mut step = CameraStep::new(CameraConfig {
            report,
            ..default_camera_config()
        })
        .unwrap();
        let mut next_id = id_source();
        let luma_buf = vec![80_u8; 640 * 360];
        let luma = Luma {
            data: &luma_buf,
            width: 640,
            height: 360,
            stride: 640,
        };
        let mut started = Vec::new();
        let mut ended = Vec::new();
        let mut opened = 0;
        let resume_us = (resume * SEC as f64).round() as Us;
        let start_us = (start * SEC as f64).round() as Us;
        let times = (0..=(40 * 20))
            .map(|i| start_us + i * 50 * MS)
            .chain((0..=((for_s * 20.0) as i64)).map(|i| resume_us + i * 50 * MS));
        let mut stalled = !stall;
        for at_us in times {
            if !stalled && at_us == resume_us {
                stalled = true;
                let out = step.stall(start_us + 42 * SEC);
                for ev in &out.report.lifecycle {
                    if let Lifecycle::Ended(st) = ev {
                        ended.push(st.clone());
                    }
                }
            }
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            for ev in &pic.step.report.lifecycle {
                if let Lifecycle::Ended(st) = ev {
                    ended.push(st.clone());
                }
            }
            opened += pic
                .step
                .incidents
                .iter()
                .filter(|e| matches!(e, IncidentEvent::Opened(_)))
                .count();
            if let Some(ticket) = pic.ticket {
                let out = step.detections(&ticket, vec![(truck, 0.8, VEHICLE)], &mut next_id);
                for ev in &out.report.lifecycle {
                    match ev {
                        Lifecycle::Started(st) => started.push(st.clone()),
                        Lifecycle::Ended(st) => ended.push(st.clone()),
                        _ => {}
                    }
                }
                opened += out
                    .incidents
                    .iter()
                    .filter(|e| matches!(e, IncidentEvent::Opened(_)))
                    .count();
            }
        }
        let live = match step.report.live().as_slice() {
            [one] => (*one).clone(),
            other => panic!("{other:?}"),
        };
        Break {
            started,
            ended,
            opened,
            live,
        }
    }

    /// The truck's two tracks, either side of the break, and the first one's end.
    fn either_side(b: &Break) -> (&TrackState, &TrackState, &TrackState) {
        let [first, after] = b.started.as_slice() else {
            panic!("{:?}", b.started);
        };
        let end = b
            .ended
            .iter()
            .find(|e| e.id == first.id)
            .unwrap_or_else(|| panic!("{:?}", b.ended));
        assert_eq!(end.stationary_since_us, Some(100 * MS));
        (first, after, end)
    }

    #[test]
    fn a_stream_break_does_not_relight_a_parked_truck() {
        // A 5 s gap: the break ends the truck's track as a source reset, as before; the track that finds it after is
        // still from the first one's anchor at once, so it is drawn faint from its first box.
        let gap = truck_through_a_break(ReportSettings::default(), 0.0, false, 45.0, 15.0);
        let (_, after, end) = either_side(&gap);
        assert_eq!(end.end, Some(EndReason::SourceReset));
        assert!(after.start_us >= 45 * SEC);
        assert_eq!(after.stationary_since_us, Some(100 * MS));
        assert_eq!(gap.opened, 0);

        // A 70 s gap, longer than remember_us (60 s), inside remember_break_us (120 s): the same.
        let long = truck_through_a_break(ReportSettings::default(), 0.0, false, 110.0, 15.0);
        let (_, after, _) = either_side(&long);
        assert_eq!(after.stationary_since_us, Some(100 * MS));
        assert_eq!(long.opened, 0);
        // With break memory off the truck starts afresh after it.
        let off = truck_through_a_break(
            ReportSettings {
                remember_break_us: 0,
                ..ReportSettings::default()
            },
            0.0,
            false,
            110.0,
            15.0,
        );
        let (_, after, _) = either_side(&off);
        assert_eq!(after.stationary_since_us, None);

        // A stall called by the watchdog at 42 s, pictures again from 50 s: the track ends `stalled`, and the truck is
        // still at once after.
        let stall = truck_through_a_break(ReportSettings::default(), 0.0, true, 50.0, 15.0);
        let (_, after, end) = either_side(&stall);
        assert_eq!(end.end, Some(EndReason::Stalled));
        assert_eq!(after.stationary_since_us, Some(100 * MS));
        assert_eq!(stall.opened, 0);
    }

    #[test]
    fn a_still_period_from_before_time_went_backwards_is_not_taken_over() {
        // The pictures go back from 40 s to 5 s (a camera's clock set back): the truck's period, last seen at 40 s, is
        // from the future of the new pictures. The new track does not take it; it starts afresh and is stationary 30 s
        // after its own first box, not from the old anchor of 0.1 s.
        let back = truck_through_a_break(ReportSettings::default(), 0.0, false, 5.0, 40.0);
        let (_, after, end) = either_side(&back);
        assert_eq!(end.end, Some(EndReason::SourceReset));
        assert_eq!(after.stationary_since_us, None);
        let since = back
            .live
            .stationary_since_us
            .expect("stationary after 30 s");
        assert!((5 * SEC..6 * SEC).contains(&since), "{since}");
        assert_eq!(back.opened, 0);

        // The pictures run from 20 s to 60 s and go back to 5 s, before the truck's still anchor (20.1 s) too.
        let before = truck_through_a_break(ReportSettings::default(), 20.0, false, 5.0, 40.0);
        let [first, after] = before.started.as_slice() else {
            panic!("{:?}", before.started);
        };
        assert!((20 * SEC..21 * SEC).contains(&first.start_us));
        assert_eq!(after.stationary_since_us, None);
        let since = before
            .live
            .stationary_since_us
            .expect("stationary after 30 s");
        assert!((5 * SEC..6 * SEC).contains(&since), "{since}");
        assert_eq!(before.opened, 0);
    }

    #[test]
    fn walking_person_opens_and_closes() {
        let mut step = CameraStep::new(default_camera_config()).unwrap();
        let mut next_id = id_source();
        let mut luma_buf = vec![80_u8; 640 * 360];

        let mut started_at = None;
        let mut confirmed_at = None;
        let mut moved_at = None;
        let mut opened = None;
        let mut cue_starts = Vec::new();
        let mut cue_ends = Vec::new();
        let mut first_snapshot_at = None;
        let mut run_times_10_to_16 = Vec::new();
        let mut track_ended_at = None;
        let mut ended_state = None;
        let mut closed = None;
        let mut closed_at_picture = None;

        for i in 0..=600 {
            let at_us = i * 50 * MS;
            let person = walking_person_box(at_us, 10 * SEC, 15 * SEC);
            paint_luma(&mut luma_buf, 640, 360, person);
            let luma = Luma {
                data: &luma_buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            for ev in &pic.step.incidents {
                match ev {
                    IncidentEvent::Closed(st) => {
                        closed = Some(st.clone());
                        closed_at_picture = Some(at_us);
                    }
                    IncidentEvent::Cue(RecordingCue::Start { at_us: cue_us, .. }) => {
                        cue_starts.push((at_us, *cue_us));
                    }
                    IncidentEvent::Cue(RecordingCue::End { at_us: cue_us, .. }) => {
                        cue_ends.push((at_us, *cue_us));
                    }
                    _ => {}
                }
            }
            if let Some(ticket) = pic.ticket {
                if (10 * SEC..=16 * SEC).contains(&ticket.at_us) {
                    run_times_10_to_16.push(ticket.at_us);
                }
                let dets = person.map(|r| vec![(r, 0.8, PERSON)]).unwrap_or_default();
                let out = step.detections(&ticket, dets, &mut next_id);

                if ticket.at_us == 10 * SEC {
                    assert!(out.report.ops.is_empty());
                    assert!(out.report.lifecycle.is_empty());
                    assert!(step.live_tracks().is_empty());
                    assert_eq!(step.core.tracker.len(), 1);
                    assert!(step.core.tracker.confirmed_at(10 * SEC).is_empty());
                }
                if (15_100 * MS..=15_900 * MS).contains(&ticket.at_us) {
                    assert_eq!(step.live_tracks().len(), 1);
                    assert!(step.incidents.any_active(ticket.at_us));
                }
                for ev in &out.report.lifecycle {
                    match ev {
                        Lifecycle::Started(st) => {
                            started_at = Some((ticket.at_us, st.start_us));
                        }
                        Lifecycle::Confirmed(st) => {
                            confirmed_at = Some((ticket.at_us, st.confirmed_us));
                        }
                        Lifecycle::Changed(st) if st.moved_us.is_some() && moved_at.is_none() => {
                            moved_at = Some((ticket.at_us, st.moved_us));
                        }
                        Lifecycle::Ended(st) => {
                            track_ended_at = Some(ticket.at_us);
                            ended_state = Some(st.clone());
                            assert!(out.report.ops.contains(&Op::End { id: st.id }));
                        }
                        _ => {}
                    }
                }
                for ev in &out.incidents {
                    match ev {
                        IncidentEvent::Opened(st) => opened = Some((ticket.at_us, st.clone())),
                        IncidentEvent::Cue(RecordingCue::Start { at_us: cue_us, .. }) => {
                            cue_starts.push((ticket.at_us, *cue_us));
                        }
                        IncidentEvent::Cue(RecordingCue::End { at_us: cue_us, .. }) => {
                            cue_ends.push((ticket.at_us, *cue_us));
                        }
                        _ => {}
                    }
                }
                if let Some(ask) = &out.snapshot
                    && first_snapshot_at.is_none()
                {
                    first_snapshot_at = Some(ask.at_us);
                }
            }
        }

        assert_eq!(started_at, Some((10_100 * MS, 10_100 * MS)));
        assert_eq!(confirmed_at, Some((10_200 * MS, Some(10_200 * MS))));
        assert_eq!(moved_at, Some((10_400 * MS, Some(10_400 * MS))));

        let (opened_run, opened_state) = opened.expect("incident should open");
        assert_eq!(opened_run, 10_400 * MS);
        assert_eq!(opened_state.activity_start_us, 10_400 * MS);
        assert_eq!(opened_state.start_us, 5_400 * MS);
        assert_eq!(cue_starts, vec![(10_400 * MS, 10_400 * MS)]);
        assert_eq!(first_snapshot_at, Some(10_400 * MS));

        let expected_10_to_16: Vec<Us> = (100..=160).map(|k| k * 100 * MS).collect();
        assert_eq!(run_times_10_to_16, expected_10_to_16);

        assert_eq!(track_ended_at, Some(16 * SEC));
        let ended = ended_state.expect("track should end");
        assert_eq!(ended.end, Some(EndReason::Lost));
        assert_eq!(ended.last_us, 15 * SEC);
        assert_eq!(cue_ends, vec![(16 * SEC, 16 * SEC)]);

        assert_eq!(closed_at_picture, Some(25 * SEC));
        let closed = closed.expect("incident should close");
        assert_eq!(closed.end_us, Some(25 * SEC));
        assert_eq!(closed.activity_end_us, 15 * SEC);
        assert_eq!(closed.close, Some(CloseReason::Ended));
    }

    /// The walking person of [`walking_person_opens_and_closes`] with `record_classes` as given and the clutter
    /// filter on or off (on, the recording cues come from the unfiltered grouping): its incident opens and closes the
    /// same, and its recording cues are the incident's only when the list records people.
    fn walking_person_with(
        record: &[sw_geom::ClassCode],
        clutter: sw_motion::Clutter,
    ) -> (Vec<IncidentState>, Vec<RecordingCue>) {
        walking_with(record, clutter, |_| PERSON)
    }

    /// The walking box of [`walking_person_with`], each detection of it labelled `class_at(at_us)`.
    fn walking_with(
        record: &[sw_geom::ClassCode],
        clutter: sw_motion::Clutter,
        class_at: impl Fn(Us) -> sw_geom::ClassCode,
    ) -> (Vec<IncidentState>, Vec<RecordingCue>) {
        moving_with(
            record,
            clutter,
            30 * SEC,
            |_| {},
            |at_us| walking_person_box(at_us, 10 * SEC, 15 * SEC),
            class_at,
        )
    }

    /// A box at `box_at` (painted, and given to the detector at each run with `class_at`'s class) for `until_us`, on
    /// the test camera as `tune` changes it: the incidents opened and closed, and the recording cues.
    fn moving_with(
        record: &[sw_geom::ClassCode],
        clutter: sw_motion::Clutter,
        until_us: Us,
        tune: impl FnOnce(&mut CameraConfig),
        box_at: impl Fn(Us) -> Option<Rect>,
        class_at: impl Fn(Us) -> sw_geom::ClassCode,
    ) -> (Vec<IncidentState>, Vec<RecordingCue>) {
        let mut cfg = default_camera_config();
        tune(&mut cfg);
        cfg.motion.clutter = clutter;
        cfg.incidents.record_classes = sw_incident::RecordClasses::only(record).unwrap();
        let mut step = CameraStep::new(cfg).unwrap();
        let mut next_id = id_source();
        let mut luma_buf = vec![80_u8; 640 * 360];
        let (mut incidents, mut cues) = (Vec::new(), Vec::new());
        let mut take = |events: &[IncidentEvent]| {
            for ev in events {
                match ev {
                    IncidentEvent::Opened(st) | IncidentEvent::Closed(st) => {
                        incidents.push(st.clone())
                    }
                    IncidentEvent::Cue(cue) => cues.push(*cue),
                    _ => {}
                }
            }
        };
        for i in 0..=until_us / (50 * MS) {
            let at_us = i * 50 * MS;
            let person = box_at(at_us);
            paint_luma(&mut luma_buf, 640, 360, person);
            let luma = Luma {
                data: &luma_buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            take(&pic.step.incidents);
            if let Some(ticket) = pic.ticket {
                let dets = person
                    .map(|r| vec![(r, 0.8, class_at(ticket.at_us))])
                    .unwrap_or_default();
                take(&step.detections(&ticket, dets, &mut next_id).incidents);
            }
        }
        (incidents, cues)
    }

    /// A camera recording for `record` (everything when empty), from 6 s to `until`, whose detector finds `boxes` at each
    /// picture time: every sent track as it last was, and the incidents and cues.
    fn play(
        record: &[ClassCode],
        until: Us,
        boxes: impl Fn(Us) -> Vec<(Rect, f32, ClassCode)>,
    ) -> (Vec<TrackState>, Vec<IncidentState>, Vec<RecordingCue>) {
        let mut cfg = default_camera_config();
        if !record.is_empty() {
            cfg.incidents.record_classes = sw_incident::RecordClasses::only(record).unwrap();
        }
        let mut step = CameraStep::new(cfg).unwrap();
        let mut next_id = id_source();
        let mut luma_buf = vec![80_u8; 640 * 360];
        let mut tracks: Vec<TrackState> = Vec::new();
        let mut incidents: Vec<IncidentState> = Vec::new();
        let mut cues = Vec::new();
        let person =
            |boxes: &[(Rect, f32, ClassCode)]| boxes.iter().find(|b| b.2 == PERSON).map(|b| b.0);
        let mut take = |events: &[IncidentEvent]| {
            for ev in events {
                match ev {
                    IncidentEvent::Opened(st)
                    | IncidentEvent::Changed(st)
                    | IncidentEvent::Closed(st) => {
                        match incidents.iter_mut().find(|i| i.id == st.id) {
                            Some(i) => *i = st.clone(),
                            None => incidents.push(st.clone()),
                        }
                    }
                    IncidentEvent::Cue(cue) => cues.push(*cue),
                    _ => {}
                }
            }
        };
        for i in 60..=until / (100 * MS) {
            let at_us = i * 100 * MS;
            paint_luma(&mut luma_buf, 640, 360, person(&boxes(at_us)));
            let luma = Luma {
                data: &luma_buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            take(&pic.step.incidents);
            if let Some(ticket) = pic.ticket {
                let out = step.detections(&ticket, boxes(ticket.at_us), &mut next_id);
                take(&out.incidents);
                for ev in out.report.lifecycle {
                    let (Lifecycle::Started(st)
                    | Lifecycle::Confirmed(st)
                    | Lifecycle::Changed(st)
                    | Lifecycle::Ended(st)) = ev;
                    match tracks.iter_mut().find(|t| t.id == st.id) {
                        Some(t) => *t = st,
                        None => tracks.push(st),
                    }
                }
            }
        }
        (tracks, incidents, cues)
    }

    /// Someone on a two-wheeler (`wheels`) crossing the picture between 10 and 15 s, who stops, gets off at 15 s and
    /// walks away from it until 20 s, when they are gone from the picture; the two-wheeler stays.
    fn ride_through(
        record: &[ClassCode],
        wheels: ClassCode,
    ) -> (Vec<TrackState>, Vec<IncidentState>, Vec<RecordingCue>) {
        play(record, 35 * SEC, |at_us| {
            let t = at_us as f32 / SEC as f32;
            if t < 10.0 {
                return Vec::new();
            }
            let x = 0.1 + 0.1 * (t.min(15.0) - 10.0);
            let walked = 0.06 * (t.clamp(15.0, 20.0) - 15.0);
            let mut boxes = vec![(Rect::new(x, 0.46, 0.06, 0.08).unwrap(), 0.7, wheels)];
            if t < 20.0 {
                let person = Rect::new(x + 0.015 + walked, 0.40, 0.03, 0.12).unwrap();
                boxes.push((person, 0.8, PERSON));
            }
            boxes
        })
    }

    /// Someone gets on a bicycle parked for 40 s and rides off slowly: its track ends as theirs becomes a cyclist's, so
    /// another bicycle that stops in its place 7 s later is not taken for it.
    #[test]
    fn riding_off_on_a_bicycle_parked_for_long_ends_its_track() {
        let (tracks, ..) = play(&[], 60 * SEC, |at_us| {
            let t = at_us as f32 / SEC as f32;
            let bicycle = |x: f32| (Rect::new(x, 0.46, 0.06, 0.08).unwrap(), 0.7);
            let mut boxes = Vec::new();
            if t >= 10.0 {
                let x = 0.2 + 0.03 * (t - 50.0).max(0.0);
                let (rect, confidence) = bicycle(x);
                boxes.push((rect, confidence, sw_geom::BICYCLE));
                if t >= 48.0 {
                    let person = Rect::new(x + 0.015, 0.40, 0.03, 0.12).unwrap();
                    boxes.push((person, 0.8, PERSON));
                }
            }
            if t >= 57.0 {
                let (rect, confidence) = bicycle(0.2);
                boxes.push((rect, confidence, sw_geom::BICYCLE));
            }
            boxes
        });
        let classes: Vec<ClassCode> = tracks.iter().map(|t| t.class).collect();
        assert_eq!(
            classes,
            [sw_geom::BICYCLE, sw_geom::CYCLIST, sw_geom::BICYCLE]
        );
        assert!(tracks[0].stationary_since_us.is_some() && tracks[0].end.is_some());
        assert_eq!(tracks[1].end, None);
        assert_eq!(tracks[2].stationary_since_us, None, "a place of its own");
    }

    /// Whoever gets on a parked bicycle hides half of it, so the tracker follows it anew, holding the whole one unseen
    /// where it stood. Ridden off, slowly, both are over.
    #[test]
    fn riding_off_on_a_half_hidden_parked_bicycle_ends_its_track() {
        let (tracks, ..) = play(&[], 53 * SEC, |at_us| {
            let t = at_us as f32 / SEC as f32;
            let mut boxes = Vec::new();
            if t >= 10.0 {
                let x = 0.2 + 0.01 * (t - 50.0).max(0.0);
                let w = if t >= 46.0 { 0.028 } else { 0.06 };
                let bicycle = Rect::new(x, 0.46, w, 0.08).unwrap();
                boxes.push((bicycle, 0.7, sw_geom::BICYCLE));
                if t >= 46.0 {
                    boxes.push((Rect::new(x, 0.40, 0.03, 0.12).unwrap(), 0.8, PERSON));
                }
            }
            boxes
        });
        let ended: Vec<(ClassCode, bool)> =
            tracks.iter().map(|t| (t.class, t.end.is_some())).collect();
        assert_eq!(ended, [(sw_geom::BICYCLE, true), (sw_geom::CYCLIST, false)]);
    }

    /// One cyclist is one track and one incident, a cyclist's; the bicycle they leave behind starts a track that has not
    /// moved, so it opens none.
    #[test]
    fn a_cyclist_is_one_track_and_one_incident_and_the_bicycle_left_behind_opens_none() {
        let (tracks, incidents, _) = ride_through(&[], sw_geom::BICYCLE);
        let classes: Vec<ClassCode> = tracks.iter().map(|t| t.class).collect();
        assert_eq!(classes, [sw_geom::CYCLIST, sw_geom::BICYCLE]);
        assert!(tracks[0].moved_us.is_some() && tracks[1].moved_us.is_none());
        assert_eq!(incidents.len(), 1);
        assert_eq!(incidents[0].classes, [sw_geom::CYCLIST]);
        assert_eq!(incidents[0].tracks, [tracks[0].id]);
        // With a class map from before vehicles had kinds, a person and a vehicle as before.
        let (tracks, incidents, _) = ride_through(&[], VEHICLE);
        let classes: Vec<ClassCode> = tracks.iter().map(|t| t.class).collect();
        assert_eq!(classes, [VEHICLE, PERSON]);
        assert_eq!(incidents.len(), 1);
        assert_eq!(incidents[0].classes, [PERSON, VEHICLE]);
    }

    /// A camera that records people records a rider, and so does one that records vehicles or that kind of two-wheeler
    /// alone, as when the two-wheeler was a track of its own; one that records animals or cars does not.
    #[test]
    fn a_rider_records_for_people_and_for_what_they_ride() {
        use sw_geom::{ANIMAL, BICYCLE, CYCLIST, MOTORCYCLE};
        for (record, wheels, records) in [
            (PERSON, BICYCLE, true),
            (CYCLIST, BICYCLE, true),
            (VEHICLE, BICYCLE, true),
            (BICYCLE, BICYCLE, true),
            (MOTORCYCLE, MOTORCYCLE, true),
            (MOTORCYCLE, BICYCLE, false),
            (201, BICYCLE, false),
            (ANIMAL, BICYCLE, false),
        ] {
            let (_, incidents, cues) = ride_through(&[record], wheels);
            assert_eq!(incidents.len(), 1);
            let starts = cues
                .iter()
                .filter(|c| matches!(c, RecordingCue::Start { .. }))
                .count();
            assert_eq!(starts, usize::from(records), "{record} for {wheels}");
        }
    }

    #[test]
    fn record_classes_decides_whether_a_walking_person_records() {
        for clutter in [sw_motion::Clutter::Off, sw_motion::Clutter::Normal] {
            let (any, recorded) = walking_person_with(&[PERSON], clutter);
            assert_eq!(
                recorded,
                vec![
                    RecordingCue::Start {
                        at_us: 10_400 * MS,
                        from_us: 5_400 * MS,
                    },
                    RecordingCue::End {
                        at_us: 16 * SEC,
                        until_us: 25 * SEC,
                    },
                ],
                "{clutter:?}"
            );
            let (vehicles, none) = walking_person_with(&[sw_geom::VEHICLE], clutter);
            assert_eq!(none, vec![], "{clutter:?}");
            assert_eq!(vehicles, any, "{clutter:?}: the incident is the same");
            assert_eq!(any.len(), 2, "{clutter:?}: opened and closed");
        }
    }

    /// A track the detector first labels Animal and later Cat, with Cats listed, starts its
    /// recording once the Cat labels come, from the incident's start (its pre-roll included), once; the incident and
    /// its class are what they were before record classes for the same input.
    #[test]
    fn a_kind_recognised_later_starts_the_recording_with_the_pre_roll() {
        const ANIMAL: sw_geom::ClassCode = 3;
        const CAT: sw_geom::ClassCode = 302;
        let later = |at_us: Us| if at_us < 12 * SEC { ANIMAL } else { CAT };
        for clutter in [sw_motion::Clutter::Off, sw_motion::Clutter::Normal] {
            let (incidents, cues) = walking_with(&[CAT], clutter, later);
            let (before, _) = walking_with(&[], clutter, later);
            assert_eq!(
                incidents, before,
                "{clutter:?}: the incident is what it was"
            );
            assert_eq!(incidents.len(), 2, "{clutter:?}: opened and closed");
            assert_eq!(
                incidents[0].classes,
                vec![ANIMAL],
                "{clutter:?}: the event's class"
            );
            let starts: Vec<_> = cues
                .iter()
                .filter_map(|cue| match *cue {
                    RecordingCue::Start { at_us, from_us } => Some((at_us, from_us)),
                    RecordingCue::End { .. } => None,
                })
                .collect();
            assert_eq!(starts.len(), 1, "{clutter:?}: one start, {cues:?}");
            let (at_us, from_us) = starts[0];
            assert!(
                at_us >= 12 * SEC,
                "{clutter:?}: not before the first Cat label: {at_us}"
            );
            assert_eq!(
                from_us, incidents[0].start_us,
                "{clutter:?}: from the incident's start"
            );
            assert_eq!(
                from_us,
                5_400 * MS,
                "{clutter:?}: the pre-roll before the incident"
            );
            assert_eq!(
                cues.last(),
                Some(&RecordingCue::End {
                    at_us: 16 * SEC,
                    until_us: 25 * SEC,
                }),
                "{clutter:?}"
            );
        }
    }

    /// A length split carries the class evidence over, as recording carries on
    /// through it (7.1 rule 5). One live track, sent as Animal, walks back and forth from 10 s and is labelled Cat from
    /// 12 s to 15 s, then only Animal. Its incident reaches the 15 s length limit and splits at 20.4 s, and the track
    /// goes on in a second incident. With Cats listed, the recording starts once at the first Cat label and carries on
    /// through the split as one recording, with no End there.
    #[test]
    fn a_split_carries_a_cat_seen_before_it_over_as_one_recording() {
        const ANIMAL: sw_geom::ClassCode = 3;
        const CAT: sw_geom::ClassCode = 302;
        let path = |at_us: Us| {
            if at_us < 10 * SEC {
                return None;
            }
            // 0.20 to 0.70 and back, at 0.1 a second.
            let phase = ((at_us - 10 * SEC) as f64 / SEC as f64 * 0.1) % 1.0;
            let x = 0.20 + if phase < 0.5 { phase } else { 1.0 - phase };
            Some(Rect::new(x as f32, 0.5, 0.05, 0.2).unwrap())
        };
        let class_at = |at_us: Us| {
            if (12 * SEC..15 * SEC).contains(&at_us) {
                CAT
            } else {
                ANIMAL
            }
        };
        let split = |cfg: &mut CameraConfig| cfg.incidents.max_len_us = 15 * SEC;
        let (incidents, cues) = moving_with(
            &[CAT],
            sw_motion::Clutter::Off,
            40 * SEC,
            split,
            path,
            class_at,
        );
        let mut ids: Vec<Uuid> = incidents.iter().map(|s| s.id).collect();
        ids.dedup();
        assert!(ids.len() >= 2, "a split: {incidents:?}");
        let first = incidents.iter().rfind(|s| s.id == ids[0]).unwrap();
        let second = incidents.iter().find(|s| s.id == ids[1]).unwrap();
        assert_eq!(first.tracks, second.tracks, "on one live track");
        assert_eq!(first.close, Some(CloseReason::Split));
        let split_us = first.end_us.expect("the first incident closed");
        assert_eq!(second.start_us, split_us);
        let starts: Vec<_> = cues
            .iter()
            .filter_map(|cue| match *cue {
                RecordingCue::Start { at_us, .. } => Some(at_us),
                RecordingCue::End { .. } => None,
            })
            .collect();
        assert_eq!(starts.len(), 1, "one recording: {cues:?}");
        assert!((12 * SEC..split_us).contains(&starts[0]), "{cues:?}");
        assert!(
            !cues
                .iter()
                .any(|cue| matches!(cue, RecordingCue::End { at_us, .. } if *at_us <= split_us)),
            "no End at the split: {cues:?}"
        );
    }

    #[test]
    fn detection_mask_drops_boxes() {
        let mask_poly = rect_polygon(0.15, 0.45, 0.85, 0.80);
        let mut cfg = default_camera_config();
        cfg.motion_mask = build_mask(std::slice::from_ref(&mask_poly), &[]);
        cfg.detection_masks = vec![mask_poly];

        let mut step = CameraStep::new(cfg).unwrap();
        let mut next_id = id_source();
        let mut luma_buf = vec![80_u8; 640 * 360];

        for i in 0..=600 {
            let at_us = i * 50 * MS;
            let person = walking_person_box(at_us, 10 * SEC, 15 * SEC);
            paint_luma(&mut luma_buf, 640, 360, person);
            let luma = Luma {
                data: &luma_buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            assert!(pic.step.report.ops.is_empty());
            assert!(pic.step.report.lifecycle.is_empty());
            assert!(pic.step.incidents.is_empty());
            if let Some(ticket) = pic.ticket {
                let dets = person.map(|r| vec![(r, 0.8, PERSON)]).unwrap_or_default();
                let out = step.detections(&ticket, dets, &mut next_id);
                assert!(out.report.ops.is_empty());
                assert!(out.report.lifecycle.is_empty());
                assert!(out.incidents.is_empty());
                assert!(out.snapshot.is_none());
            }
        }
        assert!(step.live_tracks().is_empty());
    }

    #[test]
    fn zones_flow_into_the_incident() {
        let zone_id = Uuid::from_u128(0xABCD);
        let mut cfg = default_camera_config();
        cfg.zones = vec![ZoneRule {
            id: zone_id,
            polygon: rect_polygon(0.30, 0.60, 0.55, 0.80),
            classes: vec![PERSON],
        }];

        let mut step = CameraStep::new(cfg).unwrap();
        let mut next_id = id_source();
        let mut luma_buf = vec![80_u8; 640 * 360];

        let mut track_zones = None;
        let mut incident_zones = None;

        for i in 0..=600 {
            let at_us = i * 50 * MS;
            let person = walking_person_box(at_us, 10 * SEC, 15 * SEC);
            paint_luma(&mut luma_buf, 640, 360, person);
            let luma = Luma {
                data: &luma_buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            for ev in &pic.step.incidents {
                if let IncidentEvent::Closed(st) = ev {
                    incident_zones = Some(st.zones.clone());
                }
            }
            if let Some(ticket) = pic.ticket {
                let dets = person.map(|r| vec![(r, 0.8, PERSON)]).unwrap_or_default();
                let out = step.detections(&ticket, dets, &mut next_id);
                for ev in &out.report.lifecycle {
                    if let Lifecycle::Ended(st) = ev {
                        track_zones = Some(st.zones.clone());
                    }
                }
            }
        }

        let tz = track_zones.expect("track should end with zones");
        assert_eq!(tz.len(), 1);
        assert_eq!(tz[0].0, zone_id);
        // Bottom-centre reaches x = 0.305 inside [0.30, 0.55] at 10.8 s, and the second
        // consecutive sent sample inside the zone is at 10.9 s (x = 0.315).
        assert_eq!(tz[0].1, 10_900 * MS);
        assert_eq!(incident_zones, Some(vec![zone_id]));
    }

    /// A car parked in view for 10 s of pictures, then nothing for `gap` (negative: time goes back), then 3 s more, all
    /// at `steady-1` as the server runs it. `lost`: the missing pictures were lost to the decoder. Returns the ends
    /// at the first picture after the gap, how many tracks were ever started, whether the epoch and the motion
    /// background were kept, and the track live at the end with its last sample's time.
    #[allow(clippy::type_complexity)]
    fn parked_across(
        gap: Us,
        lost: bool,
    ) -> (Vec<EndReason>, usize, bool, bool, Option<(Uuid, Us)>) {
        let mut step = CameraStep::new(CameraConfig {
            schedule: Schedule::named("steady-1").unwrap(),
            ..default_camera_config()
        })
        .unwrap();
        let mut next_id = id_source();
        let car = Rect::new(0.4, 0.5, 0.12, 0.1).unwrap();
        let mut buf = vec![80_u8; 640 * 360];
        paint_luma(&mut buf, 640, 360, Some(car));
        let (mut ends, mut started) = (Vec::new(), 0);
        let before = 100 * SEC;
        let after = before + gap;
        let times = (0..=200)
            .map(|i| before - 10 * SEC + i * 50 * MS)
            .chain((0..60).map(|i| after + i * 50 * MS));
        let (mut epoch, mut reference) = (0, 0);
        let (mut same_epoch, mut same_background) = (false, false);
        let mut last = 0;
        for (n, at_us) in times.enumerate() {
            if n == 201 {
                epoch = step.core.epoch();
                reference = step.motion.reference();
                if lost {
                    step.pictures_lost();
                }
            }
            let luma = Luma {
                data: &buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            if n == 201 {
                same_epoch = step.core.epoch() == epoch;
                same_background = step.motion.reference() == reference;
            }
            let mut records = pic.step.report.lifecycle;
            if let Some(ticket) = pic.ticket {
                let out = step.detections(&ticket, vec![(car, 0.8, VEHICLE)], &mut next_id);
                records.extend(out.report.lifecycle);
            }
            for record in records {
                match record {
                    Lifecycle::Ended(st) => ends.extend(st.end),
                    Lifecycle::Started(_) => started += 1,
                    _ => {}
                }
            }
            last = at_us;
        }
        let live = step.live_tracks();
        assert!(live.len() <= 1);
        let track = live.first().map(|t| (t.id, t.last_us));
        assert!(track.is_none_or(|(_, us)| last - us <= SEC));
        (ends, started, same_epoch, same_background, track)
    }

    #[test]
    fn a_parked_car_keeps_its_track_across_pictures_lost_to_the_decoder() {
        // Just over one key interval of 2 s, one of 4 s, and the longest gap carried.
        for gap in [2_040 * MS, 2_500 * MS, 4 * SEC, LOST_GAP_US] {
            let (ends, started, epoch, background, track) = parked_across(gap, true);
            assert_eq!(ends, [], "gap {gap}");
            assert_eq!(started, 1, "gap {gap}");
            assert!(epoch && background, "gap {gap}");
            assert!(track.is_some());
        }
        // Over the limit, time going back, and a gap with no loss behind it reset as ever.
        for (gap, lost) in [(LOST_GAP_US + 1, true), (-SEC, true), (2_500 * MS, false)] {
            let (ends, started, epoch, background, _) = parked_across(gap, lost);
            assert_eq!(ends, [EndReason::SourceReset], "gap {gap}");
            assert_eq!(started, 2, "gap {gap}");
            assert!(!epoch && !background, "gap {gap}");
        }
    }

    #[test]
    fn lost_pictures_are_forgiven_once() {
        let mut step = CameraStep::new(default_camera_config()).unwrap();
        let mut next_id = id_source();
        let buf = vec![80_u8; 640 * 360];
        let mut epoch_at = |step: &mut CameraStep, at_us: Us| {
            let luma = Luma {
                data: &buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            step.picture(at_us, luma, &mut next_id).unwrap();
            step.core.epoch()
        };
        let first = epoch_at(&mut step, SEC);
        step.pictures_lost();
        // A repeated time is a picture too: it takes the word, and the gap after it is a plain one.
        assert_eq!(epoch_at(&mut step, SEC), first);
        assert_eq!(epoch_at(&mut step, 4 * SEC), first + 1);
        step.pictures_lost();
        assert_eq!(epoch_at(&mut step, 7 * SEC), first + 1);
        assert_eq!(epoch_at(&mut step, 10 * SEC), first + 2);
    }

    #[test]
    fn a_picture_that_fails_takes_the_word_of_lost_pictures_with_it() {
        let mut step = CameraStep::new(default_camera_config()).unwrap();
        let mut next_id = id_source();
        let buf = vec![80_u8; 640 * 360];
        let luma = |data| Luma {
            data,
            width: 640,
            height: 360,
            stride: 640,
        };
        step.picture(SEC, luma(&buf), &mut next_id).unwrap();
        let (epoch, reference) = (step.core.epoch(), step.motion.reference());
        step.pictures_lost();
        assert!(
            step.picture(2 * SEC, luma(&[]), &mut next_id).is_err(),
            "a bad luma plane"
        );
        step.picture(4 * SEC, luma(&buf), &mut next_id).unwrap();
        assert_eq!(step.core.epoch(), epoch + 1);
        assert_ne!(step.motion.reference(), reference);
    }

    #[test]
    fn gap_ends_tracks_as_source_reset() {
        let mut step = CameraStep::new(default_camera_config()).unwrap();
        let mut next_id = id_source();
        let mut luma_buf = vec![80_u8; 640 * 360];

        let mut epoch_before_gap = None;
        let mut epoch_after_gap = None;
        let mut gap_picture_report = None;
        let mut cue_end_at_14_5 = false;
        let mut track2_started = None;
        let mut track2_confirmed = None;
        let mut track2_moved = None;
        let mut cue_start_at_14_9 = false;
        let mut opened_count = 0_usize;
        let mut closed_state = None;

        for i in 0..=600 {
            let at_us = i * 50 * MS;
            if at_us > 12 * SEC && at_us < 14_500 * MS {
                continue;
            }
            let person = walking_person_box(at_us, 10 * SEC, 15 * SEC);
            paint_luma(&mut luma_buf, 640, 360, person);
            let luma = Luma {
                data: &luma_buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            if at_us == 14_500 * MS {
                gap_picture_report = Some(pic.step.report.clone());
                epoch_after_gap = pic.ticket.as_ref().map(|t| t.epoch);
            }
            for ev in &pic.step.incidents {
                if let IncidentEvent::Closed(st) = ev {
                    closed_state = Some(st.clone());
                }
            }
            if let Some(ticket) = pic.ticket {
                if at_us == 12 * SEC {
                    epoch_before_gap = Some(ticket.epoch);
                }
                let dets = person.map(|r| vec![(r, 0.8, PERSON)]).unwrap_or_default();
                let out = step.detections(&ticket, dets, &mut next_id);

                if (14_500 * MS..=14_800 * MS).contains(&ticket.at_us) {
                    let open = step
                        .incidents
                        .open()
                        .expect("incident should stay open across gap");
                    assert_eq!(open.activity_end_us, 12 * SEC);
                    assert_eq!(open.tracks.len(), 1);
                }

                for ev in &out.report.lifecycle {
                    if ticket.at_us >= 14_500 * MS {
                        match ev {
                            Lifecycle::Started(st) => track2_started = Some(st.start_us),
                            Lifecycle::Confirmed(st) => track2_confirmed = st.confirmed_us,
                            Lifecycle::Changed(st)
                                if st.moved_us.is_some() && track2_moved.is_none() =>
                            {
                                track2_moved = st.moved_us;
                            }
                            _ => {}
                        }
                    }
                }
                for ev in &out.incidents {
                    match ev {
                        IncidentEvent::Opened(_) => opened_count += 1,
                        IncidentEvent::Cue(RecordingCue::End { at_us: cue_us, .. })
                            if ticket.at_us == 14_500 * MS && *cue_us == 14_500 * MS =>
                        {
                            cue_end_at_14_5 = true;
                        }
                        IncidentEvent::Cue(RecordingCue::Start { at_us: cue_us, .. })
                            if ticket.at_us == 14_900 * MS && *cue_us == 14_900 * MS =>
                        {
                            cue_start_at_14_9 = true;
                        }
                        _ => {}
                    }
                }
            }
        }

        let gap_rep = gap_picture_report.expect("14.5 s picture should report");
        assert_eq!(gap_rep.sample_us, 12 * SEC);
        assert_eq!(gap_rep.ops.len(), 1);
        assert!(matches!(gap_rep.ops[0], Op::End { .. }));
        assert_eq!(gap_rep.lifecycle.len(), 1);
        match &gap_rep.lifecycle[0] {
            Lifecycle::Ended(st) => {
                assert_eq!(st.end, Some(EndReason::SourceReset));
                assert_eq!(st.last_us, 12 * SEC);
            }
            other => panic!("expected Ended(SourceReset), got {other:?}"),
        }
        assert!(epoch_after_gap.unwrap() > epoch_before_gap.unwrap());
        assert!(cue_end_at_14_5);
        assert_eq!(track2_started, Some(14_600 * MS));
        assert_eq!(track2_confirmed, Some(14_700 * MS));
        assert_eq!(track2_moved, Some(14_900 * MS));
        assert!(cue_start_at_14_9);
        assert_eq!(opened_count, 1);

        let closed = closed_state.expect("incident should close after 15 s + 10 s");
        assert_eq!(closed.tracks.len(), 2);
        assert_eq!(closed.end_us, Some(25 * SEC));
    }

    #[test]
    fn stale_ticket_changes_nothing() {
        let mut cfg = default_camera_config();
        cfg.schedule = Schedule::Gate;
        let mut step = CameraStep::new(cfg).unwrap();
        let mut next_id = id_source();
        let luma_buf = vec![80_u8; 640 * 360];
        let luma = Luma {
            data: &luma_buf,
            width: 640,
            height: 360,
            stride: 640,
        };
        let box_rect = Rect::new(0.2, 0.3, 0.1, 0.2).unwrap();

        // 0.0 s refresh: tentative hit arms 4 follow-ups (0.1, 0.2, 0.3, 0.4).
        let t0 = step.picture(0, luma, &mut next_id).unwrap().ticket.unwrap();
        step.detections(&t0, vec![(box_rect, 0.8, PERSON)], &mut next_id);

        // 0.1 s follow-up: completes (hits = 2, live track sent).
        let t1 = step
            .picture(100 * MS, luma, &mut next_id)
            .unwrap()
            .ticket
            .unwrap();
        assert!(t1.in_burst());
        step.detections(&t1, vec![(box_rect, 0.8, PERSON)], &mut next_id);
        let live_before: Vec<TrackState> = step.live_tracks().into_iter().cloned().collect();
        assert_eq!(live_before.len(), 1);

        // 0.2 s follow-up: discarded unrun.
        let t2 = step
            .picture(200 * MS, luma, &mut next_id)
            .unwrap()
            .ticket
            .unwrap();
        assert!(t2.in_burst());
        step.discarded(&t2);

        // Live tracks unchanged and remaining follow-ups (0.3 s, 0.4 s) arrive on schedule.
        let live_after: Vec<TrackState> = step.live_tracks().into_iter().cloned().collect();
        assert_eq!(live_after, live_before);

        let t3 = step
            .picture(300 * MS, luma, &mut next_id)
            .unwrap()
            .ticket
            .unwrap();
        assert!(t3.in_burst());
        let out3 = step.detections(&t3, Vec::new(), &mut next_id);
        assert!(out3.report.lifecycle.is_empty());

        let t4 = step
            .picture(400 * MS, luma, &mut next_id)
            .unwrap()
            .ticket
            .unwrap();
        assert!(t4.in_burst());
        let out4 = step.detections(&t4, vec![(box_rect, 0.8, PERSON)], &mut next_id);
        assert!(
            out4.report
                .lifecycle
                .iter()
                .any(|ev| matches!(ev, Lifecycle::Confirmed(_)))
        );

        // Burst ends at 0.5 s.
        assert!(
            step.picture(500 * MS, luma, &mut next_id)
                .unwrap()
                .ticket
                .is_none()
        );
    }

    #[test]
    fn end_for_settings_change() {
        let mut step = CameraStep::new(default_camera_config()).unwrap();
        let mut next_id = id_source();
        let mut luma_buf = vec![80_u8; 640 * 360];

        for i in 0..=240 {
            let at_us = i * 50 * MS;
            let person = walking_person_box(at_us, 10 * SEC, 15 * SEC);
            paint_luma(&mut luma_buf, 640, 360, person);
            let luma = Luma {
                data: &luma_buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            if let Some(ticket) = pic.ticket {
                let dets = person.map(|r| vec![(r, 0.8, PERSON)]).unwrap_or_default();
                step.detections(&ticket, dets, &mut next_id);
            }
        }

        let ended = step.end(12 * SEC, EndReason::SettingsChanged);
        assert_eq!(ended.report.lifecycle.len(), 1);
        match &ended.report.lifecycle[0] {
            Lifecycle::Ended(st) => {
                assert_eq!(st.end, Some(EndReason::SettingsChanged));
                assert_eq!(st.end.unwrap().as_str(), "settings_changed");
            }
            other => panic!("expected Ended(SettingsChanged), got {other:?}"),
        }
        let closed = ended
            .incidents
            .iter()
            .find_map(|ev| match ev {
                IncidentEvent::Closed(st) => Some(st),
                _ => None,
            })
            .expect("incident should close on end");
        assert_eq!(closed.close, Some(CloseReason::SettingsChanged));
        assert_eq!(closed.activity_end_us, 12 * SEC);
        assert_eq!(closed.end_us, Some(22 * SEC));
        assert!(step.live_tracks().is_empty());
    }

    #[test]
    fn stall_closes_on_server_time() {
        let mut step = CameraStep::new(default_camera_config()).unwrap();
        let mut next_id = id_source();
        let mut luma_buf = vec![80_u8; 640 * 360];

        let mut last_epoch = 0;
        for i in 0..=300 {
            let at_us = i * 50 * MS;
            let person = walking_person_box(at_us, 10 * SEC, 15 * SEC);
            paint_luma(&mut luma_buf, 640, 360, person);
            let luma = Luma {
                data: &luma_buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            if let Some(ticket) = pic.ticket {
                last_epoch = ticket.epoch;
                let dets = person.map(|r| vec![(r, 0.8, PERSON)]).unwrap_or_default();
                step.detections(&ticket, dets, &mut next_id);
            }
        }

        let s1 = step.stall(17 * SEC);
        assert_eq!(s1.report.sample_us, 15 * SEC);
        assert_eq!(s1.report.ops.len(), 1);
        assert!(matches!(s1.report.ops[0], Op::End { .. }));
        assert_eq!(s1.report.lifecycle.len(), 1);
        match &s1.report.lifecycle[0] {
            Lifecycle::Ended(st) => {
                assert_eq!(st.end, Some(EndReason::Stalled));
                assert_eq!(st.last_us, 15 * SEC);
            }
            other => panic!("expected Ended(Stalled), got {other:?}"),
        }
        assert_eq!(
            s1.incidents,
            vec![IncidentEvent::Cue(RecordingCue::End {
                at_us: 17 * SEC,
                until_us: 25 * SEC
            })]
        );

        let s2 = step.stall(26 * SEC);
        assert!(s2.report.ops.is_empty());
        assert!(s2.report.lifecycle.is_empty());
        // The person's motion overlapped the incident, so its interval ends as no incident of its own.
        assert_eq!(s2.incidents.len(), 2, "{:?}", s2.incidents);
        assert!(matches!(s2.incidents[0], IncidentEvent::MotionDropped(_)));
        match &s2.incidents[1] {
            IncidentEvent::Closed(st) => {
                assert_eq!(st.end_us, Some(25 * SEC));
                assert_eq!(st.activity_end_us, 15 * SEC);
            }
            other => panic!("expected Closed, got {other:?}"),
        }

        // Resume at 26.5 s with the person's box: new epoch and a new track key with hits 1.
        let resumed_box = Rect::new(0.70, 0.5, 0.05, 0.2).unwrap();
        paint_luma(&mut luma_buf, 640, 360, Some(resumed_box));
        let luma = Luma {
            data: &luma_buf,
            width: 640,
            height: 360,
            stride: 640,
        };
        let pic = step.picture(26_500 * MS, luma, &mut next_id).unwrap();
        let ticket = pic.ticket.expect("26.5 s base tick should issue a ticket");
        assert!(ticket.epoch > last_epoch);
        let det_out = step.detections(&ticket, vec![(resumed_box, 0.8, PERSON)], &mut next_id);
        // First hit of the new track is held (hits == 1 < send_hits == 2), and has a new key.
        assert!(det_out.report.ops.is_empty());
        assert!(det_out.report.lifecycle.is_empty());
        assert!(step.live_tracks().is_empty());
        assert_eq!(step.core.tracker.len(), 1);

        // Next tick at 26.6 s (track boost from the tentative track) sends the new track at hits 2.
        let pic2 = step.picture(26_600 * MS, luma, &mut next_id).unwrap();
        let ticket2 = pic2.ticket.expect("26.6 s tentative track boost");
        assert_eq!(ticket2.epoch, ticket.epoch);
        let det_out2 = step.detections(&ticket2, vec![(resumed_box, 0.8, PERSON)], &mut next_id);
        assert_eq!(det_out2.report.lifecycle.len(), 1);
        match &det_out2.report.lifecycle[0] {
            Lifecycle::Started(st) => {
                assert_eq!(st.start_us, 26_600 * MS);
            }
            other => panic!("expected Started for new track, got {other:?}"),
        }
    }

    #[test]
    fn preview_follows_activity() {
        let mut step = CameraStep::new(default_camera_config()).unwrap();
        let mut next_id = id_source();
        let mut luma_buf = vec![80_u8; 640 * 360];
        let mut due_at = Vec::new();

        for i in 0..=1200 {
            let at_us = i * 50 * MS;
            let person = walking_person_box(at_us, 30 * SEC, 35 * SEC);
            paint_luma(&mut luma_buf, 640, 360, person);
            let luma = Luma {
                data: &luma_buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            if pic.preview_due {
                due_at.push(at_us);
            }
            if let Some(ticket) = pic.ticket {
                let dets = person.map(|r| vec![(r, 0.8, PERSON)]).unwrap_or_default();
                step.detections(&ticket, dets, &mut next_id);
            }
        }

        assert_eq!(
            due_at,
            vec![
                0,
                10 * SEC,
                20 * SEC,
                30 * SEC,
                32 * SEC,
                34 * SEC,
                36 * SEC,
                46 * SEC,
                56 * SEC,
            ]
        );
    }

    #[test]
    fn snapshot_asks_improve_then_stop() {
        let mut step = CameraStep::new(default_camera_config()).unwrap();
        let mut next_id = id_source();
        let mut luma_buf = vec![80_u8; 640 * 360];

        // Person present from 10 s to 20 s, growing exponentially in area from 0.002 to 0.03 while
        // moving slightly in x so it opens the incident quickly and continues to improve.
        let growing_person = |at_us: Us| -> Option<Rect> {
            if !(10 * SEC..=20 * SEC).contains(&at_us) {
                return None;
            }
            let frac = (at_us - 10 * SEC) as f64 / (10 * SEC) as f64;
            let area = 0.002_f64 * (0.03_f64 / 0.002_f64).powf(frac);
            let w = (area / 1.25).sqrt() as f32;
            let h = (area / f64::from(w)) as f32;
            let cx = 0.25 + 0.25 * (frac as f32);
            let cy = 0.5;
            Some(Rect::new(cx - w * 0.5, cy - h * 0.5, w, h).unwrap())
        };

        let mut opened_at = None;
        let mut asks: Vec<(Us, f32, SnapshotAsk)> = Vec::new();

        for i in 0..=420 {
            let at_us = i * 50 * MS;
            let person = growing_person(at_us);
            paint_luma(&mut luma_buf, 640, 360, person);
            let luma = Luma {
                data: &luma_buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            if let Some(ticket) = pic.ticket {
                let dets = person.map(|r| vec![(r, 0.8, PERSON)]).unwrap_or_default();
                let out = step.detections(&ticket, dets, &mut next_id);
                for ev in &out.incidents {
                    if matches!(ev, IncidentEvent::Opened(_)) {
                        opened_at = Some(ticket.at_us);
                    }
                }
                if let Some(ask) = out.snapshot {
                    assert_eq!(ask.boxes.len(), 1);
                    let score = snapshot_score(PERSON, 0.8, ask.boxes[0].rect);
                    asks.push((ask.at_us, score, ask));
                }
            }
        }

        let open_us = opened_at.expect("incident should open");
        assert!(!asks.is_empty());
        assert_eq!(asks[0].0, open_us);
        assert!(asks.len() <= 4);
        assert_eq!(asks.len(), 4);
        for pair in asks.windows(2) {
            let (prev_us, prev_score, _) = &pair[0];
            let (curr_us, curr_score, _) = &pair[1];
            assert!(*curr_us - *prev_us >= 2 * SEC);
            assert!(*curr_score >= *prev_score * 1.25);
        }
    }

    // --- Additional edge-case and invariant tests ---

    #[test]
    fn root_reexports_match_camera_module() {
        let cfg: crate::CameraConfig = default_camera_config();
        let _: crate::camera::CameraConfig = cfg.clone();
        let step: crate::CameraStep = crate::CameraStep::new(cfg).unwrap();
        let _: crate::camera::CameraStep = step;
        let core: crate::DetectCore =
            crate::DetectCore::new(Schedule::Gate, 0, 1, TrackerSettings::default());
        let _: crate::camera::DetectCore = core;
        let ask = crate::SnapshotAsk {
            incident: Uuid::from_u128(1),
            at_us: 0,
            boxes: Vec::new(),
            motion: None,
            region: None,
        };
        let _: crate::camera::SnapshotAsk = ask;
        let out: crate::StepOut = crate::StepOut::default();
        let _: crate::camera::StepOut = out;
    }

    #[test]
    fn duplicate_picture_time_skips_cadence_and_history() {
        let mut cfg = default_camera_config();
        cfg.schedule = Schedule::Gate;
        let mut step = CameraStep::new(cfg).unwrap();
        let mut next_id = id_source();
        let luma_buf = vec![80_u8; 640 * 360];
        let luma = Luma {
            data: &luma_buf,
            width: 640,
            height: 360,
            stride: 640,
        };

        let first = step.picture(0, luma, &mut next_id).unwrap();
        let ticket0 = first.ticket.expect("0 s gate refresh");
        step.detections(&ticket0, Vec::new(), &mut next_id);

        let p1 = step.picture(100 * MS, luma, &mut next_id).unwrap();
        assert!(p1.ticket.is_none());
        assert_eq!(step.core.cadence.pending_history().len(), 1);

        for _ in 0..5 {
            let dup = step.picture(100 * MS, luma, &mut next_id).unwrap();
            assert!(dup.ticket.is_none());
            assert_eq!(dup.motion, p1.motion);
            assert!(!dup.preview_due);
            assert_eq!(step.core.cadence.pending_history().len(), 1);
        }

        // After a stall, a picture repeating the last time still never reaches Cadence::frame.
        let epoch_before_stall = step.core.cadence.epoch();
        step.stall(3 * SEC);
        assert!(step.core.cadence.pending_history().is_empty());

        let dup_after_stall = step.picture(100 * MS, luma, &mut next_id).unwrap();
        assert!(dup_after_stall.ticket.is_none());
        assert!(!dup_after_stall.preview_due);
        assert!(step.core.cadence.pending_history().is_empty());

        // The next picture with a later time starts the new epoch (ticket and preview reset).
        let resumed = step.picture(4 * SEC, luma, &mut next_id).unwrap();
        assert!(resumed.preview_due);
        let resumed_ticket = resumed.ticket.expect("new epoch gate refresh ticket");
        assert!(resumed_ticket.epoch > epoch_before_stall);
        assert_eq!(resumed_ticket.cause, Cause::Refresh);
    }

    /// Stills off take no still at all, not the first picture's and not the first after the clock steps back;
    /// turned on in place, the next picture takes one, and the track and incident stay open throughout.
    #[test]
    fn preview_off_takes_no_first_still_and_changes_in_place() {
        let mut step = CameraStep::new(CameraConfig {
            preview: None,
            ..default_camera_config()
        })
        .unwrap();
        let mut next_id = id_source();
        let mut luma_buf = vec![80_u8; 640 * 360];
        let mut picture = |step: &mut CameraStep, at_us: Us, next_id: &mut dyn FnMut() -> Uuid| {
            let person = walking_person_box(at_us, 10 * SEC, 30 * SEC);
            paint_luma(&mut luma_buf, 640, 360, person);
            let luma = Luma {
                data: &luma_buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(at_us, luma, next_id).unwrap();
            if let Some(ticket) = &pic.ticket {
                let dets = person.map(|r| vec![(r, 0.8, PERSON)]).unwrap_or_default();
                step.detections(ticket, dets, next_id);
            }
            pic.preview_due
        };
        let mut due = 0;
        for i in 0..=240 {
            due += usize::from(picture(&mut step, i * 50 * MS, &mut next_id));
        }
        assert_eq!(due, 0, "off takes no still, the first included");
        // The clock steps back (a new epoch, which resets the cadence): still none.
        assert!(!picture(&mut step, 5 * SEC, &mut next_id));
        for i in 101..=280 {
            due += usize::from(picture(&mut step, i * 50 * MS, &mut next_id));
        }
        assert_eq!(due, 0, "off takes no still after a reset either");
        assert_eq!(step.live_tracks().len(), 1);
        assert!(step.incidents.open().is_some());
        // On in place: the next picture is the first still; the track and the incident stay open.
        step.set_preview(Some(PreviewPolicy::default()));
        assert!(picture(&mut step, 14_050 * MS, &mut next_id));
        assert_eq!(step.live_tracks().len(), 1);
        assert!(step.incidents.open().is_some());
        // Every 60 s while quiet, every 2 s while something happens: the person is still there.
        step.set_preview(Some(PreviewPolicy {
            quiet_us: 60 * SEC,
            busy_us: 2 * SEC,
        }));
        assert!(!picture(&mut step, 15 * SEC, &mut next_id));
        assert!(picture(&mut step, 16_050 * MS, &mut next_id));
        assert_eq!(step.live_tracks().len(), 1);
    }

    #[test]
    fn backwards_clock_resets_report_tracker_and_preview_and_rejects_stale_ticket() {
        let mut step = CameraStep::new(default_camera_config()).unwrap();
        let mut next_id = id_source();
        let mut luma_buf = vec![80_u8; 640 * 360];

        let mut saved_ticket = None;
        for i in 0..=240 {
            let at_us = i * 50 * MS;
            let person = walking_person_box(at_us, 10 * SEC, 15 * SEC);
            paint_luma(&mut luma_buf, 640, 360, person);
            let luma = Luma {
                data: &luma_buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            if let Some(ticket) = pic.ticket {
                if at_us == 12 * SEC {
                    saved_ticket = Some(ticket);
                } else {
                    let dets = person.map(|r| vec![(r, 0.8, PERSON)]).unwrap_or_default();
                    step.detections(&ticket, dets, &mut next_id);
                }
            }
        }
        let stale = saved_ticket.expect("12 s ticket");
        assert_eq!(step.live_tracks().len(), 1);

        // Clock steps backwards to 5.0 s: ends tracks as SourceReset, resets preview cadence.
        paint_luma(&mut luma_buf, 640, 360, None);
        let luma = Luma {
            data: &luma_buf,
            width: 640,
            height: 360,
            stride: 640,
        };
        let back = step.picture(5 * SEC, luma, &mut next_id).unwrap();
        assert!(back.preview_due);
        assert_eq!(back.step.report.sample_us, 12 * SEC);
        assert_eq!(back.step.report.lifecycle.len(), 1);
        assert!(matches!(
            back.step.report.lifecycle[0],
            Lifecycle::Ended(ref st) if st.end == Some(EndReason::SourceReset)
        ));
        assert!(step.live_tracks().is_empty());

        // Stale ticket from epoch 0 changes nothing.
        let stale_out = step.detections(
            &stale,
            vec![(Rect::new(0.4, 0.5, 0.05, 0.2).unwrap(), 0.9, PERSON)],
            &mut next_id,
        );
        assert_eq!(stale_out, StepOut::default());
        assert!(step.live_tracks().is_empty());
    }

    #[test]
    fn dynamic_setters_snapshot_stored_and_close_reasons() {
        let mut step = CameraStep::new(default_camera_config()).unwrap();
        let mut next_id = id_source();
        let mut luma_buf = vec![80_u8; 640 * 360];

        // Bad motion mask in set_masks keeps previous mask and updates detection_masks.
        let det_mask = rect_polygon(0.0, 0.0, 0.1, 0.1);
        step.set_masks(CellMask::empty(10, 10), vec![det_mask]);
        // Clear detection masks and add a zone dynamically.
        let zone_id = Uuid::from_u128(0x9999);
        step.set_masks(CellMask::empty(GRID_W, GRID_H), Vec::new());
        step.set_zones(vec![ZoneRule {
            id: zone_id,
            polygon: rect_polygon(0.20, 0.65, 0.50, 0.75),
            classes: vec![PERSON],
        }]);

        let mut open_incident_id = None;
        for i in 0..=240 {
            let at_us = i * 50 * MS;
            let person = walking_person_box(at_us, 10 * SEC, 15 * SEC);
            paint_luma(&mut luma_buf, 640, 360, person);
            let luma = Luma {
                data: &luma_buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            if let Some(ticket) = pic.ticket {
                let dets = person.map(|r| vec![(r, 0.8, PERSON)]).unwrap_or_default();
                let out = step.detections(&ticket, dets, &mut next_id);
                for ev in &out.incidents {
                    if let IncidentEvent::Opened(st) = ev {
                        open_incident_id = Some(st.id);
                    }
                }
            }
        }

        let inc_id = open_incident_id.expect("incident should open");
        let snap_id = Uuid::from_u128(0x5555);
        let evs = step.snapshot_stored(inc_id, snap_id);
        assert_eq!(evs.len(), 1);
        match &evs[0] {
            IncidentEvent::Changed(st) => {
                assert_eq!(st.id, inc_id);
                assert_eq!(st.snapshot, Some(snap_id));
                assert_eq!(st.zones, vec![zone_id]);
            }
            other => panic!("expected Changed, got {other:?}"),
        }
        assert!(step.snapshot_stored(inc_id, snap_id).is_empty());
        assert!(
            step.snapshot_stored(Uuid::from_u128(0xDEAD), snap_id)
                .is_empty()
        );

        // Change post-roll on the open incident without rebuilding.
        let mut updated_settings = default_incident_settings();
        updated_settings.post_roll_us = 15 * SEC;
        step.set_incident_settings(updated_settings);

        let ended = step.end(12 * SEC, EndReason::AnalysisFailed);
        let closed = ended
            .incidents
            .iter()
            .find_map(|ev| match ev {
                IncidentEvent::Closed(st) => Some(st),
                _ => None,
            })
            .expect("incident should close");
        assert_eq!(closed.close, Some(CloseReason::AnalysisFailed));
        assert_eq!(closed.end_us, Some(27 * SEC));

        // Verify all EndReason -> CloseReason mappings.
        assert_eq!(close_reason(EndReason::Stalled), CloseReason::Stalled);
        assert_eq!(
            close_reason(EndReason::SettingsChanged),
            CloseReason::SettingsChanged
        );
        assert_eq!(
            close_reason(EndReason::AnalysisFailed),
            CloseReason::AnalysisFailed
        );
        assert_eq!(
            close_reason(EndReason::ServerRestart),
            CloseReason::ServerRestart
        );
        assert_eq!(close_reason(EndReason::Lost), CloseReason::Ended);
        assert_eq!(close_reason(EndReason::Expired), CloseReason::Ended);
        assert_eq!(close_reason(EndReason::SourceReset), CloseReason::Ended);
    }

    /// A running motion interval asks for snapshots by the best-snapshot rule fed the motion score (the first
    /// picture with motion, then 2 s apart and 1.25 times the last score, at most 4), each framed by its motion
    /// regions' bounding box and under the interval's id, which its incident is published under; none while an
    /// object incident is open.
    #[test]
    fn a_motion_interval_asks_for_its_snapshots_by_motion_score() {
        let mut step = CameraStep::new(default_camera_config()).unwrap();
        let mut next_id = id_source();
        let mut buf = vec![80_u8; 640 * 360];
        // A box swaying between two places every 250 ms and growing from 10 s to 26 s: plain motion, ever stronger.
        let scene = |at_us: Us| -> Option<Rect> {
            if !(10 * SEC..=26 * SEC).contains(&at_us) {
                return None;
            }
            let k = (at_us - 10 * SEC) as f32 / (16 * SEC) as f32;
            let x = if (at_us / (250 * MS)) % 2 == 0 {
                0.1
            } else {
                0.15
            };
            Rect::new(x, 0.2, 0.05 + 0.45 * k, 0.1 + 0.5 * k).ok()
        };
        let mut asks = Vec::new();
        let mut published = Vec::new();
        let mut scores = std::collections::HashMap::new();
        for i in 0..=1200 {
            let at_us = i * 50 * MS;
            paint_luma(&mut buf, 640, 360, scene(at_us));
            let luma = Luma {
                data: &buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            scores.insert(at_us, pic.motion.score);
            if let Some(ask) = pic.step.snapshot.clone() {
                assert_eq!(Some(ask.incident), step.incidents.motion_interval());
                assert!(ask.boxes.is_empty());
                let bounds = ask.motion.expect("framed by the motion");
                let regions = bounding_box(&pic.motion.regions).unwrap();
                assert_eq!(bounds, regions);
                asks.push(ask);
            }
            published.extend(pic.step.incidents.into_iter().filter_map(|e| match e {
                IncidentEvent::Motion(s) => Some(s),
                _ => None,
            }));
            // A detector that sees nothing: no object incident.
            if let Some(ticket) = pic.ticket {
                step.detections(&ticket, Vec::new(), &mut next_id);
            }
        }
        assert_eq!(published.len(), 1, "{published:?}");
        assert!(published[0].detector_ran);
        assert!(!asks.is_empty() && asks.len() <= 4, "{asks:?}");
        assert!(asks.iter().all(|a| a.incident == published[0].id));
        assert_eq!(
            asks[0].at_us, published[0].activity_start_us,
            "the first picture with motion"
        );
        for pair in asks.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            assert!(b.at_us - a.at_us >= 2 * SEC, "{} then {}", a.at_us, b.at_us);
            assert!(
                scores[&b.at_us] >= scores[&a.at_us] * 1.25,
                "{} then {}",
                scores[&a.at_us],
                scores[&b.at_us]
            );
        }
        assert!(
            asks.len() >= 2,
            "the growing box was asked for again: {asks:?}"
        );

        // With an object incident open, motion asks for nothing (the interval cannot be published).
        let mut asked = 0;
        let mut opened = false;
        for i in 1200..=1500 {
            let at_us = i * 50 * MS;
            let person = walking_person_box(at_us, 62 * SEC, 67 * SEC);
            paint_luma(&mut buf, 640, 360, person);
            let luma = Luma {
                data: &buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            opened |= step.incidents.open().is_some();
            if step.incidents.open().is_some()
                && pic
                    .step
                    .snapshot
                    .as_ref()
                    .is_some_and(|a| a.motion.is_some())
            {
                asked += 1;
            }
            if let Some(ticket) = pic.ticket {
                let dets = person.map(|r| vec![(r, 0.8, PERSON)]).unwrap_or_default();
                step.detections(&ticket, dets, &mut next_id);
            }
        }
        assert!(opened, "the person opened an incident");
        assert_eq!(asked, 0);
    }

    /// A steady sway's first ask is refused (the image queue had no room), so the interval asks
    /// again at the next picture with motion, and again while refused, until one is taken; after that a refused ask
    /// is not made again, and the rule's steps (2 s and 1.25 times) hold.
    #[test]
    fn a_motion_interval_asks_again_until_a_snapshot_is_taken() {
        let mut step = CameraStep::new(default_camera_config()).unwrap();
        let mut next_id = id_source();
        let mut buf = vec![80_u8; 640 * 360];
        let scene = |at_us: Us| -> Option<Rect> {
            if !(10 * SEC..=30 * SEC).contains(&at_us) {
                return None;
            }
            let x = if (at_us / (250 * MS)) % 2 == 0 {
                0.1
            } else {
                0.15
            };
            Rect::new(x, 0.2, 0.2, 0.3).ok()
        };
        let mut asks = Vec::new();
        for i in 0..=700 {
            let at_us = i * 50 * MS;
            paint_luma(&mut buf, 640, 360, scene(at_us));
            let luma = Luma {
                data: &buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            if let Some(ask) = pic.step.snapshot.clone() {
                assert!(ask.motion.is_some());
                // The first three asks are refused, the fourth taken, the rest refused.
                if asks.len() != 3 {
                    step.motion_snapshot_lost(ask.incident);
                }
                asks.push(ask.at_us);
            }
            if let Some(ticket) = pic.ticket {
                step.detections(&ticket, Vec::new(), &mut next_id);
            }
        }
        assert!(asks.len() >= 4, "{asks:?}");
        // Refused: asked again at the next pictures with motion, well within the rule's 2 s step.
        for pair in asks[..4].windows(2) {
            assert!(pair[1] - pair[0] < 2 * SEC, "{asks:?}");
        }
        // Taken: any later ask is the rule's own, 2 s on at least, and never more than 4 from the one taken.
        for pair in asks[3..].windows(2) {
            assert!(pair[1] - pair[0] >= 2 * SEC, "{asks:?}");
        }
        assert!(asks.len() - 3 <= 4, "{asks:?}");
    }

    /// A capped interval whose only successful detector run is its cap picture's, a result that
    /// comes back after the next picture has opened the continuation. The run is carried with the interval its
    /// picture belonged to, the capped one, which has closed: it is dropped, so the capped incident says no detector
    /// ran (the stated limit) and the continuation never takes the old ticket, whether the capped interval was
    /// published or dropped (inside an object incident's span: a person walked through at its start).
    #[test]
    fn item2_a_cap_pictures_run_is_never_taken_by_the_continuation() {
        for dropped in [false, true] {
            let mut cfg = default_camera_config();
            cfg.schedule = Schedule::named("always-10").unwrap();
            cfg.incidents.motion_max_us = 40 * SEC;
            let mut step = CameraStep::new(cfg).unwrap();
            let mut next_id = id_source();
            let mut buf = vec![80_u8; 640 * 360];
            // A sway from 10 s to 60 s; with `dropped`, a person walking through from 10 s to 15 s.
            let sway = |at_us: Us| -> Option<Rect> {
                if !(10 * SEC..=60 * SEC).contains(&at_us) {
                    return None;
                }
                let x = if (at_us / (250 * MS)) % 2 == 0 {
                    0.6
                } else {
                    0.65
                };
                Rect::new(x, 0.2, 0.2, 0.3).ok()
            };
            let person = |at_us: Us| {
                if dropped {
                    walking_person_box(at_us, 10 * SEC, 15 * SEC)
                } else {
                    None
                }
            };
            let mut capped = None;
            let mut held: Option<Ticket> = None;
            let mut motion = Vec::new();
            let mut dropped_ids = Vec::new();
            for i in 0..=1200 {
                let at_us = i * 100 * MS;
                paint_luma(&mut buf, 640, 360, sway(at_us));
                if let Some(p) = person(at_us) {
                    let (w, h) = (640, 360);
                    let x0 = (p.x * w as f32) as usize;
                    let x1 = (p.right() * w as f32) as usize;
                    let y0 = (p.y * h as f32) as usize;
                    let y1 = (p.bottom() * h as f32) as usize;
                    for py in y0..y1 {
                        buf[py * w + x0..py * w + x1].fill(220);
                    }
                }
                let luma = Luma {
                    data: &buf,
                    width: 640,
                    height: 360,
                    stride: 640,
                };
                let pic = step.picture(at_us, luma, &mut next_id).unwrap();
                let mut capped_here = false;
                for e in &pic.step.incidents {
                    match e {
                        IncidentEvent::Motion(s) => {
                            if s.close == Some(CloseReason::Split) {
                                capped_here = true;
                                capped = Some(s.id);
                            }
                            motion.push(s.clone());
                        }
                        IncidentEvent::MotionDropped(id) => {
                            dropped_ids.push(*id);
                            if capped.is_none() && !pic.motion.regions.is_empty() {
                                capped_here = true;
                                capped = Some(*id);
                            }
                        }
                        _ => {}
                    }
                }
                // The held cap ticket's result comes back now, after this picture opened the continuation.
                if let Some(cap_ticket) = held.take() {
                    assert!(
                        step.incidents
                            .motion_interval()
                            .is_some_and(|m| Some(m) != capped)
                    );
                    step.detections(&cap_ticket, Vec::new(), &mut next_id);
                }
                let Some(ticket) = pic.ticket else { continue };
                if capped_here {
                    held = Some(ticket);
                } else if (10 * SEC..=16 * SEC).contains(&at_us) && dropped {
                    let dets = person(at_us)
                        .map(|r| vec![(r, 0.8, PERSON)])
                        .unwrap_or_default();
                    step.detections(&ticket, dets, &mut next_id);
                } else {
                    // Every other run fails: its ticket is discarded unrun.
                    step.discarded(&ticket);
                }
            }
            let capped = capped.expect("the interval was capped");
            if dropped {
                assert!(
                    dropped_ids.contains(&capped),
                    "the capped interval was dropped"
                );
            } else {
                let first = motion.iter().find(|s| s.id == capped).unwrap();
                assert!(!first.detector_ran, "its only run was its last picture's");
            }
            let continuation: Vec<_> = motion.iter().filter(|s| s.id != capped).collect();
            assert_eq!(continuation.len(), 1, "dropped {dropped}: {motion:?}");
            assert_eq!(continuation[0].close, Some(CloseReason::Ended));
            assert!(
                !continuation[0].detector_ran,
                "dropped {dropped}: the continuation took the cap picture's run"
            );
        }
    }

    /// A steady sway's first ask is taken, then its job is displaced by an object incident's
    /// before it was encoded. The displacement is a lost ask, the interval's only one, so the next picture with motion
    /// asks again; that ask is kept, and the steady score asks for nothing more.
    #[test]
    fn item6_a_displaced_motion_interval_asks_again_until_secured() {
        let mut step = CameraStep::new(default_camera_config()).unwrap();
        let mut next_id = id_source();
        let mut buf = vec![80_u8; 640 * 360];
        let scene = |at_us: Us| -> Option<Rect> {
            if !(10 * SEC..=30 * SEC).contains(&at_us) {
                return None;
            }
            let x = if (at_us / (250 * MS)) % 2 == 0 {
                0.1
            } else {
                0.15
            };
            Rect::new(x, 0.2, 0.2, 0.3).ok()
        };
        let mut asks = Vec::new();
        let mut displaced_at = None;
        for i in 0..=700 {
            let at_us = i * 50 * MS;
            paint_luma(&mut buf, 640, 360, scene(at_us));
            let luma = Luma {
                data: &buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            if let Some(ask) = pic.step.snapshot.clone() {
                asks.push(ask.at_us);
            }
            // At 12 s the first ask's job is displaced by an object's, reported after that picture.
            if at_us == 12 * SEC {
                let interval = step.incidents.motion_interval().expect("running");
                step.motion_snapshot_lost(interval);
                displaced_at = Some(at_us);
            }
            if let Some(ticket) = pic.ticket {
                step.detections(&ticket, Vec::new(), &mut next_id);
            }
        }
        let displaced_at = displaced_at.unwrap();
        assert_eq!(asks.len(), 2, "{asks:?}");
        assert!(asks[0] < displaced_at, "{asks:?}");
        assert!(
            asks[1] > displaced_at && asks[1] - displaced_at < SEC,
            "asked again at the next picture with motion: {asks:?}"
        );
    }

    #[test]
    fn snapshot_excludes_non_members_and_resets_on_split() {
        let mut cfg = default_camera_config();
        cfg.incidents.pre_roll_us = 0;
        cfg.incidents.max_len_us = 2 * SEC;
        let mut step = CameraStep::new(cfg).unwrap();
        let mut next_id = id_source();
        let luma_buf = vec![80_u8; 640 * 360];
        let luma = Luma {
            data: &luma_buf,
            width: 640,
            height: 360,
            stride: 640,
        };
        let parked_car = Rect::new(0.75, 0.5, 0.2, 0.15).unwrap();

        let mut incident_ids = Vec::new();
        let mut asks = Vec::new();
        for i in 0..=280 {
            let at_us = i * 50 * MS;
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            if let Some(ticket) = pic.ticket {
                let mut dets = vec![(parked_car, 0.95, VEHICLE)];
                if let Some(person) = walking_person_box(at_us, 10 * SEC, 14 * SEC) {
                    dets.push((person, 0.8, PERSON));
                }
                let out = step.detections(&ticket, dets, &mut next_id);
                for ev in &out.incidents {
                    if let IncidentEvent::Opened(st) = ev {
                        incident_ids.push(st.id);
                    }
                }
                if let Some(ask) = out.snapshot {
                    asks.push(ask);
                }
            }
        }

        // Incident opened at 10.4 s and split at 12.4 s into a second incident.
        assert_eq!(incident_ids.len(), 2);
        assert_ne!(incident_ids[0], incident_ids[1]);
        // Both incidents received a SnapshotAsk containing only the moving person, not the parked car.
        assert!(asks.iter().any(|a| a.incident == incident_ids[0]));
        assert!(asks.iter().any(|a| a.incident == incident_ids[1]));
        for ask in &asks {
            assert_eq!(ask.boxes.len(), 1);
            assert_eq!(ask.boxes[0].class, PERSON);
        }
    }

    /// Each snapshot box says whether its member was active at that run. A van that walked in and
    /// stopped stays a measured member of the incident another person keeps open, but once it is stationary it is not
    /// active, and its box says so.
    #[test]
    fn snapshot_boxes_say_which_members_are_active_at_that_run() {
        let mut cfg = default_camera_config();
        cfg.incidents.pre_roll_us = 0;
        cfg.incidents.max_len_us = 120 * SEC;
        cfg.snapshot = SnapshotPolicy {
            improve_ratio: 1.0,
            min_gap_us: SEC,
            max_requests: u8::MAX,
        };
        let mut step = CameraStep::new(cfg).unwrap();
        let mut next_id = id_source();
        let luma_buf = vec![80_u8; 640 * 360];
        let luma = Luma {
            data: &luma_buf,
            width: 640,
            height: 360,
            stride: 640,
        };
        // The van moves for 3 s and stops; the person walks for the whole minute.
        let van = |at_us: Us| {
            let x = 0.6 + 0.03 * (at_us.min(3 * SEC) as f32 / SEC as f32);
            Rect::new(x, 0.55, 0.2, 0.3).unwrap()
        };
        let person = |at_us: Us| {
            let x = 0.02 + 0.012 * (at_us as f32 / SEC as f32);
            Rect::new(x, 0.2, 0.05, 0.2).unwrap()
        };
        let mut asks = Vec::new();
        for i in 0..=1_200 {
            let at_us = i * 50 * MS;
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            if let Some(ticket) = pic.ticket {
                let dets = vec![(van(at_us), 0.9, VEHICLE), (person(at_us), 0.8, PERSON)];
                if let Some(ask) = step.detections(&ticket, dets, &mut next_id).snapshot {
                    asks.push(ask);
                }
            }
        }
        let active = |ask: &SnapshotAsk, class| {
            ask.boxes
                .iter()
                .find(|b| b.class == class)
                .map(|b| b.active)
        };
        let early = asks.iter().find(|a| a.boxes.len() == 2).unwrap();
        assert!(early.at_us < 10 * SEC, "{}", early.at_us);
        assert_eq!(active(early, VEHICLE), Some(true));
        assert_eq!(active(early, PERSON), Some(true));
        let late = asks.last().unwrap();
        assert!(late.at_us > 50 * SEC, "{}", late.at_us);
        assert_eq!(late.incident, early.incident);
        assert_eq!(active(late, VEHICLE), Some(false));
        assert_eq!(active(late, PERSON), Some(true));
    }

    #[test]
    fn errors_and_stall_before_first_picture() {
        let mut bad_params = default_camera_config();
        bad_params.motion.k = 0.0;
        assert!(matches!(
            CameraStep::new(bad_params),
            Err(MotionError::BadParams)
        ));

        let mut bad_mask = default_camera_config();
        bad_mask.motion_mask = CellMask::empty(10, 10);
        assert!(matches!(
            CameraStep::new(bad_mask),
            Err(MotionError::BadMask)
        ));

        let mut step = CameraStep::new(default_camera_config()).unwrap();
        let mut next_id = id_source();
        let bad_luma = Luma {
            data: &[],
            width: 640,
            height: 360,
            stride: 640,
        };
        assert_eq!(
            step.picture(0, bad_luma, &mut next_id),
            Err(MotionError::BadGeometry)
        );

        let s1 = step.stall(5 * SEC);
        assert!(s1.report.ops.is_empty());
        assert!(s1.incidents.is_empty());
        let s2 = step.stall(10 * SEC);
        assert!(s2.report.ops.is_empty());
        assert!(s2.incidents.is_empty());

        let luma_buf = vec![80_u8; 640 * 360];
        let luma = Luma {
            data: &luma_buf,
            width: 640,
            height: 360,
            stride: 640,
        };
        let pic = step.picture(12 * SEC, luma, &mut next_id).unwrap();
        assert!(pic.preview_due);
        assert!(pic.ticket.is_some());
    }

    #[test]
    fn repeated_or_older_ticket_in_same_epoch_changes_nothing() {
        // DetectCore: completing an older ticket again and completing the latest ticket twice.
        let mut core = DetectCore::new(Schedule::Gate, 0, 1, TrackerSettings::prototype());
        let t0 = core.frame(us(0.0), &[]).ticket.unwrap();
        assert!(core.complete(&t0, vec![det_at(0.2, PERSON)]).is_some());
        let t1 = core.frame(us(0.1), &[]).ticket.unwrap();
        assert!(core.complete(&t1, vec![det_at(0.2, PERSON)]).is_some());

        // Older ticket (0.0 s) replayed after 0.1 s -> None, state unchanged.
        assert!(core.complete(&t0, vec![]).is_none());
        // Latest ticket (0.1 s) completed a second time -> None, state unchanged.
        assert!(core.complete(&t1, vec![]).is_none());

        // Next follow-up ticket (0.2 s) still arrives on schedule and confirms the track.
        let t2 = core.frame(us(0.2), &[]).ticket.unwrap();
        let u2 = core.complete(&t2, vec![det_at(0.2, PERSON)]).unwrap();
        assert_eq!(u2.matched[0].key, TrackKey(1));
        assert_eq!(u2.matched[0].hits, 3);

        // CameraStep: walking person up to 12.0 s, saving the 11.0 s and 12.0 s tickets.
        let mut step = CameraStep::new(default_camera_config()).unwrap();
        let mut next_id = id_source();
        let mut luma_buf = vec![80_u8; 640 * 360];
        let mut ticket_11 = None;
        let mut ticket_12 = None;

        for i in 0..=240 {
            let at_us = i * 50 * MS;
            let person = walking_person_box(at_us, 10 * SEC, 15 * SEC);
            paint_luma(&mut luma_buf, 640, 360, person);
            let luma = Luma {
                data: &luma_buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            if let Some(ticket) = pic.ticket {
                let dets = person.map(|r| vec![(r, 0.8, PERSON)]).unwrap_or_default();
                step.detections(&ticket, dets, &mut next_id);
                if ticket.at_us == 11 * SEC {
                    ticket_11 = Some(ticket);
                } else if ticket.at_us == 12 * SEC {
                    ticket_12 = Some(ticket);
                }
            }
        }

        let live_before: Vec<TrackState> = step.live_tracks().into_iter().cloned().collect();
        let open_before = step.incidents.open().cloned();
        assert_eq!(live_before.len(), 1);
        assert!(open_before.is_some());

        // Replaying the 11.0 s ticket after 12.0 s -> empty StepOut, tracks & incident unchanged.
        let older_out = step.detections(&ticket_11.unwrap(), Vec::new(), &mut next_id);
        assert_eq!(older_out, StepOut::default());
        assert_eq!(
            step.live_tracks().into_iter().cloned().collect::<Vec<_>>(),
            live_before
        );
        assert_eq!(step.incidents.open().cloned(), open_before);

        // Completing the latest 12.0 s ticket a second time -> empty StepOut, state unchanged.
        let repeat_out = step.detections(&ticket_12.unwrap(), Vec::new(), &mut next_id);
        assert_eq!(repeat_out, StepOut::default());
        assert_eq!(
            step.live_tracks().into_iter().cloned().collect::<Vec<_>>(),
            live_before
        );
        assert_eq!(step.incidents.open().cloned(), open_before);

        // Next ticket at 12.1 s arrives on schedule and updates the same live track.
        let person_12_05 = walking_person_box(12_050 * MS, 10 * SEC, 15 * SEC);
        paint_luma(&mut luma_buf, 640, 360, person_12_05);
        let luma = Luma {
            data: &luma_buf,
            width: 640,
            height: 360,
            stride: 640,
        };
        assert!(
            step.picture(12_050 * MS, luma, &mut next_id)
                .unwrap()
                .ticket
                .is_none()
        );

        let person_12_1 = walking_person_box(12_100 * MS, 10 * SEC, 15 * SEC);
        paint_luma(&mut luma_buf, 640, 360, person_12_1);
        let luma = Luma {
            data: &luma_buf,
            width: 640,
            height: 360,
            stride: 640,
        };
        let next_ticket = step
            .picture(12_100 * MS, luma, &mut next_id)
            .unwrap()
            .ticket
            .expect("12.1 s track-boost ticket");
        assert_eq!(next_ticket.at_us, 12_100 * MS);
        let next_out = step.detections(
            &next_ticket,
            vec![(person_12_1.unwrap(), 0.8, PERSON)],
            &mut next_id,
        );
        assert_eq!(next_out.report.ops.len(), 1);
        assert_eq!(step.live_tracks()[0].id, live_before[0].id);
        assert_eq!(step.live_tracks()[0].last_us, 12_100 * MS);
    }

    /// An 80×45 picture (one pixel a cell) of a textured scene, with foliage swaying in place over columns 40 to
    /// 59 and rows 10 to 29 while `sway`, and a walker of 4 by 8 cells on rows 20 to 27 with its left edge at
    /// `walker` cells.
    fn clutter_scene(buf: &mut [u8], at_us: Us, sway: bool, walker: Option<f32>) {
        let mut seed = 3_u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 8
        };
        for p in buf.iter_mut() {
            *p = 60 + (next() % 9) as u8;
        }
        if sway {
            for y in 10..30 {
                for x in 40..60 {
                    let period = 300_000 + Us::from(next() % 700_000);
                    let phase = Us::from(next() % 1_000_000);
                    let i = y * 80 + x;
                    buf[i] = if (at_us + phase) % period < period / 2 {
                        buf[i] + 40
                    } else {
                        buf[i] - 40
                    };
                }
            }
        }
        if let Some(x) = walker {
            let left = x.floor() as usize;
            for y in 20..28 {
                for col in left..(left + 4).min(80) {
                    buf[y * 80 + col] = 200;
                }
            }
        }
    }

    /// Runs `scene` through a step with the clutter filter at `clutter` from 0 to `until_us` at 20 pictures a second,
    /// a detector that sees nothing, then ends it; returns the activity starts of the published motion incidents and
    /// of those the unfiltered grouping counted.
    fn plain_motion(
        clutter: sw_motion::Clutter,
        until_us: Us,
        scene: impl Fn(&mut [u8], Us),
    ) -> (Vec<Us>, Vec<Us>) {
        let mut cfg = default_camera_config();
        cfg.motion.clutter = clutter;
        let mut step = CameraStep::new(cfg).unwrap();
        step.count_unfiltered_motion();
        let mut next_id = id_source();
        let mut buf = vec![0_u8; 80 * 45];
        let mut published = Vec::new();
        let mut unfiltered = Vec::new();
        let motion = |events: Vec<IncidentEvent>, into: &mut Vec<Us>| {
            into.extend(events.into_iter().filter_map(|e| match e {
                IncidentEvent::Motion(s) => Some(s.activity_start_us),
                _ => None,
            }));
        };
        let mut at_us = 0;
        while at_us < until_us {
            scene(&mut buf, at_us);
            let luma = Luma {
                data: &buf,
                width: 80,
                height: 45,
                stride: 80,
            };
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            motion(pic.step.incidents, &mut published);
            if let Some(ticket) = pic.ticket {
                let out = step.detections(&ticket, Vec::new(), &mut next_id);
                motion(out.incidents, &mut published);
            }
            unfiltered.extend(step.take_unfiltered_motion());
            at_us += 50 * MS;
        }
        let out = step.end(at_us, EndReason::ServerRestart);
        motion(out.incidents, &mut published);
        unfiltered.extend(step.take_unfiltered_motion());
        (published, unfiltered)
    }

    /// A walker on a still scene makes one plain motion incident with the filter, starting within a second of
    /// the one it makes with the filter off; with the filter off the counted unfiltered incidents are the published
    /// ones.
    #[test]
    fn a_walker_makes_one_plain_motion_incident_within_a_second_of_the_unfiltered_one() {
        let walk = |buf: &mut [u8], at_us: Us| {
            let x = (at_us - 10 * SEC) as f32 / 1e6 * 6.0 + 2.0;
            let walker = (at_us >= 10 * SEC && x < 76.0).then_some(x);
            clutter_scene(buf, at_us, false, walker);
        };
        for clutter in [sw_motion::Clutter::Normal, sw_motion::Clutter::Strong] {
            let (published, unfiltered) = plain_motion(clutter, 40 * SEC, walk);
            assert_eq!(published.len(), 1, "{clutter:?}: {published:?}");
            assert_eq!(unfiltered.len(), 1, "{clutter:?}: {unfiltered:?}");
            assert!(
                (0..=SEC).contains(&(published[0] - unfiltered[0])),
                "{clutter:?}: filtered from {}, unfiltered from {}",
                published[0],
                unfiltered[0]
            );
        }
        let (published, unfiltered) = plain_motion(sw_motion::Clutter::Off, 40 * SEC, walk);
        assert_eq!(published.len(), 1);
        assert_eq!(published, unfiltered);
    }

    /// Swaying foliage makes plain motion without the filter for as long as it sways (one interval, split at
    /// 10 minutes); with the filter it makes at most one short incident while it is learned, and a walker crossing
    /// it later makes its own incident from within a second of its first step.
    #[test]
    fn foliage_makes_no_plain_motion_once_learned_and_a_walker_through_it_still_does() {
        let scene = |buf: &mut [u8], at_us: Us| {
            let x = (at_us - 60 * SEC) as f32 / 1e6 * 6.0 + 2.0;
            let walker = (at_us >= 60 * SEC && x < 76.0).then_some(x);
            clutter_scene(buf, at_us, true, walker);
        };
        let (published, unfiltered) = plain_motion(sw_motion::Clutter::Normal, 120 * SEC, scene);
        assert_eq!(unfiltered.len(), 1, "one long interval: {unfiltered:?}");
        assert!(unfiltered[0] < SEC);
        let learning: Vec<Us> = published
            .iter()
            .copied()
            .filter(|&t| t < 30 * SEC)
            .collect();
        assert!(learning.len() <= 1, "{published:?}");
        let walker: Vec<Us> = published
            .iter()
            .copied()
            .filter(|&t| t >= 30 * SEC)
            .collect();
        assert_eq!(walker.len(), 1, "{published:?}");
        assert!((60 * SEC..=61 * SEC).contains(&walker[0]), "{walker:?}");
    }

    // --- A real subject that the plain motion interval would publish is still published with the clutter filter on ---

    /// What a run published: each motion incident's activity, the recording cues, and the activity starts the
    /// unfiltered grouping counted.
    #[derive(Debug, Default)]
    struct Published {
        motion: Vec<(Us, Us)>,
        /// Per motion incident, whether a detector looked at it.
        detector_ran: Vec<bool>,
        cues: Vec<RecordingCue>,
        unfiltered: Vec<Us>,
    }

    impl Published {
        /// The motion incidents whose activity overlaps `from..=to`.
        fn during(&self, from: Us, to: Us) -> Vec<(Us, Us)> {
            self.motion
                .iter()
                .copied()
                .filter(|&(start, end)| start <= to && end >= from)
                .collect()
        }
    }

    /// Runs pictures at `times` through a step with the clutter filter at `clutter` (and `motion_records` as given) and
    /// a detector that sees nothing, then ends it. `scene` draws each picture into the buffer (sized to the width it
    /// returns, a 16:9 picture), and may act on the step first (a source boundary).
    fn plain_motion_in(
        clutter: sw_motion::Clutter,
        motion_records: bool,
        times: impl IntoIterator<Item = Us>,
        scene: impl FnMut(&mut CameraStep, Us, &mut Vec<u8>) -> usize,
    ) -> Published {
        plain_motion_run(clutter, motion_records, times, |_| true, scene)
    }

    /// As [`plain_motion_in`], running the detector only for the tickets of pictures `run` accepts (the others are
    /// discarded unrun).
    fn plain_motion_run(
        clutter: sw_motion::Clutter,
        motion_records: bool,
        times: impl IntoIterator<Item = Us>,
        run: impl Fn(Us) -> bool,
        mut scene: impl FnMut(&mut CameraStep, Us, &mut Vec<u8>) -> usize,
    ) -> Published {
        let mut cfg = default_camera_config();
        cfg.motion.clutter = clutter;
        cfg.incidents.motion_records = motion_records;
        let mut step = CameraStep::new(cfg).unwrap();
        step.count_unfiltered_motion();
        let mut next_id = id_source();
        let mut buf = Vec::new();
        let mut out = Published::default();
        let take = |events: Vec<IncidentEvent>, out: &mut Published| {
            for e in events {
                match e {
                    IncidentEvent::Motion(s) => {
                        out.motion.push((s.activity_start_us, s.activity_end_us));
                        out.detector_ran.push(s.detector_ran);
                    }
                    IncidentEvent::Cue(c) => out.cues.push(c),
                    _ => {}
                }
            }
        };
        let mut last = 0;
        for at_us in times {
            let width = scene(&mut step, at_us, &mut buf);
            let luma = Luma {
                data: &buf,
                width,
                height: width * 9 / 16,
                stride: width,
            };
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            take(pic.step.incidents, &mut out);
            if let Some(ticket) = pic.ticket {
                if run(ticket.at_us) {
                    let done = step.detections(&ticket, Vec::new(), &mut next_id);
                    take(done.incidents, &mut out);
                } else {
                    step.discarded(&ticket);
                }
            }
            out.unfiltered.extend(step.take_unfiltered_motion());
            last = at_us;
        }
        let end = step.end(last + 50 * MS, EndReason::ServerRestart);
        take(end.incidents, &mut out);
        out.unfiltered.extend(step.take_unfiltered_motion());
        out
    }

    /// Pictures every `step_us` from `from_us` up to `to_us`.
    fn every(from_us: Us, to_us: Us, step_us: Us) -> impl Iterator<Item = Us> {
        (0..)
            .map(move |n| from_us + n * step_us)
            .take_while(move |&t| t < to_us)
    }

    /// A picture of 80×45 cells drawn `scale` pixels a cell: the textured background, then whatever `paint` sets on
    /// the cells (`paint(cells)`, each cell's luma).
    fn cells_picture(buf: &mut Vec<u8>, scale: usize, paint: impl FnOnce(&mut [u8])) -> usize {
        let mut seed = 3_u32;
        let mut cells: Vec<u8> = (0..80 * 45)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                60 + ((seed >> 8) % 9) as u8
            })
            .collect();
        paint(&mut cells);
        let width = 80 * scale;
        buf.clear();
        buf.resize(width * 45 * scale, 0);
        for (i, p) in buf.iter_mut().enumerate() {
            let (x, y) = (i % width / scale, i / width / scale);
            *p = cells[y * 80 + x];
        }
        width
    }

    /// Sets the cells of a `w` by `h` block with its left edge at `x` (cells, may be off the picture) and top at `y`
    /// to `f(old value)`.
    fn block(cells: &mut [u8], x: f32, y: usize, w: usize, h: usize, f: impl Fn(u8) -> u8) {
        let left = x.floor() as i64;
        for row in y..(y + h).min(45) {
            for col in left.max(0)..(left + w as i64).min(80) {
                let i = row * 80 + col as usize;
                cells[i] = f(cells[i]);
            }
        }
    }

    /// Foliage swaying in place over columns 40 to 59 and rows 10 to 29: each cell 40 codes above or below its
    /// background, each with its own period and phase.
    fn sway(cells: &mut [u8], at_us: Us) {
        let mut seed = 17_u32;
        for y in 10..30 {
            for x in 40..60 {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let period = 300_000 + Us::from((seed >> 8) % 700_000);
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let phase = Us::from((seed >> 8) % 1_000_000);
                let i = y * 80 + x;
                cells[i] = if (at_us + phase) % period < period / 2 {
                    cells[i] + 40
                } else {
                    cells[i] - 40
                };
            }
        }
    }

    /// Leaves glinting in the sun over columns 40 to 59 and rows 10 to 29: each cell 60 codes above its background
    /// half the time, with its own period and phase, from the first second on (so the motion model's first picture,
    /// its first background, has them dark): the leaves' usual difference is 60 brighter.
    fn glint(cells: &mut [u8], at_us: Us) {
        let mut seed = 17_u32;
        for y in 10..30 {
            for x in 40..60 {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let period = 300_000 + Us::from((seed >> 8) % 700_000);
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let phase = Us::from((seed >> 8) % 1_000_000);
                if at_us >= SEC && (at_us + phase) % period < period / 2 {
                    cells[y * 80 + x] += 60;
                }
            }
        }
    }

    /// Rain: 40 single cells a picture, anywhere, 120 codes up.
    fn rain(cells: &mut [u8], at_us: Us) {
        rain_of(cells, at_us, 40);
    }

    /// Rain of `drops` single cells a picture.
    fn rain_of(cells: &mut [u8], at_us: Us, drops: usize) {
        let mut seed = (at_us / 1_000) as u32 ^ 0x5bd1_e995;
        for _ in 0..drops {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let i = ((seed >> 8) % (80 * 45)) as usize;
            cells[i] = 190;
        }
    }

    const NORMAL: sw_motion::Clutter = sw_motion::Clutter::Normal;

    /// Item 1: right after the camera switches to infrared (the top three fifths 70 codes brighter, the rest 10), a
    /// dark subject walks slowly along the bottom. It is published, as it is without the filter (from when it appears:
    /// its cells differ from where they are settling, and its start goes back to the start of the unfiltered motion
    /// interval, 1.95 s before); the switch on its own is not.
    #[test]
    fn a_dark_subject_after_an_infrared_switch_is_published_once_the_background_settles() {
        let ir = |at_us: Us, subject: bool| {
            move |c: &mut [u8]| {
                if at_us >= 10 * SEC {
                    for (i, v) in c.iter_mut().enumerate() {
                        *v += if i / 80 < 27 { 70 } else { 10 };
                    }
                    let x = 2.0 + 2.0 * (at_us - 12 * SEC) as f32 / 1e6;
                    if subject && at_us >= 12 * SEC {
                        block(c, x, 32, 4, 8, |v| v - 30);
                    }
                }
            }
        };
        let run = |clutter, subject| {
            plain_motion_in(clutter, false, every(0, 50 * SEC, 50 * MS), |_, at, buf| {
                cells_picture(buf, 1, ir(at, subject))
            })
        };
        let off = run(sw_motion::Clutter::Off, true);
        assert!(!off.during(40 * SEC, 45 * SEC).is_empty(), "{off:?}");
        let on = run(NORMAL, true);
        assert!(
            !on.during(40 * SEC, 45 * SEC).is_empty(),
            "the subject is published once the background settles: {on:?}"
        );
        assert!(
            on.motion.iter().all(|&(start, _)| start >= off.motion[0].0),
            "{on:?}"
        );
        let switch = run(NORMAL, false);
        assert!(switch.motion.is_empty(), "the switch is not: {switch:?}");
    }

    /// Item 1: a close vehicle covering 40% of the picture (36 by 40 cells) crosses on its own at 20 cells a second;
    /// it is published as it is without the filter (that it never starts a hold is checked in sw-motion).
    #[test]
    fn a_close_vehicle_covering_two_fifths_of_the_picture_is_published() {
        let run = |clutter| {
            plain_motion_in(clutter, false, every(0, 30 * SEC, 50 * MS), |_, at, buf| {
                cells_picture(buf, 1, |c| {
                    let x = -36.0 + 20.0 * (at - 10 * SEC) as f32 / 1e6;
                    if at >= 10 * SEC {
                        block(c, x, 2, 36, 40, |v| v + 100);
                    }
                })
            })
        };
        let off = run(sw_motion::Clutter::Off);
        assert_eq!(off.motion.len(), 1, "{off:?}");
        let on = run(NORMAL);
        assert_eq!(on.motion.len(), 1, "{on:?}");
        assert!(on.motion[0].0 - off.motion[0].0 <= SEC, "{on:?} {off:?}");
        assert!(on.motion[0].1 >= off.motion[0].1 - SEC, "{on:?} {off:?}");
    }

    /// Item 2: a subject seen once a second, moving 4 cells between pictures (its blobs never overlap), is published.
    #[test]
    fn a_sparse_crossing_at_one_picture_a_second_is_published() {
        let run = |clutter| {
            plain_motion_in(clutter, false, every(0, 40 * SEC, SEC), |_, at, buf| {
                cells_picture(buf, 1, |c| {
                    let x = 2.0 + 4.0 * ((at - 10 * SEC) / SEC) as f32;
                    if at >= 10 * SEC && x < 76.0 {
                        block(c, x, 20, 4, 8, |_| 200);
                    }
                })
            })
        };
        let off = run(sw_motion::Clutter::Off);
        assert_eq!(off.motion.len(), 1, "{off:?}");
        let on = run(NORMAL);
        assert_eq!(on.motion.len(), 1, "{on:?}");
        assert!(
            on.motion[0].0 - off.motion[0].0 <= 2 * SEC,
            "{on:?} {off:?}"
        );
    }

    /// Item 2: in the rain, a distant subject (3 by 4 cells) creeps a cell every two seconds across the middle of the
    /// picture for 30 s; it is published.
    #[test]
    fn a_slow_distant_crossing_through_rain_is_published() {
        let run = |clutter| {
            plain_motion_in(clutter, false, every(0, 60 * SEC, 50 * MS), |_, at, buf| {
                cells_picture(buf, 1, |c| {
                    rain(c, at);
                    if (20 * SEC..50 * SEC).contains(&at) {
                        let x = 30.0 + ((at - 20 * SEC) / (2 * SEC)) as f32;
                        block(c, x, 30, 3, 4, |_| 190);
                    }
                })
            })
        };
        let off = run(sw_motion::Clutter::Off);
        assert!(!off.during(25 * SEC, 45 * SEC).is_empty(), "{off:?}");
        let on = run(NORMAL);
        let crossing = on.during(20 * SEC, 50 * SEC);
        assert_eq!(crossing.len(), 1, "{on:?}");
        assert!(
            crossing[0].0 <= 30 * SEC && crossing[0].1 >= 49 * SEC,
            "{crossing:?}"
        );
        assert!(
            on.during(0, 18 * SEC).is_empty(),
            "the rain alone is not: {on:?}"
        );
    }

    /// Item 2: a subject 80 codes brighter than the background (above the motion threshold, below twice the leaves'
    /// usual 60) walks in from the left at 4 cells a second and across learned glinting leaves, among them for 4 s; it
    /// is published as one incident lasting the whole crossing.
    #[test]
    fn a_low_contrast_crossing_through_learned_foliage_is_published_whole() {
        let on = plain_motion_in(NORMAL, false, every(0, 90 * SEC, 50 * MS), |_, at, buf| {
            cells_picture(buf, 1, |c| {
                glint(c, at);
                let x = 2.0 + 4.0 * (at - 60 * SEC) as f32 / 1e6;
                if at >= 60 * SEC && x < 76.0 {
                    block(c, x, 20, 4, 8, |_| 144);
                }
            })
        });
        let crossing = on.during(60 * SEC, 79 * SEC);
        assert_eq!(crossing.len(), 1, "{on:?}");
        let (start, end) = crossing[0];
        assert!((60 * SEC..=61 * SEC).contains(&start), "{crossing:?}");
        assert!(end >= 78 * SEC, "kept all the way across: {crossing:?}");
        assert!(
            on.during(30 * SEC, 59 * SEC).is_empty(),
            "the foliage alone is not: {on:?}"
        );
    }

    /// Item 2: in the rain, a walker crosses 3 s, stops for 4 s and walks on; it is one incident, as without the
    /// filter.
    #[test]
    fn a_stop_and_start_crossing_is_one_incident() {
        let at_x = |at: Us| {
            let t = (at - 10 * SEC) as f32 / 1e6;
            2.0 + 6.0
                * if t < 3.0 {
                    t
                } else if t < 7.0 {
                    3.0
                } else {
                    t - 4.0
                }
        };
        let run = |clutter| {
            plain_motion_in(clutter, false, every(0, 40 * SEC, 50 * MS), |_, at, buf| {
                cells_picture(buf, 1, |c| {
                    rain(c, at);
                    if at >= 10 * SEC && at_x(at) < 76.0 {
                        block(c, at_x(at), 20, 4, 8, |_| 200);
                    }
                })
            })
        };
        let off = run(sw_motion::Clutter::Off);
        assert_eq!(off.during(10 * SEC, 25 * SEC).len(), 1, "{off:?}");
        let on = run(NORMAL);
        let crossing = on.during(10 * SEC, 25 * SEC);
        assert_eq!(crossing.len(), 1, "{on:?}");
        assert!(
            crossing[0].0 <= 11 * SEC && crossing[0].1 >= 22 * SEC,
            "{crossing:?}"
        );
    }

    /// Item 3: a fast subject crossing the picture in about 2.15 s (an 8 by 6 block at 40 cells a second) is published
    /// with the filter as without it, starting within a tenth of a second of it, and with `motion_records` asks for
    /// recording no later.
    #[test]
    fn a_crossing_of_two_seconds_is_published_and_records_as_without_the_filter() {
        let run = |clutter| {
            plain_motion_in(clutter, true, every(0, 20 * SEC, 50 * MS), |_, at, buf| {
                cells_picture(buf, 1, |c| {
                    if at >= 10 * SEC {
                        block(
                            c,
                            -8.0 + 40.0 * (at - 10 * SEC) as f32 / 1e6,
                            20,
                            8,
                            6,
                            |_| 200,
                        );
                    }
                })
            })
        };
        let off = run(sw_motion::Clutter::Off);
        assert_eq!(off.motion.len(), 1, "{off:?}");
        let (start, end) = off.motion[0];
        assert!(end - start < 2_300 * MS, "near the 2 s minimum: {off:?}");
        let on = run(NORMAL);
        assert_eq!(on.motion.len(), 1, "{on:?}");
        assert!(on.motion[0].0 - start <= 100 * MS, "{on:?} {off:?}");
        let started = |p: &Published| {
            p.cues.iter().find_map(|c| match c {
                RecordingCue::Start { at_us, .. } => Some(*at_us),
                _ => None,
            })
        };
        let (on_cue, off_cue) = (started(&on), started(&off));
        assert!(off_cue.is_some(), "{off:?}");
        assert!(
            on_cue.is_some_and(|t| t <= off_cue.unwrap_or(0) + 100 * MS),
            "{on_cue:?} {off_cue:?}"
        );
    }

    /// Item 4: a subject appearing in the middle of foliage that swayed for a minute and then stopped, a little
    /// brighter than the leaves were: published when the filter has started cold (`restart` before the subject) or
    /// aged its learning over a long gap, as without the filter.
    fn after_learned_foliage(
        restart: impl Fn(&mut CameraStep, Us) -> usize,
        gap_us: Us,
    ) -> Published {
        let calm = 60 * SEC + gap_us;
        let times = every(0, 60 * SEC, 50 * MS).chain(every(calm, calm + 20 * SEC, 50 * MS));
        plain_motion_in(NORMAL, false, times, |step, at, buf| {
            let scale = if at >= calm { restart(step, at) } else { 1 };
            cells_picture(buf, scale, |c| {
                if at < 60 * SEC {
                    sway(c, at);
                }
                if at >= calm + 5 * SEC && at < calm + 12 * SEC {
                    let x = 42.0 + (at - calm - 5 * SEC) as f32 / 1e6;
                    block(c, x, 14, 6, 10, |_| 120);
                }
            })
        })
    }

    #[test]
    fn learning_is_aged_over_a_long_gap() {
        let on = after_learned_foliage(|_, _| 1, 20 * 60 * SEC);
        let calm = 60 * SEC + 20 * 60 * SEC;
        assert_eq!(on.during(calm, calm + 20 * SEC).len(), 1, "{on:?}");
    }

    #[test]
    fn a_new_picture_size_starts_the_filter_cold() {
        let on = after_learned_foliage(|_, _| 2, 50 * MS);
        let calm = 60 * SEC + 50 * MS;
        assert_eq!(
            on.during(calm + 5 * SEC, calm + 20 * SEC).len(),
            1,
            "{on:?}"
        );
    }

    #[test]
    fn a_source_reset_starts_the_filter_cold() {
        let on = after_learned_foliage(
            |step, at| {
                if at == 60 * SEC + 50 * MS {
                    step.source_boundary();
                }
                1
            },
            50 * MS,
        );
        let calm = 60 * SEC + 50 * MS;
        assert_eq!(
            on.during(calm + 5 * SEC, calm + 20 * SEC).len(),
            1,
            "{on:?}"
        );
    }

    // --- The clutter filter changes no recording cue ---

    const OFF: sw_motion::Clutter = sw_motion::Clutter::Off;

    /// A dark vehicle covering 40% of the picture (36 by 40 cells) appears in one picture, moves a column
    /// a picture and is gone 2.15 s later.
    fn sudden_dark_vehicle(c: &mut [u8], at: Us) {
        if (10 * SEC..12_150 * MS).contains(&at) {
            let x = 10.0 + ((at - 10 * SEC) / (50 * MS)) as f32;
            block(c, x, 2, 36, 40, |_| 10);
        }
    }

    /// Once a second, a subject 16 cells wide and 8 tall with its left edge at columns 5, 22, 39 and 56
    /// (17-cell steps; each pair of pictures shares a 2×2-bin window, so the unfiltered detector has persistent
    /// regions).
    fn sparse_steps(c: &mut [u8], at: Us) {
        if (10 * SEC..14 * SEC).contains(&at) {
            let x = 5.0 + 17.0 * ((at - 10 * SEC) / SEC) as f32;
            block(c, x, 15, 16, 8, |_| 200);
        }
    }

    /// In light rain (12 drops a picture: the picture is speckled, but the drops make no persistent
    /// regions), a subject walks 5 cells a second from column 30, is hidden behind a post from 10.6 s to 10.85 s and is
    /// gone at 12.2 s.
    fn occluded_in_rain(c: &mut [u8], at: Us) {
        rain_of(c, at, 12);
        let hidden = (10_600 * MS..10_850 * MS).contains(&at);
        if (10 * SEC..12_200 * MS).contains(&at) && !hidden {
            block(
                c,
                30.0 + 5.0 * (at - 10 * SEC) as f32 / 1e6,
                20,
                4,
                8,
                |_| 200,
            );
        }
    }

    /// With `motion_records`, the filter changes no recording cue. In each of these cases
    /// (and in learned foliage with a walker), the cues with the filter at `normal` are exactly those with it off,
    /// whether or not the filter publishes the plain motion.
    #[test]
    fn recording_cues_are_the_unfiltered_ones() {
        /// A scene's name, how long it runs, the time between its pictures, and how it paints them.
        type Scene = (&'static str, Us, Us, fn(&mut [u8], Us));
        let scenes: [Scene; 4] = [
            (
                "sudden dark vehicle",
                20 * SEC,
                50 * MS,
                sudden_dark_vehicle,
            ),
            ("sparse steps", 20 * SEC, SEC, sparse_steps),
            ("occluded in the rain", 20 * SEC, 50 * MS, occluded_in_rain),
            (
                "walker through learned foliage",
                90 * SEC,
                50 * MS,
                |c, at| {
                    sway(c, at);
                    let x = 2.0 + 6.0 * (at - 60 * SEC) as f32 / 1e6;
                    if at >= 60 * SEC && x < 76.0 {
                        block(c, x, 20, 4, 8, |_| 200);
                    }
                },
            ),
        ];
        for (name, until, step, paint) in scenes {
            let run = |clutter| {
                plain_motion_in(clutter, true, every(0, until, step), |_, at, buf| {
                    cells_picture(buf, 1, |c| paint(c, at))
                })
            };
            let (off, on) = (run(OFF), run(NORMAL));
            assert!(!off.cues.is_empty(), "{name}: {off:?}");
            assert_eq!(on.cues, off.cues, "{name}");
        }
    }

    /// The sudden dark vehicle is a compact subject, not an exposure change: published.
    #[test]
    fn a_sudden_dark_vehicle_is_published() {
        let run = |clutter| {
            plain_motion_in(clutter, false, every(0, 20 * SEC, 50 * MS), |_, at, buf| {
                cells_picture(buf, 1, |c| sudden_dark_vehicle(c, at))
            })
        };
        let off = run(OFF);
        assert_eq!(off.motion.len(), 1, "{off:?}");
        let on = run(NORMAL);
        assert_eq!(on.motion, off.motion, "{on:?}");
    }

    /// Right after an infrared switch, a dark subject crosses the switched band at 12 cells a
    /// second and is gone before the band has settled: published.
    #[test]
    fn a_crossing_that_ends_while_its_cells_settle_is_published() {
        let on = plain_motion_in(NORMAL, false, every(0, 40 * SEC, 50 * MS), |_, at, buf| {
            cells_picture(buf, 1, |c| {
                if at >= 10 * SEC {
                    for (i, v) in c.iter_mut().enumerate() {
                        *v += if i / 80 < 27 { 70 } else { 10 };
                    }
                    let x = 2.0 + 12.0 * (at - 12 * SEC) as f32 / 1e6;
                    if at >= 12 * SEC && x < 76.0 {
                        block(c, x, 32, 4, 8, |v| v - 30);
                    }
                }
            })
        });
        assert!(!on.during(13 * SEC, 18 * SEC).is_empty(), "{on:?}");
    }

    /// The sparse crossing in 17-cell steps, which is published with the filter off, is published.
    #[test]
    fn a_sparse_crossing_beyond_the_old_reach_is_published() {
        let run = |clutter| {
            plain_motion_in(clutter, false, every(0, 20 * SEC, SEC), |_, at, buf| {
                cells_picture(buf, 1, |c| sparse_steps(c, at))
            })
        };
        let off = run(OFF);
        assert_eq!(off.motion.len(), 1, "{off:?}");
        let on = run(NORMAL);
        assert_eq!(on.motion, off.motion, "{on:?}");
    }

    /// The subject hidden briefly in the rain is confirmed only after it reappears; its incident
    /// starts where the unfiltered one does, so it is published as it is with the filter off.
    #[test]
    fn a_subject_confirmed_after_an_occlusion_starts_where_the_unfiltered_interval_did() {
        let run = |clutter| {
            plain_motion_in(clutter, false, every(0, 20 * SEC, 50 * MS), |_, at, buf| {
                cells_picture(buf, 1, |c| occluded_in_rain(c, at))
            })
        };
        let off = run(OFF);
        let crossing = off.during(10 * SEC, 12_200 * MS);
        assert_eq!(crossing.len(), 1, "{off:?}");
        let on = run(NORMAL);
        assert_eq!(on.during(10 * SEC, 12_200 * MS), crossing, "{on:?}");
    }

    /// In light rain a walker is kept only once it has travelled, well after the unfiltered interval opened;
    /// when the only detector run is on a picture in between, the published incident still says a detector looked, as
    /// it does with the filter off.
    #[test]
    fn a_detector_run_before_confirmation_counts_for_the_incident() {
        let run = |clutter| {
            let ran = |at: Us| (10_300 * MS..10_700 * MS).contains(&at);
            plain_motion_run(
                clutter,
                false,
                every(0, 30 * SEC, 50 * MS),
                ran,
                |_, at, buf| {
                    cells_picture(buf, 1, |c| {
                        rain_of(c, at, 12);
                        let x = 2.0 + 6.0 * (at - 10 * SEC) as f32 / 1e6;
                        if at >= 10 * SEC && x < 76.0 {
                            block(c, x, 20, 4, 8, |_| 200);
                        }
                    })
                },
            )
        };
        let off = run(OFF);
        assert_eq!(off.detector_ran, vec![true], "{off:?}");
        let on = run(NORMAL);
        assert_eq!(on.motion.len(), 1, "{on:?}");
        assert_eq!(on.detector_ran, vec![true], "{on:?}");
    }

    #[test]
    fn left_object_step_emits_incident_snapshot_with_person_and_removal() {
        let zone_id = Uuid::from_u128(0xabc1);
        let poly = rect_polygon(0.1, 0.1, 0.9, 0.9);
        let mut cfg = default_camera_config();
        cfg.zones = vec![ZoneRule {
            id: zone_id,
            polygon: poly.clone(),
            classes: Vec::new(),
        }];
        cfg.left_zones = vec![WatchedZone {
            id: *zone_id.as_bytes(),
            polygon: poly,
        }];
        let mut step = CameraStep::new(cfg).unwrap();
        let mut next_id = id_source();
        let mut buf = vec![80_u8; 640 * 360];

        // Prime reference at t = 0..2s and walk a person through the zone at t = 2..4s.
        let person_rect = Rect::new(0.45, 0.30, 0.12, 0.35).unwrap();
        for s in 0..=4 {
            let at_us = s * SEC;
            let show_person = (2..=4).contains(&s);
            paint_luma(&mut buf, 640, 360, show_person.then_some(person_rect));
            let luma = Luma {
                data: &buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            if let Some(ticket) = &pic.ticket {
                let dets = if show_person {
                    vec![(person_rect, 0.9, PERSON)]
                } else {
                    Vec::new()
                };
                step.detections(ticket, dets, &mut next_id);
            }
        }

        // At t = 9s approach activity passes right beside the spot, then at t = 10s a box appears (no detector box!) and stays through t = 45s.
        let parcel = Rect::new(0.25, 0.30, 0.10, 0.14).unwrap();
        let approach = Rect::new(0.15, 0.30, 0.10, 0.14).unwrap();
        let mut left_events = Vec::new();
        let mut left_snaps = Vec::new();
        for s in 5..=45 {
            let at_us = s * SEC;
            buf.fill(80);
            if s == 9 || s == 45 {
                paint_rect(&mut buf, 640, 360, approach, 200);
            }
            if s >= 10 {
                paint_rect(&mut buf, 640, 360, parcel, 200);
            }
            let luma = Luma {
                data: &buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            for ev in pic.step.incidents {
                if let IncidentEvent::LeftObject(st) = ev {
                    left_events.push(st);
                }
            }
            left_snaps.extend(pic.step.extra_snapshots);
            if let Some(ticket) = &pic.ticket {
                step.detections(ticket, Vec::new(), &mut next_id);
            }
        }
        assert_eq!(left_events.len(), 1, "expected one left_object incident");
        assert_eq!(left_events[0].kind, Kind::LeftObject);
        assert_eq!(left_events[0].activity_start_us, 10 * SEC);
        assert_eq!(left_events[0].activity_end_us, 40 * SEC);
        assert_eq!(left_events[0].zones, vec![zone_id]);
        assert_eq!(left_events[0].with_person, Some(true));
        assert!(left_events[0].region.is_some());
        assert_eq!(left_snaps.len(), 1, "expected snapshot ask for left_object");
        assert_eq!(left_snaps[0].incident, left_events[0].id);
        assert_eq!(left_snaps[0].at_us, 40 * SEC);
        assert_eq!(left_snaps[0].region, left_events[0].region);

        // At t = 46s, after t = 45s approach activity, take the box away -> object_removed after 30s hold (at t = 76s).
        let mut removed_events = Vec::new();
        for s in 46..=80 {
            let at_us = s * SEC;
            paint_luma(&mut buf, 640, 360, None);
            let luma = Luma {
                data: &buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            for ev in pic.step.incidents {
                if let IncidentEvent::LeftObject(st) = ev {
                    removed_events.push(st);
                }
            }
            if let Some(ticket) = &pic.ticket {
                step.detections(ticket, Vec::new(), &mut next_id);
            }
        }
        assert_eq!(
            removed_events.len(),
            1,
            "expected one object_removed incident"
        );
        assert_eq!(removed_events[0].kind, Kind::ObjectRemoved);
        assert_eq!(removed_events[0].activity_start_us, 46 * SEC);
        assert_eq!(removed_events[0].zones, vec![zone_id]);
        assert_eq!(removed_events[0].with_person, Some(true));
    }

    #[test]
    fn left_object_serialized_incident_has_null_detector_ran_without_detector_results() {
        let zone_id = Uuid::from_u128(0xabc2);
        let poly = rect_polygon(0.1, 0.1, 0.9, 0.9);
        let mut cfg = default_camera_config();
        cfg.left_zones = vec![WatchedZone {
            id: *zone_id.as_bytes(),
            polygon: poly,
        }];
        let mut step = CameraStep::new(cfg).unwrap();
        let mut next_id = id_source();
        let mut buf = vec![80_u8; 640 * 360];
        let parcel = Rect::new(0.25, 0.30, 0.10, 0.14).unwrap();
        let approach = Rect::new(0.20, 0.30, 0.10, 0.14).unwrap();

        // Prime reference, create approach motion without ever calling `detections()`.
        for s in 0..=45 {
            let at_us = s * SEC;
            let rect = if s == 4 {
                Some(approach)
            } else if s >= 5 {
                Some(parcel)
            } else {
                None
            };
            paint_luma(&mut buf, 640, 360, rect);
            let luma = Luma {
                data: &buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(at_us, luma, &mut next_id).unwrap();
            for ev in pic.step.incidents {
                if let IncidentEvent::LeftObject(st) = ev {
                    let run = sw_analysis_store::RunRow {
                        id: sw_analysis_store::RunId(1),
                        uuid: Uuid::from_u128(1),
                        run: sw_analysis_store::NewRun {
                            kind: sw_analysis_store::RunKind::Live,
                            model: "sim@1".into(),
                            model_sha256: "0".repeat(64),
                            compute: "gpu".into(),
                            label: None,
                            started_us: 0,
                        },
                        ended_us: None,
                    };
                    let cam = "00000000-0000-4000-8000-000000000001";
                    let row = crate::outputs::convert::incident_row(cam, run.id, &st);
                    assert_eq!(
                        row.detector_ran, None,
                        "stored row detector_ran must be None"
                    );
                    let api = crate::outputs::convert::api_incident(cam, &st, None).unwrap();
                    assert_eq!(
                        api.detector_ran, None,
                        "API incident detector_ran must be None"
                    );
                    let v = serde_json::to_value(api).unwrap();
                    assert!(
                        v["detector_ran"].is_null(),
                        "serialized detector_ran must be null: {v}"
                    );
                    return;
                }
            }
        }
        panic!("expected left_object event without detector results");
    }

    #[test]
    fn left_object_state_persists_across_restart_and_invalidates_on_mask_change() {
        let zone_id = Uuid::from_u128(0xabc3);
        let poly = rect_polygon(0.1, 0.1, 0.9, 0.9);
        let mut cfg = default_camera_config();
        cfg.left_zones = vec![WatchedZone {
            id: *zone_id.as_bytes(),
            polygon: poly.clone(),
        }];
        let mut step = CameraStep::new(cfg.clone()).unwrap();
        let mut next_id = id_source();
        let mut buf = vec![80_u8; 640 * 360];
        let parcel = Rect::new(0.25, 0.30, 0.10, 0.14).unwrap();
        let approach = Rect::new(0.15, 0.30, 0.10, 0.14).unwrap();

        let mut saved = None;
        for s in 0..=40 {
            buf.fill(80);
            if s == 4 {
                paint_rect(&mut buf, 640, 360, approach, 200);
            } else if s >= 5 {
                paint_rect(&mut buf, 640, 360, parcel, 200);
            }
            let luma = Luma {
                data: &buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(s * SEC, luma, &mut next_id).unwrap();
            if let Some(states) = pic.step.left_states {
                saved = Some(states);
            }
        }
        let saved = saved.expect("firing left_object must emit persisted left_states");
        assert_eq!(saved.len(), 1);

        // 1. Restart with unchanged config -> restores remembered object; pickup fires ONLY object_removed.
        let mut cfg_restored = cfg.clone();
        cfg_restored.saved_left_states = saved.clone();
        let mut step2 = CameraStep::new(cfg_restored).unwrap();
        let mut events_after = Vec::new();
        for s in 100..=180 {
            buf.fill(80);
            if s <= 105 {
                paint_rect(&mut buf, 640, 360, parcel, 200);
            }
            if s == 105 {
                paint_rect(&mut buf, 640, 360, approach, 200);
            }
            let luma = Luma {
                data: &buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step2.picture(s * SEC, luma, &mut next_id).unwrap();
            for ev in pic.step.incidents {
                if let IncidentEvent::LeftObject(st) = ev {
                    events_after.push(st.kind);
                }
            }
        }
        assert_eq!(
            events_after,
            vec![Kind::ObjectRemoved],
            "restart + pickup must emit only object_removed, never left_object for the floor"
        );

        // 2. Restart after masking one column (col 20, the left column of parcel x=0.25..0.35 -> cols 20..28)
        // -> intersects saved object with remaining active cells instead of dropping zone state, so pickup
        // emits one object_removed (with shrunk width) and NO new left_object.
        let mut cfg_masked = cfg.clone();
        for r in 10..25 {
            cfg_masked.motion_mask.set(20, r, true);
        }
        cfg_masked.saved_left_states = saved.clone();
        let mut step3 = CameraStep::new(cfg_masked).unwrap();
        let mut events_masked = Vec::new();
        for s in 100..=180 {
            buf.fill(80);
            if s <= 105 {
                paint_rect(&mut buf, 640, 360, parcel, 200);
            }
            if s == 105 {
                paint_rect(&mut buf, 640, 360, approach, 200);
            }
            let luma = Luma {
                data: &buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step3.picture(s * SEC, luma, &mut next_id).unwrap();
            for ev in pic.step.incidents {
                if let IncidentEvent::LeftObject(st) = ev {
                    events_masked.push(st);
                }
            }
        }
        assert_eq!(
            events_masked.len(),
            1,
            "restart with partial mask + pickup must emit one object_removed and no left_object: {events_masked:?}"
        );
        assert_eq!(events_masked[0].kind, Kind::ObjectRemoved);
        let region = events_masked[0].region.expect("region");
        assert!(
            region.x >= 21.0 / 80.0 - 1e-4,
            "restored shrunk bounds must exclude masked column 20: {region:?}"
        );

        // 3. Restart after the zone itself is removed -> saved state for the gone zone is dropped.
        let mut cfg_gone = cfg;
        cfg_gone.left_zones.clear();
        cfg_gone.saved_left_states = saved;
        let step4 = CameraStep::new(cfg_gone).unwrap();
        assert!(step4.snapshot_left_states(100 * SEC).is_empty());
    }

    #[test]
    fn combined_zone_and_mask_edit_ends_covered_object_and_persists_updated_state() {
        let zone_id = Uuid::from_u128(0xabc4);
        let poly = rect_polygon(0.1, 0.1, 0.9, 0.9);
        let mut cfg = default_camera_config();
        cfg.left_zones = vec![WatchedZone {
            id: *zone_id.as_bytes(),
            polygon: poly,
        }];
        let mut step = CameraStep::new(cfg).unwrap();
        let mut next_id = id_source();
        let mut buf = vec![80_u8; 640 * 360];
        let parcel = Rect::new(0.25, 0.30, 0.10, 0.14).unwrap();
        let approach = Rect::new(0.15, 0.30, 0.08, 0.14).unwrap();

        for s in 0..=40 {
            buf.fill(80);
            if s == 4 || s == 5 {
                paint_rect(&mut buf, 640, 360, approach, 200);
            }
            if s >= 5 {
                paint_rect(&mut buf, 640, 360, parcel, 200);
            }
            let luma = Luma {
                data: &buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let _ = step.picture(s * SEC, luma, &mut next_id).unwrap();
        }

        // Assert the parcel is remembered BEFORE the combined zone-and-mask edit.
        let before = step.snapshot_left_states(40 * SEC);
        assert_eq!(before.len(), 1);
        let before_decoded = decode_left_zone_state(*zone_id.as_bytes(), &before[0].state).unwrap();
        assert_eq!(
            before_decoded.state.present.len(),
            1,
            "parcel must be remembered before the combined edit"
        );

        // Change BOTH the zone polygon (shrinking its left edge past part of the parcel) AND the
        // motion/detection masks (covering the remaining cells of the parcel) in one atomic call.
        let new_poly = rect_polygon(0.30, 0.1, 0.9, 0.9);
        let new_left_zones = vec![WatchedZone {
            id: *zone_id.as_bytes(),
            polygon: new_poly.clone(),
        }];
        let new_zone_rules = vec![ZoneRule {
            id: zone_id,
            polygon: new_poly,
            classes: Vec::new(),
        }];
        let mut mask = CellMask::empty(80, 45);
        for row in 12..=22 {
            for col in 24..=30 {
                mask.set(col, row, true);
            }
        }
        let det_mask = rect_polygon(0.30, 0.25, 0.40, 0.50);
        let edit_out =
            step.set_zones_and_masks(new_zone_rules, new_left_zones, mask, vec![det_mask]);
        let saved = edit_out
            .left_states
            .expect("atomic zone+mask edit must emit updated persisted left_states");
        assert_eq!(saved.len(), 1);
        let decoded = decode_left_zone_state(*zone_id.as_bytes(), &saved[0].state).unwrap();
        assert!(
            decoded.state.present.is_empty(),
            "covered remembered object must be ended silently and removed from saved state"
        );
    }

    #[test]
    fn detector_failure_keeps_standing_person_suppressed_while_parcel_elsewhere_fires() {
        let zone_id = Uuid::from_u128(0xabc5);
        let poly = rect_polygon(0.1, 0.1, 0.9, 0.9);
        let mut cfg = default_camera_config();
        cfg.zones = vec![ZoneRule {
            id: zone_id,
            polygon: poly.clone(),
            classes: Vec::new(),
        }];
        cfg.left_zones = vec![WatchedZone {
            id: *zone_id.as_bytes(),
            polygon: poly,
        }];
        let mut step = CameraStep::new(cfg).unwrap();
        let mut next_id = id_source();
        let mut buf = vec![80_u8; 640 * 360];

        // Prime floor for t = 0..=4s.
        for s in 0..=4 {
            buf.fill(80);
            let luma = Luma {
                data: &buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(s * SEC, luma, &mut next_id).unwrap();
            if let Some(ticket) = &pic.ticket {
                step.detections(ticket, Vec::new(), &mut next_id);
            }
        }

        // Person walks in at t = 5s and stands still at `person` from t = 6s onwards.
        let person = Rect::new(0.20, 0.30, 0.08, 0.20).unwrap();
        let approach_person = Rect::new(0.14, 0.30, 0.06, 0.20).unwrap();
        for s in 5..=19 {
            buf.fill(80);
            if s == 5 {
                paint_rect(&mut buf, 640, 360, approach_person, 200);
            } else {
                paint_rect(&mut buf, 640, 360, person, 200);
            }
            let luma = Luma {
                data: &buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(s * SEC, luma, &mut next_id).unwrap();
            if let Some(ticket) = &pic.ticket {
                let det = if s == 5 { approach_person } else { person };
                step.detections(ticket, vec![(det, 0.9, PERSON)], &mut next_id);
            }
            assert!(
                !pic.step
                    .incidents
                    .iter()
                    .any(|e| matches!(e, IncidentEvent::LeftObject(_))),
                "tracked person must not fire before failure at t={s}s"
            );
        }
        assert!(
            !step.live_tracks().is_empty(),
            "person track must be live before detector failure"
        );

        // Detector fails at t = 20s: person stays standing still through t = 120s -> NOTHING fires for the person.
        let _ = step.detector_failed(20 * SEC);
        assert!(step.live_tracks().is_empty());

        for s in 20..=60 {
            buf.fill(80);
            paint_rect(&mut buf, 640, 360, person, 200);
            let luma = Luma {
                data: &buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(s * SEC, luma, &mut next_id).unwrap();
            for ev in pic.step.incidents {
                if let IncidentEvent::LeftObject(st) = ev {
                    panic!("standing person under stale failed track fired at t={s}s: {st:?}");
                }
            }
        }

        // At t = 61s, during the detector failure, a parcel is put down elsewhere in the zone
        // (cols 56..60, rows 20..24) with ring foreground at col 54, rows 20..24 on onset.
        let parcel = Rect::new(56.0 / 80.0, 20.0 / 45.0, 4.0 / 80.0, 4.0 / 45.0).unwrap();
        let ring_fg = Rect::new(54.0 / 80.0, 20.0 / 45.0, 1.0 / 80.0, 4.0 / 45.0).unwrap();
        let mut parcel_events = Vec::new();
        for s in 61..=120 {
            buf.fill(80);
            paint_rect(&mut buf, 640, 360, person, 200);
            paint_rect(&mut buf, 640, 360, parcel, 200);
            if s == 61 {
                paint_rect(&mut buf, 640, 360, ring_fg, 190);
            }
            let luma = Luma {
                data: &buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(s * SEC, luma, &mut next_id).unwrap();
            for ev in pic.step.incidents {
                if let IncidentEvent::LeftObject(st) = ev {
                    parcel_events.push(st);
                }
            }
        }
        assert_eq!(
            parcel_events.len(),
            1,
            "parcel placed elsewhere during detector failure must fire once while person stays suppressed: {parcel_events:?}"
        );
        assert_eq!(parcel_events[0].kind, Kind::LeftObject);
        let region = parcel_events[0].region.expect("parcel region");
        assert!(
            region.x > 0.6,
            "only the parcel on the right side must fire, not the standing person: {region:?}"
        );
    }

    #[test]
    fn decode_rejects_truncation_duplicates_overlaps_and_ignores_tampered_rect() {
        let zone_id = Uuid::from_u128(0xabc7);
        let zone_key = *zone_id.as_bytes();
        let poly = rect_polygon(0.1, 0.1, 0.9, 0.9);
        let mut cfg = default_camera_config();
        cfg.left_zones = vec![WatchedZone {
            id: zone_key,
            polygon: poly,
        }];
        let mut step = CameraStep::new(cfg.clone()).unwrap();
        let mut next_id = id_source();
        let mut buf = vec![80_u8; 640 * 360];
        let parcel = Rect::new(30.0 / 80.0, 20.0 / 45.0, 4.0 / 80.0, 4.0 / 45.0).unwrap();
        let approach = Rect::new(28.0 / 80.0, 20.0 / 45.0, 1.0 / 80.0, 4.0 / 45.0).unwrap();

        let mut saved_row = None;
        for s in 0..=40 {
            buf.fill(80);
            if s == 4 || s == 5 {
                paint_rect(&mut buf, 640, 360, approach, 200);
            }
            if s >= 5 {
                paint_rect(&mut buf, 640, 360, parcel, 200);
            }
            let luma = Luma {
                data: &buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step.picture(s * SEC, luma, &mut next_id).unwrap();
            if let Some(states) = pic.step.left_states {
                saved_row = states.into_iter().next();
            }
        }
        let saved_row = saved_row.expect("saved row");

        // 1. Truncation must fail decode cleanly.
        assert!(
            decode_left_zone_state(zone_key, &saved_row.state[..saved_row.state.len() - 1])
                .is_none()
        );

        // Helper: build a legacy v1 blob with custom objects (each with its own stored rect + cells).
        let build_v1 = |objs: &[(Rect, Vec<u16>)]| -> Vec<u8> {
            let mut out = Vec::new();
            out.push(1u8); // legacy v1 with stored rect
            out.extend_from_slice(&80.0_f32.to_le_bytes());
            out.extend_from_slice(&1u32.to_le_bytes());
            out.extend_from_slice(&(20u16 * 80 + 30).to_le_bytes());
            out.extend_from_slice(&80.0_f32.to_le_bytes());
            out.extend_from_slice(&(objs.len() as u32).to_le_bytes());
            for (rect, cells) in objs {
                out.extend_from_slice(&(10 * SEC).to_le_bytes());
                out.push(0u8);
                out.extend_from_slice(&rect.x.to_le_bytes());
                out.extend_from_slice(&rect.y.to_le_bytes());
                out.extend_from_slice(&rect.w.to_le_bytes());
                out.extend_from_slice(&rect.h.to_le_bytes());
                out.extend_from_slice(&(cells.len() as u32).to_le_bytes());
                for &c in cells {
                    out.extend_from_slice(&c.to_le_bytes());
                    out.extend_from_slice(&80.0_f32.to_le_bytes());
                    out.extend_from_slice(&200.0_f32.to_le_bytes());
                }
            }
            out
        };

        // 2. Duplicate cell in object 0 -> object 0 rejected and counted, valid object 1 still loads.
        let c_a = 20 * 80 + 30;
        let c_b = 20 * 80 + 40;
        let dup_blob = build_v1(&[(parcel, vec![c_a, c_a]), (parcel, vec![c_b])]);
        let decoded_dup = decode_left_zone_state(zone_key, &dup_blob)
            .expect("zone must still load when one object has duplicate cells");
        assert_eq!(decoded_dup.rejected_objects, 1);
        assert_eq!(
            decoded_dup.state.present.len(),
            1,
            "duplicate-cell object must be rejected while valid sibling still loads"
        );
        assert_eq!(decoded_dup.state.present[0].cells, vec![c_b]);

        // 3. Overlapping objects -> second overlapping object rejected and counted, first still loads.
        let overlap_blob = build_v1(&[
            (parcel, vec![c_a, c_a + 1]),
            (parcel, vec![c_a + 1, c_a + 2]),
        ]);
        let decoded_ov = decode_left_zone_state(zone_key, &overlap_blob)
            .expect("zone must still load when a later object overlaps an earlier one");
        assert_eq!(decoded_ov.rejected_objects, 1);
        assert_eq!(
            decoded_ov.state.present.len(),
            1,
            "overlapping object must be rejected while first object still loads"
        );
        assert_eq!(decoded_ov.state.present[0].cells, vec![c_a, c_a + 1]);

        // 3b. Out-of-grid cell (>= 3600) -> rejected and counted, valid sibling still loads.
        let oob_blob = build_v1(&[(parcel, vec![3600]), (parcel, vec![c_b])]);
        let decoded_oob = decode_left_zone_state(zone_key, &oob_blob)
            .expect("zone must still load when one object has an out-of-grid cell");
        assert_eq!(decoded_oob.rejected_objects, 1);
        assert_eq!(decoded_oob.state.present.len(), 1);
        assert_eq!(decoded_oob.state.present[0].cells, vec![c_b]);

        // Verify CameraStep::new counts rejected objects while still loading the rest of the zone.
        let mut cfg_dup = cfg.clone();
        cfg_dup.saved_left_states = vec![sw_analysis_store::LeftZoneStateRow {
            zone: zone_id.to_string(),
            config_hash: saved_row.config_hash,
            updated_us: 40 * SEC,
            state: dup_blob,
        }];
        let step_dup = CameraStep::new(cfg_dup).unwrap();
        assert_eq!(step_dup.left.rejected_saved_objects(), 1);

        // 4. Stored rectangle disagreeing with the cells in a v1 blob must be ignored on restore;
        //    picking up the parcel reports bounds derived from the cells, not the tampered rectangle.
        let tampered_rect = Rect::new(0.01, 0.01, 0.02, 0.02).unwrap();
        let mut parcel_cells: Vec<u16> = Vec::new();
        for r in 20..24u16 {
            for c in 30..34u16 {
                parcel_cells.push(r * 80 + c);
            }
        }
        // Build full reference + tampered v1 object.
        let mut tampered_v1 = Vec::new();
        tampered_v1.push(1u8);
        tampered_v1.extend_from_slice(&80.0_f32.to_le_bytes());
        tampered_v1.extend_from_slice(&(3600u32).to_le_bytes());
        for idx in 0..3600u16 {
            tampered_v1.extend_from_slice(&idx.to_le_bytes());
            tampered_v1.extend_from_slice(&80.0_f32.to_le_bytes());
        }
        tampered_v1.extend_from_slice(&1u32.to_le_bytes());
        tampered_v1.extend_from_slice(&(35 * SEC).to_le_bytes());
        tampered_v1.push(0u8);
        tampered_v1.extend_from_slice(&tampered_rect.x.to_le_bytes());
        tampered_v1.extend_from_slice(&tampered_rect.y.to_le_bytes());
        tampered_v1.extend_from_slice(&tampered_rect.w.to_le_bytes());
        tampered_v1.extend_from_slice(&tampered_rect.h.to_le_bytes());
        tampered_v1.extend_from_slice(&(parcel_cells.len() as u32).to_le_bytes());
        for &c in &parcel_cells {
            tampered_v1.extend_from_slice(&c.to_le_bytes());
            tampered_v1.extend_from_slice(&80.0_f32.to_le_bytes());
            tampered_v1.extend_from_slice(&200.0_f32.to_le_bytes());
        }
        let mut cfg_tampered = cfg;
        cfg_tampered.saved_left_states = vec![sw_analysis_store::LeftZoneStateRow {
            zone: zone_id.to_string(),
            config_hash: saved_row.config_hash,
            updated_us: 40 * SEC,
            state: tampered_v1,
        }];
        let mut step2 = CameraStep::new(cfg_tampered).unwrap();
        let mut removed = Vec::new();
        for s in 100..=180 {
            buf.fill(80);
            if s <= 105 {
                paint_rect(&mut buf, 640, 360, parcel, 200);
            }
            if s == 105 {
                paint_rect(&mut buf, 640, 360, approach, 200);
            }
            let luma = Luma {
                data: &buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let pic = step2.picture(s * SEC, luma, &mut next_id).unwrap();
            for ev in pic.step.incidents {
                if let IncidentEvent::LeftObject(st) = ev {
                    removed.push(st);
                }
            }
        }
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].kind, Kind::ObjectRemoved);
        let reg = removed[0].region.unwrap();
        assert!(
            (reg.x - 30.0 / 80.0).abs() < 1e-4 && (reg.w - 4.0 / 80.0).abs() < 1e-4,
            "bounds must be derived from cells, never the tampered stored rect: {reg:?}"
        );
    }

    /// The ticks a steady-1 camera of `fps` pictures a second is looked at from 0 to `until_s` with `dets(seconds)` in front of
    /// it.
    fn looked_at(
        fps: i64,
        until_s: i64,
        dets: impl Fn(f32) -> Vec<(Rect, f32, ClassCode)>,
    ) -> Vec<i64> {
        let mut step = CameraStep::new(CameraConfig {
            schedule: Schedule::named("steady-1").unwrap(),
            ..default_camera_config()
        })
        .unwrap();
        let mut next_id = id_source();
        let buf = vec![80_u8; 640 * 360];
        let mut ticks = Vec::new();
        for n in 0..until_s * fps {
            // A few milliseconds early or late, but at ten a second.
            let late = if fps == 10 {
                0
            } else {
                [0, 4_000, 1_000, 6_000, 2_000][n as usize % 5]
            };
            let at_us = n * SEC / fps + late;
            let picture = Luma {
                data: &buf,
                width: 640,
                height: 360,
                stride: 640,
            };
            let out = step.picture(at_us, picture, &mut next_id).unwrap();
            if let Some(ticket) = out.ticket {
                ticks.push(sw_cadence::tick(at_us));
                step.detections(&ticket, dets(at_us as f32 / 1e6), &mut next_id);
            }
        }
        ticks
    }

    /// Track boost, from the camera's side: every tick until a person walking by has moved and is sure to be one, then every
    /// third, and every tick again from the look that finds somebody else.
    #[test]
    fn a_known_person_is_looked_at_less_often_until_somebody_else_comes() {
        let walker = |t: f32| {
            (
                Rect::new(0.1 + 0.02 * t, 0.4, 0.05, 0.2).unwrap(),
                0.8,
                PERSON,
            )
        };
        let other = |t: f32| {
            (
                Rect::new(0.6 + 0.02 * t, 0.4, 0.05, 0.2).unwrap(),
                0.8,
                PERSON,
            )
        };
        let ticks = looked_at(10, 8, |t| {
            let mut found = vec![walker(t)];
            found.extend((t >= 5.0).then(|| other(t - 5.0)));
            found
        });
        let gap = |from: i64, to: i64| {
            let ticks: Vec<i64> = (ticks.iter().copied())
                .filter(|t| (from..to).contains(t))
                .collect();
            let gaps: Vec<i64> = ticks.windows(2).map(|t| t[1] - t[0]).collect();
            (gaps.iter().copied().min(), gaps.iter().copied().max())
        };
        assert_eq!(gap(0, 12), (Some(1), Some(1)), "{ticks:?}");
        assert_eq!(gap(20, 50), (Some(3), Some(3)), "{ticks:?}");
        let found = *ticks.iter().find(|&&t| t >= 50).unwrap();
        assert!(found <= 52, "{ticks:?}");
        assert_eq!(gap(found, 60), (Some(1), Some(1)), "{ticks:?}");
        assert_eq!(gap(72, 80), (Some(3), Some(3)), "{ticks:?}");
    }

    /// Someone pushing or starting a bicycle may become a cyclist, a matter of looks: every tick while that is open.
    #[test]
    fn a_person_who_may_be_riding_is_looked_at_every_tick() {
        let person = |t: f32| Rect::new(0.215 + 0.01 * t, 0.40, 0.03, 0.12).unwrap();
        // The bicycle stays: the pose holds for a while and the ride never comes.
        let bicycle = Rect::new(0.20, 0.46, 0.06, 0.08).unwrap();
        let alone = looked_at(10, 5, |t| vec![(person(t), 0.8, PERSON)]);
        let with = looked_at(10, 5, |t| {
            vec![(person(t), 0.8, PERSON), (bicycle, 0.8, sw_geom::BICYCLE)]
        });
        let looks = |ticks: &[i64]| ticks.iter().filter(|t| (25..40).contains(*t)).count();
        assert_eq!(looks(&alone), 5, "{alone:?}");
        assert_eq!(looks(&with), 15, "{with:?}");
    }

    /// Somebody who walks slowly, by 0.26 to 0.4 of their width a second, is followed all the way with looks further apart too:
    /// at 15 and 20 pictures a second, which are never quite on time.
    #[test]
    fn a_slow_walker_keeps_their_looks_once_known() {
        let mut lost = Vec::new();
        for fps in [10, 15, 20] {
            for speed in [0.26, 0.28, 0.30, 0.32, 0.35, 0.40] {
                let ticks = looked_at(fps, 20, |t| {
                    let x = 0.2 + speed * 0.05 * t;
                    vec![(Rect::new(x, 0.4, 0.05, 0.2).unwrap(), 0.8, PERSON)]
                });
                let widest = ticks.windows(2).map(|t| t[1] - t[0]).max();
                if widest > Some(3) {
                    lost.push((fps, speed, widest));
                }
            }
        }
        assert!(lost.is_empty(), "{lost:?}");
    }
}
