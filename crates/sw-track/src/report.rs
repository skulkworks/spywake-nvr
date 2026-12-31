//! Track reporting rule: turns tracker updates into live operations, lifecycle events, and stored samples.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use sw_geom::{
    ANIMAL, BICYCLE, CellMask, ClassCode, MOTORCYCLE, PERSON, Point, Polygon, Rect, Us, VEHICLE,
    aspect_distance, is_rider, list_covers_class, parent,
};
use uuid::Uuid;

use crate::animal::AnimalName;
use crate::looks::Looks;
use crate::one_object::CALLED_VEHICLE;
use crate::tracker::{Detection, EndCause, Matched, TrackKey, TrackerUpdate};

/// Tuning parameters for [`Report`].
///
/// Non-finite or negative values for `stationary_radius`, `moved_fraction`, or
/// `stationary_store_delta` are treated as `0.0`. A `border` that is `NaN` or negative ignores
/// no edges (matching [`Rect::border_edges`]). A negative `stationary_after_us` is treated as `0`.
/// A `zone_entry_samples` of `0` is treated as `1` so a track cannot enter a zone without being
/// inside it. If `send_hits` is `0` or `1`, a track is sent on its first sighting; if
/// `confirm_hits <= send_hits`, sending and confirmation happen on the same run and emit
/// [`Lifecycle::Confirmed`]. A `stationary_store_every_us` of `0` or below turns storage decimation
/// off: every sample of a stationary track is stored. A `part_inside` that is not finite, not above
/// `0.0`, or above `1.0` turns the part and whole rules off, and a `remember_us` of `0` or below turns
/// taking over another track's still period off (and with it `refind_us`); with both off and `moved_weak_samples` at
/// `1` the rules are those before these existed (a still period is the radius alone, movement the edge rule from the
/// first box on any one match, and every tracker track is its own sent track). A `refind_us` of `0` or below keeps
/// every tracker track its own sent track, and turns the vacated rule off with it; a `vacated_us` of `0` or below, or a
/// `vacated_inside` that is not finite, not above `0.0` or above `1.0`, turns the vacated rule off alone, and a
/// `vacated_around` that is not finite or below `0.0` is treated as `0.0`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReportSettings {
    /// Strong hits required before a track is first sent and assigned a public UUID.
    pub send_hits: u32,
    /// Strong hits required before a track is confirmed.
    pub confirm_hits: u32,
    /// Maximum distance from the still-period anchor centre, as a fraction of picture width.
    pub stationary_radius: f32,
    /// Duration a track must remain within `stationary_radius` of its anchor (or a part or the whole of its anchor
    /// box, see `part_inside`) before becoming stationary, in microseconds.
    pub stationary_after_us: Us,
    /// Edge displacement threshold as a fraction of the shorter aspect-scaled side of the track's origin box (its
    /// first sent box, or the box it took over or grew to, see `part_inside` and `remember_us`).
    pub moved_fraction: f32,
    /// A box is a part of a reference box when at least this fraction of its area lies inside the reference (grown by
    /// `stationary_radius` on every side) and its area is at most this fraction of the reference's; it is the whole of
    /// the reference when the reverse holds. A
    /// part neither starts a new still period nor counts as movement, and a reference grows to its whole once (a
    /// second growth does both; only a strong match grows a reference, a weak one just continues it), so a detector that reports a parked car's front, then all of it, then its back does
    /// not move it.
    pub part_inside: f32,
    /// The smaller of a part and its reference, or of a reference and its whole, has at least this fraction of the
    /// larger's area (the thinnest strip of the parked truck on the owner's Driveway camera is 0.07 of it). A value
    /// that is not finite or below `0.0` is treated as `0.0`.
    pub part_min: f32,
    /// The smaller of a part and its reference, or of a reference and its whole, shares a corner with the larger: its
    /// left or right side and its top or bottom side each lie within this distance (picture-width units, heights scaled
    /// like distances) of the larger box's same side. So an object shrinking inside its own footprint (driving away
    /// from the camera), or a smaller object crossing inside a larger one's box, is not a part. Wider than
    /// `stationary_radius`: the detector's parts of the parked truck sit up to 0.027 in from its whole's sides (9 in
    /// 10 of them). A value that is not finite or below `0.0` is treated as `0.0`.
    pub part_edge: f32,
    /// How long the still period of a track that ended stationary is kept, in microseconds: a newly sent track whose
    /// first box is near, a part, or the whole of a kept or live track's still box, with the same parent class, takes
    /// over the oldest such period and that box as its origin, so a parked car the tracker loses and finds again stays
    /// still and is not moved. A track that ends before it is stationary is not kept (time with no track is never
    /// counted as standing still), and a period is no longer taken over from anyone once a track holding it leaves it.
    pub remember_us: Us,
    /// Consecutive weak matches that must each have moved (by the edge rule, against the origin) before `moved_us` is
    /// set, to the first of them; a strong match that has moved sets it at once. The same count of weak matches outside
    /// the still box is needed before a new still period starts (at the first of them). At the end of a parked car's
    /// track the tracker's weak pass can take a faint box of something else nearby. `0` is treated as `1`.
    pub moved_weak_samples: u8,
    /// The changed-picture rule, for vehicles only (a track or a box of a bicycle or motorcycle is left out, as someone may be
    /// on it): a
    /// box scoring below this counts as a move, or as leaving the still box, only where the picture changed too, at
    /// least slightly, in a tenth of the motion cells the box touches, in the second before (as given to
    /// [`Report::motion`]). Where two parked cars overlap, a faint box of one often joins the other's track, and the car
    /// seems to jump although nothing in the picture moved. People and animals are never held back: far off, in shadow
    /// or behind railings they are faint and change little themselves. Nor is a surer box, nor any box while there is
    /// less than a second of motion pictures to ask (none given, a new background, pictures dropped) or its place is
    /// mostly under the motion mask. A box held back is only not counted: the next one is judged afresh. `0.0` or a
    /// value that is not finite turns the rule off.
    pub moved_sure: f32,
    /// Consecutive matches, strong or weak, outside the still box that a stationary track needs before a new still
    /// period starts (at the first of them), and consecutive moved matches before its `moved_us` is set (to the first of
    /// them); never fewer than `moved_weak_samples` for weak ones. A car's headlights sweeping over a parked car at night
    /// often give one box of it much larger or shifted, strong, and the next one back in place; a car that leaves gives
    /// one moved box after another. `0` or `1` lets one strong match do it, as for a track that is not stationary.
    pub stationary_leave_samples: u8,
    /// One sent track for a still object: a newly sent tracker track whose first box takes over the
    /// still period of a confirmed stationary sent track (see `remember_us`) is not a new sent track but continues that
    /// one, alongside the tracker tracks already on it or after them; and a confirmed stationary sent track whose last
    /// tracker track the tracker loses is kept, unseen, for this long after its last sample, in microseconds, for a
    /// tracker track that finds the object again to continue it. It ends at the first run after that time, or at once
    /// when a new track of its parent class starts over its box. `0` or below turns this off: every tracker track is its
    /// own sent track and ends when the tracker ends it. Needs `remember_us` above `0`.
    pub refind_us: Us,
    /// The vacated rule: a track kept unseen (see `refind_us`) ends at a run, `lost`, its still
    /// period remembered for `remember_us` like that of any track that ends stationary, once the motion pictures given
    /// to [`Report::motion`] up to that run have shown its still box vacated since its last sample for at least this
    /// long, in microseconds, in pictures no more than 0.5 s apart; joins at the run come first, except at the run
    /// where `refind_us` ends it. The pictures are counted while its tracker tracks still wait, so a track the tracker
    /// lets go after its object has left ends at once. A picture says nothing (the count starts again) while another
    /// live track's box overlaps the still box (someone in front of the car, or a neighbour; a strong box at a run,
    /// sent or not, stops the count at that run), when fewer than half of the box's cells are outside the motion mask
    /// or fewer than 8 of the ring's (see `vacated_around`), when the motion model started again (a cold start, a new
    /// picture size or a new mask) after the track's last sample, and when pictures were dropped; a source boundary
    /// ([`Report::source_boundary`]) starts every count again. Until the track's last sample plus `refind_us`, a new
    /// track that would have ended it kept clears its remembered period. A parked object that drives off leaves its
    /// place in the motion background, so the cells where it stood stay foreground for seconds while the cells around
    /// it go quiet; one the detector merely misses leaves its place as quiet as before. Needs `refind_us` above `0`.
    pub vacated_us: Us,
    /// A picture shows the still box vacated when at least this fraction of the unmasked cells whose centres lie in
    /// the box are foreground (and at least 4 such cells)...
    pub vacated_inside: f32,
    /// ...and at most this fraction of the unmasked cells around it are: those whose centres lie in a ring a quarter
    /// of the box's width and height wide (at least one cell) beyond a guard of one cell next to the box, at least 8 of
    /// them (the box's edges cut through cells, so the cells just outside it change with it). A light that comes on
    /// over a parked object, the beams of a car, rain and snow fall around it as well, and a passer-by large enough to
    /// cover the box spills out of it.
    pub vacated_around: f32,
    /// Margin from the picture border within which an edge is ignored for movement detection.
    pub border: f32,
    /// Consecutive sent samples with bottom-centre inside a zone required to record entry.
    pub zone_entry_samples: u8,
    /// Minimum time between stored samples while a track is stationary, in microseconds.
    pub stationary_store_every_us: Us,
    /// Coordinate change (`x`, `y`, `w`, or `h`) that forces storing a sample for a stationary track.
    pub stationary_store_delta: f32,
    /// How long the still periods of the tracks a stream break ends are kept, from the break, in microseconds: when
    /// [`Report::end_all`] ends tracks for a stall or a source reset, or the tracker resets, each track that is
    /// stationary at that moment has its period kept like that of a track that ends stationary (see `remember_us`),
    /// timed from the end rather than its last sample, so a parked car seen again when the stream comes back takes its
    /// period over and is drawn still at once. A camera's stream can be away for 45 s before it comes back. `0` or
    /// below forgets every period at a break, as before. Needs `remember_us` above `0`.
    pub remember_break_us: Us,
    /// A tracker track that joins a stationary track (see `refind_us`) on a box that is the whole of its still box,
    /// not near it or a part of it, is on trial: it is not one of the track's tracker tracks yet. Its boxes change
    /// nothing of the track (not its box, samples, zones, still box or clocks), it does not keep the track alive, it is
    /// not still-gated or held by the tracker, and when its trial fails nothing of the track ends. It passes at its first
    /// box that is near or a part of the still box, and stays on trial while its boxes are the whole of the still box
    /// that the still box would take (see `trial_us`). It fails at any other box, when `trial_us` is up, or when the
    /// track stops being stationary or ends, and then goes on as its own track: one that neither joins, takes over,
    /// starts from nor ends anything holding that still period. A tracker track has at most one trial: once it failed
    /// one, it never takes a still period over on a whole box again, so a van whose box holds two parked cars is on
    /// trial with one of them and then its own track, never passed from one trial to the next. A car driving past a parked one is often first sent on
    /// a box that holds the parked car's and shares a corner with it (the whole of it, by the part rules); it used to
    /// join the parked car's track, grow its still box, and take the track out of its still period as it drove on. With
    /// the trial on, a box that is the whole of a still box takes over its period only by joining its track on trial: a
    /// new track on the whole of a kept period, or of a track it cannot join, starts afresh. `false` turns the trial off:
    /// every tracker track that joins is one of the track's at once.
    pub join_trial: bool,
    /// The longest a tracker track stays on trial (see `join_trial`), in microseconds: one whose boxes are still the
    /// whole of the still box then fails and goes on as its own track, so a trial always ends and no object's boxes go
    /// unsent for longer. A car passing in front of a parked one holds a whole of it for less; a car stopped in front of
    /// it is drawn as its own track after this long. A trial never passes on time alone. `0` or below gives no time on
    /// trial: a tracker track that would join on a whole box goes on as its own track at once. On a camera slowed
    /// down ([`Report::set_pace`]) it is at least the time three runs take, at most 4 s.
    pub trial_us: Us,
}

impl Default for ReportSettings {
    fn default() -> Self {
        Self {
            send_hits: 2,
            confirm_hits: 3,
            stationary_radius: 0.02,
            stationary_after_us: 30_000_000,
            moved_fraction: 0.5,
            border: 0.005,
            zone_entry_samples: 2,
            stationary_store_every_us: 5_000_000,
            stationary_store_delta: 0.005,
            part_inside: 0.8,
            part_min: 0.06,
            part_edge: 0.03,
            remember_us: 60_000_000,
            moved_weak_samples: 2,
            moved_sure: 0.5,
            stationary_leave_samples: 2,
            refind_us: 10_000_000,
            vacated_us: 1_000_000,
            vacated_inside: 0.5,
            vacated_around: 0.25,
            remember_break_us: 120_000_000,
            join_trial: true,
            trial_us: 2_000_000,
        }
    }
}

/// A named polygon zone and the parent object classes allowed to enter it.
#[derive(Clone, Debug, PartialEq)]
pub struct ZoneRule {
    /// Stable identifier of the zone.
    pub id: Uuid,
    /// Validated polygon in normalised picture coordinates.
    pub polygon: Polygon,
    /// Parent class codes allowed to enter this zone; empty matches every class.
    pub classes: Vec<ClassCode>,
}

/// Reason a reported track ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndReason {
    /// Confirmed track removed by the tracker's lifetime rule.
    Lost,
    /// Unconfirmed track expired before confirmation.
    Expired,
    /// Pipeline or tracker source reset (including backwards time).
    SourceReset,
    /// Analysis pipeline stalled.
    Stalled,
    /// Camera or analysis settings changed.
    SettingsChanged,
    /// Analysis failed.
    AnalysisFailed,
    /// Server restarted.
    ServerRestart,
}

impl EndReason {
    /// Returns the wire and database string name for this end reason.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lost => "lost",
            Self::Expired => "expired",
            Self::SourceReset => "source_reset",
            Self::Stalled => "stalled",
            Self::SettingsChanged => "settings_changed",
            Self::AnalysisFailed => "analysis_failed",
            Self::ServerRestart => "server_restart",
        }
    }
}

impl From<EndCause> for EndReason {
    fn from(cause: EndCause) -> Self {
        match cause {
            EndCause::Lost | EndCause::Taken => Self::Lost,
            EndCause::Expired => Self::Expired,
            EndCause::Reset => Self::SourceReset,
        }
    }
}

/// Snapshot of a sent track's state.
#[derive(Clone, Debug, PartialEq)]
pub struct TrackState {
    /// Public track UUID assigned when the track is first sent.
    pub id: Uuid,
    /// Class code chosen from the sightings up to `send_hits`, then fixed, but for two things: a person found to be
    /// riding (`rider.rs`) becomes a cyclist or motorcyclist, a kind of person, and stays one; and an animal is
    /// [`ANIMAL`] until its sightings say which species it is, and again when later ones contradict it (`animal.rs`). A
    /// vehicle that turns out to be an animal becomes one (`one_object.rs`).
    pub class: ClassCode,
    /// Picture time of the track's first sent sample, in microseconds.
    pub start_us: Us,
    /// Picture time of the track's most recent sent sample, in microseconds.
    pub last_us: Us,
    /// Bounding box of the track's most recent sent sample.
    pub last_rect: Rect,
    /// Highest detector confidence observed among the track's sent samples.
    pub max_confidence: f32,
    /// Picture time when the track reached `confirm_hits`, if confirmed.
    pub confirmed_us: Option<Us>,
    /// Picture time when any non-border edge first moved beyond the movement threshold.
    pub moved_us: Option<Us>,
    /// Picture time of the run at which the track was first both confirmed and moved: from then on it can hold an event
    /// open. Never put back to an earlier sighting, as `moved_us` is when it took two of them to be sure.
    pub counted_us: Option<Us>,
    /// Anchor time of the current still period once it has lasted at least `stationary_after_us`.
    pub stationary_since_us: Option<Us>,
    /// `(zone, entered_us)`, in entry order; only grows.
    pub zones: Vec<(Uuid, Us)>,
    /// Number of sent samples recorded for this track.
    pub samples: u32,
    /// End reason once the track has ended, or `None` while live.
    pub end: Option<EndReason>,
}

/// One stored track sample.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    /// Picture time of the sample, in microseconds.
    pub at_us: Us,
    /// Bounding box at `at_us`.
    pub rect: Rect,
    /// Detector confidence at `at_us`.
    pub confidence: f32,
    /// Whether this sample came from a detector measurement (always `true` from [`Report`]).
    pub measured: bool,
    /// Whether the track was still at `at_us`: its `stationary_since_us` was set by that step, so a stored sample says
    /// what the mirror said of the track at its time.
    pub still: bool,
}

/// One live-lane operation produced for a detector run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op {
    /// Measured bounding box update for a live track.
    Measured {
        /// Public track UUID.
        id: Uuid,
        /// The track's class code (see [`TrackState::class`]).
        class: ClassCode,
        /// Measured bounding box.
        rect: Rect,
        /// Detector confidence for this sample.
        confidence: f32,
    },
    /// Terminal operation ending a live track on the lanes.
    End {
        /// Public track UUID.
        id: Uuid,
    },
}

/// Lifecycle transition produced for a sent track on a run.
#[derive(Clone, Debug, PartialEq)]
pub enum Lifecycle {
    /// First sent (second strong sighting by default).
    Started(TrackState),
    /// Third strong sighting by default: mirror entry begins.
    Confirmed(TrackState),
    /// `moved_us` set, `stationary_since_us` set or cleared, a zone added, or another class.
    Changed(TrackState),
    /// Track ended.
    Ended(TrackState),
}

/// Outputs of one [`Report::step`] or [`Report::end_all`] call.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReportOut {
    /// Picture time associated with this output batch, in microseconds.
    pub sample_us: Us,
    /// For the lanes: every Measured op, then every End op, each ordered by id.
    pub ops: Vec<Op>,
    /// Lifecycle transitions emitted on this run, ordered by track id (at most one per track).
    pub lifecycle: Vec<Lifecycle>,
    /// For storage, after stationary decimation, ordered by track id.
    pub stored: Vec<(Uuid, Sample)>,
}

struct HeldTrack {
    class: ClassCode,
    confidence: f32,
    animal: AnimalName,
}

/// What a track's box is measured against: an anchor centre for the still radius, the object's extent (the
/// largest strong box seen near that centre, or its strong whole) for parts, and whether the extent has grown to a
/// whole once.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Reference {
    centre: Point,
    rect: Rect,
    grown: bool,
}

impl Reference {
    fn new(rect: Rect) -> Reference {
        Reference {
            centre: rect.centre(),
            rect,
            grown: false,
        }
    }

    /// Takes `rect` in when it is near, a part, or the first whole of this reference; false when it is not. When `grow`
    /// (a strong match) and with the part rules on (`parts`), a near box larger than the extent becomes the extent, and
    /// the whole becomes both the extent and the anchor centre; a weak match is taken in and changes nothing, so a faint
    /// box of something nearby never bloats the reference.
    fn follow(&mut self, rect: Rect, relation: Relation, parts: bool, grow: bool) -> bool {
        if !self.takes(relation) {
            return false;
        }
        match relation {
            Relation::Part => true,
            Relation::Near => {
                if grow && parts && rect.area() > self.rect.area() {
                    self.rect = rect;
                }
                true
            }
            Relation::Whole => {
                if grow {
                    *self = Reference {
                        centre: rect.centre(),
                        rect,
                        grown: true,
                    };
                }
                true
            }
            Relation::Away => false,
        }
    }

    /// Whether a box standing in `relation` to this reference is near, a part, or the first whole of it, which
    /// [`Reference::follow`] takes in.
    fn takes(&self, relation: Relation) -> bool {
        match relation {
            Relation::Part | Relation::Near => true,
            Relation::Whole => !self.grown,
            Relation::Away => false,
        }
    }
}

/// How a box stands to a reference box (see [`ReportSettings::part_inside`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Relation {
    /// Mostly inside the reference and clearly smaller.
    Part,
    /// Mostly holding the reference and clearly larger.
    Whole,
    /// Neither, with its centre within the still radius of the reference's.
    Near,
    /// None of these.
    Away,
}

/// Whether the part and whole rules are on (see [`ReportSettings::part_inside`]).
fn parts_on(settings: &ReportSettings) -> bool {
    let inside = settings.part_inside;
    inside.is_finite() && inside > 0.0 && inside <= 1.0
}

/// Whether the picture border decides between two boxes instead of the part and whole rules. A box at the border
/// shows only how much of the object is in the picture, so: when the smaller box touches a border the larger does not,
/// the object has reached the edge; when both touch one border and differ in size across it by more than `radius`
/// (heights scaled by `aspect` like distances), the object is leaving or coming in. A larger box at a border the
/// smaller does not touch is the whole of an object the picture cuts off, and its parts stay parts.
fn at_border(a: Rect, b: Rect, aspect: f32, radius: f32, border: f32) -> bool {
    let (small, large) = if a.area() <= b.area() { (a, b) } else { (b, a) };
    let s = small.border_edges(border);
    let l = large.border_edges(border);
    if s.iter().zip(l.iter()).any(|(&s, &l)| s && !l) {
        return true;
    }
    let across_x = (s[0] && l[0]) || (s[2] && l[2]);
    let across_y = (s[1] && l[1]) || (s[3] && l[3]);
    let dw = (f64::from(a.w) - f64::from(b.w)).abs();
    let dh = (f64::from(a.h) - f64::from(b.h)).abs() / f64::from(aspect);
    // A size that cannot be compared counts as differing: the border then decides, as it would for a real change.
    let differs = |d: f64| d.is_nan() || d > f64::from(radius);
    (across_x && differs(dw)) || (across_y && differs(dh))
}

/// Whether `small` keeps a corner of `large`: its left or right side and its top or bottom side each within `edge` of
/// the same side of `large` (vertical differences scaled by 1 / `aspect`, like distances). A detector's part of a car
/// is its front or back, or a corner of it; a box that shrinks inside the car's footprint is the car driving away.
fn share_a_corner(small: Rect, large: Rect, aspect: f32, edge: f32) -> bool {
    let near = |a: f32, b: f32, scale: f32| (a - b).abs() / scale <= edge;
    let side = near(small.x, large.x, 1.0) || near(small.right(), large.right(), 1.0);
    let end = near(small.y, large.y, aspect) || near(small.bottom(), large.bottom(), aspect);
    side && end
}

fn relate(reference: &Reference, rect: Rect, aspect: f32, settings: &ReportSettings) -> Relation {
    let inside = settings.part_inside;
    let radius = non_neg_finite_f32(settings.stationary_radius);
    let extent = reference.rect;
    if parts_on(settings) && !at_border(extent, rect, aspect, radius, settings.border) {
        // Either box may stick out of the other by up to the still radius: a part's edge is never measured exactly
        // where the whole's is.
        let (area, extent_area) = (rect.area(), extent.area());
        let min = non_neg_finite_f32(settings.part_min);
        let edge = non_neg_finite_f32(settings.part_edge);
        if area <= inside * extent_area
            && area >= min * extent_area
            && share_a_corner(rect, extent, aspect, edge)
            && rect.contained_fraction(extent.grown(radius)) >= inside
        {
            return Relation::Part;
        }
        if inside * area >= extent_area
            && extent_area >= min * area
            && share_a_corner(extent, rect, aspect, edge)
            && extent.contained_fraction(rect.grown(radius)) >= inside
        {
            return Relation::Whole;
        }
        // Clearly smaller and not a part, or clearly larger and not the whole: another object, or this one moving,
        // whatever its centre.
        if area <= inside * extent_area || inside * area >= extent_area {
            return Relation::Away;
        }
    }
    let dist = aspect_distance(reference.centre, rect.centre(), aspect);
    if dist.is_finite() && dist <= radius {
        Relation::Near
    } else {
        Relation::Away
    }
}

/// The still period of an ended track, kept for a track that starts on the same object.
struct Remembered {
    /// The still period's number, shared by every track that held it.
    period: u64,
    /// Order of keeping, for a stable choice between periods with the same anchor time.
    seq: u64,
    /// The class of the track that ended.
    class: ClassCode,
    still: Reference,
    since_us: Us,
    last_us: Us,
    /// How long after `last_us` it is kept: `remember_us`, or `remember_break_us` for a period kept at a stream break.
    keep_us: Us,
    /// Whether the vacated rule ended the track (before `refind_us` would have): until then a new track that would
    /// have ended it kept clears the period instead.
    early: bool,
}

/// Most ended tracks' still periods kept at once; the oldest goes first.
const REMEMBER_MAX: usize = 256;

impl Remembered {
    /// Whether the period may be taken over at `at_us`: kept no longer than its time, and never from the future (time
    /// that went backwards, as after a camera's clock was set back, would otherwise give a track a still anchor after
    /// its own samples).
    fn fresh(&self, at_us: Us) -> bool {
        let elapsed = elapsed_us(at_us, self.last_us);
        elapsed >= 0 && elapsed <= i128::from(self.keep_us) && self.since_us <= at_us
    }
}

/// The least overlap between a new track's first box and the still box of a parked track no tracker track of which was
/// matched at the run for the new track to start from that still box (see [`Report::start`]): the tracker's least
/// overlap for matching a box to a track's prediction ([`crate::tracker::TrackerSettings::min_iou`]), so the new track
/// moves exactly when, before the still gate, the parked car's own tracker track would have taken the box and moved.
const INHERIT_IOU: f32 = 0.15;

/// A tracker track on trial with a sent track (see [`ReportSettings::join_trial`]).
#[derive(Clone, Copy, Debug)]
struct Trial {
    key: TrackKey,
    /// When it joined.
    since_us: Us,
}

struct LiveTrack {
    state: TrackState,
    origin: Reference,
    /// The first of the consecutive weak matches so far that moved, and how many, while `moved_us` waits for
    /// `moved_weak_samples` of them.
    moving: Option<(Us, u8)>,
    still_anchor_us: Us,
    still: Reference,
    /// The still period's number: a track that takes over a period takes its number.
    period: u64,
    /// Whether a new track may take this track's still period over: false once another track holding the period left it.
    offers: bool,
    /// The first of the consecutive weak matches so far outside the still box, and how many, while a new still period
    /// waits for `moved_weak_samples` of them.
    leaving: Option<(Us, u8)>,
    /// The tracker tracks whose boxes are this track's samples, in the order they came: the one that first sent it and
    /// those that found the object again (see [`ReportSettings::refind_us`]). Empty while it is kept unseen.
    keys: Vec<TrackKey>,
    /// The tracker tracks on trial with it (see [`ReportSettings::join_trial`]): not in `keys`, so they change nothing
    /// of it and do not keep it alive.
    trial: Vec<Trial>,
    zone_streaks: Vec<u8>,
    last_stored_us: Us,
    last_stored_rect: Rect,
    last_sample: Sample,
    last_sample_stored: bool,
    /// The first and the latest picture after its last sample of the pictures in a row so far that show its still box
    /// vacated, each no more than [`VACATED_GAP_US`] after the one before (see [`ReportSettings::vacated_us`]); `None`
    /// while it is not watched or the last picture did not.
    vacated: Option<(Us, Us)>,
    /// The classes the detector gave its samples at the latest run (see [`Report::seen`]), ascending and distinct;
    /// cleared as each run begins.
    seen: Vec<ClassCode>,
    /// The class of the better of its first sightings. An animal's name may be another.
    first: ClassCode,
    /// What an animal's sightings say it is.
    animal: AnimalName,
    /// How far the bottom centre of its box went between its last two samples, a second.
    heading: (f32, f32),
}

/// How far ahead a track is taken to go on as it went ([`Report::known_keys`]): the longest a known track goes without a
/// look, and one look more.
const AHEAD_S: f32 = 0.4;

/// How long after its confirmation a track that hasn't moved is still new ([`Report::known_keys`]): its event opens once it
/// moves. Where something else has opened one, somebody who stands there longer no longer asks for every look.
const NEW_US: Us = 3_000_000;

impl LiveTrack {
    /// Whether it is confirmed and has moved, or has stood for a while beside something that has (`open`).
    fn is_settled(&self, open: bool) -> bool {
        self.state.confirmed_us.is_some_and(|since| {
            self.state.moved_us.is_some()
                || (open && elapsed_us(self.state.last_us, since) >= i128::from(NEW_US))
        })
    }

    /// Whether its foot is in a zone it hasn't entered yet, or gets into one within [`AHEAD_S`]: an alert waits for that.
    fn about_to_enter(&self, zones: &[ZoneRule]) -> bool {
        let foot = self.state.last_rect.bottom_centre();
        zones.iter().any(|zone| {
            (zone.classes.is_empty() || list_covers_class(&zone.classes, self.state.class))
                && !self.state.zones.iter().any(|&(id, _)| id == zone.id)
                // In steps, so a narrow zone isn't stepped over.
                && (0..=4).any(|n| {
                    let ahead = AHEAD_S * n as f32 / 4.0;
                    zone.polygon.contains(Point {
                        x: foot.x + ahead * self.heading.0,
                        y: foot.y + ahead * self.heading.1,
                    })
                })
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum LifecycleKind {
    Changed = 1,
    Started = 2,
    Confirmed = 3,
    Ended = 4,
}

impl LifecycleKind {
    fn into_event(self, state: TrackState) -> Lifecycle {
        match self {
            Self::Changed => Lifecycle::Changed(state),
            Self::Started => Lifecycle::Started(state),
            Self::Confirmed => Lifecycle::Confirmed(state),
            Self::Ended => Lifecycle::Ended(state),
        }
    }
}

/// Longest time between two pictures in a row that show a still box vacated: past it the evidence is not continuous,
/// and the count starts again from the later picture.
const VACATED_GAP_US: Us = 500_000;

/// Most motion pictures held between detector runs (30 s at 20 a second); past it the oldest goes, and every track's
/// run of vacated pictures starts again (see [`ReportSettings::vacated_us`]).
const PICTURES_MAX: usize = 600;

/// The ring of cells around a still box is this fraction of its width and height wide (at least one cell), beyond a
/// guard of one cell next to the box: a box's edge cuts through cells, so the cells just outside it change with it.
const VACATED_RING: f32 = 0.25;

/// Fewest cells the still box, and the ring around it, must hold for a picture to show it vacated.
const VACATED_MIN_CELLS: u32 = 4;

/// Fewest unmasked cells the ring around a still box must hold: a box at the picture's edge whose ring the edge cuts
/// short shows nothing.
const VACATED_MIN_RING: u32 = 8;

/// Whether `cells` (a picture's foreground cells, an even split of the picture) shows the still box `still` vacated:
/// at least `inside` of the unmasked cells whose centres lie in it are foreground and at most `around` of those in the
/// ring around it (see [`ReportSettings::vacated_inside`] and [`ReportSettings::vacated_around`]). Cells set in `mask`
/// are not looked at; the picture shows nothing (false) when fewer than half of the box's cells, or fewer than 4, are
/// unmasked, or fewer than 8 of the ring's.
fn shows_vacated(cells: &CellMask, mask: &CellMask, still: Rect, inside: f32, around: f32) -> bool {
    let (cols, rows) = (cells.cols(), cells.rows());
    if cols == 0 || rows == 0 {
        return false;
    }
    let (cw, ch) = (1.0 / f32::from(cols), 1.0 / f32::from(rows));
    let grow_x = cw + (still.w * VACATED_RING).max(cw);
    let grow_y = ch + (still.h * VACATED_RING).max(ch);
    let (left, top) = (still.x - grow_x, still.y - grow_y);
    let (right, bottom) = (still.right() + grow_x, still.bottom() + grow_y);
    let guard = |cx: f32, cy: f32| {
        cx >= still.x - cw
            && cx <= still.right() + cw
            && cy >= still.y - ch
            && cy <= still.bottom() + ch
    };
    let first = |lo: f32, n: u16| ((lo * f32::from(n)).floor().max(0.0) as u16).min(n);
    let last = |hi: f32, n: u16| ((hi * f32::from(n)).ceil().max(0.0) as u16).min(n);
    let (mut in_all, mut in_open, mut in_fg) = (0_u32, 0_u32, 0_u32);
    let (mut ring_open, mut ring_fg) = (0_u32, 0_u32);
    for row in first(top, rows)..last(bottom, rows) {
        let cy = (f32::from(row) + 0.5) * ch;
        if cy < top || cy > bottom {
            continue;
        }
        for col in first(left, cols)..last(right, cols) {
            let cx = (f32::from(col) + 0.5) * cw;
            if cx < left || cx > right {
                continue;
            }
            let fg = u32::from(cells.get(col, row));
            let open = u32::from(!mask.get(col, row));
            if cx >= still.x && cx <= still.right() && cy >= still.y && cy <= still.bottom() {
                in_all += 1;
                in_open += open;
                in_fg += fg * open;
            } else if !guard(cx, cy) {
                ring_open += open;
                ring_fg += fg * open;
            }
        }
    }
    in_open >= VACATED_MIN_CELLS
        && 2 * in_open >= in_all
        && ring_open >= VACATED_MIN_RING
        && in_fg as f32 >= inside * in_open as f32
        && ring_fg as f32 <= around * ring_open as f32
}

/// Whether a tracker track of `class` with no sent track may be the object of a still period held by a track of class
/// `held`: one of the same parent class, except that someone known to be riding is not a person who stands still. They
/// may be a cyclist who does.
fn may_continue(held: ClassCode, class: ClassCode) -> bool {
    parent(held) == parent(class) && !(held == PERSON && is_rider(class))
}

/// Whether the vacated rule watches `track`: a confirmed stationary track.
fn watched(track: &LiveTrack) -> bool {
    track.state.confirmed_us.is_some() && track.state.stationary_since_us.is_some()
}

fn elapsed_us(later: Us, earlier: Us) -> i128 {
    i128::from(later) - i128::from(earlier)
}

fn non_neg_finite_f32(value: f32) -> f32 {
    if value.is_finite() && value >= 0.0 {
        value
    } else {
        0.0
    }
}

fn non_neg_finite_f64(value: f32) -> f64 {
    if value.is_finite() && value >= 0.0 {
        f64::from(value)
    } else {
        0.0
    }
}

fn is_higher_confidence(new_conf: f32, prev_conf: f32) -> bool {
    new_conf.is_finite() && (!prev_conf.is_finite() || new_conf > prev_conf)
}

fn has_moved_from_first(
    first: Rect,
    curr: Rect,
    aspect: f32,
    moved_fraction: f32,
    border: f32,
) -> bool {
    let first_w = f64::from(first.w);
    let first_h = f64::from(first.h);
    if !first_w.is_finite() || !first_h.is_finite() || first_w < 0.0 || first_h < 0.0 {
        return false;
    }
    let aspect_f64 = f64::from(aspect);
    let threshold = non_neg_finite_f64(moved_fraction) * first_w.min(first_h / aspect_f64);
    let [fl_b, ft_b, fr_b, fb_b] = first.border_edges(border);
    let [cl_b, ct_b, cr_b, cb_b] = curr.border_edges(border);

    let checks = [
        (fl_b || cl_b, f64::from(first.x), f64::from(curr.x), 1.0),
        (
            ft_b || ct_b,
            f64::from(first.y),
            f64::from(curr.y),
            aspect_f64,
        ),
        (
            fr_b || cr_b,
            f64::from(first.right()),
            f64::from(curr.right()),
            1.0,
        ),
        (
            fb_b || cb_b,
            f64::from(first.bottom()),
            f64::from(curr.bottom()),
            aspect_f64,
        ),
    ];

    checks.into_iter().any(|(ignored, a, b, scale)| {
        if ignored {
            return false;
        }
        let disp = (b - a).abs() / scale;
        disp.is_finite() && disp > threshold
    })
}

fn exceeds_store_delta(prev: Rect, curr: Rect, delta: f32) -> bool {
    let limit = non_neg_finite_f64(delta);
    let diffs = [
        (f64::from(curr.x) - f64::from(prev.x)).abs(),
        (f64::from(curr.y) - f64::from(prev.y)).abs(),
        (f64::from(curr.w) - f64::from(prev.w)).abs(),
        (f64::from(curr.h) - f64::from(prev.h)).abs(),
    ];
    diffs.into_iter().any(|d| !d.is_finite() || d > limit)
}

fn still_since(at_us: Us, anchor_us: Us, settings: &ReportSettings) -> Option<Us> {
    let required = i128::from(settings.stationary_after_us.max(0));
    (elapsed_us(at_us, anchor_us) >= required).then_some(anchor_us)
}

/// Continues or starts the track's still period with `rect`. A strong match outside the still box starts a new period
/// at once; weak ones must come `moved_weak_samples` in a row, and the period then starts at the first of them; while the
/// track is stationary, strong ones too must come `stationary_leave_samples` in a row ([`leave_samples`]). An `unfounded` one
/// (see [`ReportSettings::moved_sure`]) never counts. Returns
/// whether `stationary_since_us` changed, and the number of the period the track left, if it left one.
#[allow(clippy::too_many_arguments)]
fn update_stationary(
    track: &mut LiveTrack,
    at_us: Us,
    rect: Rect,
    strong: bool,
    unfounded: bool,
    next_period: &mut u64,
    aspect: f32,
    settings: &ReportSettings,
) -> (bool, Option<u64>) {
    let prev = track.state.stationary_since_us;
    let relation = relate(&track.still, rect, aspect, settings);
    let mut left = None;
    let stays = track
        .still
        .follow(rect, relation, parts_on(settings), strong);
    if stays || unfounded {
        track.leaving = None;
    } else {
        let (first_us, count) = track.leaving.unwrap_or((at_us, 0));
        let count = count.saturating_add(1);
        if count >= leave_samples(prev.is_some(), strong, settings) {
            left = Some(track.period);
            track.still_anchor_us = first_us;
            track.still = Reference::new(rect);
            track.period = take_period(next_period);
            track.offers = true;
            track.leaving = None;
        } else {
            track.leaving = Some((first_us, count));
        }
    }
    track.state.stationary_since_us = still_since(at_us, track.still_anchor_us, settings);
    (track.state.stationary_since_us != prev, left)
}

/// Consecutive matches outside the still box (or moved, for `moved_us`) a track needs: one strong match, or
/// `moved_weak_samples` weak ones, and while it is `stationary` at least `stationary_leave_samples` of either.
fn leave_samples(stationary: bool, strong: bool, settings: &ReportSettings) -> u8 {
    let need = if strong {
        1
    } else {
        settings.moved_weak_samples.max(1)
    };
    if stationary {
        need.max(settings.stationary_leave_samples)
    } else {
        need
    }
}

/// A new still period's number.
fn take_period(next_period: &mut u64) -> u64 {
    let period = *next_period;
    *next_period = next_period.wrapping_add(1);
    period
}

/// Whether `rect` moves the track: a part of its origin never does, the first whole of it becomes the origin (only on a
/// strong match: a weak whole neither moves the track nor grows the origin), and
/// anything else is judged by the edge rule against the origin's extent. The origin never follows a near box: a slow
/// mover whose box size jitters would drag it along and move late.
fn update_moved(
    track: &mut LiveTrack,
    rect: Rect,
    strong: bool,
    aspect: f32,
    settings: &ReportSettings,
) -> bool {
    let relation = relate(&track.origin, rect, aspect, settings);
    match relation {
        Relation::Part => false,
        Relation::Whole if !track.origin.grown => {
            track.origin.follow(rect, relation, true, strong);
            false
        }
        Relation::Near | Relation::Whole | Relation::Away => has_moved_from_first(
            track.origin.rect,
            rect,
            aspect,
            settings.moved_fraction,
            settings.border,
        ),
    }
}

/// The zones a track of `class` enters, with when, from its boxes in time order: the rule [`Report`] applies as they come,
/// for working out a day again with other zones.
pub fn zones_entered(
    class: ClassCode,
    boxes: impl IntoIterator<Item = (Us, Rect)>,
    zones: &[ZoneRule],
    settings: &ReportSettings,
) -> Vec<(Uuid, Us)> {
    let mut entered = Vec::new();
    let mut streaks = vec![0_u8; zones.len()];
    for (at_us, rect) in boxes {
        enter_zones(
            &mut entered,
            class,
            &mut streaks,
            zones,
            rect.bottom_centre(),
            at_us,
            settings.zone_entry_samples,
        );
    }
    entered
}

/// When a track of `class` enters `zone`, from its boxes in time order, by the rule of [`zones_entered`]: the boxes after
/// that are not asked for.
pub fn zone_entered(
    class: ClassCode,
    boxes: impl IntoIterator<Item = (Us, Rect)>,
    zone: &ZoneRule,
    settings: &ReportSettings,
) -> Option<Us> {
    let (mut entered, mut streak) = (Vec::new(), [0_u8]);
    // Most boxes are nowhere near it, and an outline can have many points: those are told by its bounds.
    let near = zone.polygon.bounds().grown(1e-4);
    boxes.into_iter().find_map(|(at_us, rect)| {
        let foot = rect.bottom_centre();
        let inside = foot.x >= near.x
            && foot.x <= near.right()
            && foot.y >= near.y
            && foot.y <= near.bottom();
        if !inside {
            streak = [0];
            return None;
        }
        enter_zones(
            &mut entered,
            class,
            &mut streak,
            std::slice::from_ref(zone),
            foot,
            at_us,
            settings.zone_entry_samples,
        )
        .then_some(at_us)
    })
}

fn update_zones(
    state: &mut TrackState,
    streaks: &mut [u8],
    zones: &[ZoneRule],
    bottom_centre: Point,
    at_us: Us,
    required_samples: u8,
) -> bool {
    enter_zones(
        &mut state.zones,
        state.class,
        streaks,
        zones,
        bottom_centre,
        at_us,
        required_samples,
    )
}

/// Adds to `entered` each zone the box's bottom centre has now been in for `required_samples` boxes in a row. Returns
/// whether it added one.
fn enter_zones(
    entered: &mut Vec<(Uuid, Us)>,
    class: ClassCode,
    streaks: &mut [u8],
    zones: &[ZoneRule],
    bottom_centre: Point,
    at_us: Us,
    required_samples: u8,
) -> bool {
    let needed = required_samples.max(1);
    let mut added = false;

    for (zone, streak) in zones.iter().zip(streaks.iter_mut()) {
        if entered.iter().any(|&(zid, _)| zid == zone.id) {
            continue;
        }
        let class_ok = zone.classes.is_empty() || list_covers_class(&zone.classes, class);
        if class_ok && zone.polygon.contains(bottom_centre) {
            *streak = streak.saturating_add(1);
            if *streak >= needed {
                entered.push((zone.id, at_us));
                added = true;
            }
        } else {
            *streak = 0;
        }
    }
    added
}

fn record_lifecycle(
    map: &mut HashMap<u64, (Uuid, LifecycleKind, TrackState)>,
    track: u64,
    id: Uuid,
    kind: LifecycleKind,
    state: TrackState,
) {
    match map.get_mut(&track) {
        Some(existing) => {
            existing.0 = id;
            existing.1 = existing.1.max(kind);
            existing.2 = state;
        }
        None => {
            map.insert(track, (id, kind, state));
        }
    }
}

/// One run's work in [`Report::step`]: the matches of sent tracks not yet given their box, the sent tracks already
/// given it, the tracker tracks parting from a sent track, and the outputs.
#[derive(Default)]
struct Pass {
    groups: BTreeMap<u64, Vec<Matched>>,
    done: HashSet<u64>,
    parted: Vec<Matched>,
    /// Sent tracks one of whose tracker tracks (not one on trial) was matched at this run, joined or passed a trial at
    /// it, or that started at it.
    matched: HashSet<u64>,
    /// Tracks started at this run that took over no still period, with their first box and the period of the trial
    /// their tracker track failed, if any: their origin is settled at the end of the run ([`Report::inherit`]).
    inherit: Vec<(u64, Rect, Option<u64>)>,
    outs: Outs,
}

/// A step of [`Report::step`]'s pass: a sent track's matches, or the match of a tracker track with no sent track.
enum Work {
    Track(u64),
    Key(Matched),
}

/// What one run gives the lanes, the mirror and storage, gathered before ordering.
#[derive(Default)]
struct Outs {
    measured: Vec<(Uuid, Op)>,
    ends: Vec<(Uuid, Op)>,
    lifecycle: HashMap<u64, (Uuid, LifecycleKind, TrackState)>,
    stored: Vec<(Uuid, Sample)>,
}

/// The still period a newly sent track takes over (see [`Report::take_over`]).
struct Taken {
    since_us: Us,
    still: Reference,
    period: u64,
    /// The live sent track whose period it is, or `None` for a kept period of a track that has ended.
    holder: Option<u64>,
}

/// Of the boxes a sent track's tracker tracks gave at one run, the one it takes: while it is stationary, of those that
/// are near, a part, or the first whole of its still box when there are any; then the strong before the weak, the
/// larger before the smaller (the most of the object), and the lower tracker key.
fn choose(track: &LiveTrack, ms: &[Matched], aspect: f32, settings: &ReportSettings) -> usize {
    let fits = |m: &Matched| {
        track
            .still
            .takes(relate(&track.still, m.detection.rect, aspect, settings))
    };
    let still = track.state.stationary_since_us.is_some() && ms.len() > 1;
    let any_fits = still && ms.iter().any(fits);
    ms.iter()
        .enumerate()
        .filter(|(_, m)| !any_fits || fits(m))
        .max_by(|(_, a), (_, b)| {
            a.strong
                .cmp(&b.strong)
                .then(a.detection.rect.area().total_cmp(&b.detection.rect.area()))
                .then(b.key.cmp(&a.key))
        })
        .map_or(0, |(i, _)| i)
}

/// How far back the changed-picture rule looks (see [`ReportSettings::moved_sure`]): a camera looked at once a second has
/// a second between its runs.
const CHANGED_US: Us = 1_000_000;
/// The share of the cells a box touches that must have changed for a faint one to count as a move.
const CHANGED_SHARE: f32 = 0.1;

/// The pictures the changed-picture rule asks (see [`ReportSettings::moved_sure`]), all against one motion reference.
#[derive(Default)]
struct Recent {
    /// The first picture looked at since the reference began, or since pictures were missing.
    since: Option<Us>,
    /// The slightly changed cells of the pictures looked at in the last [`CHANGED_US`], oldest first.
    pictures: VecDeque<(Us, CellMask)>,
    /// The motion mask they were given with.
    mask: Option<CellMask>,
}

impl Recent {
    fn clear(&mut self) {
        *self = Self::default();
    }

    fn saw(&mut self, at_us: Us, slight: CellMask, mask: Option<&CellMask>) {
        if self.since.is_none() {
            self.since = Some(at_us);
            self.mask = mask.cloned();
        }
        self.pictures.push_back((at_us, slight));
    }

    /// Forgets the pictures from more than [`CHANGED_US`] before `at_us`.
    fn forget(&mut self, at_us: Us) {
        while self
            .pictures
            .front()
            .is_some_and(|&(t, _)| elapsed_us(at_us, t) > i128::from(CHANGED_US))
        {
            self.pictures.pop_front();
        }
    }

    /// Whether the picture changed at `place` in the second up to `at_us`: at least [`CHANGED_SHARE`] of its unmasked
    /// cells, over all the pictures together. Also when that cannot be told: less than a second was seen, or half the
    /// cells or more are masked.
    fn changed(&self, at_us: Us, place: Rect) -> bool {
        let seen = self
            .since
            .is_some_and(|since| elapsed_us(at_us, since) >= i128::from(CHANGED_US));
        let Some((cols, rows)) = self.pictures.back().map(|(_, c)| (c.cols(), c.rows())) else {
            return true;
        };
        if !seen {
            return true;
        }
        let mut cells = CellMask::empty(cols, rows);
        cells.add_rect(place);
        let (mut all, mut open, mut changed) = (0_u32, 0_u32, 0_u32);
        for row in 0..rows {
            for col in 0..cols {
                if !cells.get(col, row) {
                    continue;
                }
                all += 1;
                if self.mask.as_ref().is_some_and(|m| m.get(col, row)) {
                    continue;
                }
                open += 1;
                changed += u32::from(self.pictures.iter().any(|(_, seen)| seen.get(col, row)));
            }
        }
        2 * open <= all || (changed > 0 && changed as f32 >= CHANGED_SHARE * open as f32)
    }
}

/// Whether the changed-picture rule is for `class` (see [`ReportSettings::moved_sure`]).
fn holds_back(class: ClassCode) -> bool {
    parent(class) == VEHICLE && class != BICYCLE && class != MOTORCYCLE
}

/// The class the detector's label stands for: an animal it called a vehicle is one of no known kind.
fn label(class: ClassCode) -> ClassCode {
    if class == CALLED_VEHICLE {
        ANIMAL
    } else {
        class
    }
}

/// One motion picture given to [`Report::motion`].
struct MotionPicture {
    at_us: Us,
    /// Its foreground cells.
    foreground: CellMask,
    /// Its foreground cells and those that came near it.
    slight: CellMask,
    /// Its motion reference.
    reference: u64,
    /// Its source (see [`Report::source_boundary`]).
    source: u64,
}

/// Applies the box of `m` to a sent track: its sample, confirmation (`confirms`: a tracker track of it has the hits),
/// still period, movement and zones, recording its lane op, stored sample and lifecycle event. Returns the still period
/// the track left, if it left one.
#[allow(clippy::too_many_arguments)]
fn observe(
    track: &mut LiveTrack,
    handle: u64,
    m: &Matched,
    confirms: bool,
    at_us: Us,
    next_period: &mut u64,
    aspect: f32,
    settings: &ReportSettings,
    zones: &[ZoneRule],
    changed: &dyn Fn(Rect) -> bool,
    animals: &[Detection],
    outs: &mut Outs,
) -> Option<u64> {
    let det = m.detection;
    let mut sample = Sample {
        at_us,
        rect: det.rect,
        confidence: det.confidence,
        measured: true,
        still: false,
    };
    let passed_s = elapsed_us(at_us, track.state.last_us) as f32 / 1e6;
    if passed_s > 0.0 {
        let (from, to) = (
            track.state.last_rect.bottom_centre(),
            det.rect.bottom_centre(),
        );
        track.heading = ((to.x - from.x) / passed_s, (to.y - from.y) / passed_s);
    }
    track.state.last_us = at_us;
    track.state.last_rect = det.rect;
    if is_higher_confidence(det.confidence, track.state.max_confidence) {
        track.state.max_confidence = det.confidence;
    }
    track.state.samples = track.state.samples.saturating_add(1);
    let rides = track.state.class == PERSON && is_rider(det.class);
    if rides {
        track.state.class = det.class;
    }
    // An animal, or a vehicle that has just turned out to be one ([`crate::OneObject`]).
    let animal = parent(det.class) == ANIMAL;
    let label = label(det.class);
    if (animal || label != track.state.class)
        && let Err(at) = track.seen.binary_search(&label)
    {
        track.seen.insert(at, label);
    }
    let before = track.state.class;
    // Of a vehicle only what was scored as an animal in its box is counted, for when it is one.
    track.animal.saw(det, animals);
    if animal {
        if parent(before) != ANIMAL {
            track.first = label;
        }
        track.state.class = track.animal.class();
    }
    let named = track.state.class != before;

    let newly_confirmed = track.state.confirmed_us.is_none() && confirms;
    if newly_confirmed {
        track.state.confirmed_us = Some(at_us);
    }

    let was_stationary = track.state.stationary_since_us.is_some();
    // A faint box of a vehicle where nothing in the picture changed is no move, and no reason to leave the still box. The box's
    // own class counts too: a track first taken for a car, or a parked car's, may be a bicycle's now.
    let unfounded = settings.moved_sure.is_finite()
        && det.confidence < settings.moved_sure
        && holds_back(track.state.class)
        && holds_back(det.class)
        && !changed(det.rect);
    let (stationary_changed, left_period) = update_stationary(
        track,
        at_us,
        det.rect,
        m.strong,
        unfounded,
        next_period,
        aspect,
        settings,
    );
    let mut moved_changed = false;
    if track.state.moved_us.is_none() {
        // Judged first whatever the picture says: it is also what lets the origin grow to the whole object.
        let away = update_moved(track, det.rect, m.strong, aspect, settings);
        if away && !unfounded {
            let (first_us, count) = track.moving.unwrap_or((at_us, 0));
            let count = count.saturating_add(1);
            if count >= leave_samples(was_stationary, m.strong, settings) {
                track.state.moved_us = Some(first_us);
                track.moving = None;
                moved_changed = true;
            } else {
                track.moving = Some((first_us, count));
            }
        } else {
            track.moving = None;
        }
    }
    if track.state.counted_us.is_none()
        && track.state.confirmed_us.is_some()
        && track.state.moved_us.is_some()
    {
        track.state.counted_us = Some(at_us);
    }
    let zone_added = update_zones(
        &mut track.state,
        &mut track.zone_streaks,
        zones,
        det.rect.bottom_centre(),
        at_us,
        settings.zone_entry_samples,
    );
    let changed = stationary_changed || moved_changed || zone_added || rides || named;

    let id = track.state.id;
    outs.measured.push((
        id,
        Op::Measured {
            id,
            class: track.state.class,
            rect: det.rect,
            confidence: det.confidence,
        },
    ));

    // The sample at which the still bit goes from clear to set is always stored: it is the first that says so, and a
    // recorded picture after it is told by its last stored sample before it (parked replay). A new still period that
    // starts with the bit already set is thinned as before.
    let still = track.state.stationary_since_us.is_some();
    let suppress_store = still
        && track.last_sample.still
        && elapsed_us(at_us, track.last_stored_us) < i128::from(settings.stationary_store_every_us)
        && !exceeds_store_delta(
            track.last_stored_rect,
            det.rect,
            settings.stationary_store_delta,
        );
    // What the mirror says of the track after this step, kept with the sample (parked replay).
    sample.still = still;
    track.last_sample = sample;
    if suppress_store {
        track.last_sample_stored = false;
    } else {
        track.last_stored_us = at_us;
        track.last_stored_rect = det.rect;
        track.last_sample_stored = true;
        outs.stored.push((id, sample));
    }

    if newly_confirmed {
        record_lifecycle(
            &mut outs.lifecycle,
            handle,
            id,
            LifecycleKind::Confirmed,
            track.state.clone(),
        );
    } else if changed {
        record_lifecycle(
            &mut outs.lifecycle,
            handle,
            id,
            LifecycleKind::Changed,
            track.state.clone(),
        );
    }
    left_period
}

/// Stateful reporting layer turning [`TrackerUpdate`]s into lane operations, lifecycle events, and stored samples.
pub struct Report {
    settings: ReportSettings,
    aspect: f32,
    zones: Vec<ZoneRule>,
    held: HashMap<TrackKey, HeldTrack>,
    /// Sent tracks, by a number of the report's own (a sent track can outlive the tracker track that started it).
    live: HashMap<u64, LiveTrack>,
    /// For each tracker track that is part of a sent track, that sent track's number.
    owner: HashMap<TrackKey, u64>,
    next_track: u64,
    remembered: Vec<Remembered>,
    next_period: u64,
    next_seq: u64,
    /// Motion pictures given to [`Report::motion`] and not yet looked at: a run looks at those up to its own time only.
    pictures: VecDeque<MotionPicture>,
    /// Source boundaries so far (see [`Report::source_boundary`]): the source of the pictures given from now on.
    source: u64,
    /// The source of the latest picture looked at.
    looked_source: Option<u64>,
    /// The motion mask of each motion reference the pictures held were given with, in the order given (and the latest
    /// one looked at, until the next picture is given): a mask goes with the last picture held that uses it.
    masks: VecDeque<(u64, CellMask)>,
    /// The motion reference of the latest picture looked at, and the time of the first picture looked at with it.
    reference: Option<(u64, Us)>,
    /// What the changed-picture rule asks; filled only while it is on.
    recent: Recent,
    /// Whether pictures were dropped (past [`PICTURES_MAX`]) or went back in time since the last run looked.
    pictures_broken: bool,
    /// The latest picture a run has looked at.
    looked_us: Option<Us>,
    /// The tracker tracks only the tracker's still hold keeps, as given for the next run ([`Report::set_waiting`]).
    waiting: HashSet<TrackKey>,
    /// The animals the detector found at the coming run (see [`Report::set_animals`]).
    animals: Vec<Detection>,
    /// Tracker tracks of tracks the vacated rule ended while they waited, for the tracker to let go
    /// ([`Report::take_released`]).
    released: Vec<TrackKey>,
    /// Tracker tracks whose trial failed (see [`ReportSettings::join_trial`]), with the still period they were on trial
    /// with, and riders parted from the track of someone standing still ([`Report::settle`]), with that track's, for as long as the tracker track lives (until it ends, the tracker lets it go, or [`Report::end_all`]). A
    /// tracker track has at most one trial: once it failed, it never takes a still period over on a whole box again, so
    /// never goes on trial again, and its track never joins, takes over, starts from or ends anything holding that period.
    tried: HashMap<TrackKey, u64>,
    /// When the last runs were, and how far apart they were asked to be.
    looks: Looks,
}

impl Report {
    /// Creates an empty report layer for a picture with width/height `aspect` and initial `zones`.
    ///
    /// An `aspect` that is not finite or not above `0.0` is treated as `1.0`, matching
    /// [`sw_geom::aspect_distance`].
    pub fn new(settings: ReportSettings, aspect: f32, zones: Vec<ZoneRule>) -> Report {
        let aspect = if aspect.is_finite() && aspect > 0.0 {
            aspect
        } else {
            1.0
        };
        Report {
            settings,
            aspect,
            zones,
            held: HashMap::new(),
            live: HashMap::new(),
            owner: HashMap::new(),
            next_track: 0,
            remembered: Vec::new(),
            next_period: 0,
            next_seq: 0,
            pictures: VecDeque::new(),
            masks: VecDeque::new(),
            source: 0,
            looked_source: None,
            reference: None,
            recent: Recent::default(),
            pictures_broken: false,
            looked_us: None,
            waiting: HashSet::new(),
            animals: Vec::new(),
            released: Vec::new(),
            tried: HashMap::new(),
            looks: Looks::default(),
        }
    }

    /// Says how far apart the camera's detector runs were asked to be when the ones given from now on were
    /// ([`Tracker::set_pace`](crate::Tracker::set_pace)).
    pub fn set_pace(&mut self, interval_us: Us) {
        self.looks.set_pace(interval_us);
    }

    /// Whether a rule that asks the motion pictures is on, so [`Report::motion`] wants them: the vacated rule (see
    /// [`ReportSettings::vacated_us`]) or the changed-picture rule (see [`ReportSettings::moved_sure`]).
    pub fn watches_motion(&self) -> bool {
        self.watches_places() || self.watches_changes()
    }

    /// Whether the changed-picture rule is on.
    fn watches_changes(&self) -> bool {
        self.settings.moved_sure.is_finite() && self.settings.moved_sure > 0.0
    }

    /// Whether the vacated rule is on.
    fn watches_places(&self) -> bool {
        let s = &self.settings;
        s.refind_us > 0
            && s.vacated_us > 0
            && s.vacated_inside.is_finite()
            && s.vacated_inside > 0.0
            && s.vacated_inside <= 1.0
    }

    /// Gives the report the foreground cells of one analysed picture at `at_us` (an even split of the picture, as
    /// `sw_motion::MotionDetector::foreground` gives them), those that changed at least slightly (as
    /// `MotionDetector::slight` gives them), the motion mask in force and the motion reference (as
    /// `MotionDetector::reference` gives it: it changes whenever what the background is compared with changes), for
    /// the vacated rule (see [`ReportSettings::vacated_us`]) and the changed-picture rule (see
    /// [`ReportSettings::moved_sure`]). Call it for every picture, in time order, before the
    /// detector run on that picture is stepped. A run looks only at the pictures up to its own time, whenever they were
    /// given, so its result does not depend on how far the pictures ran ahead of the detector. Does nothing while
    /// both rules are off. A picture at or before the latest one given starts every run of vacated pictures again. Pictures
    /// with a reference that began after a track's last sample say nothing about it.
    pub fn motion(
        &mut self,
        at_us: Us,
        foreground: CellMask,
        slight: CellMask,
        mask: &CellMask,
        reference: u64,
    ) {
        if !self.watches_motion() {
            return;
        }
        if self
            .pictures
            .back()
            .map(|p| p.at_us)
            .or(self.looked_us)
            .is_some_and(|t| at_us <= t)
        {
            self.pictures.clear();
            self.masks.clear();
            self.pictures_broken = true;
            self.looked_us = None;
        }
        if self.pictures.len() >= PICTURES_MAX {
            self.pictures.pop_front();
            self.pictures_broken = true;
        }
        // A mask goes with the last picture held that uses it: the masks kept are those of the
        // pictures held and of this one.
        let oldest = self.pictures.front().map_or(reference, |p| p.reference);
        while self.masks.front().is_some_and(|&(r, _)| r != oldest) {
            self.masks.pop_front();
        }
        if self.masks.back().is_none_or(|&(r, _)| r != reference) {
            self.masks.push_back((reference, mask.clone()));
        }
        self.pictures.push_back(MotionPicture {
            at_us,
            foreground,
            slight,
            reference,
            source: self.source,
        });
    }

    /// An explicit source boundary (the source reset, in live analysis and in a replay): the pictures given from now on
    /// start every count of vacated pictures again, whatever their size, since the view may have changed.
    pub fn source_boundary(&mut self) {
        self.source = self.source.wrapping_add(1);
    }

    /// The watched tracks whose still box another live track's last box overlaps: a person or a car in front of a parked
    /// one, or a neighbour whose own place may empty, so a picture says nothing about whether the parked one left.
    fn covered(&self) -> HashSet<u64> {
        self.live
            .iter()
            .filter(|&(&n, t)| {
                watched(t)
                    && self.live.iter().any(|(&o, other)| {
                        o != n && other.state.last_rect.intersection_area(t.still.rect) > 0.0
                    })
            })
            .map(|(&n, _)| n)
            .collect()
    }

    /// Looks at the pictures up to `at_us`, for every watched track counting the pictures in a row after its last
    /// sample that show its still box vacated. A picture says nothing about a track (its count starts again) while
    /// another live track's box overlaps the track's, or when its motion reference began after the track's last
    /// sample; a new reference or a source boundary starts every count again.
    fn look(&mut self, at_us: Us) {
        if std::mem::take(&mut self.pictures_broken) {
            self.recent.clear();
            for track in self.live.values_mut() {
                track.vacated = None;
            }
        }
        let (places, changes) = (self.watches_places(), self.watches_changes());
        let (inside, around) = (
            self.settings.vacated_inside,
            non_neg_finite_f32(self.settings.vacated_around),
        );
        let covered = if places {
            self.covered()
        } else {
            HashSet::new()
        };
        while self.pictures.front().is_some_and(|p| p.at_us <= at_us) {
            let Some(MotionPicture {
                at_us: t,
                foreground: cells,
                slight,
                reference,
                source,
            }) = self.pictures.pop_front()
            else {
                break;
            };
            let new_source = self.looked_source.is_some_and(|s| s != source);
            self.looked_source = Some(source);
            if self.reference.is_none_or(|(r, _)| r != reference) {
                self.reference = Some((reference, t));
                self.recent.clear();
                for track in self.live.values_mut() {
                    track.vacated = None;
                }
            } else if new_source {
                self.recent.clear();
                for track in self.live.values_mut() {
                    track.vacated = None;
                }
            }
            let since = self.reference.map_or(t, |(_, since)| since);
            while self.masks.len() > 1 && self.masks.front().is_some_and(|&(r, _)| r != reference) {
                self.masks.pop_front();
            }
            let mask = self
                .masks
                .front()
                .filter(|&&(r, _)| r == reference)
                .map(|(_, m)| m);
            if changes {
                self.recent.saw(t, slight, mask);
            }
            self.looked_us = Some(t);
            if !places {
                continue;
            }
            for (n, track) in &mut self.live {
                if !watched(track) || covered.contains(n) || since > track.state.last_us {
                    track.vacated = None;
                } else if t > track.state.last_us {
                    let shows = mask.is_some_and(|mask| {
                        shows_vacated(&cells, mask, track.still.rect, inside, around)
                    });
                    let last_us = track.state.last_us;
                    track.vacated = shows.then(|| {
                        track
                            .vacated
                            .filter(|&(first, latest)| {
                                first > last_us
                                    && elapsed_us(t, latest) <= i128::from(VACATED_GAP_US)
                            })
                            .map_or((t, t), |(first, _)| (first, t))
                    });
                }
            }
        }
        self.recent.forget(at_us);
    }

    /// The still period a new track of `class` first sent at `at_us` on `rect` takes over: the oldest of the live
    /// tracks' periods that are still offered and the kept periods of tracks that ended stationary (see
    /// [`ReportSettings::remember_us`]) whose box `rect` is near, a part, or the first whole of. Of periods with the same
    /// anchor time, a live track's comes before a kept one, live tracks in the order they started and kept periods
    /// in the order they were kept, so the choice never depends on the order of a hash map or on the tracks' ids (random
    /// in the server, so a replay of the same footage would not repeat). Returns the anchor time, the
    /// reference (grown to `rect` when it is the whole and the match is `strong`), the period's number and the live
    /// track holding it, if a live track does. Never period `avoid`, the period of a trial the tracker track failed, nor
    /// then any period on a whole box; and with the join trial on, a whole only of a live track it can join, on trial.
    /// Someone riding takes no period of a person's ([`may_continue`]), so joins no person's track: one parted from it by
    /// [`Report::settle`] never comes back to it or goes to another's.
    fn take_over(
        &self,
        class: ClassCode,
        rect: Rect,
        strong: bool,
        at_us: Us,
        avoid: Option<u64>,
    ) -> Option<Taken> {
        let keep = self.settings.remember_us;
        if keep <= 0 {
            return None;
        }
        let live = self
            .live
            .iter()
            .filter(|(_, t)| t.offers && may_continue(t.state.class, class))
            .map(|(&n, t)| {
                (
                    (t.still_anchor_us, 0_u8, u128::from(n)),
                    t.still,
                    t.period,
                    Some(n),
                )
            });
        let kept = self
            .remembered
            .iter()
            .filter(|r| may_continue(r.class, class) && r.fresh(at_us))
            .map(|r| {
                (
                    (r.since_us, 1_u8, u128::from(r.seq)),
                    r.still,
                    r.period,
                    None,
                )
            });
        live.chain(kept)
            .filter(|&(_, _, period, _)| Some(period) != avoid)
            .filter_map(|(order, mut still, period, holder)| {
                let relation = relate(&still, rect, self.aspect, &self.settings);
                // A whole only on a first trial: never for a tracker track that failed one (`avoid`), and with the
                // trial on, only of a live track it joins.
                if relation == Relation::Whole
                    && (avoid.is_some()
                        || (self.settings.join_trial && !holder.is_some_and(|n| self.joinable(n))))
                {
                    return None;
                }
                still
                    .follow(rect, relation, parts_on(&self.settings), strong)
                    .then_some((order, still, period, holder))
            })
            .min_by_key(|&(order, ..)| order)
            .map(|((since_us, ..), still, period, holder)| Taken {
                since_us,
                still,
                period,
                holder,
            })
    }

    /// Keeps the still period of a track that ended stationary for [`ReportSettings::remember_us`] after its last
    /// sample, or, when a stream break ended it (`reason` a stall or a source reset), for
    /// [`ReportSettings::remember_break_us`] after the break at `at_us`; drops the ones past their time. A track that
    /// ended before it was stationary, or whose period another holder left, is not kept.
    fn remember(&mut self, track: &LiveTrack, reason: EndReason, at_us: Us) {
        // A track whose samples or still anchor are after `at_us` ends because time went backwards: its period would be
        // one from the future.
        if self.settings.remember_us <= 0
            || track.state.stationary_since_us.is_none()
            || !track.offers
            || track.state.last_us > at_us
            || track.still_anchor_us > at_us
        {
            return;
        }
        let (last_us, keep_us) = if matches!(reason, EndReason::Stalled | EndReason::SourceReset) {
            if self.settings.remember_break_us <= 0 {
                return;
            }
            (
                at_us.max(track.state.last_us),
                self.settings.remember_break_us,
            )
        } else {
            (track.state.last_us, self.settings.remember_us)
        };
        self.remembered.retain(|r| r.fresh(at_us));
        if self.remembered.len() >= REMEMBER_MAX {
            self.remembered.remove(0);
        }
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        self.remembered.push(Remembered {
            period: track.period,
            seq,
            class: track.state.class,
            still: track.still,
            since_us: track.still_anchor_us,
            last_us,
            keep_us,
            early: false,
        });
    }

    /// A track left still period `period`: no new track takes it over from anyone any more. Live tracks that still hold
    /// it keep it for themselves (they still see the object there).
    fn forget(&mut self, period: u64) {
        self.remembered.retain(|r| r.period != period);
        for track in self.live.values_mut() {
            if track.period == period {
                track.offers = false;
            }
        }
    }

    /// Whether a tracker track with no sent track whose box takes over live track `n`'s still period joins it: `n` is
    /// confirmed and stationary and `refind_us` is above 0 (see [`ReportSettings::refind_us`]).
    fn joinable(&self, n: u64) -> bool {
        self.settings.refind_us > 0
            && self.live.get(&n).is_some_and(|t| {
                t.state.confirmed_us.is_some() && t.state.stationary_since_us.is_some()
            })
    }

    /// Whether sent track `n`, whose last tracker track has just ended for `reason`, is kept unseen for a track that
    /// finds the object again (see [`ReportSettings::refind_us`]): a confirmed stationary track that the tracker lost
    /// less than `refind_us` after its last sample, whose still period is still offered and that no other live track
    /// with a tracker track holds (that one still sees the object).
    fn keeps_unseen(&self, n: u64, reason: EndReason, at_us: Us) -> bool {
        let Some(track) = self.live.get(&n) else {
            return false;
        };
        let refind = self.settings.refind_us;
        refind > 0
            && reason == EndReason::Lost
            && track.state.confirmed_us.is_some()
            && track.state.stationary_since_us.is_some()
            && track.offers
            && elapsed_us(at_us, track.state.last_us) < i128::from(refind)
            && !self
                .live
                .iter()
                .any(|(&o, t)| o != n && t.period == track.period && !t.keys.is_empty())
    }

    /// Ends sent track `n` at this run for `reason`, keeping its still period for a later track when `keep` (see
    /// [`ReportSettings::remember_us`]).
    fn finish(&mut self, n: u64, reason: EndReason, keep: bool, at_us: Us, outs: &mut Outs) {
        let Some(mut track) = self.live.remove(&n) else {
            return;
        };
        for key in &track.keys {
            self.owner.remove(key);
        }
        // A tracker track on trial with an ending track fails its trial: it never takes the kept period over.
        for trial in &track.trial {
            self.owner.remove(&trial.key);
            self.tried.insert(trial.key, track.period);
        }
        if keep {
            self.remember(&track, reason, at_us);
        }
        let id = track.state.id;
        track.state.end = Some(reason);
        outs.ends.push((id, Op::End { id }));
        if !track.last_sample_stored {
            outs.stored.push((id, track.last_sample));
        }
        record_lifecycle(
            &mut outs.lifecycle,
            n,
            id,
            LifecycleKind::Ended,
            track.state,
        );
    }

    /// Gives sent track `n` its box at this run from its matches `ms`. While it holds its still period, a tracker track
    /// of it whose strong box is not near, a part, or the first whole of its still box is another object; once it
    /// leaves the period, only the tracker track that took it there stays. Either way the others part from it: a matched
    /// one goes to `pass.parted`, an unmatched one waits for its next match. Before that, the tracker tracks on trial
    /// with it (see [`ReportSettings::join_trial`]) are judged by their boxes, which are never applied: one passes (and
    /// its box counts like any of the track's), stays on trial, or fails and parts from it the same way, its failed trial
    /// kept in `tried`. Returns whether the track was given a box (only then is it done for this run).
    fn settle(&mut self, n: u64, ms: &[Matched], at_us: Us, pass: &mut Pass) -> bool {
        let Some(track) = self.live.get_mut(&n) else {
            return false;
        };
        let still_now = track.state.stationary_since_us.is_some();
        let (aspect, settings) = (self.aspect, &self.settings);
        let mut failed: Vec<Matched> = Vec::new();
        let mut passed: Vec<TrackKey> = Vec::new();
        for m in ms {
            let Some(trial) = track.trial.iter().find(|t| t.key == m.key).copied() else {
                continue;
            };
            // On trial as a person's box, and known to be riding since.
            let rides = !may_continue(track.state.class, m.detection.class);
            if !still_now || rides {
                failed.push(*m);
                continue;
            }
            let rect = m.detection.rect;
            let relation = relate(&track.still, rect, aspect, settings);
            if matches!(relation, Relation::Near | Relation::Part) {
                passed.push(m.key);
                continue;
            }
            let stays = relation == Relation::Whole
                && track.still.takes(Relation::Whole)
                && elapsed_us(at_us, trial.since_us)
                    < self.looks.limit(settings.trial_us, trial.since_us, at_us);
            if !stays {
                failed.push(*m);
            }
        }
        if !passed.is_empty() {
            pass.matched.insert(n);
        }
        track.trial.retain(|t| !passed.contains(&t.key));
        track.keys.extend(passed.iter().copied());
        if !failed.is_empty() {
            track
                .trial
                .retain(|t| !failed.iter().any(|f| f.key == t.key));
            let period = track.period;
            for f in &failed {
                self.owner.remove(&f.key);
                self.tried.insert(f.key, period);
                // A weak box never starts a sent track: matched weakly, it waits like an unmatched one.
                if f.strong {
                    pass.parted.push(*f);
                }
            }
        }
        let Some(track) = self.live.get_mut(&n) else {
            return false;
        };
        // Someone riding is not the person who stands here, whose track theirs joined as they started or passed close:
        // that person has a tracker track of their own (perhaps unseen behind the rider). They part, for good.
        if track.state.class == PERSON {
            for m in ms.iter().filter(|m| is_rider(m.detection.class)) {
                if track.keys.len() > 1 && track.keys.contains(&m.key) {
                    track.keys.retain(|&k| k != m.key);
                    self.owner.remove(&m.key);
                    self.tried.insert(m.key, track.period);
                    if m.strong {
                        pass.parted.push(*m);
                    }
                }
            }
        }
        // Only the track's own tracker tracks give it a box.
        let own: Vec<Matched> = ms
            .iter()
            .filter(|m| track.keys.contains(&m.key))
            .copied()
            .collect();
        let pick = choose(track, &own, self.aspect, &self.settings);
        let Some(&m) = own.get(pick) else {
            return false;
        };
        let confirms = own.iter().any(|m| m.hits >= self.settings.confirm_hits);
        let left = observe(
            track,
            n,
            &m,
            confirms,
            at_us,
            &mut self.next_period,
            self.aspect,
            &self.settings,
            &self.zones,
            &|place| self.recent.changed(at_us, place),
            &self.animals,
            &mut pass.outs,
        );
        let mut others: Vec<TrackKey> = if left.is_some() {
            track.keys.iter().copied().filter(|&k| k != m.key).collect()
        } else {
            let (still, aspect, settings) = (track.still, self.aspect, &self.settings);
            own.iter()
                .filter(|o| {
                    o.key != m.key
                        && o.strong
                        && !still.takes(relate(&still, o.detection.rect, aspect, settings))
                })
                .map(|o| o.key)
                .collect()
        };
        track.keys.retain(|k| !others.contains(k));
        // A track that left its still period is no longer the still object a tracker track on trial was joining.
        if let Some(period) = left {
            for trial in track.trial.drain(..) {
                self.tried.insert(trial.key, period);
                others.push(trial.key);
            }
        }
        for key in others {
            self.owner.remove(&key);
            // A weak box never starts a sent track: matched weakly, it waits like an unmatched one.
            if let Some(o) = ms.iter().find(|o| o.key == key && o.strong) {
                pass.parted.push(*o);
            }
        }
        if let Some(period) = left {
            self.forget(period);
        }
        true
    }

    /// A tracker track with no sent track, at hits `send_hits` or more: it joins the sent track whose still period its
    /// box takes over when that track is confirmed and stationary and `refind_us` is above 0 (given this box at once if
    /// it has had none at this run), and otherwise starts a sent track of its own. A join on trial with `trial_us` at
    /// `0` or below fails at once, whether or not the track was given a box at this run already.
    fn place(
        &mut self,
        m: &Matched,
        class: ClassCode,
        at_us: Us,
        new_id: &mut dyn FnMut() -> Uuid,
        pass: &mut Pass,
    ) {
        let avoid = self.tried.get(&m.key).copied();
        let taken = self.take_over(class, m.detection.rect, m.strong, at_us, avoid);
        let joins = taken
            .as_ref()
            .and_then(|t| t.holder)
            .filter(|&n| self.joinable(n));
        let (aspect, settings) = (self.aspect, &self.settings);
        let Some((n, track)) = joins.and_then(|n| self.live.get_mut(&n).map(|t| (n, t))) else {
            self.start(m, class, taken, at_us, new_id, pass);
            return;
        };
        if settings.join_trial
            && !matches!(
                relate(&track.still, m.detection.rect, aspect, settings),
                Relation::Near | Relation::Part
            )
        {
            if settings.trial_us <= 0 {
                // No time on trial: failed at once, and a track of its own.
                let period = track.period;
                self.tried.insert(m.key, period);
                let taken = self.take_over(class, m.detection.rect, m.strong, at_us, Some(period));
                self.start(m, class, taken, at_us, new_id, pass);
                return;
            }
            track.trial.push(Trial {
                key: m.key,
                since_us: at_us,
            });
        } else {
            track.keys.push(m.key);
            pass.matched.insert(n);
        }
        self.owner.insert(m.key, n);
        if let Some(ms) = pass.groups.get_mut(&n) {
            ms.push(*m);
        } else if !pass.done.contains(&n) && self.settle(n, &[*m], at_us, pass) {
            pass.done.insert(n);
        }
    }

    /// Settles the origin of the tracks started at this run that took over no still period, once every join and trial
    /// of the run is known. A new track whose first box overlaps, at INHERIT_IOU or more, the still box of a confirmed
    /// stationary track of the same parent class none of whose tracker tracks was matched at this run (nor joined it or
    /// passed its trial, nor started it) leaves that track as it is (a car passing in front of a parked one starts a
    /// track over it), but starts from that still box (the oldest period's, if several): a parked car the still gate
    /// refuses after it shifted, at the next run or later, has moved from its place, as it had when its own tracker track
    /// took the displaced box. Not from the track a failed trial parted it from (it was never
    /// that object), nor a track kept unseen.
    fn inherit(&mut self, pass: &mut Pass) {
        for (n, first, spared) in std::mem::take(&mut pass.inherit) {
            let Some(track) = self.live.get(&n) else {
                continue;
            };
            let (period, parent_class) = (track.period, parent(track.state.class));
            let from = self
                .live
                .iter()
                .filter(|&(&o, t)| {
                    !t.keys.is_empty()
                        && !pass.matched.contains(&o)
                        && spared != Some(t.period)
                        && t.period != period
                        && watched(t)
                        && parent(t.state.class) == parent_class
                        && t.still.rect.iou(first) >= INHERIT_IOU
                })
                .min_by_key(|&(&o, t)| (t.still_anchor_us, o))
                .map(|(_, t)| t.still);
            if let (Some(still), Some(track)) = (from, self.live.get_mut(&n)) {
                track.origin = still;
            }
        }
    }

    /// The class of the better of a newly sent tracker track's sightings up to `send_hits`.
    fn send_class(&self, m: &Matched) -> ClassCode {
        let det = m.detection;
        match self.held.get(&m.key) {
            Some(held) => {
                if is_rider(det.class) || is_higher_confidence(det.confidence, held.confidence) {
                    det.class
                } else {
                    held.class
                }
            }
            None => det.class,
        }
    }

    /// Starts a sent track for tracker track `m.key` with `m`'s box as its first sample, taking over `taken` if given.
    /// A track kept unseen (see [`ReportSettings::refind_us`]) of the same parent class whose still box the first box
    /// overlaps, and whose period this track does not take over, ends here: another object is there now, or it has
    /// moved. The new track is settled at this run: it is marked done, so a tracker track that joins it later in the
    /// run is not measured a second time.
    fn start(
        &mut self,
        m: &Matched,
        class: ClassCode,
        taken: Option<Taken>,
        at_us: Us,
        new_id: &mut dyn FnMut() -> Uuid,
        pass: &mut Pass,
    ) {
        let outs = &mut pass.outs;
        let det = m.detection;
        let id = new_id();
        let sample = Sample {
            at_us,
            rect: det.rect,
            confidence: det.confidence,
            measured: true,
            still: false,
        };
        let confirmed_us = (m.hits >= self.settings.confirm_hits).then_some(at_us);
        let took_over = taken.is_some();
        let (still_anchor_us, still, period) = match taken {
            Some(t) => (t.since_us, t.still, t.period),
            None => (
                at_us,
                Reference::new(det.rect),
                take_period(&mut self.next_period),
            ),
        };
        let stationary_since_us = still_since(at_us, still_anchor_us, &self.settings);
        let sample = Sample {
            still: stationary_since_us.is_some(),
            ..sample
        };
        // Whether the track starts from another track's still box is settled at the end of the run (see
        // `Report::inherit`), once every join and trial of the run is known.
        let parent_class = parent(class);
        let first = label(class);
        let mut animal = AnimalName::default();
        let mut seen = Vec::new();
        let class = if parent_class == ANIMAL {
            if let Some(held) = self.held.get(&m.key) {
                animal.clone_from(&held.animal);
            }
            animal.saw(det, &self.animals);
            seen.push(first);
            animal.class()
        } else {
            class
        };
        let spared = self.tried.get(&m.key).copied();
        if !took_over {
            pass.inherit.push((self.next_track, det.rect, spared));
        }
        let origin = still;
        let mut state = TrackState {
            id,
            class,
            start_us: at_us,
            last_us: at_us,
            last_rect: det.rect,
            max_confidence: det.confidence,
            confirmed_us,
            moved_us: None,
            counted_us: None,
            stationary_since_us,
            zones: Vec::new(),
            samples: 1,
            end: None,
        };
        let mut zone_streaks = vec![0_u8; self.zones.len()];
        let _ = update_zones(
            &mut state,
            &mut zone_streaks,
            &self.zones,
            det.rect.bottom_centre(),
            at_us,
            self.settings.zone_entry_samples,
        );

        outs.measured.push((
            id,
            Op::Measured {
                id,
                class,
                rect: det.rect,
                confidence: det.confidence,
            },
        ));
        outs.stored.push((id, sample));

        let kind = if confirmed_us.is_some() {
            LifecycleKind::Confirmed
        } else {
            LifecycleKind::Started
        };
        let n = self.next_track;
        self.next_track = self.next_track.wrapping_add(1);
        record_lifecycle(&mut outs.lifecycle, n, id, kind, state.clone());

        let mut replaced: Vec<(Uuid, u64)> = self
            .live
            .iter()
            .filter(|(_, t)| {
                t.keys.is_empty()
                    && spared != Some(t.period)
                    && t.period != period
                    && parent(t.state.class) == parent_class
                    && t.still.rect.iou(det.rect) > 0.0
            })
            .map(|(&o, t)| (t.state.id, o))
            .collect();
        replaced.sort_unstable_by_key(|&(_, n)| n);
        for (_, o) in replaced {
            if let Some(gone) = self.live.get(&o).map(|t| t.period) {
                self.finish(o, EndReason::Lost, false, at_us, outs);
                self.forget(gone);
            }
        }
        // The same for a track the vacated rule ended before `refind_us` would have: until then this track would have
        // ended it kept, so its period, unless a live track holds it again (the car found again), is cleared as that
        // end would have cleared it.
        let refind = i128::from(self.settings.refind_us);
        let held: HashSet<u64> = self.live.values().map(|t| t.period).collect();
        self.remembered.retain(|r| {
            !(r.early
                && spared != Some(r.period)
                && elapsed_us(at_us, r.last_us) < refind
                && r.period != period
                && parent(r.class) == parent_class
                && !held.contains(&r.period)
                && r.still.rect.iou(det.rect) > 0.0)
        });

        pass.done.insert(n);
        // Its tracker track was matched at this run.
        pass.matched.insert(n);
        self.owner.insert(m.key, n);
        self.live.insert(
            n,
            LiveTrack {
                state,
                origin,
                moving: None,
                still_anchor_us,
                still,
                period,
                offers: true,
                leaving: None,
                keys: vec![m.key],
                trial: Vec::new(),
                zone_streaks,
                last_stored_us: at_us,
                last_stored_rect: det.rect,
                last_sample: sample,
                last_sample_stored: true,
                vacated: None,
                seen,
                first,
                animal,
                heading: (0.0, 0.0),
            },
        );
    }

    /// Replaces the active zone rules for future samples.
    ///
    /// Already-recorded entries in each live track's `zones` are kept. Consecutive inside-sample
    /// counts are preserved for any zone rule that is unchanged (`old == new`) and reset to `0`
    /// for added or modified rules.
    pub fn set_zones(&mut self, zones: Vec<ZoneRule>) {
        for track in self.live.values_mut() {
            let mut next_streaks = Vec::with_capacity(zones.len());
            for new_zone in &zones {
                let carried = self
                    .zones
                    .iter()
                    .zip(track.zone_streaks.iter())
                    .find_map(|(old_zone, &streak)| (old_zone == new_zone).then_some(streak))
                    .unwrap_or(0);
                next_streaks.push(carried);
            }
            track.zone_streaks = next_streaks;
        }
        self.zones = zones;
    }

    /// Processes one tracker update. `new_id` is called once per newly sent track, never for a tracker track that
    /// continues a sent one (see [`ReportSettings::refind_us`]). It first looks at the motion pictures given up to
    /// `update.at_us` and ends the tracks the vacated rule ends (see [`ReportSettings::vacated_us`]).
    ///
    /// Each sent track gets at most one measured box per run: when several of its tracker tracks are matched, the box
    /// [`ReportSettings::refind_us`] describes. Stationary storage decimation compares the four `Rect` fields (`x`, `y`,
    /// `w`, `h`) against the last stored sample in `f64`, storing whenever stationary is false, elapsed time since the
    /// last stored sample is at least `stationary_store_every_us`, or any coordinate moved by more than
    /// `stationary_store_delta`. A track's first sent sample is always stored, and when a track ends its last sample is
    /// emitted in `stored` if decimation had skipped it.
    pub fn step(&mut self, update: &TrackerUpdate, new_id: &mut dyn FnMut() -> Uuid) -> ReportOut {
        let at_us = update.at_us;
        self.looks.note(at_us);
        let mut ended_first = Outs::default();
        // A period kept from after this run's time (time went backwards) is never taken over: drop it.
        self.remembered
            .retain(|r| r.last_us <= at_us && r.since_us <= at_us);
        // `seen` is this run's evidence only.
        for track in self.live.values_mut() {
            track.seen.clear();
            if parent(track.first) == ANIMAL {
                track.seen.push(track.first);
            }
        }

        // A track kept unseen ends with the source when the tracker reports a reset or time goes back past its last
        // sample, as `end_all` would have ended it, so a caller that does not call `end_all` cannot move its `last_us`
        // backwards.
        let tracker_reset = update
            .ended
            .iter()
            .any(|&(_, cause)| cause == EndCause::Reset);
        let mut reset: Vec<(Uuid, u64)> = self
            .live
            .iter()
            .filter(|(_, t)| t.keys.is_empty() && (tracker_reset || at_us < t.state.last_us))
            .map(|(&n, t)| (t.state.id, n))
            .collect();
        reset.sort_unstable_by_key(|&(_, n)| n);
        for (_, n) in reset {
            self.finish(n, EndReason::SourceReset, true, at_us, &mut ended_first);
        }

        // The pictures up to this run, looked at with the tracks that were live while they were taken, so a track that
        // expires at this run still covers the pictures before it; the vacated rule ends kept
        // tracks at the end of the run, after every join.
        if self.watches_motion() {
            self.look(at_us);
        }

        // A track kept unseen past `refind_us` ends first: one that finds the object from now on is a new track.
        let mut overdue: Vec<(Uuid, u64)> = self
            .live
            .iter()
            .filter(|(_, t)| {
                t.keys.is_empty()
                    && elapsed_us(at_us, t.state.last_us) >= i128::from(self.settings.refind_us)
            })
            .map(|(&n, t)| (t.state.id, n))
            .collect();
        overdue.sort_unstable_by_key(|&(_, n)| n);
        for (_, n) in overdue {
            self.finish(n, EndReason::Lost, true, at_us, &mut ended_first);
        }

        // Each match goes to the sent track its tracker track is part of, to the held sightings, or, for a tracker track
        // with no sent track, to joining or starting one. A sent track's box, which may give up or grow its still
        // period, is applied before a tracker track with no sent track looks for a period to take over. With tracks
        // kept (`refind_us` above 0) every sent track settles first, in tracker-key order, then the tracker tracks with
        // no sent track, in key order: a parked track found again holds a newer key than one held since before, so key
        // order alone would let the older one look first. With `refind_us` at 0 the work goes in
        // tracker-key order, a sent track at its lowest matched key, which is the single pass before tracks were kept
        // exactly. Tracker tracks that part from a sent track at this run come last.
        let mut pass = Pass {
            outs: ended_first,
            ..Pass::default()
        };
        for m in &update.matched {
            if let Some(&n) = self.owner.get(&m.key)
                && self.live.get(&n).is_some_and(|t| t.keys.contains(&m.key))
            {
                pass.matched.insert(n);
            }
        }
        let mut work: Vec<(TrackKey, Work)> = Vec::new();
        for m in &update.matched {
            let det = m.detection;
            if let Some(&n) = self.owner.get(&m.key) {
                pass.groups.entry(n).or_default().push(*m);
            } else if m.hits < self.settings.send_hits {
                let held = match self.held.get_mut(&m.key) {
                    Some(held) => {
                        if is_higher_confidence(det.confidence, held.confidence) {
                            held.class = det.class;
                            held.confidence = det.confidence;
                        }
                        held
                    }
                    None => self.held.entry(m.key).or_insert(HeldTrack {
                        class: det.class,
                        confidence: det.confidence,
                        animal: AnimalName::default(),
                    }),
                };
                if parent(det.class) == ANIMAL {
                    held.animal.saw(det, &self.animals);
                }
            } else if m.strong {
                work.push((m.key, Work::Key(*m)));
            }
            // A weak match of a tracker track with no sent track (one that parted from a sent track) starts nothing:
            // it waits for its next strong match, so no sent track begins on a faint box.
        }
        for (&n, ms) in &pass.groups {
            if let Some(first) = ms.iter().map(|m| m.key).min() {
                work.push((first, Work::Track(n)));
            }
        }
        let tracks_first = self.settings.refind_us > 0;
        work.sort_by_key(|(key, w)| (tracks_first && matches!(w, Work::Key(_)), *key));
        for (_, w) in work {
            match w {
                Work::Track(n) => {
                    if let Some(ms) = pass.groups.remove(&n)
                        && self.settle(n, &ms, at_us, &mut pass)
                    {
                        pass.done.insert(n);
                    }
                }
                Work::Key(m) => {
                    let class = self.send_class(&m);
                    self.place(&m, class, at_us, new_id, &mut pass);
                    self.held.remove(&m.key);
                }
            }
        }
        // A tracker track that parts is placed like one with no sent track, with its own class (as one that parts
        // while unmatched is at its next match): another object, so it starts its own sent track, unless its box takes
        // over the period of a confirmed stationary track, which it joins. That track may be one kept unseen, which has
        // no tracker track and is the object this box is on: joining it, rather than starting a second track beside it,
        // keeps one live track on one object.
        loop {
            let parted = std::mem::take(&mut pass.parted);
            if parted.is_empty() {
                break;
            }
            for m in parted {
                self.place(&m, m.detection.class, at_us, new_id, &mut pass);
            }
        }
        self.inherit(&mut pass);
        let mut outs = pass.outs;
        // They were this run's.
        self.animals.clear();

        for &(key, cause) in &update.ended {
            self.held.remove(&key);
            self.tried.remove(&key);
            let Some(n) = self.owner.remove(&key) else {
                continue;
            };
            let Some(track) = self.live.get_mut(&n) else {
                continue;
            };
            if let Some(at) = track.trial.iter().position(|t| t.key == key) {
                // A tracker track on trial never kept the track alive, so its end ends nothing.
                track.trial.remove(at);
                continue;
            }
            track.keys.retain(|&k| k != key);
            // The object has gone, so a tracker track of it that only the still hold keeps waits for nothing: the
            // tracker lets it go too. One missed for less long may be another object, behind this one, and stays.
            if cause == EndCause::Taken && track.keys.iter().all(|k| self.waiting.contains(k)) {
                for key in std::mem::take(&mut track.keys) {
                    self.owner.remove(&key);
                    self.tried.remove(&key);
                    self.released.push(key);
                }
            }
            if !track.keys.is_empty() {
                continue;
            }
            // A confirmed track whose last tracker track never confirmed was still lost, not expired.
            let reason = match cause {
                EndCause::Expired if track.state.confirmed_us.is_some() => EndReason::Lost,
                other => EndReason::from(other),
            };
            if cause == EndCause::Taken {
                // Known to be elsewhere, not lost: neither kept unseen nor remembered as standing there.
                let period = track.period;
                self.finish(n, reason, false, at_us, &mut outs);
                self.forget(period);
            } else if !self.keeps_unseen(n, reason, at_us) {
                self.finish(n, reason, true, at_us, &mut outs);
            }
        }

        // The vacated rule, last: a track kept unseen (none of its tracker tracks left, so nothing joined it at this run,
        // the tracks kept at this run included) whose still box the pictures up to this run have shown vacated for
        // `vacated_us` since its last sample, in pictures no more than VACATED_GAP_US apart, and that no other live track's box overlaps now, ends, `lost`, its still
        // period remembered like that of any track that ends stationary. A tracker reset ends every track with the
        // source instead.
        if self.watches_places() && !tracker_reset {
            // A strong box at this run over a still box stops its count, even one whose tracker track is not sent yet
            // (a person's first sighting in front of a parked car). Predicted boxes do not count.
            let strong: Vec<Rect> = update
                .matched
                .iter()
                .filter(|m| m.strong)
                .map(|m| m.detection.rect)
                .collect();
            for track in self.live.values_mut() {
                if strong
                    .iter()
                    .any(|r| r.intersection_area(track.still.rect) > 0.0)
                {
                    track.vacated = None;
                }
            }
            let need = i128::from(self.settings.vacated_us);
            let covered = self.covered();
            let waiting = &self.waiting;
            let mut vacated: Vec<(Uuid, u64)> = self
                .live
                .iter()
                .filter(|(n, t)| {
                    t.keys.iter().all(|k| waiting.contains(k))
                        && !covered.contains(n)
                        && watched(t)
                        && t.vacated.is_some_and(|(first, latest)| {
                            first > t.state.last_us && elapsed_us(latest, first) >= need
                        })
                })
                .map(|(&n, t)| (t.state.id, n))
                .collect();
            vacated.sort_unstable_by_key(|&(_, n)| n);
            for (_, n) in vacated {
                let period = self.live.get(&n).map(|t| t.period);
                if let Some(t) = self.live.get(&n) {
                    for key in &t.keys {
                        // The tracker lets these go without an end: forget them here.
                        self.tried.remove(key);
                    }
                    self.released.extend(t.keys.iter().copied());
                }
                self.finish(n, EndReason::Lost, true, at_us, &mut outs);
                if let Some(r) = self
                    .remembered
                    .iter_mut()
                    .rev()
                    .find(|r| Some(r.period) == period)
                {
                    r.early = true;
                }
            }
        }

        outs.measured.sort_by_key(|(id, _)| *id);
        outs.ends.sort_by_key(|(id, _)| *id);
        let mut ops = Vec::with_capacity(outs.measured.len().saturating_add(outs.ends.len()));
        ops.extend(outs.measured.into_iter().map(|(_, op)| op));
        ops.extend(outs.ends.into_iter().map(|(_, op)| op));

        let mut lifecycle_entries: Vec<(Uuid, u64, Lifecycle)> = outs
            .lifecycle
            .into_iter()
            .map(|(n, (id, kind, state))| (id, n, kind.into_event(state)))
            .collect();
        lifecycle_entries.sort_by_key(|(id, n, _)| (*id, *n));
        let lifecycle = lifecycle_entries.into_iter().map(|(_, _, ev)| ev).collect();

        outs.stored.sort_by_key(|(id, _)| *id);

        ReportOut {
            sample_us: at_us,
            ops,
            lifecycle,
            stored: outs.stored,
        }
    }

    /// Ends every sent track, those kept unseen too (reset, stall, settings change, failure), clears any held unsent
    /// sightings and drops the motion pictures not yet looked at (see [`Report::motion`]); `sample_us = at_us`. For a
    /// stream break (`reason` [`EndReason::Stalled`] or [`EndReason::SourceReset`]) the still periods of the tracks
    /// stationary at `at_us` are kept for [`ReportSettings::remember_break_us`] from `at_us`, with those kept already;
    /// for any other reason, or with `remember_break_us` at `0` or below, every kept still period is forgotten (see
    /// [`ReportSettings::remember_us`]).
    ///
    /// Any stationary track whose last measured sample was skipped by storage decimation has that
    /// last sample emitted in `stored`.
    ///
    /// The caller resets or replaces its tracker at the same time. The report forgets every key it
    /// ended here, so a key that came back afterwards would be taken for a new object and sent
    /// without the usual hold. The reverse also holds: a tracker reset without `end_all` leaves this
    /// report's held and live entries behind, because those keys never reach [`Report::step`] again.
    pub fn end_all(&mut self, at_us: Us, reason: EndReason) -> ReportOut {
        self.held.clear();
        self.owner.clear();
        self.waiting.clear();
        self.animals.clear();
        self.released.clear();
        self.tried.clear();
        self.pictures.clear();
        self.masks.clear();
        self.reference = None;
        self.looked_source = None;
        self.pictures_broken = false;
        self.recent.clear();
        self.looked_us = None;
        self.looks.clear();
        let mut tracks: Vec<(u64, LiveTrack)> = self.live.drain().collect();
        // In the order they started, not of their ids (random in the server), so the kept periods' order repeats.
        tracks.sort_by_key(|(n, _)| *n);
        if matches!(reason, EndReason::Stalled | EndReason::SourceReset)
            && self.settings.remember_break_us > 0
        {
            for (_, track) in &tracks {
                self.remember(track, reason, at_us);
            }
        } else {
            self.remembered.clear();
        }

        let mut ops = Vec::with_capacity(tracks.len());
        let mut lifecycle = Vec::with_capacity(tracks.len());
        let mut stored = Vec::new();

        for (_, mut track) in tracks {
            let id = track.state.id;
            track.state.end = Some(reason);
            ops.push(Op::End { id });
            if !track.last_sample_stored {
                stored.push((id, track.last_sample));
            }
            lifecycle.push(Lifecycle::Ended(track.state));
        }

        ReportOut {
            sample_us: at_us,
            ops,
            lifecycle,
            stored,
        }
    }

    /// Live sent tracks, ordered by id: those kept unseen for a track that finds the object again too (see
    /// [`ReportSettings::refind_us`]).
    pub fn live(&self) -> Vec<&TrackState> {
        let mut tracks: Vec<(&u64, &TrackState)> =
            self.live.iter().map(|(n, tr)| (n, &tr.state)).collect();
        tracks.sort_by_key(|(n, state)| (state.id, **n));
        tracks.into_iter().map(|(_, state)| state).collect()
    }

    /// The classes the detector gave the live track `id`'s samples at the latest run, ascending and distinct, for the
    /// recording rule (`record_classes`), which a kind recognised later may satisfy. They are gathered by the
    /// incident open at the run, so a label counts only for the incident it was seen in. A track's
    /// own class is left out, but for an animal: its class is the name, which takes some sightings, and what starts a
    /// recording waits for no name, so its first label is always among them. Empty for a track that isn't live, and for
    /// anything but an animal that had no other class at the latest run.
    pub fn seen(&self, id: Uuid) -> &[ClassCode] {
        self.live
            .values()
            .find(|t| t.state.id == id)
            .map_or(&[], |t| t.seen.as_slice())
    }

    /// The tracker tracks of the confirmed stationary tracks, each with its track's still box (the object's extent in
    /// its still period), in ascending key order: for [`crate::tracker::Tracker::mark_still`] after each run, so a
    /// parked object keeps its tracker tracks through a short loss and they take no other object's box. Tracker tracks
    /// on trial (see [`ReportSettings::join_trial`]) are not the track's, so they are not named.
    pub fn still_keys(&self) -> Vec<(TrackKey, Rect)> {
        let mut keys: Vec<(TrackKey, Rect)> = self
            .live
            .values()
            .filter(|t| t.state.confirmed_us.is_some() && t.state.stationary_since_us.is_some())
            .flat_map(|t| t.keys.iter().map(|&k| (k, t.still.rect)))
            .collect();
        keys.sort_by_key(|&(k, _)| k);
        keys
    }

    /// The tracker tracks of the tracks there is nothing left to find out about but where they are, in ascending key order,
    /// for [`crate::tracker::Tracker::mark_known`] after each run: confirmed, and moved, so their event is open, or
    /// standing for a while beside one that has; sure of their name, not parked, and not about to enter a zone.
    pub fn known_keys(&self) -> Vec<TrackKey> {
        // A car that parked long ago still says it moved; the event it opened is over.
        let open = (self.live.values())
            .any(|t| t.state.counted_us.is_some() && t.state.stationary_since_us.is_none());
        let mut keys: Vec<TrackKey> = self
            .live
            .values()
            .filter(|t| {
                t.is_settled(open)
                    && t.state.stationary_since_us.is_none()
                    && !t.animal.open(t.state.class)
                    && !t.about_to_enter(&self.zones)
            })
            .flat_map(|t| t.keys.iter().copied())
            .collect();
        keys.sort_unstable();
        keys
    }

    /// Gives the next [`Report::step`] every animal the detector found at that run, before the tracker kept one of
    /// several boxes on one animal: what else it took an animal for says whether its name is sure (`animal.rs`). Without
    /// it only the class of the box each track took counts. Other classes are left out.
    pub fn set_animals(&mut self, found: impl IntoIterator<Item = Detection>) {
        self.animals.clear();
        self.animals
            .extend(found.into_iter().filter(|d| parent(d.class) == ANIMAL));
    }

    /// Gives the next [`Report::step`] the tracker tracks only the tracker's still hold keeps
    /// ([`crate::tracker::Tracker::waiting`] at that run): a track all of whose tracker tracks wait is treated as kept
    /// unseen by the vacated rule (see [`ReportSettings::vacated_us`]), and when that rule ends it, its tracker tracks
    /// are handed back through [`Report::take_released`] for the tracker to let go.
    pub fn set_waiting(&mut self, keys: &[TrackKey]) {
        self.waiting = keys.iter().copied().collect();
    }

    /// The tracker tracks of the tracks the vacated rule ended while their tracker tracks waited, since the last call,
    /// for [`crate::tracker::Tracker::release`]: the report has forgotten them, so they must not come back.
    pub fn take_released(&mut self) -> Vec<TrackKey> {
        std::mem::take(&mut self.released)
    }

    /// The tracker tracks of the live track `id` ([`Report::live`]), those on trial with it left out.
    pub fn keys_of(&self, id: Uuid) -> &[TrackKey] {
        self.live
            .values()
            .find(|t| t.state.id == id)
            .map_or(&[], |t| t.keys.as_slice())
    }

    /// How many tracker tracks with no sent track something is kept for, for the tests.
    #[cfg(test)]
    pub(crate) fn unsent(&self) -> usize {
        self.held.len() + self.tried.len()
    }

    /// The id of the sent track whose samples tracker track `key`'s boxes are, if it is part of one.
    pub fn track_of(&self, key: TrackKey) -> Option<Uuid> {
        let n = self.owner.get(&key)?;
        self.live.get(n).map(|t| t.state.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tracker::{Detection, Matched};
    use sw_geom::{ANIMAL, CYCLIST, MOTORCYCLIST, VEHICLE};

    const ASPECT_16_9: f32 = 16.0 / 9.0;

    fn us(sec: f64) -> Us {
        (sec * 1_000_000.0).round() as i64
    }

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect::new(x, y, w, h).unwrap()
    }

    fn matched(
        key: u64,
        box_rect: Rect,
        confidence: f32,
        class: ClassCode,
        strong: bool,
        hits: u32,
    ) -> Matched {
        Matched {
            key: TrackKey(key),
            detection: Detection {
                rect: box_rect,
                confidence,
                class,
            },
            strong,
            hits,
        }
    }

    fn update(at_us: Us, m: Vec<Matched>, ended: Vec<(TrackKey, EndCause)>) -> TrackerUpdate {
        TrackerUpdate {
            at_us,
            matched: m,
            ended,
        }
    }

    fn id_source() -> impl FnMut() -> Uuid {
        let mut next: u128 = 1;
        move || {
            let id = Uuid::from_u128(next);
            next += 1;
            id
        }
    }

    fn zone_square(
        id: u128,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        classes: Vec<ClassCode>,
    ) -> ZoneRule {
        let poly = Polygon::new(vec![
            Point { x: x0, y: y0 },
            Point { x: x1, y: y0 },
            Point { x: x1, y: y1 },
            Point { x: x0, y: y1 },
        ])
        .unwrap();
        ZoneRule {
            id: Uuid::from_u128(id),
            polygon: poly,
            classes,
        }
    }

    #[test]
    fn first_sighting_is_held() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let b = rect(0.4, 0.4, 0.1, 0.2);

        let out = report.step(
            &update(us(0.0), vec![matched(1, b, 0.8, PERSON, true, 1)], vec![]),
            &mut ids,
        );
        assert_eq!(out.sample_us, 0);
        assert!(out.ops.is_empty());
        assert!(out.lifecycle.is_empty());
        assert!(out.stored.is_empty());
        assert!(report.live().is_empty());
    }

    #[test]
    fn second_sighting_sends() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let b1 = rect(0.4, 0.4, 0.1, 0.2);
        let b2 = rect(0.41, 0.4, 0.1, 0.2);

        report.step(
            &update(us(0.0), vec![matched(1, b1, 0.8, PERSON, true, 1)], vec![]),
            &mut ids,
        );
        let out = report.step(
            &update(us(0.1), vec![matched(1, b2, 0.75, PERSON, true, 2)], vec![]),
            &mut ids,
        );

        let id = Uuid::from_u128(1);
        assert_eq!(out.sample_us, 100_000);
        assert_eq!(
            out.ops,
            vec![Op::Measured {
                id,
                class: PERSON,
                rect: b2,
                confidence: 0.75,
            }]
        );
        assert_eq!(out.lifecycle.len(), 1);
        match &out.lifecycle[0] {
            Lifecycle::Started(st) => {
                assert_eq!(st.id, id);
                assert_eq!(st.class, PERSON);
                assert_eq!(st.start_us, 100_000);
                assert_eq!(st.last_us, 100_000);
                assert_eq!(st.last_rect, b2);
                assert_eq!(st.max_confidence, 0.75);
                assert_eq!(st.confirmed_us, None);
                assert_eq!(st.samples, 1);
                assert_eq!(st.end, None);
            }
            other => panic!("expected Started, got {other:?}"),
        }
        assert_eq!(
            out.stored,
            vec![(
                id,
                Sample {
                    at_us: 100_000,
                    rect: b2,
                    confidence: 0.75,
                    measured: true,
                    still: false,
                }
            )]
        );
    }

    /// A track keeps its fixed class in every output, and gives the other classes the
    /// detector gave its samples at each run, for the recording rule; a run's labels are that run's only.
    #[test]
    fn a_later_class_is_seen_and_the_track_keeps_its_own() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let b = rect(0.4, 0.4, 0.1, 0.2);
        let id = Uuid::from_u128(1);
        let expected: [&[ClassCode]; 7] = [&[], &[], &[], &[201], &[], &[201], &[205]];
        for (i, class) in [VEHICLE, VEHICLE, VEHICLE, 201, VEHICLE, 201, 205]
            .into_iter()
            .enumerate()
        {
            let hits = u32::try_from(i).unwrap() + 1;
            let out = report.step(
                &update(
                    us(0.1 * i as f64),
                    vec![matched(1, b, 0.8, class, true, hits)],
                    vec![],
                ),
                &mut ids,
            );
            for op in &out.ops {
                if let Op::Measured { class, .. } = op {
                    assert_eq!(*class, VEHICLE);
                }
            }
            assert_eq!(report.seen(id), expected[i], "run {i}");
        }
        assert_eq!(report.live()[0].class, VEHICLE);
        assert_eq!(report.seen(Uuid::from_u128(99)), &[] as &[ClassCode]);
    }

    /// An animal that is a cat at one moment and a bird at the next is called an animal while it is unsure. Each run's other scores in the same box come with [`Report::set_animals`].
    #[test]
    fn an_animal_is_named_once_its_sightings_are_sure() {
        const DOG: &[(ClassCode, f32)] = &[(303, 0.8)];
        const DEER: [&[(ClassCode, f32)]; 4] = [
            &[(303, 0.6), (3, 0.5)],
            &[(301, 0.8), (303, 0.4)],
            &[(302, 0.7), (3, 0.5), (303, 0.2)],
            &[(303, 0.7), (3, 0.6), (301, 0.3)],
        ];
        // The classes sent, those the recording rule is told, and the class at each lifecycle event.
        type Told = (Vec<ClassCode>, Vec<Vec<ClassCode>>, Vec<ClassCode>);
        let run = |runs: &[&[(ClassCode, f32)]]| -> Told {
            let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
            let mut ids = id_source();
            let b = rect(0.4, 0.4, 0.1, 0.2);
            let (mut sent, mut seen, mut events) = (vec![], vec![], vec![]);
            for (i, scores) in runs.iter().enumerate() {
                let hits = u32::try_from(i).unwrap() + 1;
                let boxes: Vec<Matched> = scores
                    .iter()
                    .map(|&(class, score)| matched(1, b, score, class, true, hits))
                    .collect();
                report.set_animals(boxes.iter().map(|m| m.detection));
                let at_us = us(0.1 * i as f64);
                let out = report.step(&update(at_us, vec![boxes[0]], vec![]), &mut ids);
                for op in &out.ops {
                    if let Op::Measured { class, .. } = op {
                        sent.push(*class);
                        seen.push(report.seen(Uuid::from_u128(1)).to_vec());
                    }
                }
                events.extend(out.lifecycle.iter().map(|e| match e {
                    Lifecycle::Started(t)
                    | Lifecycle::Confirmed(t)
                    | Lifecycle::Changed(t)
                    | Lifecycle::Ended(t) => t.class,
                }));
            }
            let end = report.end_all(us(60.0), EndReason::ServerRestart);
            assert!(
                matches!(&end.lifecycle[..], [Lifecycle::Ended(t)] if t.class == *sent.last().unwrap())
            );
            (sent, seen, events)
        };

        // A dog: sent as an animal at its second sighting, and named with the third, which also confirms it.
        let (sent, seen, events) = run(&[DOG; 5]);
        assert_eq!(sent, [ANIMAL, 303, 303, 303]);
        assert_eq!(events, [ANIMAL, 303]);
        // What starts a recording waits for no name.
        assert!(seen.iter().all(|s| s == &[303]));

        // A deer: never named, and the recording rule is told what it always was.
        let (sent, seen, events) = run(&DEER);
        assert_eq!(sent, [ANIMAL; 3]);
        assert_eq!(events, [ANIMAL; 2]);
        assert_eq!(seen, [vec![301], vec![301, 302], vec![301, 303]]);

        // A name the rest of the visit contradicts goes, once, and is said in a `Changed`.
        let mut runs = vec![DOG; 4];
        runs.extend([&[(3, 0.8), (303, 0.3)][..]; 12]);
        let (sent, _, events) = run(&runs);
        assert_eq!(sent.last(), Some(&ANIMAL));
        assert_eq!(events, [ANIMAL, 303, ANIMAL]);
    }

    /// The one change a class but an animal's makes: a person whose samples turn into a rider's is a rider from then on, said once in a
    /// `Changed`, and stays one when they are seen as a person again. No other class changes.
    #[test]
    fn a_person_becomes_a_cyclist_once_and_for_good() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let b = rect(0.4, 0.4, 0.1, 0.2);
        let mut classes = Vec::new();
        let mut changes = 0;
        for (i, class) in [1, 1, 1, 1, 101, 101, 1, 102, 1].into_iter().enumerate() {
            let hits = u32::try_from(i).unwrap() + 1;
            let m = vec![matched(1, b, 0.8, class, true, hits)];
            let out = report.step(&update(us(0.1 * i as f64), m, vec![]), &mut ids);
            changes += out
                .lifecycle
                .iter()
                .filter(|e| matches!(e, Lifecycle::Changed(t) if t.class == 101))
                .count();
            classes.extend(out.ops.iter().filter_map(|op| match op {
                Op::Measured { class, .. } => Some(*class),
                Op::End { .. } => None,
            }));
        }
        assert_eq!(classes, [1, 1, 1, 101, 101, 101, 101, 101]);
        assert_eq!(changes, 1);
    }

    /// A rider known by the second sighting is sent as one, even when the first, a plain person, was more confident.
    #[test]
    fn a_track_first_sent_as_a_cyclist_is_one() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let b = rect(0.4, 0.4, 0.1, 0.2);
        for (i, (class, confidence)) in [(1, 0.9), (101, 0.5)].into_iter().enumerate() {
            let hits = u32::try_from(i).unwrap() + 1;
            let m = vec![matched(1, b, confidence, class, true, hits)];
            report.step(&update(us(0.1 * i as f64), m, vec![]), &mut ids);
        }
        assert_eq!(report.live()[0].class, 101);
    }

    #[test]
    fn class_from_the_better_of_two() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let b = rect(0.4, 0.4, 0.1, 0.2);

        report.step(
            &update(us(0.0), vec![matched(1, b, 0.6, 201, true, 1)], vec![]),
            &mut ids,
        );
        let out2 = report.step(
            &update(us(0.1), vec![matched(1, b, 0.5, 205, true, 2)], vec![]),
            &mut ids,
        );
        let id = Uuid::from_u128(1);
        assert_eq!(
            out2.ops,
            vec![Op::Measured {
                id,
                class: 201,
                rect: b,
                confidence: 0.5,
            }]
        );
        assert_eq!(report.live()[0].class, 201);
        assert_eq!(report.live()[0].max_confidence, 0.5);

        let out3 = report.step(
            &update(us(0.2), vec![matched(1, b, 0.9, 204, true, 3)], vec![]),
            &mut ids,
        );
        assert_eq!(
            out3.ops,
            vec![Op::Measured {
                id,
                class: 201,
                rect: b,
                confidence: 0.9,
            }]
        );
        assert_eq!(report.live()[0].class, 201);
        assert_eq!(report.live()[0].max_confidence, 0.9);
    }

    #[test]
    fn third_sighting_confirms() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let b = rect(0.4, 0.4, 0.1, 0.2);

        report.step(
            &update(us(0.0), vec![matched(1, b, 0.8, PERSON, true, 1)], vec![]),
            &mut ids,
        );
        report.step(
            &update(us(0.1), vec![matched(1, b, 0.8, PERSON, true, 2)], vec![]),
            &mut ids,
        );
        let out = report.step(
            &update(us(0.2), vec![matched(1, b, 0.8, PERSON, true, 3)], vec![]),
            &mut ids,
        );

        assert_eq!(out.lifecycle.len(), 1);
        match &out.lifecycle[0] {
            Lifecycle::Confirmed(st) => {
                assert_eq!(st.confirmed_us, Some(200_000));
                assert_eq!(st.start_us, 100_000);
                assert_eq!(st.last_us, 200_000);
                assert_eq!(st.samples, 2);
            }
            other => panic!("expected Confirmed, got {other:?}"),
        }
    }

    #[test]
    fn weak_matches_are_sent() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let b = rect(0.4, 0.4, 0.1, 0.2);

        report.step(
            &update(us(0.0), vec![matched(1, b, 0.8, PERSON, true, 1)], vec![]),
            &mut ids,
        );
        report.step(
            &update(us(0.1), vec![matched(1, b, 0.8, PERSON, true, 2)], vec![]),
            &mut ids,
        );
        report.step(
            &update(us(0.2), vec![matched(1, b, 0.8, PERSON, true, 3)], vec![]),
            &mut ids,
        );
        let out = report.step(
            &update(us(0.3), vec![matched(1, b, 0.2, PERSON, false, 3)], vec![]),
            &mut ids,
        );

        let id = Uuid::from_u128(1);
        assert_eq!(
            out.ops,
            vec![Op::Measured {
                id,
                class: PERSON,
                rect: b,
                confidence: 0.2,
            }]
        );
        assert!(out.lifecycle.is_empty());
        assert_eq!(report.live()[0].samples, 3);
        assert_eq!(report.live()[0].last_us, 300_000);
    }

    #[test]
    fn unsent_end_is_silent() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let b = rect(0.4, 0.4, 0.1, 0.2);

        report.step(
            &update(us(0.0), vec![matched(1, b, 0.8, PERSON, true, 1)], vec![]),
            &mut ids,
        );
        let out = report.step(
            &update(us(1.6), vec![], vec![(TrackKey(1), EndCause::Expired)]),
            &mut ids,
        );
        assert_eq!(out.sample_us, 1_600_000);
        assert!(out.ops.is_empty());
        assert!(out.lifecycle.is_empty());
        assert!(out.stored.is_empty());
        assert!(report.live().is_empty());
    }

    #[test]
    fn sent_but_unconfirmed_ends_expired() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let b = rect(0.4, 0.4, 0.1, 0.2);

        report.step(
            &update(us(0.0), vec![matched(1, b, 0.8, PERSON, true, 1)], vec![]),
            &mut ids,
        );
        report.step(
            &update(us(0.1), vec![matched(1, b, 0.8, PERSON, true, 2)], vec![]),
            &mut ids,
        );
        let out = report.step(
            &update(us(1.6), vec![], vec![(TrackKey(1), EndCause::Expired)]),
            &mut ids,
        );

        let id = Uuid::from_u128(1);
        assert_eq!(out.sample_us, 1_600_000);
        assert_eq!(out.ops, vec![Op::End { id }]);
        assert!(out.stored.is_empty());
        assert_eq!(out.lifecycle.len(), 1);
        match &out.lifecycle[0] {
            Lifecycle::Ended(st) => {
                assert_eq!(st.id, id);
                assert_eq!(st.end, Some(EndReason::Expired));
                assert_eq!(st.confirmed_us, None);
                assert_eq!(st.last_us, 100_000);
            }
            other => panic!("expected Ended, got {other:?}"),
        }
        assert!(report.live().is_empty());
    }

    #[test]
    fn stationary_after_thirty_seconds() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let b = rect(0.4, 0.4, 0.1, 0.2);

        report.step(
            &update(us(0.0), vec![matched(1, b, 0.8, PERSON, true, 1)], vec![]),
            &mut ids,
        );
        report.step(
            &update(us(0.1), vec![matched(1, b, 0.8, PERSON, true, 2)], vec![]),
            &mut ids,
        );
        report.step(
            &update(us(0.2), vec![matched(1, b, 0.8, PERSON, true, 3)], vec![]),
            &mut ids,
        );

        let first_sent_us = us(0.1);
        let mut changed_count = 0_u32;

        // Every 1 s after the first sent sample up to 40 s.
        for sec in 1..=40 {
            let t = first_sent_us + us(f64::from(sec));
            let out = report.step(
                &update(
                    t,
                    vec![matched(1, b, 0.8, PERSON, true, 3 + sec as u32)],
                    vec![],
                ),
                &mut ids,
            );
            let live = report.live();
            if sec < 30 {
                assert_eq!(live[0].stationary_since_us, None, "at +{sec} s");
                assert!(out.lifecycle.is_empty(), "unexpected lifecycle at +{sec} s");
            } else if sec == 30 {
                assert_eq!(live[0].stationary_since_us, Some(first_sent_us));
                assert_eq!(out.lifecycle.len(), 1);
                assert!(matches!(
                    out.lifecycle[0],
                    Lifecycle::Changed(ref s) if s.stationary_since_us == Some(first_sent_us)
                ));
                changed_count += 1;
            } else {
                assert_eq!(live[0].stationary_since_us, Some(first_sent_us));
                assert!(out.lifecycle.is_empty(), "unexpected lifecycle at +{sec} s");
            }
        }
        assert_eq!(changed_count, 1);
    }

    #[test]
    fn stationary_cleared_on_move() {
        let mut report = Report::new(one_box_leaves(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let b = rect(0.4, 0.4, 0.1, 0.2);

        report.step(
            &update(us(0.0), vec![matched(1, b, 0.8, PERSON, true, 1)], vec![]),
            &mut ids,
        );
        report.step(
            &update(us(0.1), vec![matched(1, b, 0.8, PERSON, true, 2)], vec![]),
            &mut ids,
        );
        report.step(
            &update(us(0.2), vec![matched(1, b, 0.8, PERSON, true, 3)], vec![]),
            &mut ids,
        );
        let first_sent_us = us(0.1);
        for sec in 1..=35 {
            let t = first_sent_us + us(f64::from(sec));
            report.step(
                &update(
                    t,
                    vec![matched(1, b, 0.8, PERSON, true, 3 + sec as u32)],
                    vec![],
                ),
                &mut ids,
            );
        }
        assert_eq!(report.live()[0].stationary_since_us, Some(first_sent_us));

        // Move centre by 0.03 of picture width (> 0.02 stationary_radius).
        let moved_box = rect(0.43, 0.4, 0.1, 0.2);
        let out = report.step(
            &update(
                first_sent_us + us(36.0),
                vec![matched(1, moved_box, 0.8, PERSON, true, 40)],
                vec![],
            ),
            &mut ids,
        );
        assert_eq!(report.live()[0].stationary_since_us, None);
        assert_eq!(out.lifecycle.len(), 1);
        assert!(matches!(
            out.lifecycle[0],
            Lifecycle::Changed(ref s) if s.stationary_since_us.is_none()
        ));
    }

    /// Today's settings with the part and whole rules, the taking over of still periods and the two weak
    /// matches for movement turned off: the plain edge rule, which the tests below pin.
    fn edge_rule_only() -> ReportSettings {
        ReportSettings {
            part_inside: f32::INFINITY,
            remember_us: 0,
            moved_weak_samples: 1,
            stationary_leave_samples: 1,
            ..ReportSettings::default()
        }
    }

    /// Today's rules but one strong match away from a stationary track's still box ends its period and moves it, as
    /// before STILLKEEP: for the tests of other rules that take a parked track out of its period in one run.
    fn one_box_leaves() -> ReportSettings {
        ReportSettings {
            stationary_leave_samples: 1,
            ..ReportSettings::default()
        }
    }

    #[test]
    fn moved_by_an_edge() {
        let mut report = Report::new(edge_rule_only(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let b1 = rect(0.40, 0.4, 0.1, 0.2);
        let b2 = rect(0.40, 0.4, 0.16, 0.2);

        report.step(
            &update(us(0.0), vec![matched(1, b1, 0.8, PERSON, true, 1)], vec![]),
            &mut ids,
        );
        report.step(
            &update(us(0.1), vec![matched(1, b1, 0.8, PERSON, true, 2)], vec![]),
            &mut ids,
        );
        report.step(
            &update(us(0.2), vec![matched(1, b1, 0.8, PERSON, true, 3)], vec![]),
            &mut ids,
        );
        assert_eq!(report.live()[0].moved_us, None);

        let out = report.step(
            &update(us(0.3), vec![matched(1, b2, 0.8, PERSON, true, 4)], vec![]),
            &mut ids,
        );
        assert_eq!(report.live()[0].moved_us, Some(us(0.3)));
        assert_eq!(out.lifecycle.len(), 1);
        assert!(matches!(
            out.lifecycle[0],
            Lifecycle::Changed(ref s) if s.moved_us == Some(us(0.3))
        ));
    }

    #[test]
    fn border_edge_is_ignored() {
        let first = rect(0.0, 0.4, 0.05, 0.2);

        // Case 1: right edge moves 0.07 (> 0.025) -> moved_us set.
        let mut r1 = Report::new(edge_rule_only(), ASPECT_16_9, vec![]);
        let mut ids1 = id_source();
        r1.step(
            &update(
                us(0.0),
                vec![matched(1, first, 0.8, PERSON, true, 1)],
                vec![],
            ),
            &mut ids1,
        );
        r1.step(
            &update(
                us(0.1),
                vec![matched(1, first, 0.8, PERSON, true, 2)],
                vec![],
            ),
            &mut ids1,
        );
        r1.step(
            &update(
                us(0.2),
                vec![matched(1, first, 0.8, PERSON, true, 3)],
                vec![],
            ),
            &mut ids1,
        );
        r1.step(
            &update(
                us(0.3),
                vec![matched(1, rect(0.0, 0.4, 0.12, 0.2), 0.8, PERSON, true, 4)],
                vec![],
            ),
            &mut ids1,
        );
        assert_eq!(r1.live()[0].moved_us, Some(us(0.3)));

        // Case 2: right edge moves 0.02 (<= 0.025), left edge at border is ignored -> None.
        let mut r2 = Report::new(edge_rule_only(), ASPECT_16_9, vec![]);
        let mut ids2 = id_source();
        r2.step(
            &update(
                us(0.0),
                vec![matched(1, first, 0.8, PERSON, true, 1)],
                vec![],
            ),
            &mut ids2,
        );
        r2.step(
            &update(
                us(0.1),
                vec![matched(1, first, 0.8, PERSON, true, 2)],
                vec![],
            ),
            &mut ids2,
        );
        r2.step(
            &update(
                us(0.2),
                vec![matched(1, first, 0.8, PERSON, true, 3)],
                vec![],
            ),
            &mut ids2,
        );
        r2.step(
            &update(
                us(0.3),
                vec![matched(1, rect(0.0, 0.4, 0.07, 0.2), 0.8, PERSON, true, 4)],
                vec![],
            ),
            &mut ids2,
        );
        assert_eq!(r2.live()[0].moved_us, None);
    }

    /// Runs one track through hits 1, 2, 3 on `first`, then one more sample on `later`, and returns `moved_us`.
    fn moved_after(first: Rect, later: Rect) -> Option<Us> {
        let mut report = Report::new(edge_rule_only(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        for (i, t) in [0.0, 0.1, 0.2].into_iter().enumerate() {
            report.step(
                &update(
                    us(t),
                    vec![matched(1, first, 0.8, PERSON, true, i as u32 + 1)],
                    vec![],
                ),
                &mut ids,
            );
        }
        report.step(
            &update(
                us(0.3),
                vec![matched(1, later, 0.8, PERSON, true, 4)],
                vec![],
            ),
            &mut ids,
        );
        report.live()[0].moved_us
    }

    #[test]
    fn border_edge_rule_decides_moved() {
        // An edge at the border in the first box is ignored: the clipped left edge comes in by 0.03 (above the
        // threshold of 0.025) while the right edge holds at 0.05, so nothing counts as movement.
        assert_eq!(
            moved_after(rect(0.0, 0.4, 0.05, 0.2), rect(0.03, 0.4, 0.02, 0.2)),
            None
        );

        // An edge at the border in the current box is ignored: the right edge goes from 0.80 to 0.998, which is
        // 0.198 against a threshold of 0.5 x min(0.2, 0.2 / (16/9)) = 0.05625.
        let first = rect(0.6, 0.4, 0.2, 0.2);
        assert_eq!(moved_after(first, rect(0.6, 0.4, 0.398, 0.2)), None);
        // The same edge stopping clear of the border (0.99) counts.
        assert_eq!(moved_after(first, rect(0.6, 0.4, 0.39, 0.2)), Some(us(0.3)));
    }

    #[test]
    fn clipped_entry_counts_once_inside() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let first = rect(0.0, 0.4, 0.05, 0.2);
        let later = rect(0.06, 0.4, 0.1, 0.2);

        report.step(
            &update(
                us(0.0),
                vec![matched(1, first, 0.8, PERSON, true, 1)],
                vec![],
            ),
            &mut ids,
        );
        report.step(
            &update(
                us(0.1),
                vec![matched(1, first, 0.8, PERSON, true, 2)],
                vec![],
            ),
            &mut ids,
        );
        report.step(
            &update(
                us(0.2),
                vec![matched(1, first, 0.8, PERSON, true, 3)],
                vec![],
            ),
            &mut ids,
        );
        report.step(
            &update(
                us(0.3),
                vec![matched(1, later, 0.8, PERSON, true, 4)],
                vec![],
            ),
            &mut ids,
        );

        assert_eq!(report.live()[0].moved_us, Some(us(0.3)));
    }

    #[test]
    fn zone_entry_needs_two_samples() {
        let zone = zone_square(100, 0.4, 0.4, 0.6, 0.6, vec![]);
        let zone_id = zone.id;
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![zone]);
        let mut ids = id_source();

        // bottom-centre = (0.5, 0.5) inside; (0.15, 0.5) outside.
        let inside = rect(0.45, 0.3, 0.1, 0.2);
        let outside = rect(0.10, 0.3, 0.1, 0.2);

        // Held first sighting.
        report.step(
            &update(
                us(0.0),
                vec![matched(1, outside, 0.8, PERSON, true, 1)],
                vec![],
            ),
            &mut ids,
        );
        // Sent sample 1: inside (streak 1).
        report.step(
            &update(
                us(0.1),
                vec![matched(1, inside, 0.8, PERSON, true, 2)],
                vec![],
            ),
            &mut ids,
        );
        assert!(report.live()[0].zones.is_empty());
        // Sent sample 2: outside (streak reset to 0).
        report.step(
            &update(
                us(0.2),
                vec![matched(1, outside, 0.8, PERSON, true, 3)],
                vec![],
            ),
            &mut ids,
        );
        assert!(report.live()[0].zones.is_empty());
        // Sent sample 3: inside (streak 1).
        report.step(
            &update(
                us(0.3),
                vec![matched(1, inside, 0.8, PERSON, true, 4)],
                vec![],
            ),
            &mut ids,
        );
        assert!(report.live()[0].zones.is_empty());
        // Sent sample 4: inside (streak 2 -> entered!).
        let out4 = report.step(
            &update(
                us(0.4),
                vec![matched(1, inside, 0.8, PERSON, true, 5)],
                vec![],
            ),
            &mut ids,
        );
        assert_eq!(report.live()[0].zones, vec![(zone_id, us(0.4))]);
        assert!(matches!(
            out4.lifecycle.as_slice(),
            [Lifecycle::Changed(s)] if s.zones == vec![(zone_id, us(0.4))]
        ));

        // Sent sample 5: outside -> zone entry is never removed.
        let out5 = report.step(
            &update(
                us(0.5),
                vec![matched(1, outside, 0.8, PERSON, true, 6)],
                vec![],
            ),
            &mut ids,
        );
        assert_eq!(report.live()[0].zones, vec![(zone_id, us(0.4))]);
        assert!(out5.lifecycle.is_empty());
    }

    #[test]
    fn zone_classes_filter() {
        let zone = zone_square(100, 0.4, 0.4, 0.6, 0.6, vec![VEHICLE]);
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![zone]);
        let mut ids = id_source();
        let inside = rect(0.45, 0.3, 0.1, 0.2);

        report.step(
            &update(
                us(0.0),
                vec![matched(1, inside, 0.8, PERSON, true, 1)],
                vec![],
            ),
            &mut ids,
        );
        for i in 1..=5_u32 {
            report.step(
                &update(
                    us(0.1 * f64::from(i)),
                    vec![matched(1, inside, 0.8, PERSON, true, 1 + i)],
                    vec![],
                ),
                &mut ids,
            );
        }
        assert!(report.live()[0].zones.is_empty());
    }

    #[test]
    fn a_zone_for_vehicles_or_for_people_labels_riders() {
        let inside = rect(0.45, 0.3, 0.1, 0.2);
        let labelled = |zone_class: ClassCode, class: ClassCode| {
            let zone = zone_square(100, 0.4, 0.4, 0.6, 0.6, vec![zone_class]);
            let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![zone]);
            let mut ids = id_source();
            for i in 0..=5_u32 {
                report.step(
                    &update(
                        us(0.1 * f64::from(i)),
                        vec![matched(1, inside, 0.8, class, true, 1 + i)],
                        vec![],
                    ),
                    &mut ids,
                );
            }
            !report.live()[0].zones.is_empty()
        };
        for rider in [CYCLIST, MOTORCYCLIST] {
            assert!(labelled(VEHICLE, rider), "vehicles, {rider}");
            assert!(labelled(PERSON, rider), "people, {rider}");
            assert!(!labelled(ANIMAL, rider), "animals, {rider}");
        }
        assert!(labelled(VEHICLE, 201));
        assert!(!labelled(PERSON, 202));
        assert!(!labelled(VEHICLE, PERSON));
    }

    #[test]
    fn stationary_storage_decimates() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let b = rect(0.4, 0.4, 0.1, 0.2);

        // Start, confirm, and reach stationary at 30.1 s.
        report.step(
            &update(us(0.0), vec![matched(1, b, 0.8, PERSON, true, 1)], vec![]),
            &mut ids,
        );
        report.step(
            &update(us(0.1), vec![matched(1, b, 0.8, PERSON, true, 2)], vec![]),
            &mut ids,
        );
        report.step(
            &update(us(0.2), vec![matched(1, b, 0.8, PERSON, true, 3)], vec![]),
            &mut ids,
        );
        report.step(
            &update(us(30.1), vec![matched(1, b, 0.8, PERSON, true, 4)], vec![]),
            &mut ids,
        );
        assert_eq!(report.live()[0].stationary_since_us, Some(us(0.1)));

        // Sample every 0.1 s for 10 s (100 samples) with no movement.
        let mut ops_count = 0_usize;
        let mut stored_count = 0_usize;
        for i in 1..=100_u32 {
            let t = us(30.1) + i64::from(i) * 100_000;
            let out = report.step(
                &update(t, vec![matched(1, b, 0.8, PERSON, true, 4 + i)], vec![]),
                &mut ids,
            );
            ops_count += out.ops.len();
            stored_count += out.stored.len();
        }
        assert_eq!(ops_count, 100);
        assert_eq!(stored_count, 2);
    }

    #[test]
    fn end_all_ends_sent_tracks() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let b1 = rect(0.1, 0.4, 0.1, 0.2);
        let b2 = rect(0.6, 0.4, 0.1, 0.2);

        report.step(
            &update(
                us(0.0),
                vec![
                    matched(1, b1, 0.8, PERSON, true, 1),
                    matched(2, b2, 0.8, PERSON, true, 1),
                ],
                vec![],
            ),
            &mut ids,
        );
        report.step(
            &update(
                us(0.1),
                vec![
                    matched(1, b1, 0.8, PERSON, true, 2),
                    matched(2, b2, 0.8, PERSON, true, 2),
                ],
                vec![],
            ),
            &mut ids,
        );
        assert_eq!(report.live().len(), 2);

        let out = report.end_all(us(5.0), EndReason::Stalled);
        let id1 = Uuid::from_u128(1);
        let id2 = Uuid::from_u128(2);
        assert_eq!(out.sample_us, us(5.0));
        assert_eq!(out.ops, vec![Op::End { id: id1 }, Op::End { id: id2 }]);
        assert_eq!(out.lifecycle.len(), 2);
        for (ev, expected_id) in out.lifecycle.iter().zip([id1, id2]) {
            match ev {
                Lifecycle::Ended(st) => {
                    assert_eq!(st.id, expected_id);
                    assert_eq!(st.end, Some(EndReason::Stalled));
                }
                other => panic!("expected Ended, got {other:?}"),
            }
        }
        assert!(report.live().is_empty());
    }

    #[test]
    fn ids_drawn_once_per_sent_track() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let calls = std::cell::Cell::new(0_u32);
        let mut ids = || {
            let next = calls.get() + 1;
            calls.set(next);
            Uuid::from_u128(u128::from(next))
        };
        let b1 = rect(0.1, 0.4, 0.1, 0.2);
        let b2 = rect(0.4, 0.4, 0.1, 0.2);
        let b3 = rect(0.7, 0.4, 0.1, 0.2);

        // Three tracks start at hits 1.
        report.step(
            &update(
                us(0.0),
                vec![
                    matched(1, b1, 0.8, PERSON, true, 1),
                    matched(2, b2, 0.8, PERSON, true, 1),
                    matched(3, b3, 0.8, PERSON, true, 1),
                ],
                vec![],
            ),
            &mut ids,
        );
        assert_eq!(calls.get(), 0);

        // Only tracks 1 and 2 reach hits 2.
        report.step(
            &update(
                us(0.1),
                vec![
                    matched(1, b1, 0.8, PERSON, true, 2),
                    matched(2, b2, 0.8, PERSON, true, 2),
                ],
                vec![],
            ),
            &mut ids,
        );
        assert_eq!(calls.get(), 2);

        // Further matches on tracks 1 and 2 do not draw new IDs; track 3 ends unsent.
        report.step(
            &update(
                us(0.2),
                vec![
                    matched(1, b1, 0.8, PERSON, true, 3),
                    matched(2, b2, 0.8, PERSON, true, 3),
                ],
                vec![(TrackKey(3), EndCause::Expired)],
            ),
            &mut ids,
        );
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn end_reason_strings_and_cause_conversions() {
        assert_eq!(EndReason::Lost.as_str(), "lost");
        assert_eq!(EndReason::Expired.as_str(), "expired");
        assert_eq!(EndReason::SourceReset.as_str(), "source_reset");
        assert_eq!(EndReason::Stalled.as_str(), "stalled");
        assert_eq!(EndReason::SettingsChanged.as_str(), "settings_changed");
        assert_eq!(EndReason::AnalysisFailed.as_str(), "analysis_failed");
        assert_eq!(EndReason::ServerRestart.as_str(), "server_restart");

        assert_eq!(EndReason::from(EndCause::Lost), EndReason::Lost);
        assert_eq!(EndReason::from(EndCause::Expired), EndReason::Expired);
        assert_eq!(EndReason::from(EndCause::Reset), EndReason::SourceReset);
    }

    #[test]
    fn class_tie_goes_to_earlier_and_higher_second_wins() {
        let b = rect(0.4, 0.4, 0.1, 0.2);

        // Exact tie -> earlier sighting wins.
        let mut r_tie = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids_tie = id_source();
        r_tie.step(
            &update(us(0.0), vec![matched(1, b, 0.6, 201, true, 1)], vec![]),
            &mut ids_tie,
        );
        r_tie.step(
            &update(us(0.1), vec![matched(1, b, 0.6, 205, true, 2)], vec![]),
            &mut ids_tie,
        );
        assert_eq!(r_tie.live()[0].class, 201);

        // Strictly higher second confidence -> second sighting wins, held conf excluded from max_confidence.
        let mut r_second = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids_second = id_source();
        r_second.step(
            &update(us(0.0), vec![matched(1, b, 0.5, 201, true, 1)], vec![]),
            &mut ids_second,
        );
        r_second.step(
            &update(us(0.1), vec![matched(1, b, 0.7, 205, true, 2)], vec![]),
            &mut ids_second,
        );
        assert_eq!(r_second.live()[0].class, 205);
        assert_eq!(r_second.live()[0].max_confidence, 0.7);
    }

    #[test]
    fn lifecycle_priority_collapses_confirmation_with_changes() {
        let zone = zone_square(10, 0.4, 0.4, 0.6, 0.6, vec![]);
        let zone_id = zone.id;
        let mut report = Report::new(edge_rule_only(), ASPECT_16_9, vec![zone]);
        let mut ids = id_source();

        let b1 = rect(0.45, 0.3, 0.1, 0.2);
        // Right edge moves 0.06 > 0.05 while bottom-centre stays inside (0.4..0.6, 0.4..0.6).
        let b2 = rect(0.45, 0.3, 0.16, 0.2);

        report.step(
            &update(us(0.0), vec![matched(1, b1, 0.8, PERSON, true, 1)], vec![]),
            &mut ids,
        );
        // Sent sample 1 inside zone (streak 1).
        report.step(
            &update(us(0.1), vec![matched(1, b1, 0.8, PERSON, true, 2)], vec![]),
            &mut ids,
        );
        // Sent sample 2 confirms AND sets moved_us AND enters zone -> only Confirmed emitted.
        let out = report.step(
            &update(us(0.2), vec![matched(1, b2, 0.8, PERSON, true, 3)], vec![]),
            &mut ids,
        );
        assert_eq!(out.lifecycle.len(), 1);
        match &out.lifecycle[0] {
            Lifecycle::Confirmed(st) => {
                assert_eq!(st.confirmed_us, Some(us(0.2)));
                assert_eq!(st.moved_us, Some(us(0.2)));
                assert_eq!(st.zones, vec![(zone_id, us(0.2))]);
            }
            other => panic!("expected Confirmed, got {other:?}"),
        }
    }

    #[test]
    fn ops_and_live_are_ordered_by_id_with_measured_before_end() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        // Deliberately hand out IDs in descending order: 30, 10, 20.
        let mut pool = [
            Uuid::from_u128(30),
            Uuid::from_u128(10),
            Uuid::from_u128(20),
        ]
        .into_iter();
        let mut ids = || pool.next().unwrap();
        let b = rect(0.3, 0.3, 0.1, 0.2);

        report.step(
            &update(
                us(0.0),
                vec![
                    matched(1, b, 0.8, PERSON, true, 1),
                    matched(2, b, 0.8, PERSON, true, 1),
                    matched(3, b, 0.8, PERSON, true, 1),
                ],
                vec![],
            ),
            &mut ids,
        );
        report.step(
            &update(
                us(0.1),
                vec![
                    matched(1, b, 0.8, PERSON, true, 2),
                    matched(2, b, 0.8, PERSON, true, 2),
                    matched(3, b, 0.8, PERSON, true, 2),
                ],
                vec![],
            ),
            &mut ids,
        );

        let live_ids: Vec<Uuid> = report.live().into_iter().map(|s| s.id).collect();
        assert_eq!(
            live_ids,
            vec![
                Uuid::from_u128(10),
                Uuid::from_u128(20),
                Uuid::from_u128(30)
            ]
        );

        // Key 1 (id 30) and Key 3 (id 20) end; Key 2 (id 10) is measured.
        let out = report.step(
            &update(
                us(0.2),
                vec![matched(2, b, 0.8, PERSON, true, 3)],
                vec![
                    (TrackKey(1), EndCause::Expired),
                    (TrackKey(3), EndCause::Lost),
                ],
            ),
            &mut ids,
        );
        assert_eq!(
            out.ops,
            vec![
                Op::Measured {
                    id: Uuid::from_u128(10),
                    class: PERSON,
                    rect: b,
                    confidence: 0.8,
                },
                Op::End {
                    id: Uuid::from_u128(20),
                },
                Op::End {
                    id: Uuid::from_u128(30),
                },
            ]
        );
    }

    #[test]
    fn stationary_end_flushes_decimated_last_sample_only_when_unstored() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let b = rect(0.4, 0.4, 0.1, 0.2);

        // Track 1 and Track 2 both reach stationary at 30.1 s (stored because >= 5 s since 0.2 s).
        report.step(
            &update(
                us(0.0),
                vec![
                    matched(1, b, 0.8, PERSON, true, 1),
                    matched(2, b, 0.8, PERSON, true, 1),
                ],
                vec![],
            ),
            &mut ids,
        );
        report.step(
            &update(
                us(0.1),
                vec![
                    matched(1, b, 0.8, PERSON, true, 2),
                    matched(2, b, 0.8, PERSON, true, 2),
                ],
                vec![],
            ),
            &mut ids,
        );
        report.step(
            &update(
                us(0.2),
                vec![
                    matched(1, b, 0.8, PERSON, true, 3),
                    matched(2, b, 0.8, PERSON, true, 3),
                ],
                vec![],
            ),
            &mut ids,
        );
        let at_30 = report.step(
            &update(
                us(30.1),
                vec![
                    matched(1, b, 0.8, PERSON, true, 4),
                    matched(2, b, 0.8, PERSON, true, 4),
                ],
                vec![],
            ),
            &mut ids,
        );
        assert_eq!(at_30.stored.len(), 2);

        // At 31.1 s, only Track 1 gets a decimated sample; Track 2's last sample (30.1 s) was already stored.
        let at_31 = report.step(
            &update(us(31.1), vec![matched(1, b, 0.77, PERSON, true, 5)], vec![]),
            &mut ids,
        );
        assert!(at_31.stored.is_empty());

        // Track 1 ends via step -> flushes 31.1 s sample.
        let end1 = report.step(
            &update(us(32.0), vec![], vec![(TrackKey(1), EndCause::Lost)]),
            &mut ids,
        );
        assert_eq!(
            end1.stored,
            vec![(
                Uuid::from_u128(1),
                Sample {
                    at_us: us(31.1),
                    rect: b,
                    confidence: 0.77,
                    measured: true,
                    still: true,
                }
            )]
        );

        // Track 2 gets a decimated sample at 32.1 s, then ends via end_all -> flushes 32.1 s sample.
        let at_32 = report.step(
            &update(us(32.1), vec![matched(2, b, 0.66, PERSON, true, 5)], vec![]),
            &mut ids,
        );
        assert!(at_32.stored.is_empty());
        let end2 = report.end_all(us(33.0), EndReason::ServerRestart);
        assert_eq!(
            end2.stored,
            vec![(
                Uuid::from_u128(2),
                Sample {
                    at_us: us(32.1),
                    rect: b,
                    confidence: 0.66,
                    measured: true,
                    still: true,
                }
            )]
        );
    }

    #[test]
    fn stationary_storage_stores_when_coordinate_delta_exceeded() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let b = rect(0.4, 0.4, 0.1, 0.2);

        report.step(
            &update(us(0.0), vec![matched(1, b, 0.8, PERSON, true, 1)], vec![]),
            &mut ids,
        );
        report.step(
            &update(us(0.1), vec![matched(1, b, 0.8, PERSON, true, 2)], vec![]),
            &mut ids,
        );
        report.step(
            &update(us(0.2), vec![matched(1, b, 0.8, PERSON, true, 3)], vec![]),
            &mut ids,
        );
        report.step(
            &update(us(30.1), vec![matched(1, b, 0.8, PERSON, true, 4)], vec![]),
            &mut ids,
        );

        // Tiny move (0.003 <= 0.005) -> decimated.
        let small = rect(0.403, 0.4, 0.1, 0.2);
        let out_small = report.step(
            &update(
                us(31.1),
                vec![matched(1, small, 0.8, PERSON, true, 5)],
                vec![],
            ),
            &mut ids,
        );
        assert!(out_small.stored.is_empty());

        // Move of 0.006 (> 0.005 delta, still within 0.02 stationary_radius) -> stored!
        let bigger = rect(0.406, 0.4, 0.1, 0.2);
        let out_big = report.step(
            &update(
                us(32.1),
                vec![matched(1, bigger, 0.8, PERSON, true, 6)],
                vec![],
            ),
            &mut ids,
        );
        assert_eq!(out_big.stored.len(), 1);
        assert_eq!(report.live()[0].stationary_since_us, Some(us(0.1)));
    }

    #[test]
    fn vertical_movement_and_stationary_respect_aspect_and_current_border() {
        let mut report = Report::new(edge_rule_only(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        // w = 0.2, h = 0.1 -> h / (16/9) = 0.05625, threshold = 0.5 * 0.05625 = 0.028125.
        let b1 = rect(0.4, 0.4, 0.2, 0.1);
        report.step(
            &update(us(0.0), vec![matched(1, b1, 0.8, PERSON, true, 1)], vec![]),
            &mut ids,
        );
        report.step(
            &update(us(0.1), vec![matched(1, b1, 0.8, PERSON, true, 2)], vec![]),
            &mut ids,
        );
        report.step(
            &update(us(0.2), vec![matched(1, b1, 0.8, PERSON, true, 3)], vec![]),
            &mut ids,
        );

        // Bottom edge moves 0.04 -> scaled 0.0225 <= 0.028125 -> NOT moved.
        report.step(
            &update(
                us(0.3),
                vec![matched(1, rect(0.4, 0.4, 0.2, 0.14), 0.8, PERSON, true, 4)],
                vec![],
            ),
            &mut ids,
        );
        assert_eq!(report.live()[0].moved_us, None);

        // Bottom edge moves 0.06 -> scaled 0.03375 > 0.028125 -> moved!
        report.step(
            &update(
                us(0.4),
                vec![matched(1, rect(0.4, 0.4, 0.2, 0.16), 0.8, PERSON, true, 5)],
                vec![],
            ),
            &mut ids,
        );
        assert_eq!(report.live()[0].moved_us, Some(us(0.4)));

        // Current box touching right border ignores right edge movement.
        let mut r2 = Report::new(edge_rule_only(), ASPECT_16_9, vec![]);
        let mut ids2 = id_source();
        let start_box = rect(0.6, 0.4, 0.2, 0.4); // w = 0.2, h/aspect = 0.225 -> thresh = 0.1
        r2.step(
            &update(
                us(0.0),
                vec![matched(1, start_box, 0.8, PERSON, true, 1)],
                vec![],
            ),
            &mut ids2,
        );
        r2.step(
            &update(
                us(0.1),
                vec![matched(1, start_box, 0.8, PERSON, true, 2)],
                vec![],
            ),
            &mut ids2,
        );
        // Right edge jumps from 0.80 to 0.998: 0.198 is above the threshold of 0.1, but the edge is within
        // the 0.005 border in the current box, so it is ignored.
        r2.step(
            &update(
                us(0.2),
                vec![matched(1, rect(0.6, 0.4, 0.398, 0.4), 0.8, PERSON, true, 3)],
                vec![],
            ),
            &mut ids2,
        );
        assert_eq!(r2.live()[0].moved_us, None);

        // Vertical stationary radius with 16/9: dy = 0.025 -> 0.0140625 <= 0.02 stays stationary; dy = 0.04 -> 0.0225 > 0.02 clears.
        let mut r3 = Report::new(edge_rule_only(), ASPECT_16_9, vec![]);
        let mut ids3 = id_source();
        let s = rect(0.4, 0.4, 0.1, 0.1);
        r3.step(
            &update(us(0.0), vec![matched(1, s, 0.8, PERSON, true, 1)], vec![]),
            &mut ids3,
        );
        r3.step(
            &update(us(0.1), vec![matched(1, s, 0.8, PERSON, true, 2)], vec![]),
            &mut ids3,
        );
        r3.step(
            &update(
                us(30.1),
                vec![matched(1, rect(0.4, 0.425, 0.1, 0.1), 0.8, PERSON, true, 3)],
                vec![],
            ),
            &mut ids3,
        );
        assert_eq!(r3.live()[0].stationary_since_us, Some(us(0.1)));
        r3.step(
            &update(
                us(31.1),
                vec![matched(1, rect(0.4, 0.44, 0.1, 0.1), 0.8, PERSON, true, 4)],
                vec![],
            ),
            &mut ids3,
        );
        assert_eq!(r3.live()[0].stationary_since_us, None);
    }

    #[test]
    fn set_zones_preserves_entries_and_unchanged_streaks_and_matches_subclasses() {
        let z_a = zone_square(1, 0.4, 0.4, 0.6, 0.6, vec![3]); // ANIMAL parent matches 302
        let z_b = zone_square(2, 0.4, 0.4, 0.6, 0.6, vec![]);
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![z_a.clone()]);
        let mut ids = id_source();
        let inside = rect(0.45, 0.3, 0.1, 0.2);

        // Held sighting inside does not count toward streak.
        report.step(
            &update(us(0.0), vec![matched(1, inside, 0.8, 302, true, 1)], vec![]),
            &mut ids,
        );
        // Sent sample 1 inside -> streak for z_a becomes 1.
        report.step(
            &update(us(0.1), vec![matched(1, inside, 0.8, 302, true, 2)], vec![]),
            &mut ids,
        );
        assert!(report.live()[0].zones.is_empty());

        // Add z_b while keeping z_a unchanged -> z_a keeps streak 1, z_b starts at 0.
        report.set_zones(vec![z_a.clone(), z_b.clone()]);
        report.step(
            &update(us(0.2), vec![matched(1, inside, 0.8, 302, true, 3)], vec![]),
            &mut ids,
        );
        assert_eq!(report.live()[0].zones, vec![(z_a.id, us(0.2))]);

        // Replace z_b with a modified polygon (same id) -> z_b streak resets to 0; z_a entry remains even when z_a is removed.
        let z_b_mod = zone_square(2, 0.35, 0.35, 0.65, 0.65, vec![]);
        report.set_zones(vec![z_b_mod]);
        report.step(
            &update(us(0.3), vec![matched(1, inside, 0.8, 302, true, 4)], vec![]),
            &mut ids,
        );
        // Only 1 sample inside modified z_b so far.
        assert_eq!(report.live()[0].zones, vec![(z_a.id, us(0.2))]);
        report.step(
            &update(us(0.4), vec![matched(1, inside, 0.8, 302, true, 5)], vec![]),
            &mut ids,
        );
        assert_eq!(
            report.live()[0].zones,
            vec![(z_a.id, us(0.2)), (z_b.id, us(0.4))]
        );
    }

    // ---- Still objects: parts and wholes, taking over a still period, weak jumps. ----

    /// The parked truck on Driveway: its whole box and the two parts the detector reports in turn.
    const TRUCK: (f32, f32, f32, f32) = (0.716, 0.11, 0.107, 0.096);
    const TRUCK_RIGHT: (f32, f32, f32, f32) = (0.776, 0.11, 0.046, 0.096);
    const TRUCK_LEFT: (f32, f32, f32, f32) = (0.717, 0.11, 0.06, 0.096);

    fn r4((x, y, w, h): (f32, f32, f32, f32)) -> Rect {
        rect(x, y, w, h)
    }

    /// One tracker key's samples: each is (seconds, box, strong). Hits count every sample from 1, as the tracker's do.
    fn drive(
        report: &mut Report,
        ids: &mut dyn FnMut() -> Uuid,
        key: u64,
        class: ClassCode,
        samples: &[(f64, Rect, bool)],
    ) -> Vec<Lifecycle> {
        let mut events = Vec::new();
        for (i, &(t, r, strong)) in samples.iter().enumerate() {
            let conf = if strong { 0.8 } else { 0.2 };
            let out = report.step(
                &update(
                    us(t),
                    vec![matched(key, r, conf, class, strong, i as u32 + 1)],
                    vec![],
                ),
                ids,
            );
            events.extend(out.lifecycle);
        }
        events
    }

    fn lose(report: &mut Report, ids: &mut dyn FnMut() -> Uuid, key: u64, t: f64) {
        report.step(
            &update(us(t), vec![], vec![(TrackKey(key), EndCause::Lost)]),
            ids,
        );
    }

    /// The truck at 1 s steps from `from` to `to` seconds, its box cycling whole, left part, right part.
    fn flipping_truck(from: f64, to: f64, first: Rect) -> Vec<(f64, Rect, bool)> {
        let cycle = [r4(TRUCK), r4(TRUCK_LEFT), r4(TRUCK_RIGHT)];
        let mut samples = vec![
            (from, first, true),
            (from + 0.1, first, true),
            (from + 0.2, first, true),
        ];
        let mut t = from + 1.0;
        let mut i = 0;
        while t <= to {
            samples.push((t, cycle[i % 3], true));
            t += 1.0;
            i += 1;
        }
        samples
    }

    #[test]
    fn part_and_whole_flips_stay_stationary() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let samples = flipping_truck(0.0, 40.0, r4(TRUCK_RIGHT));
        drive(&mut report, &mut ids, 1, VEHICLE, &samples);
        let state = report.live()[0].clone();
        assert_eq!(state.moved_us, None);
        // Still from its first sent sample: the right part, then the whole it belongs to, then parts of that whole.
        assert_eq!(state.stationary_since_us, Some(us(0.1)));

        // Under the plain edge rule the same truck moves at its first whole and is never still for 30 s.
        let mut old = Report::new(edge_rule_only(), ASPECT_16_9, vec![]);
        drive(&mut old, &mut ids, 1, VEHICLE, &samples);
        assert_eq!(old.live()[0].moved_us, Some(us(1.0)));
        assert_eq!(old.live()[0].stationary_since_us, None);
    }

    #[test]
    fn a_second_growth_moves_the_track() {
        // A box that grows to a whole once is the detector finding all of the object; growing again is movement (a
        // door opening, a person standing up), judged by the edge rule against the first whole.
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let part = rect(0.40, 0.4, 0.05, 0.1);
        let whole = rect(0.40, 0.4, 0.08, 0.1);
        let larger = rect(0.40, 0.4, 0.14, 0.1);
        let samples = [
            (0.0, part, true),
            (0.1, part, true),
            (0.2, part, true),
            (0.3, whole, true),
            (0.4, part, true),
            (0.5, larger, true),
        ];
        drive(&mut report, &mut ids, 1, PERSON, &samples);
        assert_eq!(report.live()[0].moved_us, Some(us(0.5)));
        assert_eq!(report.live()[0].stationary_since_us, None);
    }

    #[test]
    fn a_slow_mover_whose_box_size_jitters_still_moves_on_time() {
        // A person creeping right at 0.0013 of the width every 0.1 s, the box one picture column wider every other run.
        // The origin is the first sent box (at 0.1 s, 0.0875 wide) and stays put: the left edge passes 0.5 x 0.0875 =
        // 0.04375 at the 34th step from it, as with the edge rule alone.
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let samples: Vec<(f64, Rect, bool)> = (0..=40)
            .map(|i| {
                let w = if i % 2 == 0 { 0.08 } else { 0.0875 };
                (
                    f64::from(i) * 0.1,
                    rect(0.1 + 0.0013 * i as f32, 0.4, w, 0.3),
                    true,
                )
            })
            .collect();
        drive(&mut report, &mut ids, 1, PERSON, &samples);
        assert_eq!(report.live()[0].moved_us, Some(us(3.5)));
        let mut old = Report::new(edge_rule_only(), ASPECT_16_9, vec![]);
        drive(&mut old, &mut ids, 1, PERSON, &samples);
        assert_eq!(old.live()[0].moved_us, Some(us(3.5)));
    }

    #[test]
    fn a_car_that_drives_in_and_parks_moves_then_becomes_stationary() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        // In from the left at 0.03 of the width every 0.1 s, at x 0.5 from 1 s and parked there for 40 s.
        let mut samples = Vec::new();
        for i in 0..=10 {
            let t = f64::from(i) * 0.1;
            samples.push((t, rect(0.2 + 0.03 * i as f32, 0.4, 0.1, 0.08), true));
        }
        for i in 1..=40 {
            samples.push((2.0 + f64::from(i), rect(0.5, 0.4, 0.1, 0.08), true));
        }
        let events = drive(&mut report, &mut ids, 1, VEHICLE, &samples);
        let state = report.live()[0].clone();
        // Half the shorter side is 0.5 x 0.08 / (16/9) = 0.0225: the left edge passes it at the first step from the
        // first sent box at 0.1 s.
        assert_eq!(state.moved_us, Some(us(0.2)));
        assert_eq!(state.stationary_since_us, Some(us(1.0)));
        let set_at = events.iter().find_map(|e| match e {
            Lifecycle::Changed(s) if s.stationary_since_us.is_some() => Some(s.last_us),
            _ => None,
        });
        assert_eq!(set_at, Some(us(31.0)));
    }

    /// Today's rules with every tracker track its own sent track: a re-found parked vehicle is a new track that takes
    /// over the still period of the one before (what happens anyway once `refind_us` has passed).
    fn periods_only() -> ReportSettings {
        ReportSettings {
            refind_us: 0,
            ..one_box_leaves()
        }
    }

    #[test]
    fn a_refound_parked_vehicle_takes_over_its_still_period() {
        let mut report = Report::new(periods_only(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        drive(
            &mut report,
            &mut ids,
            1,
            VEHICLE,
            &flipping_truck(0.0, 40.0, r4(TRUCK)),
        );
        lose(&mut report, &mut ids, 1, 41.0);
        assert!(report.live().is_empty());

        // Found again 4 s later on a part of its box: still from the first track's anchor, and never moved.
        let events = drive(
            &mut report,
            &mut ids,
            2,
            VEHICLE,
            &flipping_truck(44.0, 80.0, r4(TRUCK_LEFT)),
        );
        let confirmed = events.iter().find_map(|e| match e {
            Lifecycle::Confirmed(s) => Some(s.clone()),
            _ => None,
        });
        let confirmed = confirmed.unwrap();
        assert_eq!(confirmed.stationary_since_us, Some(us(0.1)));
        assert_eq!(confirmed.moved_us, None);
        let state = report.live()[0].clone();
        assert_eq!(state.moved_us, None);
        assert_eq!(state.stationary_since_us, Some(us(0.1)));
    }

    #[test]
    fn a_still_period_is_kept_only_for_its_class_and_for_remember_us() {
        let settings = periods_only();
        for (class, gap_s, kept) in [
            (VEHICLE, 59.0, true),
            (VEHICLE, 61.0, false),
            (PERSON, 4.0, false),
        ] {
            let mut report = Report::new(settings, ASPECT_16_9, vec![]);
            let mut ids = id_source();
            drive(
                &mut report,
                &mut ids,
                1,
                VEHICLE,
                &flipping_truck(0.0, 40.0, r4(TRUCK)),
            );
            lose(&mut report, &mut ids, 1, 41.0);
            let start = 40.0 + gap_s;
            let first = r4(TRUCK);
            drive(
                &mut report,
                &mut ids,
                2,
                class,
                &[
                    (start, first, true),
                    (start + 0.1, first, true),
                    (start + 0.2, first, true),
                ],
            );
            let since = report.live()[0].stationary_since_us;
            assert_eq!(since.is_some(), kept, "class {class} after {gap_s} s");
        }

        // end_all forgets every kept period: after a restart the same car is a new still period.
        let mut report = Report::new(settings, ASPECT_16_9, vec![]);
        let mut ids = id_source();
        drive(
            &mut report,
            &mut ids,
            1,
            VEHICLE,
            &flipping_truck(0.0, 40.0, r4(TRUCK)),
        );
        report.end_all(us(41.0), EndReason::ServerRestart);
        let first = r4(TRUCK);
        drive(
            &mut report,
            &mut ids,
            2,
            VEHICLE,
            &[
                (42.0, first, true),
                (42.1, first, true),
                (42.2, first, true),
            ],
        );
        assert_eq!(report.live()[0].stationary_since_us, None);
    }

    #[test]
    fn a_refound_parked_car_that_drives_off_is_moved_promptly() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        drive(
            &mut report,
            &mut ids,
            1,
            VEHICLE,
            &flipping_truck(0.0, 40.0, r4(TRUCK)),
        );
        lose(&mut report, &mut ids, 1, 41.0);
        let mut samples = flipping_truck(43.0, 60.0, r4(TRUCK_RIGHT));
        // Drives off to the left at 0.01 of the width every 0.1 s.
        for i in 1..=10 {
            let (x, y, w, h) = TRUCK;
            samples.push((
                60.0 + 0.1 * f64::from(i),
                rect(x - 0.01 * i as f32, y, w, h),
                true,
            ));
        }
        let events = drive(&mut report, &mut ids, 2, VEHICLE, &samples);
        let state = report.live()[0].clone();
        // Half the shorter side of the whole is 0.5 x 0.096 / (16/9) = 0.027: the left edge is past it at 0.03.
        assert_eq!(state.moved_us, Some(us(60.3)));
        assert_eq!(state.stationary_since_us, None);
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Lifecycle::Changed(s) if s.moved_us == Some(us(60.3))))
        );
    }

    #[test]
    fn a_passing_car_beside_a_parked_one_still_moves() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        drive(
            &mut report,
            &mut ids,
            1,
            VEHICLE,
            &flipping_truck(0.0, 40.0, r4(TRUCK)),
        );
        // A car passing along the street below the truck, right to left, while the truck is parked.
        let mut samples = Vec::new();
        for i in 0..=20 {
            samples.push((
                40.1 + 0.1 * f64::from(i),
                rect(0.9 - 0.03 * i as f32, 0.25, 0.09, 0.07),
                true,
            ));
        }
        let mut events = Vec::new();
        for (i, &(t, r, _)) in samples.iter().enumerate() {
            let out = report.step(
                &update(
                    us(t),
                    vec![
                        matched(1, r4(TRUCK), 0.8, VEHICLE, true, 50 + i as u32),
                        matched(2, r, 0.8, VEHICLE, true, i as u32 + 1),
                    ],
                    vec![],
                ),
                &mut ids,
            );
            events.extend(out.lifecycle);
        }
        let passing = report
            .live()
            .into_iter()
            .find(|s| s.moved_us.is_some())
            .cloned();
        let passing = passing.unwrap();
        // Half the shorter side is 0.5 x 0.07 / (16/9) = 0.0197: the first step of 0.03 from the first sent box.
        assert_eq!(passing.moved_us, Some(us(40.3)));
        assert_eq!(passing.stationary_since_us, None);
        assert_eq!(
            report
                .live()
                .iter()
                .filter(|s| s.moved_us.is_some())
                .count(),
            1
        );
    }

    #[test]
    fn the_border_decides_between_a_part_and_an_object_leaving() {
        // Leaving at the right border: both boxes touch it and the width shrinks by more than the still radius, so the
        // smaller box is not a part; its left edge moved 0.05, past 0.5 x 0.1 / (16/9) = 0.028.
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let at_edge = rect(0.9, 0.4, 0.1, 0.1);
        let leaving = rect(0.95, 0.4, 0.05, 0.1);
        let samples = [
            (0.0, at_edge, true),
            (0.1, at_edge, true),
            (0.2, at_edge, true),
            (0.3, leaving, true),
        ];
        drive(&mut report, &mut ids, 1, VEHICLE, &samples);
        assert_eq!(report.live()[0].moved_us, Some(us(0.3)));

        // Reaching the border: the smaller box, which would otherwise be a part (all of it inside, 0.8 of the area),
        // touches a border the larger does not; its left edge moved 0.04.
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let inside = rect(0.88, 0.4, 0.1, 0.1);
        let reached = rect(0.92, 0.4, 0.0799, 0.1);
        let samples = [
            (0.0, inside, true),
            (0.1, inside, true),
            (0.2, inside, true),
            (0.3, reached, true),
        ];
        drive(&mut report, &mut ids, 1, VEHICLE, &samples);
        assert_eq!(report.live()[0].moved_us, Some(us(0.3)));

        // A car the picture cuts off at the left border: its whole touches the border and a part of it does not, so
        // the part is a part and nothing moves (the left car on Garage).
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let whole = rect(0.0, 0.085, 0.148, 0.27);
        let part = rect(0.05, 0.085, 0.098, 0.255);
        let mut samples = vec![(0.0, whole, true), (0.1, whole, true), (0.2, whole, true)];
        for i in 1..=35 {
            samples.push((f64::from(i), if i % 2 == 0 { whole } else { part }, true));
        }
        drive(&mut report, &mut ids, 1, VEHICLE, &samples);
        assert_eq!(report.live()[0].moved_us, None);
        assert_eq!(report.live()[0].stationary_since_us, Some(us(0.1)));
    }

    #[test]
    fn one_weak_jump_does_not_move_a_track_and_two_do() {
        let jump = rect(0.6, 0.07, 0.12, 0.11);
        let base = flipping_truck(0.0, 40.0, r4(TRUCK));
        let back = |from: f64, to: f64| -> Vec<(f64, Rect, bool)> {
            let mut t = from;
            let mut samples = Vec::new();
            while t <= to {
                samples.push((t, r4(TRUCK), true));
                t += 1.0;
            }
            samples
        };

        // At the end of a parked track the tracker's weak pass takes one faint box of something nearby: the track does
        // not move, stays still, and keeps its still box (the truck after it is still the same still period).
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let mut samples = base.clone();
        samples.push((40.5, jump, false));
        drive(&mut report, &mut ids, 1, VEHICLE, &samples);
        assert_eq!(report.live()[0].moved_us, None);
        assert_eq!(report.live()[0].stationary_since_us, Some(us(0.1)));
        drive(&mut report, &mut ids, 1, VEHICLE, &back(41.0, 60.0));
        assert_eq!(report.live()[0].moved_us, None);
        assert_eq!(report.live()[0].stationary_since_us, Some(us(0.1)));

        // Two in a row are movement, from the first of them, and a new still period from it.
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut samples = base.clone();
        samples.push((40.5, jump, false));
        samples.push((40.6, rect(0.58, 0.07, 0.12, 0.11), false));
        drive(&mut report, &mut ids, 1, VEHICLE, &samples);
        assert_eq!(report.live()[0].moved_us, Some(us(40.5)));
        // It only began to count at the second, which is when an event can begin.
        assert_eq!(report.live()[0].counted_us, Some(us(40.6)));
        assert_eq!(report.live()[0].stationary_since_us, None);

        // A weak jump and then a box back on the truck start counting again.
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut samples = base;
        samples.push((40.5, jump, false));
        samples.push((40.6, r4(TRUCK), false));
        samples.push((40.7, jump, false));
        drive(&mut report, &mut ids, 1, VEHICLE, &samples);
        assert_eq!(report.live()[0].moved_us, None);
        assert_eq!(report.live()[0].stationary_since_us, Some(us(0.1)));
    }

    /// Several keys sampled together, strong, at `from`, `from` + 0.1 and + 0.2 s, then every second to `to`; each
    /// key's hits count from `first_hit`.
    fn together(
        report: &mut Report,
        ids: &mut dyn FnMut() -> Uuid,
        from: f64,
        to: f64,
        first_hit: u32,
        boxes: &[(u64, Rect)],
    ) {
        let mut times = vec![from, from + 0.1, from + 0.2];
        let mut t = from + 1.0;
        while t <= to {
            times.push(t);
            t += 1.0;
        }
        for (i, t) in times.into_iter().enumerate() {
            let m = boxes
                .iter()
                .map(|&(key, r)| matched(key, r, 0.8, VEHICLE, true, first_hit + i as u32))
                .collect();
            report.step(&update(us(t), m, vec![]), ids);
        }
    }

    #[test]
    fn time_with_no_track_is_not_stillness() {
        // A 0.1 s sighting that never confirms, 35 s of nothing, then a new arrival in the same place.
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let b = rect(0.40, 0.40, 0.10, 0.08);
        drive(
            &mut report,
            &mut ids,
            1,
            VEHICLE,
            &[(0.0, b, true), (0.1, b, true)],
        );
        report.step(
            &update(us(1.6), vec![], vec![(TrackKey(1), EndCause::Expired)]),
            &mut ids,
        );
        let events = drive(
            &mut report,
            &mut ids,
            2,
            VEHICLE,
            &[(35.9, b, true), (36.0, b, true)],
        );
        assert!(matches!(
            events.as_slice(),
            [Lifecycle::Started(s)] if s.start_us == us(36.0) && s.stationary_since_us.is_none() && s.moved_us.is_none()
        ));
    }

    #[test]
    fn a_departed_cars_still_period_is_not_given_to_the_next_car() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let place = rect(0.40, 0.40, 0.10, 0.08);
        // Car A parks, is lost at 41 s and found again at 43 s.
        together(&mut report, &mut ids, 0.0, 40.0, 1, &[(1, place)]);
        lose(&mut report, &mut ids, 1, 41.0);
        together(&mut report, &mut ids, 43.0, 50.0, 1, &[(2, place)]);
        assert_eq!(report.live()[0].stationary_since_us, Some(us(0.1)));
        // It drives off to the left and is gone at 56 s.
        let mut samples = Vec::new();
        for i in 1..=20 {
            samples.push((
                50.0 + 0.1 * f64::from(i),
                rect(0.40 - 0.015 * i as f32, 0.40, 0.10, 0.08),
                true,
            ));
        }
        drive(&mut report, &mut ids, 2, VEHICLE, &samples);
        assert!(report.live()[0].moved_us.is_some());
        lose(&mut report, &mut ids, 2, 56.0);
        // Car B drives in at 70 s, stands still from 72 s, is lost at 75 s and found again at 77 s.
        let mut samples = Vec::new();
        for i in 0..=20 {
            samples.push((
                70.0 + 0.1 * f64::from(i),
                rect(0.10 + 0.015 * i as f32, 0.40, 0.10, 0.08),
                true,
            ));
        }
        for t in [73.0, 74.0] {
            samples.push((t, place, true));
        }
        drive(&mut report, &mut ids, 3, VEHICLE, &samples);
        lose(&mut report, &mut ids, 3, 75.0);
        together(&mut report, &mut ids, 77.0, 101.0, 1, &[(4, place)]);
        assert_eq!(report.live()[0].stationary_since_us, None);
        together(&mut report, &mut ids, 102.0, 110.0, 30, &[(4, place)]);
        let since = report.live()[0].stationary_since_us.unwrap();
        assert!(since >= us(72.0), "B still from {since}");
    }

    #[test]
    fn taking_over_gives_the_same_answer_on_every_run() {
        // Two live tracks on one object with the same anchor time and different boxes, and a third that starts on both.
        let mut answers = std::collections::HashSet::new();
        for _ in 0..100 {
            let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
            let mut ids = id_source();
            let a = rect(0.40, 0.40, 0.10, 0.20);
            let b = rect(0.41, 0.40, 0.12, 0.20);
            let c = rect(0.41, 0.40, 0.095, 0.20);
            let d = rect(0.46, 0.40, 0.10, 0.20);
            let step =
                |report: &mut Report, ids: &mut dyn FnMut() -> Uuid, t: f64, m: Vec<Matched>| {
                    report.step(&update(us(t), m, vec![]), ids);
                };
            step(
                &mut report,
                &mut ids,
                0.0,
                vec![
                    matched(1, a, 0.8, VEHICLE, true, 1),
                    matched(2, b, 0.8, VEHICLE, true, 1),
                ],
            );
            step(
                &mut report,
                &mut ids,
                0.1,
                vec![
                    matched(1, a, 0.8, VEHICLE, true, 2),
                    matched(2, b, 0.8, VEHICLE, true, 2),
                    matched(3, c, 0.8, VEHICLE, true, 1),
                ],
            );
            step(
                &mut report,
                &mut ids,
                0.2,
                vec![
                    matched(1, a, 0.8, VEHICLE, true, 3),
                    matched(2, b, 0.8, VEHICLE, true, 3),
                    matched(3, c, 0.8, VEHICLE, true, 2),
                ],
            );
            step(
                &mut report,
                &mut ids,
                0.3,
                vec![
                    matched(1, a, 0.8, VEHICLE, true, 4),
                    matched(2, b, 0.8, VEHICLE, true, 4),
                    matched(3, d, 0.8, VEHICLE, true, 3),
                ],
            );
            let third = report.live()[2].clone();
            answers.insert((third.moved_us, third.stationary_since_us));
        }
        assert_eq!(answers.len(), 1, "{answers:?}");
    }

    /// Moves a track from `from` to `to` in `steps` samples 0.1 s apart starting at `t0` + 0.1 s, every coordinate in
    /// a straight line.
    fn glide(t0: f64, from: Rect, to: Rect, steps: u32) -> Vec<(f64, Rect, bool)> {
        (1..=steps)
            .map(|i| {
                let k = i as f32 / steps as f32;
                let lerp = |a: f32, b: f32| a + (b - a) * k;
                let r = rect(
                    lerp(from.x, to.x),
                    lerp(from.y, to.y),
                    lerp(from.w, to.w),
                    lerp(from.h, to.h),
                );
                (t0 + 0.1 * f64::from(i), r, true)
            })
            .collect()
    }

    #[test]
    fn a_car_driving_away_inside_its_own_box_moves() {
        // Straight away from the camera, shrinking inside the box it was parked in.
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let parked = rect(0.40, 0.40, 0.12, 0.10);
        together(&mut report, &mut ids, 0.0, 40.0, 1, &[(1, parked)]);
        drive(
            &mut report,
            &mut ids,
            1,
            VEHICLE,
            &glide(40.0, parked, rect(0.44, 0.375, 0.04, 0.04), 40),
        );
        let state = report.live()[0].clone();
        assert!(state.moved_us.is_some());
        assert_eq!(state.stationary_since_us, None);
    }

    #[test]
    fn a_small_car_crossing_inside_a_parked_vans_box_moves() {
        // Case b: a car drives across the background inside a large parked vehicle's box.
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        together(
            &mut report,
            &mut ids,
            0.0,
            36.0,
            1,
            &[(1, rect(0.30, 0.30, 0.35, 0.30))],
        );
        let first = rect(0.35, 0.40, 0.08, 0.07);
        let mut samples = vec![(36.0, first, true)];
        samples.extend(glide(36.0, first, rect(0.60, 0.40, 0.08, 0.07), 25));
        drive(&mut report, &mut ids, 2, VEHICLE, &samples);
        let car = report.live()[1].clone();
        assert!(car.moved_us.is_some());
        assert_eq!(car.stationary_since_us, None);
    }

    /// A van whose box holds a small parked car's box, sampled at `first` from 40.0 s (sent at 40.1 s) and then
    /// gliding to `to` over 8 samples. Returns the van's state when it was sent and at the end.
    fn van_over_a_parked_car(first: Rect, to: Rect) -> (TrackState, TrackState) {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        together(
            &mut report,
            &mut ids,
            0.0,
            40.0,
            1,
            &[(1, rect(0.45, 0.35, 0.06, 0.05))],
        );
        // The second box is the first sent, one glide step from `first`.
        let mut samples = vec![(40.0, first, true)];
        samples.extend(glide(40.0, first, to, 8));
        let events = drive(&mut report, &mut ids, 2, VEHICLE, &samples);
        let sent = match &events[0] {
            Lifecycle::Started(s) => s.clone(),
            other => panic!("expected Started, got {other:?}"),
        };
        (sent, report.live()[1].clone())
    }

    #[test]
    fn a_van_arriving_over_a_small_parked_car_is_not_still() {
        // At the coordinates seen: the van's first sent box, at x 0.36, holds the car's 13 times over, its
        // centre 0.013 from the car's.
        let (sent, van) =
            van_over_a_parked_car(rect(0.35, 0.30, 0.22, 0.18), rect(0.43, 0.30, 0.22, 0.18));
        assert_eq!(sent.stationary_since_us, None);
        assert!(van.moved_us.is_some());
        assert_eq!(van.stationary_since_us, None);
        // The same van centred on the car.
        let (sent, van) =
            van_over_a_parked_car(rect(0.37, 0.285, 0.22, 0.18), rect(0.45, 0.285, 0.22, 0.18));
        assert_eq!(sent.stationary_since_us, None);
        assert!(van.moved_us.is_some());
        assert_eq!(van.stationary_since_us, None);
    }

    #[test]
    fn a_parked_car_whose_box_jumps_to_four_times_its_area_is_not_still() {
        // Centred on the car and sharing no corner with it, so not its whole: something else, or the car moving.
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        together(
            &mut report,
            &mut ids,
            0.0,
            40.0,
            1,
            &[(1, rect(0.42, 0.42, 0.08, 0.08))],
        );
        together(
            &mut report,
            &mut ids,
            41.0,
            45.0,
            50,
            &[(1, rect(0.38, 0.38, 0.16, 0.16))],
        );
        let state = report.live()[0].clone();
        assert!(state.moved_us.is_some());
        assert_eq!(state.stationary_since_us, None);
    }

    #[test]
    fn a_car_leaving_its_neighbour_after_one_merged_box_moves() {
        // Case d: two cars parked side by side, one box of both once, then the right one drives off to the left.
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let right = rect(0.49, 0.40, 0.08, 0.08);
        together(
            &mut report,
            &mut ids,
            0.0,
            40.0,
            1,
            &[(1, rect(0.40, 0.40, 0.08, 0.08)), (2, right)],
        );
        let mut samples = vec![
            (40.5, rect(0.40, 0.40, 0.17, 0.08), true),
            (41.0, right, true),
        ];
        samples.extend(glide(41.0, right, rect(0.39, 0.40, 0.08, 0.08), 10));
        drive(&mut report, &mut ids, 2, VEHICLE, &samples);
        let car = report.live()[1].clone();
        assert!(car.moved_us.is_some());
        assert_eq!(car.stationary_since_us, None);
    }

    #[test]
    fn a_truck_pulling_out_while_its_box_shrinks_moves() {
        // Case e: the parked truck's box shrinks by about a fifth (a part of it), then the truck pulls out to the left
        // by 0.037, every box still 0.8 inside its whole grown by the still radius.
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        together(&mut report, &mut ids, 0.0, 40.0, 1, &[(1, r4(TRUCK))]);
        let shrunk = rect(0.716, 0.11, 0.090, 0.090);
        let mut samples = vec![(40.0, shrunk, true)];
        samples.extend(glide(40.0, shrunk, rect(0.679, 0.11, 0.090, 0.090), 10));
        drive(&mut report, &mut ids, 1, VEHICLE, &samples);
        let state = report.live()[0].clone();
        assert!(state.moved_us.is_some());
        assert_eq!(state.stationary_since_us, None);
    }

    /// What the report said of each track at each of its sample times (whether `stationary_since_us` was set), and the
    /// still bits of the samples it stored, in order, checked against it (parked replay). After every step the
    /// newest sample stored of each live track says what the report says of it now: a recorded picture's last stored
    /// sample before it tells whether the track was still there.
    #[derive(Default)]
    struct StillBits {
        said: std::collections::HashMap<(Uuid, Us), bool>,
        stored: Vec<(Uuid, bool)>,
        newest: std::collections::HashMap<Uuid, bool>,
    }

    impl StillBits {
        fn step(&mut self, report: &mut Report, ids: &mut dyn FnMut() -> Uuid, u: &TrackerUpdate) {
            let out = report.step(u, ids);
            for state in report.live() {
                if state.last_us == u.at_us {
                    self.said
                        .insert((state.id, u.at_us), state.stationary_since_us.is_some());
                }
            }
            for (id, sample) in &out.stored {
                assert_eq!(
                    Some(&sample.still),
                    self.said.get(&(*id, sample.at_us)),
                    "the still bit of {id}'s sample at {} us",
                    sample.at_us
                );
                self.stored.push((*id, sample.still));
                self.newest.insert(*id, sample.still);
            }
            for state in report.live() {
                assert_eq!(
                    self.newest.get(&state.id),
                    Some(&state.stationary_since_us.is_some()),
                    "{}'s newest stored sample at {} us",
                    state.id,
                    u.at_us
                );
            }
        }

        /// One tracker key's samples, as `drive` takes them.
        fn drive(
            &mut self,
            report: &mut Report,
            ids: &mut dyn FnMut() -> Uuid,
            key: u64,
            class: ClassCode,
            samples: &[(f64, Rect, bool)],
        ) {
            for (i, &(t, r, strong)) in samples.iter().enumerate() {
                let conf = if strong { 0.8 } else { 0.2 };
                let m = matched(key, r, conf, class, strong, i as u32 + 1);
                self.step(report, ids, &update(us(t), vec![m], vec![]));
            }
        }

        /// The still bits of `id`'s stored samples, each run of equal bits once.
        fn runs(&self, id: Uuid) -> Vec<bool> {
            let mut runs: Vec<bool> = Vec::new();
            for &(_, still) in self.stored.iter().filter(|(i, _)| *i == id) {
                if runs.last() != Some(&still) {
                    runs.push(still);
                }
            }
            runs
        }
    }

    /// A box at `r` every second from `from` to `to`, after three a tenth of a second apart (as `flipping_truck`).
    fn parked(from: f64, to: f64, r: Rect) -> Vec<(f64, Rect, bool)> {
        let mut samples = vec![
            (from, r, true),
            (from + 0.1, r, true),
            (from + 0.2, r, true),
        ];
        let mut t = from + 1.0;
        while t <= to {
            samples.push((t, r, true));
            t += 1.0;
        }
        samples
    }

    #[test]
    fn the_still_bit_of_a_stored_sample_follows_the_report() {
        let first = Uuid::from_u128(1);
        // Still for 40 s, moved, still again for 40 s; then lost, its last decimated sample stored at its end.
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let mut bits = StillBits::default();
        let mut samples = parked(0.0, 40.0, rect(0.4, 0.4, 0.1, 0.2));
        samples.extend(
            parked(41.0, 80.5, rect(0.5, 0.4, 0.1, 0.2))
                .into_iter()
                .skip(1),
        );
        bits.drive(&mut report, &mut ids, 1, VEHICLE, &samples);
        bits.step(
            &mut report,
            &mut ids,
            &update(us(81.0), vec![], vec![(TrackKey(1), EndCause::Lost)]),
        );
        assert_eq!(bits.runs(first), [false, true, false, true]);

        // A parked truck whose box shrinks to a part of it and then pulls out: still, then moving.
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let mut bits = StillBits::default();
        let shrunk = rect(0.716, 0.11, 0.090, 0.090);
        let mut samples = parked(0.0, 40.0, r4(TRUCK));
        samples.push((40.5, shrunk, true));
        samples.extend(glide(40.5, shrunk, rect(0.679, 0.11, 0.090, 0.090), 10));
        bits.drive(&mut report, &mut ids, 1, VEHICLE, &samples);
        assert_eq!(bits.runs(first), [false, true, false]);

        // A box that shrinks to half its size about the same centre: still as long as the report says so.
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let mut bits = StillBits::default();
        let mut samples = parked(0.0, 40.0, rect(0.4, 0.4, 0.2, 0.2));
        samples.extend(
            parked(41.0, 50.0, rect(0.45, 0.45, 0.1, 0.1))
                .into_iter()
                .skip(1),
        );
        bits.drive(&mut report, &mut ids, 1, VEHICLE, &samples);
        assert_eq!(bits.runs(first)[..2], [false, true]);

        // A truck whose box alternates between its whole and its parts: still from 30 s on.
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let mut bits = StillBits::default();
        bits.drive(
            &mut report,
            &mut ids,
            1,
            VEHICLE,
            &flipping_truck(0.0, 40.0, r4(TRUCK_RIGHT)),
        );
        assert_eq!(bits.runs(first), [false, true]);

        // Found again after it was lost: the new track takes the still period over, still from its first sample.
        let mut report = Report::new(periods_only(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let mut bits = StillBits::default();
        bits.drive(
            &mut report,
            &mut ids,
            1,
            VEHICLE,
            &flipping_truck(0.0, 40.0, r4(TRUCK)),
        );
        bits.step(
            &mut report,
            &mut ids,
            &update(us(41.0), vec![], vec![(TrackKey(1), EndCause::Lost)]),
        );
        bits.drive(
            &mut report,
            &mut ids,
            2,
            VEHICLE,
            &flipping_truck(44.0, 80.0, r4(TRUCK_LEFT)),
        );
        let second = report.live()[0].id;
        assert_ne!(second, first);
        assert_eq!(bits.runs(first), [false, true]);
        assert_eq!(bits.runs(second), [true]);
    }

    #[test]
    fn a_new_stationary_start_with_the_still_bit_already_set_keeps_the_thinning() {
        // Only the sample at which the still bit goes from clear to set is stored whatever the
        // thinning says. Still from the first sample, a strong box 0.03 over starts a new still period with the bit
        // still set, and is thinned like any still sample within the store delta.
        let settings = ReportSettings {
            stationary_after_us: 0,
            stationary_store_delta: 0.05,
            ..one_box_leaves()
        };
        let mut report = Report::new(settings, ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let mut bits = StillBits::default();
        let mut starts = Vec::new();
        let steps = [
            (0.0, 0.40),
            (0.1, 0.40),
            (0.2, 0.40),
            (0.3, 0.43),
            (0.4, 0.43),
        ];
        for (i, (t, x)) in steps.into_iter().enumerate() {
            let m = matched(1, rect(x, 0.4, 0.1, 0.2), 0.8, VEHICLE, true, i as u32 + 1);
            bits.step(&mut report, &mut ids, &update(us(t), vec![m], vec![]));
            starts.push(report.live().first().and_then(|s| s.stationary_since_us));
        }
        assert!(starts[2..].iter().all(Option::is_some), "{starts:?}");
        assert_ne!(starts[2], starts[3], "the move starts a new still period");
        assert_eq!(bits.stored, [(Uuid::from_u128(1), true)]);
    }

    #[test]
    fn a_weak_first_box_does_not_grow_the_period_it_takes_over() {
        // A track whose first boxes are weak takes the period over without growing it, so its next
        // strong part of the truck still keeps a corner of the truck's box.
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        together(&mut report, &mut ids, 0.0, 40.0, 1, &[(1, r4(TRUCK))]);
        lose(&mut report, &mut ids, 1, 41.5);
        let bloated = rect(0.685, 0.098, 0.139, 0.105);
        drive(
            &mut report,
            &mut ids,
            2,
            VEHICLE,
            &[
                (43.0, bloated, false),
                (43.1, bloated, false),
                (43.2, bloated, false),
            ],
        );
        together(
            &mut report,
            &mut ids,
            44.0,
            60.0,
            4,
            &[(2, rect(0.719, 0.121, 0.062, 0.075))],
        );
        let state = report.live()[0].clone();
        assert_eq!(state.moved_us, None);
        assert_eq!(state.stationary_since_us, Some(us(0.1)));
    }

    #[test]
    fn a_weak_bloated_box_does_not_grow_the_still_box() {
        // One weak box larger than the parked truck (its whole by area and corner) at the end
        // of a track, then the next track's strong box of the truck's left half.
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        together(&mut report, &mut ids, 0.0, 40.0, 1, &[(1, r4(TRUCK))]);
        drive(
            &mut report,
            &mut ids,
            1,
            VEHICLE,
            &[(40.5, rect(0.685, 0.098, 0.139, 0.105), false)],
        );
        lose(&mut report, &mut ids, 1, 41.5);
        together(&mut report, &mut ids, 43.0, 44.0, 1, &[(2, r4(TRUCK))]);
        together(
            &mut report,
            &mut ids,
            45.0,
            60.0,
            10,
            &[(2, rect(0.719, 0.121, 0.062, 0.075))],
        );
        let state = report.live()[0].clone();
        assert_eq!(state.moved_us, None);
        assert_eq!(state.stationary_since_us, Some(us(0.1)));
        // The period is kept: a track after it takes it over.
        lose(&mut report, &mut ids, 2, 61.0);
        together(&mut report, &mut ids, 63.0, 63.0, 1, &[(3, r4(TRUCK))]);
        assert_eq!(report.live()[0].stationary_since_us, Some(us(0.1)));
    }

    /// One run: `(key, box, confidence, hits)` for each matched tracker track (strong from 0.35), and the tracker tracks
    /// that end lost at it.
    fn run(
        report: &mut Report,
        ids: &mut dyn FnMut() -> Uuid,
        t: f64,
        boxes: &[(u64, Rect, f32, u32)],
        lost: &[u64],
    ) -> ReportOut {
        let m = boxes
            .iter()
            .map(|&(key, r, conf, hits)| matched(key, r, conf, VEHICLE, conf >= 0.35, hits))
            .collect();
        let ended = lost
            .iter()
            .map(|&k| (TrackKey(k), EndCause::Lost))
            .collect();
        report.step(&update(us(t), m, ended), ids)
    }

    /// Someone who stood still is not seen any more, and their track is kept unseen: a cyclist who starts there is not
    /// them, whatever the first box, and nor is one whose tracker track was on trial with it as a person's.
    #[test]
    fn a_rider_never_continues_the_track_of_someone_kept_unseen() {
        let stands = rect(0.40, 0.40, 0.05, 0.14);
        let near = rect(0.402, 0.40, 0.05, 0.14);
        let whole = rect(0.39, 0.38, 0.07, 0.17);
        for on_trial in [false, true] {
            let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
            let mut ids = id_source();
            let mut run = |t: f64, boxes: &[(u64, Rect, ClassCode, u32)], lost: &[u64]| {
                let m = boxes
                    .iter()
                    .map(|&(key, r, class, hits)| matched(key, r, 0.8, class, true, hits))
                    .collect();
                let ended = lost.iter().map(|&k| (TrackKey(k), EndCause::Lost));
                report.step(&update(us(t), m, ended.collect()), &mut ids);
                let tracks: Vec<TrackState> = report.live().into_iter().cloned().collect();
                (tracks, report.track_of(TrackKey(2)))
            };
            for i in 0..350_u32 {
                run(f64::from(i) * 0.1, &[(1, stands, PERSON, i + 1)], &[]);
            }
            let (tracks, _) = run(35.0, &[], &[1]);
            assert_eq!(tracks.len(), 1, "kept unseen");
            let id = tracks[0].id;
            let mut hits = 2;
            if on_trial {
                let (_, joined) = run(35.1, &[(2, whole, PERSON, hits)], &[]);
                assert_eq!(joined, Some(id));
                hits += 1;
            }
            let (tracks, own) = run(35.2, &[(2, near, CYCLIST, hits)], &[]);
            assert!(own.is_some_and(|own| own != id), "on trial: {on_trial}");
            let rider = tracks.iter().find(|t| Some(t.id) == own).unwrap();
            assert_eq!((rider.class, rider.start_us), (CYCLIST, us(35.2)));
            assert_eq!(rider.stationary_since_us, None);
            assert!(tracks.iter().all(|t| t.id != id || t.class == PERSON));
        }
    }

    /// Nor does a cyclist take the still period of someone who stood there and has gone.
    #[test]
    fn a_rider_never_takes_over_the_kept_still_period_of_a_person() {
        for (class, takes) in [(PERSON, true), (CYCLIST, false)] {
            let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
            let mut ids = id_source();
            let stands = rect(0.40, 0.40, 0.05, 0.14);
            for i in 0..350_u32 {
                let m = matched(1, stands, 0.8, PERSON, true, i + 1);
                report.step(&update(us(f64::from(i) * 0.1), vec![m], vec![]), &mut ids);
            }
            let lost = vec![(TrackKey(1), EndCause::Lost)];
            report.step(&update(us(35.0), vec![], lost), &mut ids);
            report.step(&update(us(50.0), vec![], vec![]), &mut ids);
            assert!(report.live().is_empty());
            let m = matched(2, stands, 0.8, class, true, 2);
            report.step(&update(us(51.0), vec![m], vec![]), &mut ids);
            assert_eq!(report.live()[0].stationary_since_us.is_some(), takes);
        }
    }

    fn ends(out: &ReportOut) -> Vec<Uuid> {
        out.ops
            .iter()
            .filter_map(|op| match op {
                Op::End { id } => Some(*id),
                Op::Measured { .. } => None,
            })
            .collect()
    }

    fn measured(out: &ReportOut) -> Vec<(Uuid, Rect)> {
        out.ops
            .iter()
            .filter_map(|op| match op {
                Op::Measured { id, rect, .. } => Some((*id, *rect)),
                Op::End { .. } => None,
            })
            .collect()
    }

    /// The truck parked from 0 s to 40 s on tracker track 1, stationary from 0.1 s; its id.
    fn parked_truck(report: &mut Report, ids: &mut dyn FnMut() -> Uuid) -> Uuid {
        // The pictures' motion reference begins before the truck's boxes, as on a camera already running.
        give(report, 0, CellMask::empty(80, 45));
        drive(
            report,
            ids,
            1,
            VEHICLE,
            &flipping_truck(0.0, 40.0, r4(TRUCK)),
        );
        let state = report.live()[0].clone();
        assert_eq!(state.stationary_since_us, Some(us(0.1)));
        state.id
    }

    /// Two parked cars, one half behind the other: the near one, and a faint box of the far one its track sometimes takes.
    const NEAR_CAR: (f32, f32, f32, f32) = (0.785, 0.484, 0.043, 0.069);
    const FAR_CAR: (f32, f32, f32, f32) = (0.800, 0.449, 0.027, 0.045);

    /// What the changed-picture rule is asked about in one test case.
    struct Jump {
        settings: ReportSettings,
        class: ClassCode,
        /// The class of the boxes after the jump, when it is another.
        then: Option<ClassCode>,
        /// The slightly changed cells of the picture at a time; `None` for no pictures.
        shows: Option<fn(f64) -> CellMask>,
        mask: CellMask,
        /// The motion reference at a time.
        reference: fn(f64) -> u64,
        score: f32,
        /// When the jump comes, for four runs.
        at: f64,
    }

    impl Jump {
        /// A vehicle's faint jump at 2 s in a picture where nothing changed, on a camera that has run since 0 s.
        fn quiet() -> Jump {
            Jump {
                settings: ReportSettings::default(),
                class: VEHICLE,
                then: None,
                shows: Some(|_| cells(&[])),
                mask: CellMask::empty(80, 45),
                reference: |_| 1,
                score: 0.21,
                at: 2.0,
            }
        }

        /// Whether the track counts as moved, and since when it stands still, after the jump.
        fn result(&self) -> (bool, Option<Us>) {
            let mut report = Report::new(self.settings, ASPECT_16_9, vec![]);
            let mut ids = id_source();
            let last = (self.at * 10.0).round() as u32 + 3;
            for n in 0..=last {
                let t = f64::from(n) * 0.1;
                if let Some(shows) = self.shows {
                    // Foreground nowhere: the rule asks for the slight changes.
                    report.motion(us(t), cells(&[]), shows(t), &self.mask, (self.reference)(t));
                }
                let (at, score, class) = if n + 3 < last {
                    (r4(NEAR_CAR), 0.6, self.class)
                } else {
                    (r4(FAR_CAR), self.score, self.then.unwrap_or(self.class))
                };
                let m = matched(1, at, score, class, score >= 0.35, n + 1);
                report.step(&update(us(t), vec![m], vec![]), &mut ids);
            }
            let state = &report.live()[0];
            (state.moved_us.is_some(), state.stationary_since_us)
        }
    }

    /// With the rule a vehicle's faint jump is a move only if something changed in the picture where the box is now.
    #[test]
    fn a_faint_jump_to_a_neighbour_is_no_move_unless_the_picture_changed_there() {
        let quiet = Jump::quiet;
        let sure = |moved_sure| ReportSettings {
            moved_sure,
            ..ReportSettings::default()
        };
        let mut masked = CellMask::empty(80, 45);
        masked.add_rect(rect(0.7, 0.4, 0.2, 0.2));
        let table = [
            ("a quiet picture", quiet(), false),
            (
                "a faint box that counts as strong",
                Jump {
                    score: 0.40,
                    ..quiet()
                },
                false,
            ),
            (
                "just under",
                Jump {
                    score: 0.499,
                    ..quiet()
                },
                false,
            ),
            (
                "exactly sure",
                Jump {
                    score: 0.5,
                    ..quiet()
                },
                true,
            ),
            (
                "surer",
                Jump {
                    score: 0.55,
                    ..quiet()
                },
                true,
            ),
            (
                "a car's own class",
                Jump {
                    class: 201,
                    ..quiet()
                },
                false,
            ),
            (
                "a person",
                Jump {
                    class: PERSON,
                    ..quiet()
                },
                true,
            ),
            (
                "a cyclist",
                Jump {
                    class: sw_geom::CYCLIST,
                    ..quiet()
                },
                true,
            ),
            (
                "a dog",
                Jump {
                    class: 303,
                    ..quiet()
                },
                true,
            ),
            (
                "a bicycle",
                Jump {
                    class: BICYCLE,
                    ..quiet()
                },
                true,
            ),
            (
                "a motorcycle",
                Jump {
                    class: MOTORCYCLE,
                    ..quiet()
                },
                true,
            ),
            (
                "a bicycle on a track first taken for a car",
                Jump {
                    class: 201,
                    then: Some(BICYCLE),
                    ..quiet()
                },
                true,
            ),
            (
                "a motorcycle on a track first taken for some vehicle",
                Jump {
                    then: Some(MOTORCYCLE),
                    ..quiet()
                },
                true,
            ),
            (
                "a car's box on a bicycle's track",
                Jump {
                    class: BICYCLE,
                    then: Some(201),
                    ..quiet()
                },
                true,
            ),
            (
                "a truck's box on a car's track",
                Jump {
                    class: 201,
                    then: Some(205),
                    ..quiet()
                },
                false,
            ),
            (
                "the rule off",
                Jump {
                    settings: sure(0.0),
                    ..quiet()
                },
                true,
            ),
            (
                "not a number",
                Jump {
                    settings: sure(f32::NAN),
                    ..quiet()
                },
                true,
            ),
            (
                "a slight change there",
                Jump {
                    shows: Some(|_| cells(&[r4(FAR_CAR)])),
                    ..quiet()
                },
                true,
            ),
            (
                "a change somewhere else",
                Jump {
                    shows: Some(|_| cells(&[rect(0.1, 0.1, 0.2, 0.2)])),
                    ..quiet()
                },
                false,
            ),
            (
                "a change there that was over a second before",
                Jump {
                    shows: Some(|t| {
                        if t < 0.9 {
                            cells(&[r4(FAR_CAR)])
                        } else {
                            cells(&[])
                        }
                    }),
                    ..quiet()
                },
                false,
            ),
            (
                "under the motion mask",
                Jump {
                    mask: masked,
                    ..quiet()
                },
                true,
            ),
            (
                "no pictures at all",
                Jump {
                    shows: None,
                    ..quiet()
                },
                true,
            ),
        ];
        for (what, jump, moved) in table {
            assert_eq!(jump.result().0, moved, "{what}");
        }
    }

    /// A background that has just begun shows no change whatever moved, so for a second it holds nothing back: at the
    /// start, and when a new one replaces it.
    #[test]
    fn a_new_background_holds_no_faint_box_back() {
        for (what, at, reference, moved) in [
            ("a cold start", 0.6, (|_| 1) as fn(f64) -> u64, true),
            ("a second on", 1.3, |_| 1, false),
            (
                "a new one just before",
                3.0,
                |t| if t < 2.55 { 1 } else { 2 },
                true,
            ),
            (
                "a new one a second before",
                3.0,
                |t| if t < 1.75 { 1 } else { 2 },
                false,
            ),
        ] {
            let jump = Jump {
                at,
                reference,
                ..Jump::quiet()
            };
            assert_eq!(jump.result().0, moved, "{what}");
        }
    }

    /// The rule asks the pictures for itself, whether or not the vacated rule does too.
    #[test]
    fn the_changed_picture_rule_works_without_the_vacated_rule() {
        for settings in [
            ReportSettings {
                vacated_us: 0,
                ..ReportSettings::default()
            },
            ReportSettings {
                refind_us: 0,
                ..ReportSettings::default()
            },
        ] {
            assert!(Report::new(settings, ASPECT_16_9, vec![]).watches_motion());
            assert!(
                !Jump {
                    settings,
                    ..Jump::quiet()
                }
                .result()
                .0
            );
            let off = ReportSettings {
                moved_sure: 0.0,
                ..settings
            };
            assert!(!Report::new(off, ASPECT_16_9, vec![]).watches_motion());
        }
    }

    /// A parked car whose track takes a neighbour's faint box goes on standing still; with the rule off its still period
    /// starts again, and it is drawn as moving meanwhile.
    #[test]
    fn a_faint_jump_does_not_break_a_still_period() {
        let quiet = Jump {
            score: 0.4,
            at: 32.0,
            ..Jump::quiet()
        };
        assert_eq!(quiet.result(), (false, Some(us(0.1))));
        // A bicycle that rides off from a parked car's place, on the car's track, leaves it.
        let ridden = Jump {
            then: Some(BICYCLE),
            ..Jump {
                score: 0.4,
                at: 32.0,
                ..Jump::quiet()
            }
        };
        assert_eq!(ridden.result(), (true, None));
        let off = Jump {
            settings: ReportSettings {
                moved_sure: 0.0,
                ..ReportSettings::default()
            },
            ..quiet
        };
        assert_eq!(off.result(), (true, None));
    }

    /// The motion mask is edited while the detector runs: a run is judged by the mask its own pictures were taken with.
    #[test]
    fn a_mask_changed_during_a_run_is_not_asked_about_pictures_before_it() {
        let all = {
            let mut m = CellMask::empty(80, 45);
            m.add_rect(rect(0.0, 0.0, 1.0, 1.0));
            m
        };
        let open = CellMask::empty(80, 45);
        for (before, after, moved) in [(&open, &all, false), (&all, &open, true)] {
            let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
            let mut ids = id_source();
            for n in 0..=24_u32 {
                let t = f64::from(n) * 0.1;
                report.motion(us(t), cells(&[]), cells(&[]), before, 1);
                if n == 24 {
                    // The picture after the edit is already here when the run on the one before it is done.
                    report.motion(us(2.5), cells(&[]), cells(&[]), after, 2);
                }
                let at = if n < 21 { NEAR_CAR } else { FAR_CAR };
                let score = if n < 21 { 0.6 } else { 0.4 };
                if n < 21 || n == 24 {
                    run(&mut report, &mut ids, t, &[(1, r4(at), score, n + 1)], &[]);
                }
            }
            assert_eq!(report.live()[0].moved_us.is_some(), moved);
        }
    }

    #[test]
    fn a_parked_truck_missed_for_a_while_at_low_confidence_keeps_its_track() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let truck = parked_truck(&mut report, &mut ids);
        let mut outs = Vec::new();
        // Two faint boxes of it, then the tracker loses it 3 s after the last.
        outs.push(run(
            &mut report,
            &mut ids,
            41.0,
            &[(1, r4(TRUCK), 0.22, 41)],
            &[],
        ));
        outs.push(run(
            &mut report,
            &mut ids,
            42.0,
            &[(1, r4(TRUCK_LEFT), 0.2, 41)],
            &[],
        ));
        outs.push(run(&mut report, &mut ids, 45.0, &[], &[1]));
        assert_eq!(report.live().len(), 1, "kept while unseen");
        // Found again 6 s after its last box, on its left part at 0.4: a new tracker track, the same sent track.
        for (i, t) in [48.0, 48.1, 48.2, 49.0, 50.0, 60.0].into_iter().enumerate() {
            let hits = i as u32 + 1;
            outs.push(run(
                &mut report,
                &mut ids,
                t,
                &[(2, r4(TRUCK_LEFT), 0.4, hits)],
                &[],
            ));
        }
        for out in &outs {
            assert!(ends(out).is_empty(), "no end at {}", out.sample_us);
            assert!(measured(out).iter().all(|&(id, _)| id == truck));
            assert!(out.stored.iter().all(|&(id, _)| id == truck));
            assert!(
                out.lifecycle
                    .iter()
                    .all(|l| matches!(l, Lifecycle::Changed(s) if s.id == truck)),
                "{:?}",
                out.lifecycle
            );
        }
        assert_eq!(measured(&outs[4]), vec![(truck, r4(TRUCK_LEFT))]);
        assert_eq!(report.track_of(TrackKey(2)), Some(truck));
        let state = report.live()[0].clone();
        assert_eq!((state.id, state.start_us), (truck, us(0.1)));
        assert_eq!(state.stationary_since_us, Some(us(0.1)));
        assert_eq!(state.moved_us, None);

        // With every tracker track its own sent track, the same night is two tracks and a fade between them.
        let mut old = Report::new(periods_only(), ASPECT_16_9, vec![]);
        let first = parked_truck(&mut old, &mut ids);
        let lost = run(&mut old, &mut ids, 43.0, &[], &[1]);
        assert_eq!(ends(&lost), vec![first]);
        run(
            &mut old,
            &mut ids,
            48.0,
            &[(2, r4(TRUCK_LEFT), 0.4, 1)],
            &[],
        );
        let found = run(
            &mut old,
            &mut ids,
            48.1,
            &[(2, r4(TRUCK_LEFT), 0.4, 2)],
            &[],
        );
        assert!(matches!(found.lifecycle.as_slice(), [Lifecycle::Started(s)] if s.id != first));
    }

    #[test]
    fn a_second_tracker_track_on_a_part_of_a_parked_truck_is_the_same_track() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let truck = parked_truck(&mut report, &mut ids);
        let (left, right, whole) = (r4(TRUCK_LEFT), r4(TRUCK_RIGHT), r4(TRUCK));
        // The detector reports both halves: the right one starts tracker track 3 beside track 1.
        let a = run(
            &mut report,
            &mut ids,
            41.0,
            &[(1, left, 0.4, 41), (3, right, 0.4, 1)],
            &[],
        );
        let b = run(
            &mut report,
            &mut ids,
            41.1,
            &[(1, left, 0.4, 42), (3, right, 0.4, 2)],
            &[],
        );
        let c = run(
            &mut report,
            &mut ids,
            41.2,
            &[(1, whole, 0.4, 43), (3, right, 0.4, 3)],
            &[],
        );
        // The larger of the two halves, then the whole: one box a run, all the truck's.
        assert_eq!(measured(&a), vec![(truck, left)]);
        assert_eq!(measured(&b), vec![(truck, left)]);
        assert_eq!(measured(&c), vec![(truck, whole)]);
        assert!(
            [&a, &b, &c]
                .iter()
                .all(|o| o.lifecycle.is_empty() && ends(o).is_empty())
        );
        // Track 1 goes; track 3 carries the truck on, with no end and no new id.
        let d = run(&mut report, &mut ids, 43.0, &[(3, right, 0.4, 4)], &[1]);
        assert_eq!(measured(&d), vec![(truck, right)]);
        assert!(ends(&d).is_empty());
        assert_eq!(report.live().len(), 1);
        assert_eq!(report.live()[0].moved_us, None);
        assert_eq!(report.live()[0].stationary_since_us, Some(us(0.1)));

        // Every tracker track its own sent track: two boxes of the truck from 41.1 s.
        let mut old = Report::new(periods_only(), ASPECT_16_9, vec![]);
        parked_truck(&mut old, &mut ids);
        run(
            &mut old,
            &mut ids,
            41.0,
            &[(1, left, 0.4, 41), (3, right, 0.4, 1)],
            &[],
        );
        let b = run(
            &mut old,
            &mut ids,
            41.1,
            &[(1, left, 0.4, 42), (3, right, 0.4, 2)],
            &[],
        );
        assert_eq!(measured(&b).len(), 2);
    }

    #[test]
    fn a_kept_track_ends_once_refind_us_has_passed_since_its_last_box() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let truck = parked_truck(&mut report, &mut ids);
        assert!(ends(&run(&mut report, &mut ids, 43.0, &[], &[1])).is_empty());
        assert!(ends(&run(&mut report, &mut ids, 49.9, &[], &[])).is_empty());
        let out = run(&mut report, &mut ids, 50.0, &[], &[]);
        // The lanes get operation 3 at this run; the stored track still ends at its last box.
        assert_eq!(out.sample_us, us(50.0));
        assert_eq!(ends(&out), vec![truck]);
        assert!(matches!(
            out.lifecycle.as_slice(),
            [Lifecycle::Ended(s)] if s.id == truck && s.end == Some(EndReason::Lost) && s.last_us == us(40.0)
        ));
        assert!(report.live().is_empty());
        // Found after that it is a new track, which takes over the kept still period as before.
        run(&mut report, &mut ids, 52.0, &[(2, r4(TRUCK), 0.4, 1)], &[]);
        let found = run(&mut report, &mut ids, 52.1, &[(2, r4(TRUCK), 0.4, 2)], &[]);
        assert!(matches!(
            found.lifecycle.as_slice(),
            [Lifecycle::Started(s)] if s.id != truck && s.stationary_since_us == Some(us(0.1))
        ));
    }

    #[test]
    fn a_track_is_kept_unseen_only_when_confirmed_stationary_and_lost() {
        // Not yet stationary: lost is lost.
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        drive(
            &mut report,
            &mut ids,
            1,
            VEHICLE,
            &flipping_truck(0.0, 20.0, r4(TRUCK)),
        );
        assert_eq!(ends(&run(&mut report, &mut ids, 21.0, &[], &[1])).len(), 1);
        // Stationary but ended by a reset: no keeping.
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        parked_truck(&mut report, &mut ids);
        let reset = report.step(
            &update(us(41.0), vec![], vec![(TrackKey(1), EndCause::Reset)]),
            &mut ids,
        );
        assert_eq!(ends(&reset).len(), 1);
        // Kept, then ended with everything by end_all.
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let truck = parked_truck(&mut report, &mut ids);
        run(&mut report, &mut ids, 41.0, &[], &[1]);
        let all = report.end_all(us(42.0), EndReason::Stalled);
        assert_eq!(all.ops, vec![Op::End { id: truck }]);
        assert!(report.live().is_empty());
        // refind_us 0: lost is lost.
        let mut report = Report::new(periods_only(), ASPECT_16_9, vec![]);
        parked_truck(&mut report, &mut ids);
        assert_eq!(ends(&run(&mut report, &mut ids, 41.0, &[], &[1])).len(), 1);
    }

    #[test]
    fn a_car_arriving_where_a_parked_one_was_lost_gets_its_own_track() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let place = rect(0.40, 0.40, 0.10, 0.08);
        together(&mut report, &mut ids, 0.0, 40.0, 1, &[(1, place)]);
        let a = report.live()[0].id;
        run(&mut report, &mut ids, 41.0, &[], &[1]);
        // Car B drives in from the left at 0.02 of the width every 0.1 s; its first sent box overlaps A's.
        let mut events = Vec::new();
        let mut a_ended_at = None;
        for i in 0..=8 {
            let t = 43.0 + 0.1 * f64::from(i);
            let b = rect(0.32 + 0.02 * i as f32, 0.40, 0.10, 0.08);
            let out = run(&mut report, &mut ids, t, &[(2, b, 0.6, i + 1)], &[]);
            if ends(&out) == vec![a] {
                a_ended_at = Some(out.sample_us);
            }
            events.extend(out.lifecycle);
        }
        assert_eq!(a_ended_at, Some(us(43.1)), "A ends where B starts over it");
        let b = report.live()[0].clone();
        assert_ne!(b.id, a);
        assert!(
            matches!(&events[..2], [Lifecycle::Ended(s), Lifecycle::Started(_)] | [Lifecycle::Started(_), Lifecycle::Ended(s)] if s.id == a)
        );
        assert!(b.moved_us.is_some());
        assert_eq!(b.stationary_since_us, None);
    }

    #[test]
    fn a_parked_car_found_again_driving_off_ends_at_once_and_its_departure_moves() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let truck = parked_truck(&mut report, &mut ids);
        run(&mut report, &mut ids, 43.0, &[], &[1]);
        // Seen again at 45 s already pulling out to the left, 0.01 of the width every 0.1 s.
        let (x, y, w, h) = TRUCK;
        let mut ended = Vec::new();
        for i in 0..6 {
            let t = 45.0 + 0.1 * f64::from(i);
            let r = rect(x - 0.03 - 0.01 * i as f32, y, w, h);
            let out = run(&mut report, &mut ids, t, &[(2, r, 0.5, i + 1)], &[]);
            ended.extend(ends(&out).into_iter().map(|id| (id, out.sample_us)));
        }
        assert_eq!(ended, vec![(truck, us(45.1))]);
        let gone = report.live()[0].clone();
        assert_ne!(gone.id, truck);
        assert!(gone.moved_us.is_some());
        assert_eq!(gone.stationary_since_us, None);

        // Found again while it is still in its place, then pulling out: the same track, moved promptly.
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let truck = parked_truck(&mut report, &mut ids);
        run(&mut report, &mut ids, 43.0, &[], &[1]);
        let mut hits = 0;
        let mut out_ends = 0;
        for i in 0..10 {
            let t = 45.0 + 0.1 * f64::from(i);
            let shift = if i < 3 { 0.0 } else { 0.01 * (i - 2) as f32 };
            hits += 1;
            let out = run(
                &mut report,
                &mut ids,
                t,
                &[(2, rect(x - shift, y, w, h), 0.5, hits)],
                &[],
            );
            out_ends += ends(&out).len();
        }
        assert_eq!(out_ends, 0);
        let state = report.live()[0].clone();
        assert_eq!(state.id, truck);
        assert_eq!(state.moved_us, Some(us(45.5)));
        assert_eq!(state.stationary_since_us, None);
    }

    #[test]
    fn a_tracker_track_whose_strong_box_is_another_object_goes_on_as_its_own() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let truck = parked_truck(&mut report, &mut ids);
        run(
            &mut report,
            &mut ids,
            41.0,
            &[(1, r4(TRUCK), 0.4, 41), (2, r4(TRUCK_RIGHT), 0.4, 1)],
            &[],
        );
        run(
            &mut report,
            &mut ids,
            41.1,
            &[(1, r4(TRUCK), 0.4, 42), (2, r4(TRUCK_RIGHT), 0.4, 2)],
            &[],
        );
        assert_eq!(report.track_of(TrackKey(2)), Some(truck));
        // Track 2 follows a car passing on the right; track 1 stays on the truck.
        let car = rect(0.86, 0.11, 0.06, 0.09);
        let out = run(
            &mut report,
            &mut ids,
            42.0,
            &[(1, r4(TRUCK), 0.4, 43), (2, car, 0.5, 3)],
            &[],
        );
        let other = report.track_of(TrackKey(2)).unwrap();
        assert_ne!(other, truck);
        let mut want = vec![(truck, r4(TRUCK)), (other, car)];
        want.sort_by_key(|&(id, _)| id);
        assert_eq!(measured(&out), want);
        assert!(out.lifecycle.iter().any(
            |l| matches!(l, Lifecycle::Confirmed(s) if s.id == other && s.start_us == us(42.0))
        ));
        assert_eq!(
            report
                .live()
                .iter()
                .find(|s| s.id == truck)
                .unwrap()
                .stationary_since_us,
            Some(us(0.1))
        );
        // A weak box that is not the truck is not taken, and does not part its tracker track from it.
        let out = run(
            &mut report,
            &mut ids,
            43.0,
            &[(1, r4(TRUCK), 0.4, 44), (3, r4(TRUCK_LEFT), 0.4, 1)],
            &[],
        );
        assert_eq!(measured(&out), vec![(truck, r4(TRUCK))]);
        run(
            &mut report,
            &mut ids,
            43.1,
            &[(1, r4(TRUCK), 0.4, 45), (3, r4(TRUCK_LEFT), 0.4, 2)],
            &[],
        );
        let out = run(
            &mut report,
            &mut ids,
            44.0,
            &[(1, r4(TRUCK), 0.4, 46), (3, car, 0.2, 2)],
            &[],
        );
        assert_eq!(
            measured(&out).iter().filter(|(id, _)| *id == truck).count(),
            1
        );
        assert_eq!(report.track_of(TrackKey(3)), Some(truck));
    }

    #[test]
    fn once_a_parked_track_leaves_its_place_its_other_tracker_tracks_go_on_as_their_own() {
        let mut report = Report::new(one_box_leaves(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let truck = parked_truck(&mut report, &mut ids);
        run(
            &mut report,
            &mut ids,
            41.0,
            &[(1, r4(TRUCK), 0.4, 41), (2, r4(TRUCK_RIGHT), 0.4, 1)],
            &[],
        );
        run(
            &mut report,
            &mut ids,
            41.1,
            &[(1, r4(TRUCK), 0.4, 42), (2, r4(TRUCK_RIGHT), 0.4, 2)],
            &[],
        );
        // Only track 2 is matched, on a box well to the right: the truck's track follows it and leaves its period.
        let away = rect(0.80, 0.11, 0.107, 0.096);
        run(&mut report, &mut ids, 42.0, &[(2, away, 0.5, 3)], &[]);
        let state = report.live()[0].clone();
        assert_eq!(state.id, truck);
        assert!(state.moved_us.is_some());
        assert_eq!(state.stationary_since_us, None);
        assert_eq!(report.track_of(TrackKey(1)), None);
        // Track 1, seen again in the old place, is a new track: the old period is given up, so it is not still.
        let out = run(
            &mut report,
            &mut ids,
            42.1,
            &[(1, r4(TRUCK), 0.4, 43), (2, away, 0.5, 4)],
            &[],
        );
        let again = report.track_of(TrackKey(1)).unwrap();
        assert_ne!(again, truck);
        assert!(out.lifecycle.iter().any(|l| matches!(l, Lifecycle::Confirmed(s) if s.id == again && s.stationary_since_us.is_none())));
    }

    /// The truck parked from 0 s to 40 s on tracker track 1, seen only as its right part; stationary from 0.1 s.
    fn parked_right_part(report: &mut Report, ids: &mut dyn FnMut() -> Uuid) -> Uuid {
        let samples: Vec<(f64, Rect, bool)> = [0.0, 0.1, 0.2]
            .into_iter()
            .chain((1..=40).map(f64::from))
            .map(|t| (t, r4(TRUCK_RIGHT), true))
            .collect();
        drive(report, ids, 1, VEHICLE, &samples);
        let state = report.live()[0].clone();
        assert_eq!(state.stationary_since_us, Some(us(0.1)));
        state.id
    }

    /// At a run, a sent track's own box is applied before a newly sent tracker track looks for a
    /// still period to take over, as in the single pass before tracks were kept: a track leaving its period at this run
    /// has given it up, and one growing its still box at this run has grown it.
    #[test]
    fn a_track_settles_its_still_period_before_a_new_tracker_track_looks_for_one() {
        for (settings, joining) in [(periods_only(), false), (one_box_leaves(), true)] {
            // The truck drives off left on tracker track 1 while track 2 is first sent on its old place.
            let mut report = Report::new(settings, ASPECT_16_9, vec![]);
            let mut ids = id_source();
            let truck = parked_truck(&mut report, &mut ids);
            let away = rect(0.616, 0.11, 0.107, 0.096);
            run(
                &mut report,
                &mut ids,
                41.0,
                &[(1, away, 0.8, 44), (2, r4(TRUCK), 0.8, 2)],
                &[],
            );
            let live = report.live();
            assert_eq!(live.len(), 2, "joining {joining}");
            let gone = live.iter().find(|s| s.id == truck).unwrap();
            assert!(gone.moved_us.is_some(), "joining {joining}");
            let new = live.iter().find(|s| s.id != truck).unwrap();
            assert_eq!(report.track_of(TrackKey(2)), Some(new.id));
            assert_eq!(new.stationary_since_us, None, "joining {joining}");

            // The truck, seen only as its right part, is seen whole on track 1 while track 2 is first sent on its left.
            let mut report = Report::new(settings, ASPECT_16_9, vec![]);
            let mut ids = id_source();
            let truck = parked_right_part(&mut report, &mut ids);
            let out = run(
                &mut report,
                &mut ids,
                41.0,
                &[(1, r4(TRUCK), 0.8, 44), (2, r4(TRUCK_LEFT), 0.8, 2)],
                &[],
            );
            if joining {
                assert_eq!(report.track_of(TrackKey(2)), Some(truck));
                assert_eq!(measured(&out), vec![(truck, r4(TRUCK))]);
                assert_eq!(report.live().len(), 1);
            } else {
                let live = report.live();
                assert_eq!(live.len(), 2);
                let new = live.iter().find(|s| s.id != truck).unwrap();
                assert_eq!(new.stationary_since_us, Some(us(0.1)));
            }
        }

        // The same two cases with the truck found again by a newer tracker track (5) than one
        // held since before (2), so the truck's key is the higher one; with tracks kept, the truck still settles first.
        let refound =
            |report: &mut Report, ids: &mut dyn FnMut() -> Uuid, place: Rect, held: Rect| {
                run(report, ids, 40.5, &[(2, held, 0.8, 1)], &[1]);
                run(report, ids, 40.6, &[(5, place, 0.8, 2)], &[]);
            };
        // It drives off on tracker track 5 while track 2 is first sent on its old place.
        let mut report = Report::new(one_box_leaves(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let truck = parked_truck(&mut report, &mut ids);
        refound(&mut report, &mut ids, r4(TRUCK), r4(TRUCK));
        assert_eq!(report.track_of(TrackKey(5)), Some(truck));
        let away = rect(0.616, 0.11, 0.107, 0.096);
        run(
            &mut report,
            &mut ids,
            40.7,
            &[(2, r4(TRUCK), 0.8, 2), (5, away, 0.8, 3)],
            &[],
        );
        assert_eq!(report.track_of(TrackKey(5)), Some(truck));
        let live = report.live();
        assert_eq!(live.len(), 2);
        assert!(
            live.iter()
                .find(|s| s.id == truck)
                .unwrap()
                .moved_us
                .is_some()
        );
        let new = live.iter().find(|s| s.id != truck).unwrap();
        assert_eq!(report.track_of(TrackKey(2)), Some(new.id));
        assert_eq!(new.stationary_since_us, None);
        // Seen only as its right part, it is seen whole on track 5 while track 2 is first sent on its left.
        let mut report = Report::new(one_box_leaves(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let truck = parked_right_part(&mut report, &mut ids);
        refound(&mut report, &mut ids, r4(TRUCK_RIGHT), r4(TRUCK_LEFT));
        assert_eq!(report.track_of(TrackKey(5)), Some(truck));
        let out = run(
            &mut report,
            &mut ids,
            40.7,
            &[(2, r4(TRUCK_LEFT), 0.8, 2), (5, r4(TRUCK), 0.8, 3)],
            &[],
        );
        assert_eq!(report.track_of(TrackKey(2)), Some(truck));
        assert_eq!(measured(&out), vec![(truck, r4(TRUCK))]);
        assert_eq!(report.live().len(), 1);
    }

    /// A tracker track that parts while matched starts with its own detection's class, as one
    /// parting while unmatched does at its next match.
    #[test]
    fn a_tracker_track_parting_while_matched_keeps_its_own_class() {
        const TRUCK_CLASS: ClassCode = 202;
        const CAR_CLASS: ClassCode = 201;
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        drive(
            &mut report,
            &mut ids,
            1,
            TRUCK_CLASS,
            &flipping_truck(0.0, 40.0, r4(TRUCK)),
        );
        let truck = report.live()[0].id;
        // A car's tracker track is first sent on the truck's left part, and joins it by parent class.
        report.step(
            &update(
                us(41.0),
                vec![
                    matched(1, r4(TRUCK), 0.8, TRUCK_CLASS, true, 44),
                    matched(2, r4(TRUCK_LEFT), 0.8, CAR_CLASS, true, 2),
                ],
                vec![],
            ),
            &mut ids,
        );
        assert_eq!(report.track_of(TrackKey(2)), Some(truck));
        // Then its strong box is beside the truck: another object, a track of its own, a car.
        report.step(
            &update(
                us(41.1),
                vec![
                    matched(1, r4(TRUCK), 0.8, TRUCK_CLASS, true, 45),
                    matched(2, rect(0.6, 0.11, 0.06, 0.096), 0.8, CAR_CLASS, true, 3),
                ],
                vec![],
            ),
            &mut ids,
        );
        let car = report.track_of(TrackKey(2)).unwrap();
        assert_ne!(car, truck);
        let live = report.live();
        assert_eq!(live.iter().find(|s| s.id == car).unwrap().class, CAR_CLASS);
        assert_eq!(
            live.iter().find(|s| s.id == truck).unwrap().class,
            TRUCK_CLASS
        );
    }

    /// No sent track starts on a weak box. A tracker track that parts from a sent track, matched
    /// weakly at that run or unmatched and then weak, waits for its next strong match.
    #[test]
    fn a_parted_tracker_track_starts_a_track_only_on_a_strong_box() {
        let away = rect(0.616, 0.11, 0.107, 0.096);
        let faint = rect(0.5, 0.3, 0.05, 0.05);
        for weak_with_the_move in [true, false] {
            let mut report = Report::new(one_box_leaves(), ASPECT_16_9, vec![]);
            let mut ids = id_source();
            let truck = parked_truck(&mut report, &mut ids);
            // Tracker track 2 joins the truck on its left part and is confirmed there.
            run(
                &mut report,
                &mut ids,
                41.0,
                &[(1, r4(TRUCK), 0.8, 44), (2, r4(TRUCK_LEFT), 0.8, 2)],
                &[],
            );
            run(
                &mut report,
                &mut ids,
                41.1,
                &[(1, r4(TRUCK), 0.8, 45), (2, r4(TRUCK_LEFT), 0.8, 3)],
                &[],
            );
            assert_eq!(report.track_of(TrackKey(2)), Some(truck));
            // The truck leaves on track 1; track 2 parts from it with a faint box of something else.
            let mut boxes = vec![(1, away, 0.8, 46)];
            if weak_with_the_move {
                boxes.push((2, faint, 0.16, 3));
            }
            let a = run(&mut report, &mut ids, 41.2, &boxes, &[]);
            let b = run(&mut report, &mut ids, 41.3, &[(2, faint, 0.16, 3)], &[]);
            for out in [&a, &b] {
                assert!(
                    out.lifecycle.iter().all(|l| match l {
                        Lifecycle::Started(s) | Lifecycle::Confirmed(s) => s.id == truck,
                        _ => true,
                    }),
                    "no track starts on a weak box ({weak_with_the_move}): {:?}",
                    out.lifecycle
                );
                assert!(measured(out).iter().all(|&(id, _)| id == truck));
            }
            assert_eq!(report.track_of(TrackKey(2)), None);
            assert_eq!(report.live().len(), 1);
            // Its next strong box starts it.
            let c = run(&mut report, &mut ids, 41.4, &[(2, faint, 0.5, 4)], &[]);
            let own = report.track_of(TrackKey(2)).expect("a track of its own");
            assert_ne!(own, truck);
            assert_eq!(measured(&c), vec![(own, faint)]);
            let state = report
                .live()
                .into_iter()
                .find(|s| s.id == own)
                .unwrap()
                .clone();
            assert_eq!(state.max_confidence, 0.5);
        }
    }

    /// A tracker track that parts from one parked car onto another, kept unseen, joins it: one
    /// live track on that car, and one box for it a run when a new tracker track finds it too.
    #[test]
    fn a_tracker_track_parting_onto_a_car_kept_unseen_joins_it() {
        let car_a = rect(0.2, 0.3, 0.12, 0.1);
        let car_b = rect(0.5, 0.3, 0.12, 0.1);
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let times: Vec<f64> = [0.0, 0.1, 0.2]
            .into_iter()
            .chain((1..=40).map(f64::from))
            .collect();
        for (i, &t) in times.iter().enumerate() {
            let hits = i as u32 + 1;
            run(
                &mut report,
                &mut ids,
                t,
                &[(1, car_a, 0.8, hits), (2, car_b, 0.8, hits)],
                &[],
            );
        }
        let id_of = |report: &Report, key| report.track_of(TrackKey(key)).unwrap();
        let (a, b) = (id_of(&report, 1), id_of(&report, 2));
        // B's tracker track is lost and B is kept unseen; tracker track 3 joins A.
        run(
            &mut report,
            &mut ids,
            41.0,
            &[(1, car_a, 0.8, 44), (3, car_a, 0.8, 2)],
            &[2],
        );
        assert_eq!(report.live().len(), 2);
        assert_eq!(report.track_of(TrackKey(3)), Some(a));
        // Track 3 jumps onto B: it parts from A and joins B, which takes its box.
        let out = run(
            &mut report,
            &mut ids,
            41.1,
            &[(1, car_a, 0.8, 45), (3, car_b, 0.8, 3)],
            &[],
        );
        assert_eq!(report.track_of(TrackKey(3)), Some(b));
        assert_eq!(report.live().len(), 2, "{:?}", report.live());
        assert_eq!(measured(&out), vec![(a, car_a), (b, car_b)]);
        // A new tracker track on B joins it too: still one box for B.
        let out = run(
            &mut report,
            &mut ids,
            41.2,
            &[(1, car_a, 0.8, 46), (3, car_b, 0.8, 4), (4, car_b, 0.8, 2)],
            &[],
        );
        assert_eq!(report.track_of(TrackKey(4)), Some(b));
        assert_eq!(report.live().len(), 2);
        assert_eq!(measured(&out), vec![(a, car_a), (b, car_b)]);
    }

    /// A track kept unseen ends with the source-reset reason when time goes back past its last
    /// sample, or when the tracker reports a reset, so a caller that does not call `end_all` cannot move it backwards.
    #[test]
    fn a_kept_track_ends_on_a_reset_or_when_time_goes_back() {
        for backwards in [true, false] {
            let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
            let mut ids = id_source();
            let truck = parked_truck(&mut report, &mut ids);
            run(&mut report, &mut ids, 41.0, &[], &[1]);
            assert_eq!(report.live().len(), 1, "kept");
            let out = if backwards {
                run(&mut report, &mut ids, 35.0, &[], &[])
            } else {
                report.step(
                    &update(us(42.0), vec![], vec![(TrackKey(7), EndCause::Reset)]),
                    &mut ids,
                )
            };
            assert_eq!(ends(&out), vec![truck], "backwards {backwards}");
            assert!(matches!(
                out.lifecycle.as_slice(),
                [Lifecycle::Ended(s)] if s.id == truck && s.end == Some(EndReason::SourceReset) && s.last_us == us(40.0)
            ));
            assert!(report.live().is_empty());
            // Found again after that, it is a new track.
            let t = if backwards { 36.0 } else { 43.0 };
            run(&mut report, &mut ids, t, &[(2, r4(TRUCK), 0.8, 1)], &[]);
            run(
                &mut report,
                &mut ids,
                t + 0.1,
                &[(2, r4(TRUCK), 0.8, 2)],
                &[],
            );
            let found = report.track_of(TrackKey(2)).unwrap();
            assert_ne!(found, truck);
        }
    }

    /// When the last tracker track of a confirmed stationary track is one that joined it and never
    /// confirmed, and the tracker ends it expired, the track was still lost, and is kept unseen.
    #[test]
    fn a_track_whose_last_tracker_track_expires_unconfirmed_is_kept_as_lost() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let truck = parked_truck(&mut report, &mut ids);
        run(
            &mut report,
            &mut ids,
            41.0,
            &[(1, r4(TRUCK), 0.8, 44), (2, r4(TRUCK_LEFT), 0.8, 2)],
            &[],
        );
        assert_eq!(report.track_of(TrackKey(2)), Some(truck));
        assert!(ends(&run(&mut report, &mut ids, 41.1, &[], &[1])).is_empty());
        let expired = report.step(
            &update(us(42.0), vec![], vec![(TrackKey(2), EndCause::Expired)]),
            &mut ids,
        );
        assert!(ends(&expired).is_empty(), "kept unseen");
        assert_eq!(report.live().len(), 1);
        let out = run(&mut report, &mut ids, 51.0, &[], &[]);
        assert!(matches!(
            out.lifecycle.as_slice(),
            [Lifecycle::Ended(s)] if s.id == truck && s.end == Some(EndReason::Lost) && s.last_us == us(41.0)
        ));
    }

    /// Two tracks started on one remembered still period at one run, both confirmed: the truck seen as its left part
    /// on tracker track 2 and its right part on tracker track 3, 11 s after its first track was lost.
    fn two_tracks_on_one_period(
        report: &mut Report,
        ids: &mut dyn FnMut() -> Uuid,
    ) -> (Uuid, Uuid) {
        parked_truck(report, ids);
        run(report, ids, 41.0, &[], &[1]);
        assert_eq!(ends(&run(report, ids, 50.0, &[], &[])).len(), 1);
        for (i, t) in [51.0, 51.1, 51.2].into_iter().enumerate() {
            let hits = i as u32 + 1;
            run(
                report,
                ids,
                t,
                &[
                    (2, r4(TRUCK_LEFT), 0.8, hits),
                    (3, r4(TRUCK_RIGHT), 0.8, hits),
                ],
                &[],
            );
        }
        let (left, right) = (
            report.track_of(TrackKey(2)).unwrap(),
            report.track_of(TrackKey(3)).unwrap(),
        );
        assert_ne!(left, right);
        assert!(
            report
                .live()
                .iter()
                .all(|s| s.confirmed_us.is_some() && s.stationary_since_us == Some(us(0.1)))
        );
        (left, right)
    }

    /// A track is not kept unseen while another live track with tracker tracks holds its still
    /// period (that one sees the object), nor once a track holding the period has left it (the period is not offered).
    #[test]
    fn a_track_is_not_kept_while_another_sees_its_period_or_once_its_period_is_given_up() {
        // The other track still sees the truck.
        let mut report = Report::new(one_box_leaves(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let (left, right) = two_tracks_on_one_period(&mut report, &mut ids);
        let out = run(
            &mut report,
            &mut ids,
            51.3,
            &[(2, r4(TRUCK_LEFT), 0.8, 4)],
            &[3],
        );
        assert_eq!(ends(&out), vec![right]);
        assert_eq!(report.live().len(), 1);
        assert_eq!(report.live()[0].id, left);

        // The other track drives off, giving the period up; then this one's tracker track is lost.
        let mut report = Report::new(one_box_leaves(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let (left, right) = two_tracks_on_one_period(&mut report, &mut ids);
        run(
            &mut report,
            &mut ids,
            51.3,
            &[
                (2, rect(0.5, 0.11, 0.06, 0.096), 0.8, 4),
                (3, r4(TRUCK_RIGHT), 0.8, 4),
            ],
            &[],
        );
        assert_eq!(
            report
                .live()
                .iter()
                .find(|s| s.id == left)
                .unwrap()
                .stationary_since_us,
            None
        );
        let out = run(
            &mut report,
            &mut ids,
            51.4,
            &[(2, rect(0.5, 0.11, 0.06, 0.096), 0.8, 5)],
            &[3],
        );
        assert_eq!(ends(&out), vec![right]);
    }

    /// A person over a vehicle kept unseen neither ends it nor joins it; the vehicle found again
    /// keeps its id.
    #[test]
    fn a_person_over_a_kept_vehicle_neither_ends_nor_joins_it() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let truck = parked_truck(&mut report, &mut ids);
        run(&mut report, &mut ids, 41.0, &[], &[1]);
        let person = rect(0.75, 0.1, 0.03, 0.1);
        for (i, t) in [42.0, 42.1, 42.2].into_iter().enumerate() {
            let out = report.step(
                &update(
                    us(t),
                    vec![matched(2, person, 0.8, PERSON, true, i as u32 + 1)],
                    vec![],
                ),
                &mut ids,
            );
            assert!(ends(&out).is_empty());
        }
        let walker = report.track_of(TrackKey(2)).unwrap();
        assert_ne!(walker, truck);
        assert_eq!(report.live().len(), 2);
        run(&mut report, &mut ids, 43.0, &[(3, r4(TRUCK), 0.8, 1)], &[]);
        run(&mut report, &mut ids, 43.1, &[(3, r4(TRUCK), 0.8, 2)], &[]);
        assert_eq!(report.track_of(TrackKey(3)), Some(truck));
    }

    /// When a track leaves its still period at a run where another of its tracker tracks is matched
    /// on a strong box, that one parts at once and starts its own track (already confirmed, with its own box).
    #[test]
    fn a_matched_tracker_track_parts_when_its_track_leaves_its_period() {
        let mut report = Report::new(one_box_leaves(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let truck = parked_truck(&mut report, &mut ids);
        run(
            &mut report,
            &mut ids,
            41.0,
            &[(1, r4(TRUCK), 0.8, 44), (2, r4(TRUCK_LEFT), 0.8, 2)],
            &[],
        );
        run(
            &mut report,
            &mut ids,
            41.1,
            &[(1, r4(TRUCK), 0.8, 45), (2, r4(TRUCK_LEFT), 0.8, 3)],
            &[],
        );
        let away = rect(0.616, 0.11, 0.107, 0.096);
        let beside = rect(0.3, 0.3, 0.06, 0.096);
        let out = run(
            &mut report,
            &mut ids,
            41.2,
            &[(1, away, 0.8, 46), (2, beside, 0.8, 4)],
            &[],
        );
        let own = report.track_of(TrackKey(2)).unwrap();
        assert_ne!(own, truck);
        assert_eq!(report.track_of(TrackKey(1)), Some(truck));
        let mut want = vec![(truck, away), (own, beside)];
        want.sort_by_key(|&(id, _)| id);
        assert_eq!(measured(&out), want);
        assert!(out.lifecycle.iter().any(
            |l| matches!(l, Lifecycle::Confirmed(s) if s.id == own && s.confirmed_us == Some(s.start_us))
        ));
        assert!(
            report
                .live()
                .iter()
                .find(|s| s.id == truck)
                .unwrap()
                .moved_us
                .is_some()
        );
    }

    /// A track started at a run is settled once in it. Tracker track 2, confirmed and parted from
    /// a car that drove off, starts a track on the truck's remembered still period; tracker track 3, sent in the same
    /// run on the truck's left part, joins that new track without its box being measured or stored a second time.
    #[test]
    fn a_track_started_at_a_run_is_settled_once_in_it() {
        let car_b = rect(0.3, 0.3, 0.12, 0.1);
        let away = rect(0.3, 0.6, 0.12, 0.1);
        let mut report = Report::new(one_box_leaves(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let times: Vec<f64> = [0.0, 0.1, 0.2]
            .into_iter()
            .chain((1..=40).map(f64::from))
            .collect();
        for (i, &t) in times.iter().enumerate() {
            let hits = i as u32 + 1;
            run(
                &mut report,
                &mut ids,
                t,
                &[(1, r4(TRUCK), 0.8, hits), (10, car_b, 0.8, hits)],
                &[],
            );
        }
        let truck = report.track_of(TrackKey(1)).unwrap();
        let b = report.track_of(TrackKey(10)).unwrap();
        // The truck's tracker track is lost (the truck is kept unseen); tracker track 2 joins car B and confirms there.
        run(
            &mut report,
            &mut ids,
            41.0,
            &[(10, car_b, 0.8, 44), (2, car_b, 0.8, 2)],
            &[1],
        );
        assert_eq!(report.track_of(TrackKey(2)), Some(b));
        run(
            &mut report,
            &mut ids,
            41.1,
            &[(10, car_b, 0.8, 45), (2, car_b, 0.8, 3)],
            &[],
        );
        // B drives off while tracker track 2 is unmatched: it parts and has no sent track.
        run(&mut report, &mut ids, 42.0, &[(10, away, 0.8, 46)], &[]);
        assert_eq!(report.track_of(TrackKey(2)), None);
        // The truck, kept for 10 s, ends; its still period is remembered.
        let out = run(&mut report, &mut ids, 51.0, &[(10, away, 0.8, 47)], &[]);
        assert_eq!(ends(&out), vec![truck]);
        let out = run(
            &mut report,
            &mut ids,
            52.0,
            &[
                (2, r4(TRUCK), 0.8, 4),
                (3, r4(TRUCK_LEFT), 0.8, 2),
                (10, away, 0.8, 48),
            ],
            &[],
        );
        let new = report.track_of(TrackKey(2)).unwrap();
        assert!(new != truck && new != b);
        assert_eq!(report.track_of(TrackKey(3)), Some(new));
        let boxes = measured(&out).iter().filter(|&&(id, _)| id == new).count();
        let samples = out.stored.iter().filter(|&&(id, _)| id == new).count();
        assert_eq!((boxes, samples), (1, 1));
        let state = report.live().into_iter().find(|s| s.id == new).unwrap();
        assert_eq!(state.samples, 1);
        assert_eq!(state.confirmed_us, Some(us(52.0)));
        // It took the truck's still period over, so it is stationary from that period's start.
        assert_eq!(state.stationary_since_us, Some(us(0.1)));
    }

    #[test]
    fn extreme_timestamps_and_degenerate_settings_do_not_panic_or_overflow() {
        let weird = ReportSettings {
            send_hits: 0,
            confirm_hits: 0,
            stationary_radius: f32::NAN,
            stationary_after_us: -10,
            moved_fraction: -1.0,
            border: f32::NAN,
            zone_entry_samples: 0,
            stationary_store_every_us: -1,
            stationary_store_delta: f32::NAN,
            part_inside: f32::NAN,
            part_min: f32::NAN,
            part_edge: f32::NAN,
            remember_us: i64::MIN,
            moved_weak_samples: 0,
            moved_sure: f32::NAN,
            stationary_leave_samples: 0,
            refind_us: i64::MIN,
            vacated_us: i64::MIN,
            vacated_inside: f32::NAN,
            vacated_around: f32::NAN,
            remember_break_us: i64::MIN,
            join_trial: false,
            trial_us: i64::MIN,
        };
        let z = zone_square(99, 0.0, 0.0, 1.0, 1.0, vec![]);
        let mut report = Report::new(weird, f32::NAN, vec![z.clone()]);
        let mut ids = id_source();
        let b = rect(0.2, 0.2, 0.1, 0.1);

        let out1 = report.step(
            &update(i64::MIN, vec![matched(1, b, 0.5, PERSON, true, 1)], vec![]),
            &mut ids,
        );
        // send_hits = 0, confirm_hits = 0 -> immediately Confirmed; zone_entry_samples = 0 treated as 1.
        assert!(matches!(
            out1.lifecycle.as_slice(),
            [Lifecycle::Confirmed(s)] if s.confirmed_us == Some(i64::MIN) && s.zones == vec![(z.id, i64::MIN)]
        ));

        let out2 = report.step(
            &update(i64::MAX, vec![matched(1, b, 0.9, PERSON, true, 2)], vec![]),
            &mut ids,
        );
        assert_eq!(out2.sample_us, i64::MAX);
        assert_eq!(out2.stored.len(), 1);

        let end_out = report.end_all(i64::MAX, EndReason::AnalysisFailed);
        assert_eq!(end_out.lifecycle.len(), 1);
        assert!(report.live().is_empty());
    }

    // --- The vacated rule: a parked object that leaves unseen ends promptly. ---

    /// Foreground cells, 80x45, whose centres lie in any of `rects`.
    fn cells(rects: &[Rect]) -> CellMask {
        let mut m = CellMask::empty(80, 45);
        for r in rects {
            for row in 0..45_u16 {
                for col in 0..80_u16 {
                    let (cx, cy) = ((f32::from(col) + 0.5) / 80.0, (f32::from(row) + 0.5) / 45.0);
                    if cx >= r.x && cx <= r.right() && cy >= r.y && cy <= r.bottom() {
                        m.set(col, row, true);
                    }
                }
            }
        }
        m
    }

    /// Every `n`th cell of the picture foreground, the pattern moving each picture: sensor noise, rain or snow.
    fn speckle(t: f64, n: u32) -> CellMask {
        let mut m = CellMask::empty(80, 45);
        let shift = (t * 20.0).round() as u32;
        for row in 0..45_u16 {
            for col in 0..80_u16 {
                let i = u32::from(row) * 80 + u32::from(col);
                if (i.wrapping_mul(7919) + shift.wrapping_mul(104_729)).is_multiple_of(n) {
                    m.set(col, row, true);
                }
            }
        }
        m
    }

    type Scene = dyn Fn(f64) -> CellMask;

    /// Gives `report` one picture's foreground cells, with no motion mask and motion reference 1.
    fn give(report: &mut Report, at_us: Us, foreground: CellMask) {
        report.motion(
            at_us,
            foreground.clone(),
            foreground,
            &CellMask::empty(80, 45),
            1,
        );
    }

    /// From `from` to `to` seconds: a picture every 0.05 s showing `scene`, and a detector run every `every` s with no
    /// box, tracker track 1 lost at the first run at or after `lost` (if given). Returns each run's time and output.
    fn unseen(
        report: &mut Report,
        ids: &mut dyn FnMut() -> Uuid,
        from: f64,
        to: f64,
        every: f64,
        mut lost: Option<f64>,
        scene: &Scene,
    ) -> Vec<(f64, ReportOut)> {
        let mut outs = Vec::new();
        let mut picture = 1;
        let mut runs = 1;
        loop {
            let t = from + every * f64::from(runs);
            if t > to + 1e-9 {
                break;
            }
            loop {
                let p = from + 0.05 * f64::from(picture);
                if p > t + 1e-9 {
                    break;
                }
                give(report, us(p), scene(p));
                picture += 1;
            }
            let lose: &[u64] = if lost.is_some_and(|l| t >= l - 1e-9) {
                lost = None;
                &[1]
            } else {
                &[]
            };
            outs.push((t, run(report, ids, t, &[], lose)));
            runs += 1;
        }
        outs
    }

    /// The first run that sends operation 3 for `id`, and the track's stored end there.
    fn ended_at(outs: &[(f64, ReportOut)], id: Uuid) -> Option<(f64, Lifecycle)> {
        outs.iter().find_map(|(t, out)| {
            ends(out).contains(&id).then(|| {
                let ended = out
                    .lifecycle
                    .iter()
                    .find(|l| matches!(l, Lifecycle::Ended(s) if s.id == id))
                    .cloned()
                    .expect("an end op comes with its lifecycle");
                (*t, ended)
            })
        })
    }

    /// The truck's box grown by `by` on every side.
    fn around_truck(by: f32) -> Rect {
        let t = r4(TRUCK);
        Rect::from_corners(t.x - by, t.y - by, t.right() + by, t.bottom() + by).unwrap()
    }

    #[test]
    fn a_still_box_is_vacated_when_its_cells_are_foreground_and_the_cells_around_it_are_not() {
        let truck = r4(TRUCK);
        let hole = cells(&[truck]);
        let (inside, around) = (0.5, 0.25);
        // (what the picture shows, the box looked at, vacated)
        let table: Vec<(&str, CellMask, Rect, bool)> = vec![
            ("its place, nothing else", hole.clone(), truck, true),
            ("nothing", cells(&[]), truck, false),
            (
                "the left half of its place",
                cells(&[r4(TRUCK_LEFT)]),
                truck,
                true,
            ),
            (
                "a third of its place",
                cells(&[rect(truck.x, truck.y, truck.w / 3.0, truck.h)]),
                truck,
                false,
            ),
            (
                "its place and a light around it",
                cells(&[around_truck(0.05)]),
                truck,
                false,
            ),
            (
                "its place and a light along one side of it",
                cells(&[
                    truck,
                    rect(truck.right(), truck.y - 0.05, 0.06, truck.h + 0.1),
                ]),
                truck,
                false,
            ),
            (
                "its place and the cells its edges cut through",
                cells(&[around_truck(0.012)]),
                truck,
                true,
            ),
            (
                "speckle on every cell in four",
                speckle(0.0, 4),
                truck,
                false,
            ),
            (
                "speckle on every cell in two",
                speckle(0.0, 2),
                truck,
                false,
            ),
            (
                "a box of fewer than four cells",
                cells(&[rect(0.3, 0.5, 0.012, 0.02)]),
                rect(0.3, 0.5, 0.012, 0.02),
                false,
            ),
            (
                "a box at the picture's corner",
                cells(&[rect(0.0, 0.0, 0.1, 0.1)]),
                rect(0.0, 0.0, 0.1, 0.1),
                true,
            ),
            (
                "a box filling the picture, with no ring",
                cells(&[rect(0.0, 0.0, 1.0, 1.0)]),
                rect(0.0, 0.0, 1.0, 1.0),
                false,
            ),
        ];
        let open = CellMask::empty(80, 45);
        for (what, picture, still, expected) in table {
            assert_eq!(
                shows_vacated(&picture, &open, still, inside, around),
                expected,
                "{what}"
            );
        }
        assert!(!shows_vacated(
            &CellMask::empty(0, 0),
            &open,
            truck,
            inside,
            around
        ));
        // The rule reads any even grid, the bins included.
        let mut coarse = CellMask::empty(20, 12);
        for (c, r) in [(14, 1), (15, 1), (16, 1), (14, 2), (15, 2), (16, 2)] {
            coarse.set(c, r, true);
        }
        assert!(shows_vacated(
            &coarse,
            &CellMask::empty(20, 12),
            rect(0.7, 0.09, 0.15, 0.16),
            inside,
            around
        ));
        // A box whose ring the picture's edge cuts to under 8 cells shows nothing; the same box
        // away from the edge does.
        let corner = rect(0.0, 0.0, 0.025, 0.0444);
        assert!(!shows_vacated(
            &cells(&[corner]),
            &open,
            corner,
            inside,
            around
        ));
        let away = rect(0.5, 0.5, 0.025, 0.0444);
        assert!(shows_vacated(&cells(&[away]), &open, away, inside, around));
        // A mask over more than half of the box shows nothing; over less, the rest of the box decides.
        let mask_cols = |n: u16| {
            let mut m = CellMask::empty(80, 45);
            for col in 57..57 + n {
                for row in 0..45 {
                    m.set(col, row, true);
                }
            }
            m
        };
        assert!(!shows_vacated(&hole, &mask_cols(5), truck, inside, around));
        assert!(shows_vacated(&hole, &mask_cols(3), truck, inside, around));
        // Masked ring cells are not counted: a ring changed where it is not masked still vetoes.
        let lit = cells(&[around_truck(0.05)]);
        assert!(!shows_vacated(&lit, &mask_cols(3), truck, inside, around));
    }

    #[test]
    fn a_kept_truck_ends_at_refind_us_unless_its_place_shows_it_left() {
        // Pictures from 40 s, runs every 0.5 s (steady-2), the tracker losing the truck at 43 s. The truck's last box is
        // at 40 s; kept, it ends at 50 s with no evidence either way.
        let truck = r4(TRUCK);
        let quiet: Box<Scene> = Box::new(|_| cells(&[]));
        let table: Vec<(&str, Box<Scene>, f64)> = vec![
            ("missed at night, its place quiet", quiet, 50.0),
            ("missed in rain or snow", Box::new(|t| speckle(t, 3)), 50.0),
            (
                "missed under heavier rain",
                Box::new(|t| speckle(t, 2)),
                50.0,
            ),
            (
                "a light comes on over it and its surroundings at 44 s",
                Box::new(|t| {
                    if t >= 44.0 {
                        cells(&[around_truck(0.08)])
                    } else {
                        cells(&[])
                    }
                }),
                50.0,
            ),
            (
                "headlights sweep across it at 44 s and 46 s",
                Box::new(|t| {
                    let beam = |start: f64| {
                        let x = 0.55 + 0.4 * ((t - start) / 0.8) as f32;
                        (start..start + 0.8)
                            .contains(&t)
                            .then(|| rect(x, 0.02, 0.12, 0.3))
                    };
                    cells(
                        &[beam(44.0), beam(46.0)]
                            .into_iter()
                            .flatten()
                            .collect::<Vec<_>>(),
                    )
                }),
                50.0,
            ),
            (
                "a person walks past in front of it from 44 s to 47 s",
                Box::new(|t| {
                    let x = 0.66 + 0.06 * (t - 44.0) as f32;
                    let person = (44.0..47.0).contains(&t).then(|| rect(x, 0.1, 0.025, 0.12));
                    cells(&person.into_iter().collect::<Vec<_>>())
                }),
                50.0,
            ),
            (
                "a person stands in front of it from 44 s to 49 s",
                Box::new(|t| {
                    let person = (44.0..49.0)
                        .contains(&t)
                        .then(|| rect(0.75, 0.1, 0.03, 0.11));
                    cells(&person.into_iter().collect::<Vec<_>>())
                }),
                50.0,
            ),
            (
                "it drives off at 45 s, out of sight between runs",
                Box::new(move |t| {
                    if t >= 45.0 {
                        cells(&[truck])
                    } else {
                        cells(&[])
                    }
                }),
                46.0,
            ),
            (
                "it pulls out to the left from 45 s at 0.1 of the width a second",
                Box::new(move |t| {
                    if t < 45.0 {
                        return cells(&[]);
                    }
                    let x = truck.x - 0.1 * (t - 45.0) as f32;
                    let car = (x > 0.0).then(|| rect(x, truck.y, truck.w, truck.h));
                    cells(&[Some(truck), car].into_iter().flatten().collect::<Vec<_>>())
                }),
                // Its place is foreground from the start (it, then the gap it leaves), and the strip of the ring it
                // drives through is less than a quarter of the ring: 1 s of pictures.
                46.0,
            ),
        ];
        for (what, scene, expected) in table {
            let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
            let mut ids = id_source();
            let id = parked_truck(&mut report, &mut ids);
            let outs = unseen(&mut report, &mut ids, 40.0, 52.0, 0.5, Some(43.0), &*scene);
            let (at, ended) = ended_at(&outs, id).unwrap_or_else(|| panic!("{what}: never ended"));
            assert_eq!(at, expected, "{what}");
            assert!(
                matches!(&ended, Lifecycle::Ended(s) if s.end == Some(EndReason::Lost) && s.last_us == us(40.0)),
                "{what}: {ended:?}"
            );
            assert!(
                outs.iter().all(|(_, o)| o
                    .lifecycle
                    .iter()
                    .all(|l| !matches!(l, Lifecycle::Started(_) | Lifecycle::Confirmed(_)))),
                "{what}: no new track"
            );
        }
    }

    #[test]
    fn a_parked_truck_missed_at_night_keeps_its_id_while_its_place_stays_quiet() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let truck = parked_truck(&mut report, &mut ids);
        // Unseen from 40 s with its place quiet but for noise, lost by the tracker at 43 s; found again on its left part at 48 s.
        let outs = unseen(&mut report, &mut ids, 40.0, 47.5, 0.5, Some(43.0), &|t| {
            speckle(t, 5)
        });
        assert!(outs.iter().all(|(_, o)| ends(o).is_empty()));
        for (i, t) in [48.0, 48.5, 49.0].into_iter().enumerate() {
            give(&mut report, us(t), speckle(t, 5));
            let out = run(
                &mut report,
                &mut ids,
                t,
                &[(2, r4(TRUCK_LEFT), 0.4, i as u32 + 1)],
                &[],
            );
            assert!(ends(&out).is_empty());
            assert!(measured(&out).iter().all(|&(id, _)| id == truck));
        }
        assert_eq!(report.track_of(TrackKey(2)), Some(truck));
    }

    #[test]
    fn a_truck_that_left_while_its_tracker_track_waited_ends_when_the_tracker_lets_it_go() {
        let truck = r4(TRUCK);
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let id = parked_truck(&mut report, &mut ids);
        // Gone at 40.2 s. While the tracker keeps track 1 waiting the track stays (the key may
        // still find the car displaced); the pictures are counted meanwhile.
        let outs = unseen(&mut report, &mut ids, 40.0, 42.0, 0.5, None, &move |t| {
            if t >= 40.2 {
                cells(&[truck])
            } else {
                cells(&[])
            }
        });
        assert!(outs.iter().all(|(_, o)| o.ops.is_empty()));
        assert_eq!(report.track_of(TrackKey(1)), Some(id));
        // The tracker lets track 1 go at 42.5 s: kept, and ended in the same run, its place having shown empty since
        // 40.25 s; the stored end is its last box.
        give(&mut report, us(42.5), cells(&[truck]));
        let out = run(&mut report, &mut ids, 42.5, &[], &[1]);
        assert_eq!(ends(&out), vec![id]);
        assert!(matches!(
            out.lifecycle.as_slice(),
            [Lifecycle::Ended(s)] if s.end == Some(EndReason::Lost) && s.last_us == us(40.0)
        ));
        // Its still period is remembered, as for any track that ends stationary: a car found on the same place within
        // remember_us takes it over and is still at once (the accepted cost when the rule ends a car that stayed).
        run(&mut report, &mut ids, 50.0, &[(2, truck, 0.8, 1)], &[]);
        let found = run(&mut report, &mut ids, 50.1, &[(2, truck, 0.8, 2)], &[]);
        assert!(matches!(
            found.lifecycle.as_slice(),
            [Lifecycle::Started(s)] if s.id != id && s.stationary_since_us == Some(us(0.1))
        ));
    }

    /// A parked car shifts five cells and stops while unseen; the tracker's key survives its
    /// misses and finds it displaced. The track is not kept while its key waits, so the displacement moves it and its
    /// departure counts, exactly as with the rule off.
    #[test]
    fn a_car_displaced_while_its_key_waits_moves_as_with_the_rule_off() {
        let h = 4.0 / 45.0;
        let parked = rect(0.4, 0.4, 0.1, h);
        let displaced = rect(0.4625, 0.4, 0.1, h);
        let scene = move |t: f64| {
            if t >= 60.5 {
                cells(&[rect(0.4, 0.4, 0.0625, h), rect(0.5, 0.4, 0.0625, h)])
            } else {
                cells(&[])
            }
        };
        let night = |settings: ReportSettings| {
            let mut report = Report::new(settings, ASPECT_16_9, vec![]);
            let mut ids = id_source();
            together(&mut report, &mut ids, 0.0, 60.0, 1, &[(1, parked)]);
            let mut outs = Vec::new();
            for (hits, t) in (64..).zip([61.0, 62.0, 63.0, 64.0, 65.0]) {
                for p in 1..=20 {
                    let at = t - 1.0 + 0.05 * f64::from(p);
                    give(&mut report, us(at), scene(at));
                }
                let boxes: &[(u64, Rect, f32, u32)] = if t >= 63.0 {
                    &[(1, displaced, 0.8, hits)]
                } else {
                    &[]
                };
                outs.push(run(&mut report, &mut ids, t, boxes, &[]));
            }
            (outs, report.live().into_iter().cloned().collect::<Vec<_>>())
        };
        let (on, live_on) = night(ReportSettings::default());
        let (off, live_off) = night(ReportSettings {
            vacated_us: 0,
            ..ReportSettings::default()
        });
        assert_eq!(on, off);
        assert_eq!(live_on, live_off);
        let [car] = live_on.as_slice() else {
            panic!("{live_on:?}");
        };
        assert_eq!(car.moved_us, Some(us(63.0)));
        assert_eq!(car.stationary_since_us, None);
    }

    /// A kept truck found again on a new key whose second strong sighting comes at the run its
    /// evidence completes is joined, not ended.
    #[test]
    fn a_kept_truck_found_again_on_the_run_its_evidence_completes_is_joined() {
        let truck = r4(TRUCK);
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let id = parked_truck(&mut report, &mut ids);
        let lit = move |t: f64| {
            if t >= 45.0 {
                cells(&[truck])
            } else {
                cells(&[])
            }
        };
        let outs = unseen(&mut report, &mut ids, 40.0, 45.0, 0.5, Some(43.0), &lit);
        assert!(outs.iter().all(|(_, o)| ends(o).is_empty()));
        for p in 1..=10 {
            let at = 45.0 + 0.05 * f64::from(p);
            give(&mut report, us(at), lit(at));
        }
        run(&mut report, &mut ids, 45.5, &[(2, truck, 0.8, 1)], &[]);
        for p in 11..=20 {
            let at = 45.0 + 0.05 * f64::from(p);
            give(&mut report, us(at), lit(at));
        }
        let out = run(&mut report, &mut ids, 46.0, &[(2, truck, 0.8, 2)], &[]);
        assert!(ends(&out).is_empty(), "{out:?}");
        assert_eq!(measured(&out), vec![(id, truck)]);
        assert_eq!(report.track_of(TrackKey(2)), Some(id));
    }

    /// A key that parts from one parked car onto a kept neighbour joins it at the run the
    /// neighbour's evidence completes, rather than the neighbour ending first.
    #[test]
    fn a_parting_key_joins_a_kept_neighbour_on_the_run_its_evidence_completes() {
        let car_a = rect(0.2, 0.3, 0.12, 0.1);
        let car_b = rect(0.5, 0.3, 0.12, 0.1);
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        together(
            &mut report,
            &mut ids,
            0.0,
            40.0,
            1,
            &[(1, car_a), (2, car_b)],
        );
        let id_of = |report: &Report, key| report.track_of(TrackKey(key)).unwrap();
        let (a, b) = (id_of(&report, 1), id_of(&report, 2));
        for p in 1..=20 {
            give(&mut report, us(40.0 + 0.05 * f64::from(p)), cells(&[car_b]));
        }
        // B lost and kept; key 3 joins A.
        run(
            &mut report,
            &mut ids,
            41.0,
            &[(1, car_a, 0.8, 44), (3, car_a, 0.8, 2)],
            &[2],
        );
        assert_eq!(report.live().len(), 2);
        give(&mut report, us(41.05), cells(&[car_b]));
        give(&mut report, us(41.1), cells(&[car_b]));
        // B's place has shown empty for 1.05 s, but key 3 parts onto it at this run: it joins B.
        let out = run(
            &mut report,
            &mut ids,
            41.1,
            &[(1, car_a, 0.8, 45), (3, car_b, 0.8, 3)],
            &[],
        );
        assert!(ends(&out).is_empty(), "{out:?}");
        assert_eq!(report.track_of(TrackKey(3)), Some(b));
        assert_eq!(measured(&out), vec![(a, car_a), (b, car_b)]);
    }

    /// Evidence completing on the run that refind_us expires gives the same end either way: lost,
    /// the period remembered.
    #[test]
    fn evidence_and_expiry_on_one_run_end_the_track_the_same_way() {
        let truck = r4(TRUCK);
        let night = |settings: ReportSettings| {
            let mut report = Report::new(settings, ASPECT_16_9, vec![]);
            let mut ids = id_source();
            parked_truck(&mut report, &mut ids);
            let mut outs = unseen(
                &mut report,
                &mut ids,
                40.0,
                50.0,
                0.5,
                Some(43.0),
                &move |t| {
                    if t >= 49.0 {
                        cells(&[truck])
                    } else {
                        cells(&[])
                    }
                },
            );
            run(&mut report, &mut ids, 51.0, &[(2, truck, 0.8, 1)], &[]);
            outs.push((
                51.1,
                run(&mut report, &mut ids, 51.1, &[(2, truck, 0.8, 2)], &[]),
            ));
            outs
        };
        let on = night(ReportSettings::default());
        assert_eq!(
            on,
            night(ReportSettings {
                vacated_us: 0,
                ..ReportSettings::default()
            })
        );
        assert!(on.iter().any(|(t, o)| *t == 50.0 && ends(o).len() == 1));
    }

    #[test]
    fn a_track_measured_at_every_run_never_ends_whatever_its_place_shows() {
        let truck = r4(TRUCK);
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let id = parked_truck(&mut report, &mut ids);
        for (hits, i) in (41..).zip(1..=20) {
            let t = 40.0 + 0.5 * f64::from(i);
            for p in 1..=10 {
                let at = t - 0.5 + 0.05 * f64::from(p);
                give(&mut report, us(at), cells(&[truck]));
            }
            let out = run(&mut report, &mut ids, t, &[(1, truck, 0.3, hits)], &[]);
            assert!(ends(&out).is_empty(), "at {t}");
            assert_eq!(measured(&out), vec![(id, truck)]);
        }
        // Measured last at 50 s, then unseen with its place empty from the next picture, 50.05 s, and let go by the
        // tracker at 50.5 s: 1 s of pictures to look at by the 51.5 s run.
        let outs = unseen(
            &mut report,
            &mut ids,
            50.0,
            52.0,
            0.5,
            Some(50.5),
            &move |_| cells(&[truck]),
        );
        assert_eq!(ended_at(&outs, id).map(|(t, _)| t), Some(51.5));
    }

    #[test]
    fn a_run_looks_only_at_the_pictures_up_to_its_own_time() {
        let truck = r4(TRUCK);
        let scene = move |t: f64| {
            if (45.0..=46.0).contains(&t) {
                cells(&[truck])
            } else {
                cells(&[])
            }
        };
        // Interleaved: pictures given up to each run.
        let mut a = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids_a = id_source();
        let id = parked_truck(&mut a, &mut ids_a);
        let outs_a = unseen(&mut a, &mut ids_a, 40.0, 47.0, 0.5, Some(43.0), &scene);
        // Ahead: every picture to 47 s given before the first run (the detector far behind).
        let mut b = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids_b = id_source();
        parked_truck(&mut b, &mut ids_b);
        for p in 1..=140 {
            let t = 40.0 + 0.05 * f64::from(p);
            give(&mut b, us(t), scene(t));
        }
        let mut outs_b = Vec::new();
        for r in 1..=14 {
            let t = 40.0 + 0.5 * f64::from(r);
            let lost: &[u64] = if (t - 43.0).abs() < 1e-9 { &[1] } else { &[] };
            outs_b.push((t, run(&mut b, &mut ids_b, t, &[], lost)));
        }
        assert_eq!(outs_a, outs_b);
        // Vacated from 45 s to 46 s: the 46 s run ends it, though the pictures after it, quiet again, were given first.
        assert_eq!(ended_at(&outs_b, id).map(|(t, _)| t), Some(46.0));
    }

    #[test]
    fn a_break_in_the_pictures_starts_the_count_again() {
        let truck = r4(TRUCK);
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let id = parked_truck(&mut report, &mut ids);
        run(&mut report, &mut ids, 43.0, &[], &[1]);
        for p in 0..=12 {
            give(&mut report, us(45.0 + 0.05 * f64::from(p)), cells(&[truck]));
        }
        // A picture back in time: the count starts again from it.
        give(&mut report, us(45.3), cells(&[truck]));
        for p in 1..=20 {
            give(&mut report, us(45.3 + 0.05 * f64::from(p)), cells(&[truck]));
        }
        assert!(ends(&run(&mut report, &mut ids, 46.0, &[], &[])).is_empty());
        assert_eq!(ends(&run(&mut report, &mut ids, 46.3, &[], &[])), vec![id]);
    }

    /// Pictures that show the box vacated count in a row only while they are no more than 0.5 s
    /// apart.
    #[test]
    fn pictures_more_than_half_a_second_apart_start_the_count_again() {
        let truck = r4(TRUCK);
        // 0.5 s apart: continuous, 44 s to 45 s, and the 45 s run ends it.
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let id = parked_truck(&mut report, &mut ids);
        run(&mut report, &mut ids, 43.0, &[], &[1]);
        for t in [44.0, 44.5, 45.0] {
            give(&mut report, us(t), cells(&[truck]));
        }
        assert_eq!(ends(&run(&mut report, &mut ids, 45.0, &[], &[])), vec![id]);
        // 1.5 s apart, with no picture between: the count starts again at the second; the pictures after it end the
        // track a second later.
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let id = parked_truck(&mut report, &mut ids);
        run(&mut report, &mut ids, 43.0, &[], &[1]);
        give(&mut report, us(44.0), cells(&[truck]));
        give(&mut report, us(45.5), cells(&[truck]));
        assert!(ends(&run(&mut report, &mut ids, 45.5, &[], &[])).is_empty());
        for p in 1..=19 {
            give(&mut report, us(45.5 + 0.05 * f64::from(p)), cells(&[truck]));
        }
        assert!(ends(&run(&mut report, &mut ids, 46.45, &[], &[])).is_empty());
        give(&mut report, us(46.5), cells(&[truck]));
        assert_eq!(ends(&run(&mut report, &mut ids, 46.5, &[], &[])), vec![id]);
    }

    /// When the pictures held between runs pass 600 the oldest go, and every count starts again
    /// from the first picture still held.
    #[test]
    fn pictures_dropped_past_600_start_the_count_again() {
        let truck = r4(TRUCK);
        let scene = move |t: f64| {
            if t >= 44.0 {
                cells(&[truck])
            } else {
                cells(&[])
            }
        };
        // Pictures every 0.02 s, so the ones dropped leave no gap over 0.5 s. Vacated from 44 s; at the 44.5 s run the
        // count holds 0.5 s.
        let setup = |report: &mut Report, ids: &mut dyn FnMut() -> Uuid| {
            let id = parked_truck(report, ids);
            unseen(report, ids, 40.0, 44.5, 0.5, Some(43.0), &scene);
            id
        };
        // Without a drop, the pictures to 45.5 s given before the 45.5 s run end the track there.
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let id = setup(&mut report, &mut ids);
        for p in 1..=50 {
            give(&mut report, us(44.5 + 0.02 * f64::from(p)), cells(&[truck]));
        }
        assert_eq!(ends(&run(&mut report, &mut ids, 45.5, &[], &[])), vec![id]);
        // 610 pictures to 56.7 s given before it: the 10 oldest (to 44.7 s) go, and the count starts again at 44.72 s,
        // so the 45.5 s run does not end the track and the 46 s run does.
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let id = setup(&mut report, &mut ids);
        for p in 1..=610 {
            give(&mut report, us(44.5 + 0.02 * f64::from(p)), cells(&[truck]));
        }
        assert!(ends(&run(&mut report, &mut ids, 45.5, &[], &[])).is_empty());
        assert_eq!(ends(&run(&mut report, &mut ids, 46.0, &[], &[])), vec![id]);
    }

    /// 1,200 pictures, each with a new motion reference, given with no run between: 600 pictures
    /// are held, and only their 600 masks; a run that looks at them all leaves one, the latest.
    #[test]
    fn review_122_item_5_masks_go_with_the_pictures_dropped_past_600() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        parked_truck(&mut report, &mut ids);
        for p in 1..=1200_u32 {
            let mut mask = CellMask::empty(80, 45);
            mask.set((p % 80) as u16, 0, true);
            report.motion(
                us(40.0 + 0.05 * f64::from(p)),
                cells(&[]),
                cells(&[]),
                &mask,
                u64::from(p) + 1,
            );
            assert!(report.masks.len() <= PICTURES_MAX, "after {p}");
        }
        assert_eq!(report.pictures.len(), PICTURES_MAX);
        assert_eq!(report.masks.len(), PICTURES_MAX);
        assert!(
            report
                .pictures
                .iter()
                .zip(&report.masks)
                .all(|(p, m)| p.reference == m.0)
        );
        run(&mut report, &mut ids, 100.0, &[], &[]);
        assert!(report.pictures.is_empty());
        assert_eq!(report.masks.len(), 1);
        // A picture back in time drops what is held, masks included; the next picture's mask is the only one kept.
        give(&mut report, us(100.05), cells(&[]));
        give(&mut report, us(100.0), cells(&[]));
        assert_eq!(report.masks.len(), 1);
        assert_eq!(report.pictures.len(), 1);
    }

    /// On the 50 s run three things meet: the truck (last measured at 40 s) reaches `refind_us`,
    /// its place has shown empty for over 1 s (from 48.65 s, after a new key's first sighting at 48.6 s), and that key's
    /// second strong sighting finds it. The hard expiry comes first: the truck's ID ends `lost` with its stored end at
    /// 40 s, its period remembered, and the key starts a new ID that takes the period over and is still at once. The
    /// same with the vacated rule off.
    #[test]
    fn review_122_item_7_at_exactly_refind_us_the_track_ends_before_a_re_find_joins_it() {
        let truck = r4(TRUCK);
        let night = |settings: ReportSettings| {
            let mut report = Report::new(settings, ASPECT_16_9, vec![]);
            let mut ids = id_source();
            let id = parked_truck(&mut report, &mut ids);
            let scene = move |t: f64| {
                if t > 48.6 {
                    cells(&[truck])
                } else {
                    cells(&[])
                }
            };
            let mut outs = unseen(&mut report, &mut ids, 40.0, 48.5, 0.5, Some(43.0), &scene);
            for p in 1..=2 {
                give(
                    &mut report,
                    us(48.5 + 0.05 * f64::from(p)),
                    scene(48.5 + 0.05 * f64::from(p)),
                );
            }
            outs.push((
                48.6,
                run(&mut report, &mut ids, 48.6, &[(2, truck, 0.8, 1)], &[]),
            ));
            for p in 1..=28 {
                let at = 48.6 + 0.05 * f64::from(p);
                give(&mut report, us(at), scene(at));
            }
            assert_eq!(report.live().len(), 1);
            let out = run(&mut report, &mut ids, 50.0, &[(2, truck, 0.8, 2)], &[]);
            (id, outs, out)
        };
        let (id, outs, out) = night(ReportSettings::default());
        assert!(outs.iter().all(|(_, o)| ends(o).is_empty()));
        assert_eq!(ends(&out), vec![id]);
        let ended = out.lifecycle.iter().find_map(|l| match l {
            Lifecycle::Ended(s) => Some(s.clone()),
            _ => None,
        });
        let found = out.lifecycle.iter().find_map(|l| match l {
            Lifecycle::Started(s) => Some(s.clone()),
            _ => None,
        });
        let (Some(ended), Some(found)) = (ended, found) else {
            panic!("{:?}", out.lifecycle);
        };
        assert_eq!(out.lifecycle.len(), 2);
        assert_eq!(ended.id, id);
        assert_eq!(ended.end, Some(EndReason::Lost));
        assert_eq!(ended.last_us, us(40.0));
        assert_ne!(found.id, id);
        assert_eq!(found.stationary_since_us, Some(us(0.1)));
        let (_, outs_off, out_off) = night(ReportSettings {
            vacated_us: 0,
            ..ReportSettings::default()
        });
        assert_eq!((outs, out), (outs_off, out_off));
    }

    #[test]
    fn the_vacated_rule_is_off_with_keeping_or_on_its_own() {
        let truck = r4(TRUCK);
        let gone = move |t: f64| {
            if t >= 40.2 {
                cells(&[truck])
            } else {
                cells(&[])
            }
        };
        // refind_us 0: no keeping and no vacated rule; the track ends only when the tracker ends it, at 43 s.
        let mut report = Report::new(periods_only(), ASPECT_16_9, vec![]);
        assert!(!report.watches_places());
        let mut ids = id_source();
        let id = parked_truck(&mut report, &mut ids);
        let outs = unseen(&mut report, &mut ids, 40.0, 44.0, 0.5, Some(43.0), &gone);
        assert_eq!(ended_at(&outs, id).map(|(t, _)| t), Some(43.0));
        // vacated_us 0, or vacated_inside out of range: kept to refind_us.
        for settings in [
            ReportSettings {
                vacated_us: 0,
                ..ReportSettings::default()
            },
            ReportSettings {
                vacated_inside: 0.0,
                ..ReportSettings::default()
            },
            ReportSettings {
                vacated_inside: f32::NAN,
                ..ReportSettings::default()
            },
        ] {
            let mut report = Report::new(settings, ASPECT_16_9, vec![]);
            assert!(!report.watches_places());
            let id = parked_truck(&mut report, &mut ids);
            let outs = unseen(&mut report, &mut ids, 40.0, 52.0, 0.5, Some(43.0), &gone);
            assert_eq!(ended_at(&outs, id).map(|(t, _)| t), Some(50.0));
        }
    }

    #[test]
    fn the_bound_on_each_run_spacing() {
        // Driven off at 45 s, out of sight: 1 s of pictures, then the next run. Steady-1 runs each second, steady-2
        // each half, a gate schedule at every 0.1 s tick while the empty place is motion.
        let truck = r4(TRUCK);
        for (every, expected) in [
            (1.0, 46.0),
            (0.5, 46.0),
            (0.1, 46.0),
            (0.3, 46.0),
            (0.7, 46.3),
        ] {
            let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
            let mut ids = id_source();
            let id = parked_truck(&mut report, &mut ids);
            let outs = unseen(
                &mut report,
                &mut ids,
                40.0,
                52.0,
                every,
                Some(43.0),
                &move |t| {
                    if t >= 45.0 {
                        cells(&[truck])
                    } else {
                        cells(&[])
                    }
                },
            );
            let at = ended_at(&outs, id).map(|(t, _)| t).expect("ended");
            assert!((at - expected).abs() < 1e-6, "every {every}: {at}");
        }
    }

    #[test]
    fn degenerate_vacated_settings_and_extreme_picture_times_do_not_panic() {
        let truck = r4(TRUCK);
        for (vacated_us, around) in [(i64::MAX, f32::NAN), (1, -1.0), (1, f32::INFINITY)] {
            let mut report = Report::new(
                ReportSettings {
                    vacated_us,
                    vacated_around: around,
                    ..ReportSettings::default()
                },
                ASPECT_16_9,
                vec![],
            );
            let mut ids = id_source();
            parked_truck(&mut report, &mut ids);
            give(&mut report, i64::MAX, cells(&[truck]));
            give(&mut report, i64::MIN, cells(&[truck]));
            give(&mut report, us(40.5), CellMask::empty(0, 0));
            give(&mut report, us(41.0), CellMask::empty(3, 1));
            give(&mut report, us(41.5), cells(&[truck]));
            give(&mut report, us(43.0), cells(&[truck]));
            run(&mut report, &mut ids, 43.0, &[], &[1]);
            run(&mut report, &mut ids, 43.5, &[], &[]);
            report.end_all(i64::MAX, EndReason::Stalled);
            give(&mut report, i64::MAX, cells(&[truck]));
            run(&mut report, &mut ids, 44.0, &[], &[]);
        }
    }

    /// A car of 8 by 4 motion cells parked from 0 to 40 s on key 1, its key lost at 43 s (kept).
    fn kept_car(report: &mut Report, ids: &mut dyn FnMut() -> Uuid, place: Rect) -> Uuid {
        give(report, 0, CellMask::empty(80, 45));
        together(report, ids, 0.0, 40.0, 1, &[(1, place)]);
        let id = report.track_of(TrackKey(1)).unwrap();
        for p in 1..=60 {
            give(report, us(40.0 + 0.05 * f64::from(p)), cells(&[]));
        }
        run(report, ids, 43.0, &[], &[1]);
        assert_eq!(report.live().len(), 1);
        id
    }

    /// A tracked person standing in front of a kept car, covering 20 of its 32 cells for 5 s,
    /// does not end it; the same pictures with nobody tracked do.
    #[test]
    fn a_tracked_person_covering_a_kept_car_does_not_end_it() {
        let h = 4.0 / 45.0;
        let place = rect(0.4, 0.4, 0.1, h);
        let person = rect(0.4, 0.4, 0.0625, h);
        let night = |tracked: bool| {
            let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
            let mut ids = id_source();
            let car = kept_car(&mut report, &mut ids, place);
            let mut end = None;
            for (hits, r) in (1..).zip(1..=16) {
                let t = 43.0 + 0.5 * f64::from(r);
                for p in 1..=10 {
                    let at = t - 0.5 + 0.05 * f64::from(p);
                    let shown = if (44.0..49.0).contains(&at) {
                        cells(&[person])
                    } else {
                        cells(&[])
                    };
                    give(&mut report, us(at), shown);
                }
                let m = if tracked && (44.0..49.0).contains(&t) {
                    vec![matched(2, person, 0.8, PERSON, true, hits)]
                } else {
                    vec![]
                };
                let out = report.step(&update(us(t), m, vec![]), &mut ids);
                if ends(&out).contains(&car) {
                    end.get_or_insert(t);
                }
            }
            end
        };
        // Tracked: kept to refind_us, 10 s after its last box at 40 s.
        assert_eq!(night(true), Some(50.0));
        // Untracked, the same pictures pass for its place emptied.
        assert_eq!(night(false), Some(45.0));
    }

    /// A light confined to a kept truck's box can end it (the accepted cost); found again, the
    /// truck takes its remembered still period over and is still, drawn faint, at once, under a new ID.
    #[test]
    fn a_light_confined_to_a_kept_truck_may_end_it_and_found_again_it_is_still_at_once() {
        let truck = r4(TRUCK);
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let id = parked_truck(&mut report, &mut ids);
        let lit = move |t: f64| {
            if (44.0..47.0).contains(&t) {
                cells(&[truck])
            } else {
                cells(&[])
            }
        };
        let outs = unseen(&mut report, &mut ids, 40.0, 47.5, 0.5, Some(43.0), &lit);
        assert_eq!(ended_at(&outs, id).map(|(t, _)| t), Some(45.0));
        run(&mut report, &mut ids, 48.0, &[(2, truck, 0.4, 1)], &[]);
        let found = run(&mut report, &mut ids, 48.1, &[(2, truck, 0.4, 2)], &[]);
        assert!(matches!(
            found.lifecycle.as_slice(),
            [Lifecycle::Started(s)] if s.id != id && s.stationary_since_us == Some(us(0.1))
        ));
    }

    /// A kept car whose box a kept neighbour's overlaps is not ended by pictures of its place: the neighbour leaving
    /// would empty part of it.
    #[test]
    fn a_kept_car_overlapped_by_a_kept_neighbour_waits_for_refind_us() {
        let a = rect(0.30, 0.40, 0.12, 0.10);
        let b = rect(0.40, 0.40, 0.12, 0.10);
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        together(&mut report, &mut ids, 0.0, 40.0, 1, &[(1, a), (2, b)]);
        let ids_ab = (
            report.track_of(TrackKey(1)).unwrap(),
            report.track_of(TrackKey(2)).unwrap(),
        );
        let mut outs = Vec::new();
        for r in 1..=24 {
            let t = 40.0 + 0.5 * f64::from(r);
            for p in 1..=10 {
                let at = t - 0.5 + 0.05 * f64::from(p);
                give(
                    &mut report,
                    us(at),
                    if at >= 44.0 { cells(&[a]) } else { cells(&[]) },
                );
            }
            let lost: &[u64] = if t == 43.0 { &[1, 2] } else { &[] };
            outs.push((t, run(&mut report, &mut ids, t, &[], lost)));
        }
        assert_eq!(ended_at(&outs, ids_ab.0).map(|(t, _)| t), Some(50.0));
        assert_eq!(ended_at(&outs, ids_ab.1).map(|(t, _)| t), Some(50.0));
    }

    /// Two overlapping kept cars, A last measured at 40 s and B at 42 s; B's place shows empty from
    /// 48.9 s. A expires at the 50 s run, but it was live while the pictures before that run were taken, so they say
    /// nothing about B and B is not ended at 50 s. Once A has gone, 1 s of pictures with nothing over B ends it.
    #[test]
    fn review_122_item_1_a_neighbour_expiring_at_a_run_still_covers_the_pictures_taken_before_it() {
        let a = rect(0.30, 0.40, 0.12, 0.10);
        let b = rect(0.40, 0.40, 0.12, 0.10);
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        give(&mut report, 0, CellMask::empty(80, 45));
        together(&mut report, &mut ids, 0.0, 40.0, 1, &[(1, a), (2, b)]);
        let (id_a, id_b) = (
            report.track_of(TrackKey(1)).unwrap(),
            report.track_of(TrackKey(2)).unwrap(),
        );
        for (t, hits) in [(41.0, 44), (42.0, 45)] {
            for p in 1..=20 {
                give(&mut report, us(t - 1.0 + 0.05 * f64::from(p)), cells(&[]));
            }
            run(&mut report, &mut ids, t, &[(2, b, 0.8, hits)], &[]);
        }
        let mut outs = Vec::new();
        for r in 1..=22 {
            let t = 42.0 + 0.5 * f64::from(r);
            for p in 1..=10 {
                let at = t - 0.5 + 0.05 * f64::from(p);
                let shown = if at >= 48.9 { cells(&[b]) } else { cells(&[]) };
                give(&mut report, us(at), shown);
            }
            let lost: &[u64] = match t {
                43.0 => &[1],
                44.0 => &[2],
                _ => &[],
            };
            outs.push((t, run(&mut report, &mut ids, t, &[], lost)));
        }
        assert_eq!(ended_at(&outs, id_a).map(|(t, _)| t), Some(50.0));
        assert_eq!(ended_at(&outs, id_b).map(|(t, _)| t), Some(51.5));
    }

    /// The kept truck's place shows empty from 44.0 s to 44.4 s, a source reset follows, and from
    /// 44.6 s to 45.0 s it shows empty again, at the same picture size and with no gap past either limit. The count
    /// starts again at 44.6 s, so the 45.0 s run does not end the truck; without the boundary it does.
    #[test]
    fn review_122_item_2_a_source_boundary_starts_the_count_again() {
        let truck = r4(TRUCK);
        let night = |boundary: bool| {
            let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
            let mut ids = id_source();
            let id = parked_truck(&mut report, &mut ids);
            let mut outs = unseen(&mut report, &mut ids, 40.0, 44.0, 0.5, Some(43.0), &|_| {
                cells(&[])
            });
            for p in 0..=8 {
                give(&mut report, us(44.0 + 0.05 * f64::from(p)), cells(&[truck]));
            }
            if boundary {
                report.source_boundary();
            }
            for p in 0..=8 {
                give(&mut report, us(44.6 + 0.05 * f64::from(p)), cells(&[truck]));
            }
            outs.push((45.0, run(&mut report, &mut ids, 45.0, &[], &[])));
            for t in [45.5, 46.0] {
                for p in 1..=10 {
                    give(
                        &mut report,
                        us(t - 0.5 + 0.05 * f64::from(p)),
                        cells(&[truck]),
                    );
                }
                outs.push((t, run(&mut report, &mut ids, t, &[], &[])));
            }
            ended_at(&outs, id).map(|(t, _)| t)
        };
        assert_eq!(night(false), Some(45.0));
        assert_eq!(night(true), Some(46.0));
    }

    /// A car of 8 by 4 cells, last measured at 40 s, is ended by the vacated rule at 45 s. (a) At
    /// 46 s a second car starts half a box to its right, overlapping its place but too far off to take its period over;
    /// with the rule off it would have ended the kept car and cleared the period, and so it clears it now: a third car
    /// starting on the first one's place at 47 s is not still. (b) After a false early end, the same car found again
    /// before 50 s still takes its period over and is still at once.
    #[test]
    fn review_122_item_3_a_conflicting_arrival_clears_the_period_of_a_car_ended_early() {
        let h = 4.0 / 45.0;
        let place = rect(0.4, 0.4, 0.1, h);
        let beside = rect(0.45, 0.4, 0.1, h);
        let ended_early = |report: &mut Report, ids: &mut dyn FnMut() -> Uuid| {
            let car = kept_car(report, ids, place);
            let mut outs = Vec::new();
            for r in 1..=4 {
                let t = 43.0 + 0.5 * f64::from(r);
                for p in 1..=10 {
                    let at = t - 0.5 + 0.05 * f64::from(p);
                    let shown = if at >= 44.0 {
                        cells(&[place])
                    } else {
                        cells(&[])
                    };
                    give(report, us(at), shown);
                }
                outs.push((t, run(report, ids, t, &[], &[])));
            }
            assert_eq!(ended_at(&outs, car).map(|(t, _)| t), Some(45.0));
        };
        let first_state = |out: &ReportOut| match out.lifecycle.as_slice() {
            [Lifecycle::Started(s) | Lifecycle::Confirmed(s)] => s.clone(),
            other => panic!("{other:?}"),
        };
        // (a) The three cars.
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        ended_early(&mut report, &mut ids);
        run(&mut report, &mut ids, 45.9, &[(2, beside, 0.8, 1)], &[]);
        let second = run(&mut report, &mut ids, 46.0, &[(2, beside, 0.8, 2)], &[]);
        assert_eq!(first_state(&second).stationary_since_us, None);
        run(
            &mut report,
            &mut ids,
            46.9,
            &[(2, beside, 0.8, 3), (3, place, 0.8, 1)],
            &[],
        );
        let third = run(
            &mut report,
            &mut ids,
            47.0,
            &[(2, beside, 0.8, 4), (3, place, 0.8, 2)],
            &[],
        );
        let third = third
            .lifecycle
            .iter()
            .find_map(|l| match l {
                Lifecycle::Started(s) if s.last_rect == place => Some(s.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(third.stationary_since_us, None);
        // (b) The same car found again.
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        ended_early(&mut report, &mut ids);
        run(&mut report, &mut ids, 47.9, &[(2, place, 0.8, 1)], &[]);
        let found = run(&mut report, &mut ids, 48.0, &[(2, place, 0.8, 2)], &[]);
        assert_eq!(first_state(&found).stationary_since_us, Some(us(0.1)));
    }

    /// A person covers 20 of a kept car's 32 cells from 44 s, and the detector sees the person
    /// strongly for the first time at the 45 s run (one hit, not yet sent). That sighting stops the car's count at the
    /// run: no end at 45 s. Seen again at 45.5 s, the person is sent and covers the car to `refind_us`; seen once only,
    /// the count starts again after 45 s and ends the car at 46.5 s. Never seen, the car ends at 45 s.
    #[test]
    fn review_122_item_4_a_first_strong_sighting_over_a_kept_car_stops_its_count() {
        let h = 4.0 / 45.0;
        let place = rect(0.4, 0.4, 0.1, h);
        let person = rect(0.4, 0.4, 0.0625, h);
        let night = |sightings: &[(f64, u32)]| {
            let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
            let mut ids = id_source();
            let car = kept_car(&mut report, &mut ids, place);
            for r in 1..=16 {
                let t = 43.0 + 0.5 * f64::from(r);
                for p in 1..=10 {
                    let at = t - 0.5 + 0.05 * f64::from(p);
                    let shown = if at >= 44.0 {
                        cells(&[person])
                    } else {
                        cells(&[])
                    };
                    give(&mut report, us(at), shown);
                }
                let m = sightings
                    .iter()
                    .filter(|&&(s, _)| (s - t).abs() < 1e-9)
                    .map(|&(_, hits)| matched(2, person, 0.8, PERSON, true, hits))
                    .collect();
                let out = report.step(&update(us(t), m, vec![]), &mut ids);
                if ends(&out).contains(&car) {
                    return Some(t);
                }
            }
            None
        };
        assert_eq!(night(&[]), Some(45.0));
        let tracked: Vec<(f64, u32)> = (0..10)
            .map(|i| (45.0 + 0.5 * f64::from(i), i + 1))
            .collect();
        assert_eq!(night(&tracked), Some(50.0));
        assert_eq!(night(&[(45.0, 1)]), Some(46.5));
    }

    /// When the pictures cannot tell, a kept car waits for refind_us. Its place empties at 44 s;
    /// it ends at 45 s when the pictures can tell.
    #[test]
    fn a_kept_car_waits_for_refind_us_when_the_pictures_cannot_tell() {
        let h = 4.0 / 45.0;
        let place = rect(0.4, 0.4, 0.1, h);
        let corner = rect(0.0, 0.0, 0.025, 0.0444);
        let mut half_masked = CellMask::empty(80, 45);
        for col in 32..37 {
            for row in 18..22 {
                half_masked.set(col, row, true);
            }
        }
        // (what, the car's place, the mask, the motion reference of each picture, when it ends)
        type Reference = fn(f64) -> u64;
        let cases: Vec<(&str, Rect, CellMask, Reference, f64)> = vec![
            (
                "the pictures can tell",
                place,
                CellMask::empty(80, 45),
                |_| 1,
                45.0,
            ),
            (
                "a ring the picture's edge cuts short",
                corner,
                CellMask::empty(80, 45),
                |_| 1,
                50.0,
            ),
            (
                "a mask over 20 of its 32 cells",
                place,
                half_masked,
                |_| 1,
                50.0,
            ),
            (
                "the motion model starting again at 41 s",
                place,
                CellMask::empty(80, 45),
                |t| if t < 41.0 { 1 } else { 2 },
                50.0,
            ),
            (
                "a new mask or picture size at 44.5 s",
                place,
                CellMask::empty(80, 45),
                |t| if t < 44.5 { 1 } else { 2 },
                50.0,
            ),
            (
                "the motion model starting again at 20 s, before its last box",
                place,
                CellMask::empty(80, 45),
                |t| if t < 20.0 { 1 } else { 2 },
                45.0,
            ),
        ];
        for (what, at, mask, reference, expected) in cases {
            let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
            let mut ids = id_source();
            for p in 0..=400 {
                let t = 0.1 * f64::from(p);
                report.motion(us(t), cells(&[]), cells(&[]), &mask, reference(t));
            }
            together(&mut report, &mut ids, 0.0, 40.0, 1, &[(1, at)]);
            let car = report.track_of(TrackKey(1)).unwrap();
            let mut end = None;
            for r in 1..=20 {
                let t = 40.0 + 0.5 * f64::from(r);
                for p in 1..=10 {
                    let pt = t - 0.5 + 0.05 * f64::from(p);
                    let shown = if pt >= 44.0 { cells(&[at]) } else { cells(&[]) };
                    report.motion(us(pt), shown.clone(), shown, &mask, reference(pt));
                }
                let lost: &[u64] = if t == 43.0 { &[1] } else { &[] };
                let out = run(&mut report, &mut ids, t, &[], lost);
                if ends(&out).contains(&car) {
                    end.get_or_insert(t);
                }
            }
            assert_eq!(end, Some(expected), "{what}");
        }
    }

    // --- Keeping still tracks through stream breaks, hijacks and short losses ---

    /// What a new tracker track on the parked truck's place starts as, `after` seconds after `end_all` with `reason`
    /// ends the truck at 41 s: its stationary-since time.
    fn found_after_end_all(reason: EndReason, after: f64) -> Option<Us> {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let id = parked_truck(&mut report, &mut ids);
        let out = report.end_all(us(41.0), reason);
        assert_eq!(ends(&out), vec![id]);
        let t = 41.0 + after;
        run(&mut report, &mut ids, t, &[(2, r4(TRUCK), 0.8, 1)], &[]);
        let found = run(
            &mut report,
            &mut ids,
            t + 0.1,
            &[(2, r4(TRUCK), 0.8, 2)],
            &[],
        );
        match found.lifecycle.as_slice() {
            [Lifecycle::Started(s)] => {
                assert_ne!(s.id, id);
                s.stationary_since_us
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_stream_break_keeps_still_periods_for_remember_break_us_and_other_ends_forget_them() {
        // A stall or a source reset remembers the truck's period: found again 70 s later (past remember_us, inside
        // remember_break_us), it is still at once from its first anchor.
        assert_eq!(found_after_end_all(EndReason::Stalled, 70.0), Some(us(0.1)));
        assert_eq!(
            found_after_end_all(EndReason::SourceReset, 70.0),
            Some(us(0.1))
        );
        // Past remember_break_us it starts afresh.
        assert_eq!(found_after_end_all(EndReason::Stalled, 130.0), None);
        // A change of settings forgets every period, as before.
        assert_eq!(found_after_end_all(EndReason::SettingsChanged, 5.0), None);
    }

    /// The parked truck on tracker track 1, unseen from 41 s while tracker track 2 finds a passing van: first its box
    /// holding the truck's (a whole, sharing the truck's left corners), then driving right. The truck's state at 44 s
    /// and the sent track tracker track 2 ends up part of.
    fn van_passing_a_hidden_truck(settings: ReportSettings) -> (Uuid, TrackState, Option<Uuid>) {
        let mut report = Report::new(settings, ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let id = parked_truck(&mut report, &mut ids);
        let t = r4(TRUCK);
        let van = |dx: f32| rect(t.x + dx, t.y, 0.16, t.h);
        run(&mut report, &mut ids, 41.0, &[(2, van(0.0), 0.8, 1)], &[]);
        run(&mut report, &mut ids, 41.5, &[(2, van(0.0), 0.8, 2)], &[]);
        assert_eq!(
            report.track_of(TrackKey(2)),
            Some(id),
            "the van joins on its whole box"
        );
        for (i, dx) in [0.06, 0.12, 0.18, 0.24].into_iter().enumerate() {
            let at = 42.0 + 0.5 * i as f64;
            run(
                &mut report,
                &mut ids,
                at,
                &[(2, van(dx), 0.8, 3 + i as u32)],
                &[],
            );
        }
        let truck = report
            .live()
            .into_iter()
            .find(|s| s.id == id)
            .cloned()
            .unwrap();
        (id, truck, report.track_of(TrackKey(2)))
    }

    #[test]
    fn a_passing_box_joined_as_the_whole_of_a_parked_track_parts_when_it_moves_away() {
        // On trial, the van's first box away from the truck parts it: the truck stays still and the van is its own.
        let (truck_id, truck, van) = van_passing_a_hidden_truck(ReportSettings::default());
        assert_eq!(truck.stationary_since_us, Some(us(0.1)));
        assert_eq!(truck.moved_us, None);
        assert!(van.is_some_and(|v| v != truck_id), "{van:?}");

        // Without the trial the van drags the truck's track out of its still period.
        let (truck_id, truck, van) = van_passing_a_hidden_truck(ReportSettings {
            join_trial: false,
            ..ReportSettings::default()
        });
        assert_eq!(truck.stationary_since_us, None);
        assert!(truck.moved_us.is_some());
        assert_eq!(van, Some(truck_id));
    }

    /// The parked truck's track after one strong box 0.1 of the width to the left at 41 s, its own box again at 42 s,
    /// and, if `twice`, two more boxes to the left at 43 and 44 s.
    fn truck_jumping(settings: ReportSettings, twice: bool) -> TrackState {
        let mut report = Report::new(settings, ASPECT_16_9, vec![]);
        let mut ids = id_source();
        parked_truck(&mut report, &mut ids);
        let t = r4(TRUCK);
        let away = |dx: f32| rect(t.x - dx, t.y, t.w, t.h);
        run(&mut report, &mut ids, 41.0, &[(1, away(0.1), 0.8, 50)], &[]);
        run(&mut report, &mut ids, 42.0, &[(1, t, 0.8, 51)], &[]);
        if twice {
            run(&mut report, &mut ids, 43.0, &[(1, away(0.1), 0.8, 52)], &[]);
            run(&mut report, &mut ids, 44.0, &[(1, away(0.2), 0.8, 53)], &[]);
        }
        report.live()[0].clone()
    }

    #[test]
    fn a_still_track_leaves_its_period_only_on_stationary_leave_samples_strong_boxes_away() {
        // One strong box away (a headlight's glare) does not end the period; two in a row do, and the track has moved
        // from the first of them.
        let once = truck_jumping(ReportSettings::default(), false);
        assert_eq!(once.stationary_since_us, Some(us(0.1)));
        assert_eq!(once.moved_us, None);
        let twice = truck_jumping(ReportSettings::default(), true);
        assert_eq!(twice.stationary_since_us, None);
        assert_eq!(twice.moved_us, Some(us(43.0)));
        // At 1 a single strong box is enough, as before.
        let once = truck_jumping(one_box_leaves(), false);
        assert_eq!(once.moved_us, Some(us(41.0)));
    }

    #[test]
    fn the_vacated_rule_ends_a_track_whose_tracker_tracks_all_wait_and_releases_them() {
        let truck = r4(TRUCK);
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let id = parked_truck(&mut report, &mut ids);
        let empty = move |t: f64| {
            if t >= 40.2 {
                cells(&[truck])
            } else {
                cells(&[])
            }
        };
        // Gone at 40.2 s, its place showing empty, but the tracker holds track 1 without its waiting: kept.
        let outs = unseen(&mut report, &mut ids, 40.0, 42.0, 0.5, None, &empty);
        assert!(outs.iter().all(|(_, o)| o.ops.is_empty()));
        assert!(report.take_released().is_empty());
        // Once the tracker says track 1 waits, the track ends at the next run, lost at its last box, and track 1 is
        // handed back to be let go.
        report.set_waiting(&[TrackKey(1)]);
        give(&mut report, us(42.5), cells(&[truck]));
        let out = run(&mut report, &mut ids, 42.5, &[], &[]);
        assert_eq!(ends(&out), vec![id]);
        assert!(matches!(
            out.lifecycle.as_slice(),
            [Lifecycle::Ended(s)] if s.end == Some(EndReason::Lost) && s.last_us == us(40.0)
        ));
        assert_eq!(report.take_released(), vec![TrackKey(1)]);
        assert!(report.take_released().is_empty());
        assert_eq!(report.track_of(TrackKey(1)), None);
    }

    #[test]
    fn still_keys_name_the_tracker_tracks_of_confirmed_still_tracks_with_their_still_box() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        assert!(report.still_keys().is_empty());
        parked_truck(&mut report, &mut ids);
        let keys = report.still_keys();
        let [(key, still)] = keys.as_slice() else {
            panic!("{keys:?}");
        };
        assert_eq!(*key, TrackKey(1));
        assert!(still.contained_fraction(r4(TRUCK)) > 0.99);
    }

    /// A parked car of 8 by 4 motion cells on tracker track 1 from 0 to 60 s. From `from` seconds, at runs `every`
    /// seconds apart, tracker track 2 finds a car at `other`; tracker track 1 is matched at those runs too when
    /// `seen` (the parked car is still there), and when `waits` it waits from 62 s. The new track's state after five
    /// runs.
    fn new_car_by_a_parked_one(
        from: f64,
        every: f64,
        seen: bool,
        waits: bool,
        other: Rect,
    ) -> TrackState {
        let parked = rect(0.4, 0.4, 0.1, 4.0 / 45.0);
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        together(&mut report, &mut ids, 0.0, 60.0, 1, &[(1, parked)]);
        let car = report.live()[0].id;
        let mut t = 61.0;
        while t < from - 1e-9 {
            if waits && t >= 62.0 - 1e-9 {
                report.set_waiting(&[TrackKey(1)]);
            }
            run(&mut report, &mut ids, t, &[], &[]);
            t += 1.0;
        }
        for i in 0..5_u32 {
            let t = from + every * f64::from(i);
            let mut boxes = vec![(2, other, 0.8, 1 + i)];
            if seen {
                boxes.push((1, parked, 0.8, 100 + i));
            }
            run(&mut report, &mut ids, t, &boxes, &[]);
        }
        let live = report.live();
        assert_eq!(live.len(), 2, "{live:?}");
        live.into_iter().find(|s| s.id != car).cloned().unwrap()
    }

    #[test]
    fn a_new_track_over_an_unmatched_still_track_takes_its_still_box_as_origin() {
        let h = 4.0 / 45.0;
        // The parked car found displaced 0.0625 to the right (overlap 0.23, under the still gate's 0.5).
        let displaced = rect(0.4625, 0.4, 0.1, h);
        // After its tracker track waited: the displacement from its place counts, and the new track has moved.
        let after_wait = new_car_by_a_parked_one(63.0, 0.5, false, true, displaced);
        assert!(after_wait.moved_us.is_some(), "{after_wait:?}");
        assert_eq!(after_wait.stationary_since_us, None);
        // At the next runs after it shifted, before its tracker track waits (review: 5.2): the same.
        let at_once = new_car_by_a_parked_one(61.0, 0.1, false, false, displaced);
        assert!(at_once.moved_us.is_some(), "{at_once:?}");
        // A car beside a parked one still seen at the same runs starts where it is.
        let beside = new_car_by_a_parked_one(61.0, 0.1, true, false, displaced);
        assert_eq!(beside.moved_us, None, "{beside:?}");
        // A motionless neighbour overlapping the waiting car's still box only a little (0.05, under 0.15) starts
        // where it is (review: 5.1).
        let neighbour = rect(0.49, 0.4, 0.1, h);
        assert!(neighbour.iou(rect(0.4, 0.4, 0.1, h)) < 0.06);
        let neighbour = new_car_by_a_parked_one(63.0, 0.5, false, true, neighbour);
        assert_eq!(neighbour.moved_us, None, "{neighbour:?}");
    }

    // --- Review of the stillkeep package ---

    /// The parked truck, with `settings`, lost at 41 s (ended and its period kept, with `refind_us` 0); a source reset
    /// at 45 s; a new tracker track on its place at 50 s. Its stationary-since time.
    fn kept_then_break(settings: ReportSettings) -> Option<Us> {
        let mut report = Report::new(
            ReportSettings {
                refind_us: 0,
                ..settings
            },
            ASPECT_16_9,
            vec![],
        );
        let mut ids = id_source();
        parked_truck(&mut report, &mut ids);
        lose(&mut report, &mut ids, 1, 41.0);
        assert!(report.live().is_empty());
        report.end_all(us(45.0), EndReason::SourceReset);
        run(&mut report, &mut ids, 50.0, &[(2, r4(TRUCK), 0.8, 1)], &[]);
        let found = run(&mut report, &mut ids, 50.1, &[(2, r4(TRUCK), 0.8, 2)], &[]);
        match found.lifecycle.as_slice() {
            [Lifecycle::Started(s)] => s.stationary_since_us,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn with_break_memory_off_a_break_forgets_the_periods_kept_before_it() {
        assert_eq!(kept_then_break(ReportSettings::default()), Some(us(0.1)));
        assert_eq!(
            kept_then_break(ReportSettings {
                remember_break_us: 0,
                ..ReportSettings::default()
            }),
            None
        );
    }

    #[test]
    fn a_period_kept_at_a_break_is_not_taken_over_once_time_has_gone_back() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        parked_truck(&mut report, &mut ids);
        report.end_all(us(41.0), EndReason::SourceReset);
        // Time goes back to 5 s: the truck's period (anchored at 0.1 s, kept from 41 s) is from the future.
        let events = drive(
            &mut report,
            &mut ids,
            2,
            VEHICLE,
            &parked(5.0, 40.0, r4(TRUCK)),
        );
        let started = events.iter().find_map(|e| match e {
            Lifecycle::Started(s) => Some(s.clone()),
            _ => None,
        });
        assert_eq!(started.unwrap().stationary_since_us, None);
        // It becomes stationary 30 s after its own first box.
        assert_eq!(report.live()[0].stationary_since_us, Some(us(5.1)));
    }

    /// The parked truck on tracker track 1 to 40 s; tracker track 2 on a box holding the truck's (its whole) from
    /// 41 s, at 0.5 s steps, hits 1 to 4, so it joins on trial at 41.5 s and confirms at 42 s while still on trial.
    fn truck_with_a_key_on_trial(
        report: &mut Report,
        ids: &mut dyn FnMut() -> Uuid,
    ) -> (Uuid, Rect) {
        let id = parked_truck(report, ids);
        let t = r4(TRUCK);
        let whole = rect(t.x, t.y, 0.16, t.h);
        for (i, at) in [41.0, 41.5, 42.0, 42.5].into_iter().enumerate() {
            run(report, ids, at, &[(2, whole, 0.8, 1 + i as u32)], &[]);
        }
        (id, whole)
    }

    #[test]
    fn a_tracker_track_on_trial_changes_nothing_of_the_track_and_is_not_still_marked() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let before = {
            let mut probe = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
            let mut probe_ids = id_source();
            parked_truck(&mut probe, &mut probe_ids);
            probe.live()[0].clone()
        };
        let (id, _) = truck_with_a_key_on_trial(&mut report, &mut ids);
        let truck = report.live()[0].clone();
        assert_eq!(report.live().len(), 1);
        assert_eq!(truck.id, id);
        // Its box, time and sample count are its own tracker track's, from 40 s.
        assert_eq!(truck.last_us, us(40.0));
        assert_eq!(truck.last_rect, before.last_rect);
        assert_eq!(truck.samples, before.samples);
        // Confirmed but on trial, tracker track 2 is not given to the tracker as still.
        let keys: Vec<TrackKey> = report.still_keys().into_iter().map(|(k, _)| k).collect();
        assert_eq!(keys, vec![TrackKey(1)]);
        // When both are matched at a run, the track takes its own tracker track's box, not the larger one on trial.
        let t = r4(TRUCK);
        let whole = rect(t.x, t.y, 0.16, t.h);
        let out = run(
            &mut report,
            &mut ids,
            43.0,
            &[(1, t, 0.8, 50), (2, whole, 0.8, 5)],
            &[],
        );
        assert_eq!(measured(&out), vec![(id, t)]);
    }

    #[test]
    fn a_track_whose_own_tracker_track_ends_while_another_is_on_trial_is_kept_and_the_failed_trial_ends_nothing()
     {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let (id, _) = truck_with_a_key_on_trial(&mut report, &mut ids);
        // Tracker track 1 ends at 43 s: the truck's track is kept unseen (the one on trial does not keep it alive).
        let out = run(&mut report, &mut ids, 43.0, &[], &[1]);
        assert!(ends(&out).is_empty());
        // At 43.5 s tracker track 2's box drives on past the truck: its trial fails and it goes on as its own track,
        // and the truck's kept track neither ends nor loses its period.
        let t = r4(TRUCK);
        let on = rect(t.x + 0.06, t.y, 0.16, t.h);
        let out = run(&mut report, &mut ids, 43.5, &[(2, on, 0.8, 5)], &[]);
        assert!(!ends(&out).contains(&id), "{out:?}");
        let van = report.track_of(TrackKey(2));
        assert!(van.is_some_and(|v| v != id), "{van:?}");
        let truck = report
            .live()
            .into_iter()
            .find(|s| s.id == id)
            .cloned()
            .unwrap();
        assert_eq!(truck.last_us, us(40.0));
        // The truck found again at 44 s on a new tracker track continues its track, still.
        run(&mut report, &mut ids, 44.0, &[(3, t, 0.8, 1)], &[]);
        run(&mut report, &mut ids, 44.1, &[(3, t, 0.8, 2)], &[]);
        assert_eq!(report.track_of(TrackKey(3)), Some(id));
        let truck = report
            .live()
            .into_iter()
            .find(|s| s.id == id)
            .cloned()
            .unwrap();
        assert_eq!(truck.stationary_since_us, Some(us(0.1)));
        assert_eq!(truck.moved_us, None);
    }

    // --- Second review of the stillkeep package ---

    /// A parked car of 0.1 by 0.1 on tracker track 1 from 0 to 40 s, stationary from 0.1 s; its id.
    fn parked_car(report: &mut Report, ids: &mut dyn FnMut() -> Uuid, at: Rect) -> Uuid {
        together(report, ids, 0.0, 40.0, 1, &[(1, at)]);
        let car = report.live()[0].clone();
        assert_eq!(car.stationary_since_us, Some(us(0.1)));
        car.id
    }

    #[test]
    fn a_trial_ends_in_time_even_when_the_still_box_grew_under_it() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let p = rect(0.50, 0.30, 0.06, 0.10);
        let car = parked_car(&mut report, &mut ids, p);
        // Tracker track 2 joins on a whole of the car (joins on trial at 40.5 s); at 41 s the car's own tracker track
        // gives a smaller whole, so the still box grows to it and track 2's box is a whole it no longer takes.
        let w2 = rect(0.40, 0.30, 0.16, 0.10);
        let w1 = rect(0.44, 0.30, 0.12, 0.10);
        let mut hits = 0;
        let mut t: f64 = 40.0;
        let mut last = None;
        while t <= 60.0 + 1e-9 {
            hits += 1;
            let own = if (t - 41.0).abs() < 1e-9 { w1 } else { p };
            last = Some(run(
                &mut report,
                &mut ids,
                t,
                &[(1, own, 0.8, 100 + hits), (2, w2, 0.8, hits)],
                &[],
            ));
            t += 0.5;
        }
        // By 60 s the trial has ended: tracker track 2 is a track of its own, and its boxes are sent.
        let other = report.track_of(TrackKey(2));
        assert!(other.is_some_and(|o| o != car), "{other:?}");
        let out = last.unwrap();
        assert!(measured(&out).contains(&(other.unwrap(), w2)), "{out:?}");
    }

    #[test]
    fn a_parked_truck_still_on_one_part_and_then_seen_whole_and_twice_as_its_other_part_never_moves()
     {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        // Still on its right part, 0 to 35 s.
        drive(
            &mut report,
            &mut ids,
            1,
            VEHICLE,
            &parked(0.0, 35.0, r4(TRUCK_RIGHT)),
        );
        let id = report.live()[0].id;
        assert_eq!(report.live()[0].stationary_since_us, Some(us(0.1)));
        // Then seen on a new tracker track (the still gate refuses the whole for track 1) as its whole from 36 s to
        // 41 s at 0.5 s steps, and then twice in a row as its left part.
        let mut samples: Vec<(f64, Rect)> = (0..=10)
            .map(|i| (36.0 + 0.5 * f64::from(i), r4(TRUCK)))
            .collect();
        samples.push((41.5, r4(TRUCK_LEFT)));
        samples.push((42.0, r4(TRUCK_LEFT)));
        for (i, &(t, r)) in samples.iter().enumerate() {
            run(&mut report, &mut ids, t, &[(2, r, 0.8, 1 + i as u32)], &[]);
        }
        // Nothing has moved: the truck's track is still from 0.1 s, and the whole went on as a track of its own, whose
        // left part is a part of it.
        let live = report.live();
        let truck = live.iter().find(|s| s.id == id).unwrap();
        assert_eq!(truck.stationary_since_us, Some(us(0.1)));
        assert_eq!(truck.moved_us, None);
        assert!(live.iter().all(|s| s.moved_us.is_none()), "{live:?}");
        assert!(report.track_of(TrackKey(2)).is_some_and(|o| o != id));
    }

    #[test]
    fn a_tracker_track_on_trial_when_its_track_ends_does_not_take_over_the_kept_period() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let p = rect(0.50, 0.30, 0.10, 0.10);
        let car = parked_car(&mut report, &mut ids, p);
        // Hidden from 40 s; a van holding the car's box (its whole) joins on trial at 49.5 s; the car's tracker track
        // ends at 50 s, too late to be kept unseen, so its period is kept.
        run(
            &mut report,
            &mut ids,
            49.0,
            &[(2, rect(0.35, 0.30, 0.25, 0.10), 0.8, 1)],
            &[],
        );
        run(
            &mut report,
            &mut ids,
            49.5,
            &[(2, rect(0.35, 0.30, 0.25, 0.10), 0.8, 2)],
            &[],
        );
        let out = run(
            &mut report,
            &mut ids,
            50.0,
            &[(2, rect(0.36, 0.30, 0.25, 0.10), 0.8, 3)],
            &[1],
        );
        assert_eq!(ends(&out), vec![car]);
        // At 50.1 s the van is a track of its own, not still.
        run(
            &mut report,
            &mut ids,
            50.1,
            &[(2, rect(0.37, 0.30, 0.25, 0.10), 0.8, 4)],
            &[],
        );
        let van = report
            .live()
            .into_iter()
            .find(|s| Some(s.id) == report.track_of(TrackKey(2)))
            .cloned();
        let van = van.unwrap();
        assert_eq!(van.stationary_since_us, None, "{van:?}");
        // The car, found again at 52 s, takes its kept period over.
        run(&mut report, &mut ids, 52.0, &[(3, p, 0.8, 1)], &[]);
        run(&mut report, &mut ids, 52.1, &[(3, p, 0.8, 2)], &[]);
        let found = report
            .live()
            .into_iter()
            .find(|s| Some(s.id) == report.track_of(TrackKey(3)))
            .cloned();
        assert_eq!(found.unwrap().stationary_since_us, Some(us(0.1)));
    }

    #[test]
    fn a_new_box_that_is_the_whole_of_a_kept_period_does_not_start_still() {
        let mut report = Report::new(
            ReportSettings {
                refind_us: 0,
                ..ReportSettings::default()
            },
            ASPECT_16_9,
            vec![],
        );
        let mut ids = id_source();
        let p = rect(0.50, 0.30, 0.10, 0.10);
        parked_car(&mut report, &mut ids, p);
        lose(&mut report, &mut ids, 1, 41.0);
        assert!(report.live().is_empty());
        let van = rect(0.35, 0.30, 0.25, 0.10);
        run(&mut report, &mut ids, 42.0, &[(2, van, 0.8, 1)], &[]);
        let out = run(&mut report, &mut ids, 42.1, &[(2, van, 0.8, 2)], &[]);
        match out.lifecycle.as_slice() {
            [Lifecycle::Started(s)] => assert_eq!(s.stationary_since_us, None, "{s:?}"),
            other => panic!("{other:?}"),
        }
        // The car itself, found again, still takes its period over.
        run(&mut report, &mut ids, 43.0, &[(3, p, 0.8, 1)], &[]);
        let out = run(&mut report, &mut ids, 43.1, &[(3, p, 0.8, 2)], &[]);
        match out.lifecycle.as_slice() {
            [Lifecycle::Started(s)] => assert_eq!(s.stationary_since_us, Some(us(0.1)), "{s:?}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_car_that_unmerges_beside_a_parked_one_leaves_its_trial_at_once() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let p = rect(0.50, 0.30, 0.10, 0.10);
        let car = parked_car(&mut report, &mut ids, p);
        // Merged with the parked car for two runs (a whole of it), then clear of it, beside it.
        let merged = rect(0.35, 0.30, 0.25, 0.10);
        let beside = rect(0.35, 0.30, 0.14, 0.10);
        assert_eq!(beside.iou(p), 0.0);
        run(&mut report, &mut ids, 40.0, &[(2, merged, 0.8, 1)], &[]);
        run(&mut report, &mut ids, 40.1, &[(2, merged, 0.8, 2)], &[]);
        let out = run(&mut report, &mut ids, 40.2, &[(2, beside, 0.8, 3)], &[]);
        let own = report.track_of(TrackKey(2));
        assert!(own.is_some_and(|o| o != car), "{own:?}");
        assert!(measured(&out).contains(&(own.unwrap(), beside)), "{out:?}");
    }

    #[test]
    fn a_trial_that_fails_on_a_weak_box_ends_nothing_at_its_next_strong_box() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let (id, _) = truck_with_a_key_on_trial(&mut report, &mut ids);
        // Tracker track 1 ends at 43 s: the truck's track is kept unseen.
        let out = run(&mut report, &mut ids, 43.0, &[], &[1]);
        assert!(ends(&out).is_empty());
        // Tracker track 2's box drives on, weak at 43.5 s (its trial fails) and strong at 44 s, still over the truck.
        let t = r4(TRUCK);
        let on = rect(t.x + 0.06, t.y, 0.16, t.h);
        run(&mut report, &mut ids, 43.5, &[(2, on, 0.2, 5)], &[]);
        let out = run(&mut report, &mut ids, 44.0, &[(2, on, 0.8, 6)], &[]);
        assert!(!ends(&out).contains(&id), "{out:?}");
        assert!(report.live().iter().any(|s| s.id == id));
        assert!(report.track_of(TrackKey(2)).is_some_and(|o| o != id));
    }

    /// The parked truck on tracker track 1 to 40 s, with `trial_us` 0; tracker track 2 on a whole of it at 41 s and
    /// 41.5 s (sent at 41.5 s), tracker track 1 matched at 41.5 s when `seen`; at 42 s tracker track 2 gives the
    /// truck's own box. Whether tracker track 2 is a track of its own after 41.5 s and after 42 s.
    fn no_time_on_trial(seen: bool) -> (bool, bool) {
        let settings = ReportSettings {
            trial_us: 0,
            ..ReportSettings::default()
        };
        let mut report = Report::new(settings, ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let id = parked_truck(&mut report, &mut ids);
        let t = r4(TRUCK);
        let whole = rect(t.x, t.y, 0.16, t.h);
        run(&mut report, &mut ids, 41.0, &[(2, whole, 0.8, 1)], &[]);
        let mut boxes = vec![(2, whole, 0.8, 2)];
        if seen {
            boxes.push((1, t, 0.8, 50));
        }
        run(&mut report, &mut ids, 41.5, &boxes, &[]);
        let own = |r: &Report| r.track_of(TrackKey(2)).is_some_and(|o| o != id);
        let at_join = own(&report);
        run(&mut report, &mut ids, 42.0, &[(2, t, 0.8, 3)], &[]);
        (at_join, own(&report))
    }

    #[test]
    fn with_no_time_on_trial_a_whole_never_joins() {
        // A track of its own from the run it was sent, whether or not the truck's own tracker track was matched then.
        assert_eq!(no_time_on_trial(false), (true, true));
        assert_eq!(no_time_on_trial(true), (true, true));
    }

    /// A parked car on tracker track 1 to 60 s; at 61 s tracker track `joins` finds it (and joins its track) and tracker
    /// track `beside` finds a car beside it (IoU 0.23), both sent at that run, tracker track 1 not matched. The car
    /// beside after five runs.
    fn beside_a_car_joined_at_the_same_run(joins: u64, beside: u64) -> TrackState {
        let h = 4.0 / 45.0;
        let parked = rect(0.4, 0.4, 0.1, h);
        let displaced = rect(0.4625, 0.4, 0.1, h);
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        together(&mut report, &mut ids, 0.0, 60.0, 1, &[(1, parked)]);
        let car = report.live()[0].id;
        run(
            &mut report,
            &mut ids,
            60.9,
            &[(joins, parked, 0.8, 1), (beside, displaced, 0.8, 1)],
            &[],
        );
        for i in 0..5_u32 {
            let t = 61.0 + 0.1 * f64::from(i);
            run(
                &mut report,
                &mut ids,
                t,
                &[(joins, parked, 0.8, 2 + i), (beside, displaced, 0.8, 2 + i)],
                &[],
            );
        }
        assert_eq!(report.track_of(TrackKey(joins)), Some(car));
        let other = report.track_of(TrackKey(beside)).unwrap();
        assert_ne!(other, car);
        report
            .live()
            .into_iter()
            .find(|s| s.id == other)
            .cloned()
            .unwrap()
    }

    #[test]
    fn a_new_track_beside_a_parked_one_another_tracker_track_joined_at_the_same_run_starts_where_it_is()
     {
        // Whichever of the two tracker tracks has the lower key.
        let first = beside_a_car_joined_at_the_same_run(2, 3);
        assert_eq!(first.moved_us, None, "{first:?}");
        let second = beside_a_car_joined_at_the_same_run(3, 2);
        assert_eq!(second.moved_us, None, "{second:?}");
    }

    #[test]
    fn a_period_kept_at_a_break_is_not_taken_over_once_time_has_gone_back_before_its_anchor() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        drive(
            &mut report,
            &mut ids,
            1,
            VEHICLE,
            &parked(10.0, 50.0, r4(TRUCK)),
        );
        assert_eq!(report.live()[0].stationary_since_us, Some(us(10.1)));
        report.end_all(us(51.0), EndReason::SourceReset);
        // Time goes back to 5 s, before the truck's still anchor (10.1 s) and its last box (50 s).
        let events = drive(
            &mut report,
            &mut ids,
            2,
            VEHICLE,
            &parked(5.0, 40.0, r4(TRUCK)),
        );
        let started = events.iter().find_map(|e| match e {
            Lifecycle::Started(s) => Some(s.clone()),
            _ => None,
        });
        assert_eq!(started.unwrap().stationary_since_us, None);
        assert_eq!(report.live()[0].stationary_since_us, Some(us(5.1)));
    }

    // --- Third review of the stillkeep package ---

    #[test]
    fn a_van_holding_two_parked_cars_is_on_trial_once_and_then_its_own_track() {
        for trial_us in [2_000_000, 0] {
            let settings = ReportSettings {
                trial_us,
                ..ReportSettings::default()
            };
            let mut report = Report::new(settings, ASPECT_16_9, vec![]);
            let mut ids = id_source();
            let a = rect(0.35, 0.30, 0.10, 0.10);
            let b = rect(0.50, 0.30, 0.10, 0.10);
            together(&mut report, &mut ids, 0.0, 40.0, 1, &[(1, a), (2, b)]);
            let cars: Vec<Uuid> = report.live().iter().map(|s| s.id).collect();
            // A van whose box is the whole of both cars, from 40 s at 0.5 s steps; the cars' tracker tracks unmatched.
            let van = rect(0.35, 0.30, 0.25, 0.10);
            let mut own_from = None;
            for i in 0..40_u32 {
                let t = 40.0 + 0.5 * f64::from(i);
                let out = run(&mut report, &mut ids, t, &[(3, van, 0.8, 1 + i)], &[]);
                let mine = report.track_of(TrackKey(3)).filter(|o| !cars.contains(o));
                if let Some(o) = mine {
                    own_from.get_or_insert(t);
                    assert!(measured(&out).contains(&(o, van)), "{trial_us} {t} {out:?}");
                } else {
                    assert!(own_from.is_none(), "{trial_us}: back on trial at {t}");
                }
            }
            // On trial with one car for at most trial_us, then a track of its own for good.
            let from = own_from.unwrap_or_else(|| panic!("{trial_us}: never its own track"));
            assert!(
                from <= 40.5 + trial_us as f64 / 1e6 + 1e-9,
                "{trial_us}: {from}"
            );
        }
    }

    /// How long a van whose box holds a parked car is on trial with it, in seconds, its runs at `at` after it first shows;
    /// `None` if it never becomes a track of its own.
    fn on_trial_for(pace_us: impl Fn(f64) -> Us, at: &[f64]) -> Option<f64> {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let car = parked_car(&mut report, &mut ids, rect(0.50, 0.30, 0.06, 0.10));
        let van = rect(0.40, 0.30, 0.16, 0.10);
        let mut joined = None;
        for (i, &after) in at.iter().enumerate() {
            let t = 40.5 + after;
            report.set_pace(pace_us(after));
            run(
                &mut report,
                &mut ids,
                t,
                &[(2, van, 0.8, 1 + i as u32)],
                &[],
            );
            match report.track_of(TrackKey(2)) {
                Some(id) if id == car => _ = joined.get_or_insert(after),
                Some(_) => return joined.map(|from| after - from),
                None => {}
            }
        }
        None
    }

    /// A trial is given the time three looks take on a slowed camera, and its two seconds on any other, however far apart
    /// the runs, and across a gap.
    #[test]
    fn a_trial_lasts_three_looks_on_a_slowed_camera_only() {
        let every_second: Vec<f64> = (0..10).map(f64::from).collect();
        assert_eq!(on_trial_for(|_| 100_000, &every_second), Some(2.0));
        assert_eq!(on_trial_for(|_| 1_000_000, &every_second), Some(4.0));
        // It joins at 1 s; then nothing is looked at for 3 s, slowed down or not.
        for pace_us in [100_000, 1_000_000] {
            assert_eq!(on_trial_for(|_| pace_us, &[0.0, 1.0, 4.0]), Some(3.0));
        }
        // The pace is back to full 2.1 s into the trial: it has its third look, and no more.
        let back = |after| if after < 3.05 { 1_000_000 } else { 100_000 };
        let lasted = on_trial_for(back, &[0.0, 1.0, 2.0, 3.0, 3.1, 3.2, 3.3]);
        assert_eq!(lasted.map(|s| (s * 10.0).round()), Some(22.0));
    }

    #[test]
    fn a_tracker_track_the_vacated_rule_lets_go_is_forgotten_with_its_failed_trial() {
        let truck = r4(TRUCK);
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        parked_truck(&mut report, &mut ids);
        // As if tracker track 1 had failed a trial with another parked car before it joined the truck.
        report.tried.insert(TrackKey(1), u64::MAX);
        let empty = move |t: f64| {
            if t >= 40.2 {
                cells(&[truck])
            } else {
                cells(&[])
            }
        };
        unseen(&mut report, &mut ids, 40.0, 42.0, 0.5, None, &empty);
        report.set_waiting(&[TrackKey(1)]);
        give(&mut report, us(42.5), cells(&[truck]));
        run(&mut report, &mut ids, 42.5, &[], &[]);
        assert_eq!(report.take_released(), vec![TrackKey(1)]);
        assert!(!report.tried.contains_key(&TrackKey(1)));
    }

    #[test]
    fn a_new_track_beside_one_that_starts_confirmed_and_still_at_the_same_run_starts_where_it_is() {
        let h = 4.0 / 45.0;
        let parked = rect(0.4, 0.4, 0.1, h);
        let displaced = rect(0.4625, 0.4, 0.1, h);
        let mut report = Report::new(
            ReportSettings {
                refind_us: 0,
                ..ReportSettings::default()
            },
            ASPECT_16_9,
            vec![],
        );
        let mut ids = id_source();
        together(&mut report, &mut ids, 0.0, 60.0, 1, &[(1, parked)]);
        lose(&mut report, &mut ids, 1, 61.0);
        assert!(report.live().is_empty());
        // Tracker track 2 finds the car again and is first sent at its third hit (its second was weak), so its track
        // starts confirmed and, taking the kept period over, still; tracker track 3 finds a car beside it at the same run.
        run(
            &mut report,
            &mut ids,
            62.0,
            &[(2, parked, 0.8, 1), (3, displaced, 0.8, 1)],
            &[],
        );
        run(
            &mut report,
            &mut ids,
            62.1,
            &[(2, parked, 0.2, 2), (3, displaced, 0.2, 2)],
            &[],
        );
        run(
            &mut report,
            &mut ids,
            62.2,
            &[(2, parked, 0.8, 3), (3, displaced, 0.8, 3)],
            &[],
        );
        let car = report
            .live()
            .into_iter()
            .find(|s| Some(s.id) == report.track_of(TrackKey(2)))
            .cloned()
            .unwrap();
        assert_eq!(car.confirmed_us, Some(us(62.2)));
        assert_eq!(car.stationary_since_us, Some(us(0.1)));
        for i in 0..4_u32 {
            let t = 62.3 + 0.1 * f64::from(i);
            run(
                &mut report,
                &mut ids,
                t,
                &[(2, parked, 0.8, 4 + i), (3, displaced, 0.8, 4 + i)],
                &[],
            );
        }
        let other = report.track_of(TrackKey(3)).unwrap();
        let beside = report
            .live()
            .into_iter()
            .find(|s| s.id == other)
            .cloned()
            .unwrap();
        assert_eq!(beside.moved_us, None, "{beside:?}");
    }

    #[test]
    fn a_tracker_track_joining_a_track_settled_only_for_a_trial_at_the_same_run_gives_it_its_box() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        let (id, whole) = truck_with_a_key_on_trial(&mut report, &mut ids);
        // At 43 s tracker track 2 is still on trial (its box still the whole), and tracker track 3 finds the truck
        // itself and is sent at that run: it joins the truck's track, which takes its box.
        let t = r4(TRUCK);
        run(&mut report, &mut ids, 42.9, &[(3, t, 0.8, 1)], &[]);
        let out = run(
            &mut report,
            &mut ids,
            43.0,
            &[(2, whole, 0.8, 5), (3, t, 0.8, 2)],
            &[],
        );
        assert_eq!(report.track_of(TrackKey(3)), Some(id));
        assert!(measured(&out).contains(&(id, t)), "{out:?}");
    }

    #[test]
    fn the_period_a_new_track_takes_over_does_not_depend_on_the_tracks_ids() {
        // Two tracks started at the same run, so their periods have the same anchor time: a wide box and a car inside it.
        // A new tracker track on that car, before either is stationary, takes over the period of the track that started
        // first, whether the ids count up or down.
        let wide = rect(0.36, 0.53, 0.20, 0.17);
        let car = rect(0.34, 0.485, 0.10, 0.085);
        let inside = rect(0.343, 0.495, 0.085, 0.075);
        let period_of = |ids: &mut dyn FnMut() -> Uuid| {
            let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
            together(&mut report, ids, 0.0, 5.0, 1, &[(1, wide), (2, car)]);
            run(&mut report, ids, 5.5, &[(3, inside, 0.8, 1)], &[]);
            run(&mut report, ids, 5.6, &[(3, inside, 0.8, 2)], &[]);
            let n = report.owner[&TrackKey(3)];
            let first = report.owner[&TrackKey(1)];
            (report.live[&n].period, report.live[&first].period)
        };
        let mut up = id_source();
        let mut next: u128 = u128::MAX;
        let mut down = move || {
            next -= 1;
            Uuid::from_u128(next)
        };
        let (a, first_a) = period_of(&mut up);
        let (b, first_b) = period_of(&mut down);
        assert_eq!(a, first_a);
        assert_eq!(b, first_b);
    }

    /// Whether a track is known after each of its boxes of `class`, 0.1 s apart, its left edge at `x(n)`.
    fn known_after(
        class: ClassCode,
        looks: u32,
        x: impl Fn(u32) -> f32,
        zones: Vec<ZoneRule>,
    ) -> Vec<bool> {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, zones);
        let mut ids = id_source();
        (0..looks)
            .map(|n| {
                let m = matched(1, rect(x(n), 0.4, 0.1, 0.2), 0.8, class, true, n + 1);
                report.step(&update(us(f64::from(n) / 10.0), vec![m], vec![]), &mut ids);
                !report.known_keys().is_empty()
            })
            .collect()
    }

    #[test]
    fn a_track_is_known_once_it_has_moved_and_is_sure_of_its_name() {
        // It has moved by half its height over the picture's shape, 0.05, since it was first sent, at its second look.
        let walk = |n| 0.1 + 0.011 * n as f32;
        let known = known_after(PERSON, 10, walk, vec![]);
        assert_eq!(known.iter().position(|&k| k), Some(6));
        assert!(known[6..].iter().all(|&k| k));
        // Someone who only stands there alone is waited for.
        assert!(!known_after(PERSON, 60, |_| 0.1, vec![]).contains(&true));
        // A dog is one at its third sighting; an animal without a kind is taken as such after twenty.
        assert_eq!(known_after(303, 10, walk, vec![]), known);
        let nameless = known_after(ANIMAL, 30, walk, vec![]);
        assert_eq!(nameless.iter().position(|&k| k), Some(19));
    }

    /// Somebody who stands there for 3 s is known beside a car that has just come, not beside one that has long parked.
    #[test]
    fn a_long_parked_car_makes_nobody_known() {
        let known = |person_from: u32| {
            let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
            let mut ids = id_source();
            for n in 0..person_from + 50 {
                let x = 0.1 + 0.02 * n.min(10) as f32;
                let mut m = vec![matched(
                    1,
                    rect(x, 0.4, 0.1, 0.1),
                    0.8,
                    VEHICLE,
                    true,
                    n + 1,
                )];
                if n >= person_from {
                    let hits = n - person_from + 1;
                    m.push(matched(
                        2,
                        rect(0.7, 0.4, 0.05, 0.2),
                        0.8,
                        PERSON,
                        true,
                        hits,
                    ));
                }
                report.step(&update(us(f64::from(n) / 10.0), m, vec![]), &mut ids);
            }
            report.known_keys().contains(&TrackKey(2))
        };
        assert!(known(5));
        assert!(!known(400));
    }

    #[test]
    fn a_car_scored_as_an_animal_too_is_not_known() {
        let mut report = Report::new(ReportSettings::default(), ASPECT_16_9, vec![]);
        let mut ids = id_source();
        for n in 0..12_u32 {
            let m = matched(
                1,
                rect(0.1 + 0.02 * n as f32, 0.4, 0.1, 0.2),
                0.8,
                201,
                true,
                n + 1,
            );
            let dog = Detection {
                class: 303,
                confidence: 0.2,
                ..m.detection
            };
            report.set_animals((n == 8).then_some(dog));
            report.step(&update(us(f64::from(n) / 10.0), vec![m], vec![]), &mut ids);
            assert_eq!(!report.known_keys().is_empty(), (4..8).contains(&n), "{n}");
        }
    }

    /// Its zone alert waits for two looks inside, so it is looked at all the time from before it gets there until it has
    /// entered.
    #[test]
    fn a_track_about_to_enter_a_zone_is_not_known_until_it_has() {
        let zone = |classes| ZoneRule {
            id: Uuid::from_u128(77),
            polygon: Polygon::new(
                [(0.5, 0.0), (1.0, 0.0), (1.0, 1.0), (0.5, 1.0)]
                    .map(|(x, y)| Point { x, y })
                    .to_vec(),
            )
            .unwrap(),
            classes,
        };
        // Its foot goes 0.01 a look from 0.15 and is in the zone at look 35 or 36: 0.04 before it is 0.4 s away.
        let walk = |n| 0.1 + 0.01 * n as f32;
        let known = known_after(PERSON, 45, walk, vec![zone(vec![])]);
        let open: Vec<usize> = (10..45).filter(|&n| !known[n]).collect();
        assert!((31..=33).contains(&open[0]), "{open:?}");
        assert!((35..=36).contains(open.last().unwrap()), "{open:?}");
        assert_eq!(open.len(), open.last().unwrap() - open[0] + 1);
        // A zone for vehicles is nothing to a person.
        let known = known_after(PERSON, 45, walk, vec![zone(vec![VEHICLE])]);
        assert!(known[10..].iter().all(|&k| k));
    }
}
