//! Multi-object tracker core ported from the analysis prototype.

use std::collections::VecDeque;

use sw_geom::{ANIMAL, ClassCode, Point, Rect, Us, aspect_distance, same_parent};

use crate::looks::Looks;

/// One detector output in normalised picture coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Detection {
    /// Bounding box as fractions of the displayed picture.
    pub rect: Rect,
    /// Detector confidence score.
    pub confidence: f32,
    /// Object class or species code.
    pub class: ClassCode,
}

/// Lifetime rule governing track expiry, parking, and cadence boost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lifetime {
    /// Steady-cadence lifetime with miss/age expiry and movement boost.
    Steady,
    /// Motion-gated lifetime with parking and refresh-miss expiry.
    Gate,
}

/// Tuning parameters for [`Tracker`].
///
/// Its times hold for ten looks (detector runs) a second. While the camera is slowed down ([`Tracker::set_pace`]),
/// `tentative_us` and `park_after_us` are at least the time three looks take, at most 4 s, so that a track is confirmed and
/// kept at a look a second too. They are not stretched at full pace, nor across a gap longer than one lost look explains.
///
/// Non-finite or negative values for `established_bonus` or `boost_move` are treated as `0.0`.
/// A track matched on a run is never removed by miss counts on that same run, even if
/// `steady_misses` or `gate_misses` is `0`. If `confirm_hits` is `0` or `1`, a newly created
/// track is already confirmed at birth and receives the confirmation boost in [`Lifetime::Steady`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackerSettings {
    /// Minimum detector confidence kept before duplicate suppression and association.
    pub min_confidence: f32,
    /// Confidence threshold separating strong detections from weak detections.
    pub strong: f32,
    /// Minimum IoU required to match a detection to a track's predicted box.
    pub min_iou: f32,
    /// Weight bonus added to confirmed tracks during assignment so established tracks win ties.
    pub established_bonus: f32,
    /// Strong hits needed to confirm a track.
    pub confirm_hits: u32,
    /// Maximum age from birth before an unconfirmed track expires, in microseconds; longer on a camera slowed
    /// down.
    pub tentative_us: Us,
    /// Consecutive unmatched runs required before a confirmed steady track can end.
    pub steady_misses: u32,
    /// Minimum time since last match required before a confirmed steady track ends, in microseconds.
    pub steady_lost_us: Us,
    /// Duration of the 10 Hz movement and confirmation boost hold in steady mode, in microseconds.
    /// Controls the hold duration only; the movement lookback window is 1 s, and one look more for a known track looked at less often.
    pub boost_us: Us,
    /// Centre movement fraction of the box's shorter aspect-scaled side that refreshes steady boost.
    pub boost_move: f32,
    /// Motion-free duration before a confirmed gate track parks, and unparked age limit in gate mode; longer on
    /// a camera slowed down.
    pub park_after_us: Us,
    /// Consecutive refresh misses that end a parked or unseen-since-woken gate track.
    pub gate_misses: u8,
    /// Same-parent IoU threshold at or above which the lower-confidence box is dropped.
    pub duplicate_iou: f32,
    /// Optional same-parent contained-area threshold at or above which the lower-confidence box is dropped.
    pub duplicate_contained: Option<f32>,
    /// The still gate (steady lifetime): a confirmed track marked still ([`Tracker::mark_still`]) is matched only to a
    /// box that overlaps its still box or its own last measured box at this IoU or more, not to any box near its
    /// prediction, so a car driving past a parked one cannot carry the parked car's track off with it. A value that is
    /// not finite, not above `0.0` or above `1.0` turns the gate off: a still track is matched like any other.
    pub still_iou: f32,
    /// The still hold (steady lifetime): a confirmed track marked still ends only once it has gone this long without a
    /// match, in microseconds, instead of after `steady_misses` runs and `steady_lost_us`, so a parked car hidden by a
    /// passing one, or lit by its headlights, keeps its track. At or below `steady_lost_us` (or `0`) it changes nothing.
    pub still_lost_us: Us,
}

impl Default for TrackerSettings {
    fn default() -> Self {
        Self {
            min_confidence: 0.15,
            strong: 0.35,
            min_iou: 0.15,
            established_bonus: 0.04,
            confirm_hits: 3,
            tentative_us: 1_500_000,
            steady_misses: 3,
            steady_lost_us: 1_000_000,
            boost_us: 1_000_000,
            boost_move: 0.25,
            park_after_us: 1_000_000,
            gate_misses: 2,
            duplicate_iou: 0.7,
            duplicate_contained: Some(0.9),
            still_iou: 0.5,
            still_lost_us: 10_000_000,
        }
    }
}

impl TrackerSettings {
    /// The prototype's behaviour for ported tests: duplicates only at IoU 0.85, no containment rule.
    ///
    /// Because the same-parent duplicate rule applies to every parent class rather than vehicles
    /// alone, this does not reproduce the prototype for two people or animals overlapping at IoU 0.85 or more.
    pub fn prototype() -> TrackerSettings {
        TrackerSettings {
            duplicate_iou: 0.85,
            duplicate_contained: None,
            ..TrackerSettings::default()
        }
    }
}

/// The tracker's own key for a track; not the public UUID (the reporter draws those).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TrackKey(pub u64);

/// A detection matched to an existing or newly created track during a run.
///
/// `detection` is the input detection unchanged, including its `class`, so callers such as the reporter
/// can choose the track's reported class; internally the tracker keeps the track's birth class
/// for parent matching and [`Tracker::busy_class`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Matched {
    /// Key of the matched track.
    pub key: TrackKey,
    /// Matched input detection, unchanged (including its class).
    pub detection: Detection,
    /// Whether this detection met [`TrackerSettings::strong`].
    pub strong: bool,
    /// Strong hits including this one.
    pub hits: u32,
}

/// Where a track is expected at a picture time ([`Tracker::places`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    /// Key of the track.
    pub key: TrackKey,
    /// Its still box while it is marked still, otherwise its predicted box.
    pub rect: Rect,
    /// The class it was born with.
    pub class: ClassCode,
    /// Whether it has the strong hits that confirm a track.
    pub confirmed: bool,
    /// Whether it is marked still ([`Tracker::mark_still`]).
    pub still: bool,
    /// How long ago it was last seen.
    pub unseen_us: i128,
}

/// Reason a track was removed from the tracker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndCause {
    /// Confirmed track removed by its lifetime miss or age rule.
    Lost,
    /// Unconfirmed track removed before reaching [`TrackerSettings::confirm_hits`].
    Expired,
    /// Track removed because detector time went backwards.
    Reset,
    /// The object is followed under another key from now on, as a bicycle is once it is ridden. Never given by the
    /// tracker, only by [`crate::rider::Riders`]: the track report ends the track at once and keeps nothing of it.
    Taken,
}

/// Result of one [`Tracker::update`] call.
#[derive(Clone, Debug, PartialEq)]
pub struct TrackerUpdate {
    /// Picture time of the detector run in microseconds.
    pub at_us: Us,
    /// Every detection matched to a track at this run, ordered by key. Unmatched detections
    /// that start a track appear here with hits 1.
    pub matched: Vec<Matched>,
    /// Tracks removed at this run, ordered by key.
    pub ended: Vec<(TrackKey, EndCause)>,
}

const GRID_TOLERANCE_US: i128 = 1;
const MOVEMENT_WINDOW_US: i128 = 1_000_000;
const MOVEMENT_ASPECT: f32 = 16.0 / 9.0;
const MAX_PREDICT_US: i128 = 5_000_000;
/// The fastest anything is taken to move between two looks of a slowed camera, in sides of a square as large as its box a
/// second. Somebody who walks up to a front door makes about 1.7.
const SPEED: f32 = 3.0;
/// The least the smaller of two boxes has of the larger's area for them to be the same thing after it moved.
const ALIKE: f32 = 0.4;

/// The interval between looks a track asks for until it is known for sure: ten a second (`sw_cadence::FULL_PACE_US`).
const EVERY_LOOK_US: Us = 100_000;
/// The longest interval a moving track asks for once it is known ([`Tracker::look_every`]).
const KNOWN_LOOK_US: Us = 300_000;
/// How far such a track may move between two looks, in its own width or height. Further, and a look that finds it beside
/// something else could take one for the other, and a box drawn between the looks would trail it.
const OWN_SIZE: f32 = 0.3;
/// The least score of its latest box...
const SURE: f32 = 0.5;
/// ...and the least overlap of that box with where it was expected, for a track to need fewer looks. A person half hidden is
/// one box now and another a moment later, with gaps between, and followed only by looking all the time.
const AS_EXPECTED: f32 = 0.5;

/// Two sightings whose boxes overlap this much are of something that stood where it was, like a car that has just parked.
const STOOD: f32 = 0.7;

/// What a round of matching looks for.
#[derive(Clone, Copy, PartialEq)]
enum Pass {
    /// Boxes sure enough to be a hit, where a track is expected.
    Strong,
    /// The others, for confirmed tracks.
    Weak,
    /// Sure boxes nothing was expected at, where a track left over can have moved to ([`Tracker::moved_to`]).
    Moved,
}

#[derive(Clone, Copy)]
struct Axis {
    position: f32,
    velocity: f32,
    pp: f32,
    pv: f32,
    vv: f32,
}

impl Axis {
    fn new(position: f32) -> Self {
        Self {
            position,
            velocity: 0.0,
            pp: 0.0004,
            pv: 0.0,
            vv: 0.25,
        }
    }

    fn advance(&mut self, dt: f32) {
        self.position += dt * self.velocity;
        let q = 0.08_f32;
        self.pp += 2.0 * dt * self.pv + dt * dt * self.vv + q * dt.powi(4) / 4.0;
        self.pv += dt * self.vv + q * dt.powi(3) / 2.0;
        self.vv += q * dt * dt;
    }

    fn observe(&mut self, measurement: f32) {
        let variance = self.pp + 0.0001;
        if !self.position.is_finite()
            || !self.velocity.is_finite()
            || !self.pp.is_finite()
            || !self.pv.is_finite()
            || !self.vv.is_finite()
            || !variance.is_finite()
            || variance <= 0.0
        {
            *self = Self::new(measurement);
            return;
        }
        let innovation = measurement - self.position;
        let (kp, kv) = (self.pp / variance, self.pv / variance);
        self.position += kp * innovation;
        self.velocity += kv * innovation;
        self.vv -= kv * self.pv;
        self.pv *= 1.0 - kp;
        self.pp *= 1.0 - kp;
        if !self.position.is_finite()
            || !self.velocity.is_finite()
            || !self.pp.is_finite()
            || !self.pv.is_finite()
            || !self.vv.is_finite()
        {
            *self = Self::new(measurement);
        }
    }
}

fn is_valid_rect(rect: Rect) -> bool {
    let right = rect.right();
    let bottom = rect.bottom();
    rect.x.is_finite()
        && rect.y.is_finite()
        && rect.w.is_finite()
        && rect.h.is_finite()
        && rect.w > 0.0
        && rect.h > 0.0
        && right.is_finite()
        && bottom.is_finite()
        && right > rect.x
        && bottom > rect.y
        && rect.area() > 0.0
}

fn measurement(rect: Rect) -> [f32; 4] {
    let c = rect.centre();
    [c.x, c.y, rect.w.max(0.001), rect.h.max(0.001)]
}

fn elapsed_us(later: Us, earlier: Us) -> i128 {
    i128::from(later) - i128::from(earlier)
}

struct Track {
    key: TrackKey,
    class: ClassCode,
    born_us: Us,
    life: TrackLife,
    last_seen_us: Us,
    hits: u32,
    axes: [Axis; 4],
    /// The box of its latest match (its first box until then).
    last_rect: Rect,
    /// The box of the match before that one.
    rect_before: Option<Rect>,
    /// The still box it was last marked with ([`Tracker::mark_still`]), while it is marked still.
    still: Option<Rect>,
    /// Whether it was last marked known ([`Tracker::mark_known`]).
    known: bool,
    /// Whether its latest box was a sure one about where it was expected, so the next will be found from afar too.
    steady: bool,
}

enum TrackLife {
    Gate {
        last_motion_us: Us,
        parked: bool,
        misses: u8,
        woken_us: Us,
    },
    Steady {
        unmatched: u32,
        boosted_until_us: Us,
        centres: VecDeque<(Us, f32, f32)>,
    },
}

impl Track {
    fn age_us(&self, at_us: Us) -> i128 {
        match self.life {
            TrackLife::Gate { parked: true, .. } => 0,
            TrackLife::Gate { woken_us, .. } => elapsed_us(at_us, self.last_seen_us.max(woken_us)),
            TrackLife::Steady { .. } => elapsed_us(at_us, self.last_seen_us),
        }
    }

    fn predicted(&self, at_us: Us) -> Rect {
        let dt_us = self.age_us(at_us).clamp(0, MAX_PREDICT_US);
        let dt = (dt_us as f64 / 1_000_000.0) as f32;
        let [x, y, w, h] = self.axes.map(|a| a.position + dt * a.velocity);
        let w = w.clamp(0.001, 1.0);
        let h = h.clamp(0.001, 1.0);
        let x = x.clamp(w * 0.5, 1.0 - w * 0.5);
        let y = y.clamp(h * 0.5, 1.0 - h * 0.5);
        let left = x - w * 0.5;
        let top = y - h * 0.5;
        let right = x + w * 0.5;
        let bottom = y + h * 0.5;
        Rect::from_corners(left, top, right, bottom).unwrap_or(Rect {
            x: 0.0,
            y: 0.0,
            w: 0.001,
            h: 0.001,
        })
    }

    fn observe(&mut self, at_us: Us, det: Detection, settings: &TrackerSettings) {
        let dt_us = self.age_us(at_us).max(0);
        let dt = (dt_us as f64 / 1_000_000.0) as f32;
        let old_hits = self.hits;
        self.steady = det.confidence >= SURE && self.predicted(at_us).iou(det.rect) >= AS_EXPECTED;
        let meas = measurement(det.rect);
        for (axis, m) in self.axes.iter_mut().zip(meas) {
            axis.advance(dt);
            axis.observe(m);
        }
        self.last_seen_us = at_us;
        self.rect_before = Some(std::mem::replace(&mut self.last_rect, det.rect));

        if det.confidence >= settings.strong {
            self.hits = self.hits.saturating_add(1);
        }

        match &mut self.life {
            TrackLife::Gate { misses, .. } => *misses = 0,
            TrackLife::Steady {
                unmatched,
                boosted_until_us,
                centres,
            } => {
                *unmatched = 0;
                let [x, y, w, h] = meas;
                // With looks further apart the oldest within a second is seen a look less far back, and somebody slow
                // would seem to stand.
                let further = if self.known && dt_us > i128::from(EVERY_LOOK_US) * 3 / 2 {
                    dt_us.min(i128::from(KNOWN_LOOK_US))
                } else {
                    0
                };
                let window_us = MOVEMENT_WINDOW_US + GRID_TOLERANCE_US + further;
                centres.retain(|(time_us, ..)| elapsed_us(at_us, *time_us) <= window_us);
                let move_factor = if settings.boost_move.is_finite() && settings.boost_move > 0.0 {
                    settings.boost_move
                } else {
                    0.0
                };
                let threshold = move_factor * w.min(h / MOVEMENT_ASPECT);
                let moved = |&(_, cx, cy): &(Us, f32, f32)| {
                    aspect_distance(Point { x: cx, y: cy }, Point { x, y }, MOVEMENT_ASPECT)
                        > threshold
                };
                let moving = centres.iter().any(moved);
                if self.hits >= settings.confirm_hits
                    && (old_hits < settings.confirm_hits || moving)
                {
                    *boosted_until_us = at_us.saturating_add(settings.boost_us);
                }
                centres.push_back((at_us, x, y));
            }
        }
    }

    /// How much of its own size its fastest edge crosses in a second.
    fn crossing(&self) -> f32 {
        let [x, y, w, h] = self.axes;
        let edge = |centre: Axis, size: Axis| {
            (centre.velocity.abs() + size.velocity.abs() / 2.0) / size.position.max(0.001)
        };
        edge(x, w).max(edge(y, h))
    }

    fn end_cause(&self, confirm_hits: u32) -> EndCause {
        if self.hits < confirm_hits {
            EndCause::Expired
        } else {
            EndCause::Lost
        }
    }
}

// A woken track never seen since waking returns to its parked position once the motion has
// passed; one that was seen re-parks only if it was seen near the end of the motion.
fn repark(tr: &mut Track, at_us: Us, park_after_us: Us, looks: &Looks) {
    if let TrackLife::Gate {
        last_motion_us,
        parked,
        woken_us,
        ..
    } = &mut tr.life
        && elapsed_us(at_us, *last_motion_us) >= i128::from(park_after_us)
        && (tr.last_seen_us < *woken_us
            || looks.seen_to_the_end(tr.last_seen_us, *last_motion_us, park_after_us, at_us))
    {
        *parked = true;
        for axis in &mut tr.axes {
            axis.velocity = 0.0;
        }
    }
}

/// Constant-velocity Kalman tracker supporting steady and motion-gated lifetimes.
pub struct Tracker {
    lifetime: Lifetime,
    settings: TrackerSettings,
    tracks: Vec<Track>,
    motion_until_us: Option<Us>,
    next_key: u64,
    last_time_us: Option<Us>,
    looks: Looks,
    /// See [`Tracker::set_moving`].
    moving: Vec<Rect>,
}

// Hungarian shortest augmenting path. Append an unmatched column for every row.
// Cardinality precedes IoU: one additional valid match outweighs every IoU tie-break.
fn assignment(weights: &[Vec<f32>]) -> Vec<(usize, usize)> {
    let n = weights.len();
    if n == 0 {
        return Vec::new();
    }
    let real = weights.first().map_or(0, Vec::len);
    if real == 0 {
        return Vec::new();
    }
    let Some(m) = real.checked_add(n) else {
        return Vec::new();
    };
    let Some(n1) = n.checked_add(1) else {
        return Vec::new();
    };
    let Some(m1) = m.checked_add(1) else {
        return Vec::new();
    };
    let mut u = vec![0.0_f64; n1];
    let mut v = vec![0.0_f64; m1];
    let mut owner = vec![0_usize; m1];
    let mut parent = vec![0_usize; m1];

    for i in 1..=n {
        if let Some(slot) = owner.first_mut() {
            *slot = i;
        }
        let mut j = 0_usize;
        let mut slack = vec![f64::INFINITY; m1];
        let mut seen = vec![false; m1];
        loop {
            if let Some(s) = seen.get_mut(j) {
                *s = true;
            }
            let row = owner.get(j).copied().unwrap_or(0);
            let u_row = u.get(row).copied().unwrap_or(0.0);
            let mut delta = f64::INFINITY;
            let mut next = 0_usize;
            for k in 1..=m {
                if seen.get(k).copied().unwrap_or(true) {
                    continue;
                }
                let w = if k <= real {
                    row.checked_sub(1)
                        .and_then(|r| weights.get(r))
                        .and_then(|wr| wr.get(k.saturating_sub(1)))
                        .copied()
                        .unwrap_or(0.0)
                } else {
                    0.0
                };
                let cost = if w > 0.0 && w.is_finite() {
                    -(n as f64 + 1.0 + f64::from(w))
                } else {
                    0.0
                };
                let v_k = v.get(k).copied().unwrap_or(0.0);
                let reduced = cost - u_row - v_k;
                if let Some(sk) = slack.get_mut(k) {
                    if reduced < *sk {
                        *sk = reduced;
                        if let Some(pk) = parent.get_mut(k) {
                            *pk = j;
                        }
                    }
                    if *sk < delta {
                        delta = *sk;
                        next = k;
                    }
                }
            }
            if next == 0 || !delta.is_finite() {
                break;
            }
            for k in 0..=m {
                if seen.get(k).copied().unwrap_or(false) {
                    let own_k = owner.get(k).copied().unwrap_or(0);
                    if let Some(uk) = u.get_mut(own_k) {
                        *uk += delta;
                    }
                    if let Some(vk) = v.get_mut(k) {
                        *vk -= delta;
                    }
                } else if let Some(sk) = slack.get_mut(k) {
                    *sk -= delta;
                }
            }
            j = next;
            if owner.get(j).copied().unwrap_or(0) == 0 {
                break;
            }
        }
        let mut steps = 0_usize;
        while j != 0 && steps <= m {
            let predecessor = parent.get(j).copied().unwrap_or(0);
            let pred_owner = owner.get(predecessor).copied().unwrap_or(0);
            if let Some(slot) = owner.get_mut(j) {
                *slot = pred_owner;
            }
            if predecessor == j {
                break;
            }
            j = predecessor;
            steps = steps.saturating_add(1);
        }
    }

    (1..=real)
        .filter_map(|j| {
            let row = owner.get(j).copied().unwrap_or(0).checked_sub(1)?;
            let col = j.checked_sub(1)?;
            let w = weights
                .get(row)
                .and_then(|r| r.get(col))
                .copied()
                .unwrap_or(0.0);
            (w > 0.0 && w.is_finite()).then_some((row, col))
        })
        .collect()
}

fn suppress_duplicates(detections: &mut Vec<Detection>, settings: &TrackerSettings) {
    let mut order: Vec<usize> = (0..detections.len()).collect();
    order.sort_by(|&i, &j| {
        let ci = detections
            .get(i)
            .map_or(f32::NEG_INFINITY, |d| d.confidence);
        let cj = detections
            .get(j)
            .map_or(f32::NEG_INFINITY, |d| d.confidence);
        cj.total_cmp(&ci).then_with(|| i.cmp(&j))
    });
    let mut kept: Vec<usize> = Vec::with_capacity(detections.len());
    let mut keep = vec![true; detections.len()];
    for i in order {
        let Some(di) = detections.get(i) else {
            continue;
        };
        let suppressed = kept.iter().any(|&j| {
            let Some(dj) = detections.get(j) else {
                return false;
            };
            if !same_parent(di.class, dj.class) {
                return false;
            }
            di.rect.iou(dj.rect) >= settings.duplicate_iou
                || settings
                    .duplicate_contained
                    .is_some_and(|c| di.rect.contained_fraction(dj.rect) >= c)
        });
        if suppressed {
            if let Some(flag) = keep.get_mut(i) {
                *flag = false;
            }
        } else {
            kept.push(i);
        }
    }
    let mut flags = keep.into_iter();
    detections.retain(|_| flags.next() == Some(true));
}

impl Tracker {
    /// Creates an empty tracker with the given lifetime rule and settings.
    pub fn new(lifetime: Lifetime, settings: TrackerSettings) -> Tracker {
        Tracker {
            lifetime,
            settings,
            tracks: Vec::new(),
            motion_until_us: None,
            next_key: 0,
            last_time_us: None,
            looks: Looks::default(),
            moving: Vec::new(),
        }
    }

    /// Returns the lifetime rule configured for this tracker.
    pub fn lifetime(&self) -> Lifetime {
        self.lifetime
    }

    /// Says how far apart the camera's detector runs were asked to be when the ones given from now on were: 100 ms or less
    /// is full pace, where every time in [`TrackerSettings`] is what it says. It may change at any run: what began on a
    /// slowed camera gets its three looks after the pace is back. It outlives a [`Tracker::reset`].
    pub fn set_pace(&mut self, interval_us: Us) {
        self.looks.set_pace(interval_us);
    }

    /// Ends every track with cause Reset and returns their keys in ascending key order.
    ///
    /// Clears the last run time and last motion time without reusing previously issued keys.
    pub fn reset(&mut self) -> Vec<TrackKey> {
        let keys = self.tracks.drain(..).map(|tr| tr.key).collect();
        self.last_time_us = None;
        self.looks.clear();
        self.motion_until_us = None;
        keys
    }

    /// One detector run. `refresh` is the ticket's refresh flag (counts misses for parked tracks).
    ///
    /// A run whose time goes back resets first (every track ends with [`EndCause::Reset`]); a run
    /// at the same time as the last returns an empty [`TrackerUpdate`] and changes nothing.
    /// Detections with non-finite confidence or invalid/empty boxes are dropped before duplicate
    /// suppression and association. When two same-parent duplicate detections have equal
    /// confidence, the earlier one in `detections` wins. If an extreme forward time jump makes a
    /// Kalman axis non-finite, that axis re-initialises from the new measurement.
    pub fn update(
        &mut self,
        at_us: Us,
        mut detections: Vec<Detection>,
        refresh: bool,
    ) -> TrackerUpdate {
        let mut ended = Vec::new();
        if let Some(last) = self.last_time_us {
            if at_us == last {
                return TrackerUpdate {
                    at_us,
                    matched: Vec::new(),
                    ended: Vec::new(),
                };
            }
            if at_us < last {
                for key in self.reset() {
                    ended.push((key, EndCause::Reset));
                }
            }
        }
        self.last_time_us = Some(at_us);

        detections.retain(|d| {
            is_valid_rect(d.rect)
                && d.confidence.is_finite()
                && d.confidence >= self.settings.min_confidence
        });
        suppress_duplicates(&mut detections, &self.settings);

        self.looks.note(at_us);
        let within = |fixed_us, since_us| {
            elapsed_us(at_us, since_us)
                <= self.looks.limit(fixed_us, since_us, at_us) + GRID_TOLERANCE_US
        };
        let confirm_hits = self.settings.confirm_hits;

        let mut surviving = Vec::with_capacity(self.tracks.len());
        for tr in self.tracks.drain(..) {
            let stands = tr.hits >= confirm_hits || within(self.settings.tentative_us, tr.born_us);
            let keep = match tr.life {
                TrackLife::Gate {
                    parked, woken_us, ..
                } => {
                    let seen_us = tr.last_seen_us.max(woken_us);
                    parked || (within(self.settings.park_after_us, seen_us) && stands)
                }
                TrackLife::Steady { .. } => stands,
            };
            if keep {
                surviving.push(tr);
            } else {
                ended.push((tr.key, tr.end_cause(confirm_hits)));
            }
        }
        self.tracks = surviving;

        let mut used = vec![false; self.tracks.len()];
        let mut det_matched = vec![false; detections.len()];
        let mut matched_out = Vec::new();
        let bonus = if self.settings.established_bonus.is_finite()
            && self.settings.established_bonus > 0.0
        {
            self.settings.established_bonus
        } else {
            0.0
        };
        let denom = 1.0 + bonus;

        for pass in [Pass::Strong, Pass::Weak, Pass::Moved] {
            let is_strong = pass != Pass::Weak;
            let rows: Vec<usize> = self
                .tracks
                .iter()
                .enumerate()
                .filter_map(|(i, tr)| {
                    let already_used = used.get(i).copied().unwrap_or(true);
                    (!already_used && (is_strong || tr.hits >= confirm_hits)).then_some(i)
                })
                .collect();
            let cols: Vec<usize> = detections
                .iter()
                .enumerate()
                .filter_map(|(j, d)| {
                    let already_matched = det_matched.get(j).copied().unwrap_or(true);
                    (!already_matched && (d.confidence >= self.settings.strong) == is_strong)
                        .then_some(j)
                })
                .collect();
            let weights: Vec<Vec<f32>> = rows
                .iter()
                .map(|&i| {
                    let Some(tr) = self.tracks.get(i) else {
                        return vec![0.0; cols.len()];
                    };
                    let pred = tr.predicted(at_us);
                    let gate = self.still_gate(tr);
                    cols.iter()
                        .map(|&j| {
                            let Some(det) = detections.get(j) else {
                                return 0.0;
                            };
                            if pass == Pass::Moved {
                                return self.moved_to(tr, det, at_us);
                            }
                            let (ov, min_iou) = match gate {
                                Some(still) => (
                                    still.iou(det.rect).max(tr.last_rect.iou(det.rect)),
                                    self.settings.still_iou,
                                ),
                                None => (pred.iou(det.rect), self.settings.min_iou),
                            };
                            if same_parent(tr.class, det.class) && ov >= min_iou {
                                (ov + if tr.hits >= confirm_hits { bonus } else { 0.0 }) / denom
                            } else {
                                0.0
                            }
                        })
                        .collect()
                })
                .collect();

            for (r, c) in assignment(&weights) {
                let (Some(&i), Some(&j)) = (rows.get(r), cols.get(c)) else {
                    continue;
                };
                if let Some(u) = used.get_mut(i) {
                    *u = true;
                }
                if let Some(m) = det_matched.get_mut(j) {
                    *m = true;
                }
                let (Some(tr), Some(&det)) = (self.tracks.get_mut(i), detections.get(j)) else {
                    continue;
                };
                let tentative = tr.hits < confirm_hits;
                tr.observe(at_us, det, &self.settings);
                // Motion is kept for confirmed tracks only, and on a slowed camera a track is seconds old by then: taken
                // to have been still since its birth, it would park and wake at once, and for good count as unseen since.
                if tentative
                    && tr.hits >= confirm_hits
                    && self.looks.slowed_since(tr.born_us)
                    && let TrackLife::Gate { last_motion_us, .. } = &mut tr.life
                {
                    *last_motion_us = at_us;
                }
                matched_out.push(Matched {
                    key: tr.key,
                    detection: det,
                    strong: det.confidence >= self.settings.strong,
                    hits: tr.hits,
                });
            }
        }

        let steady_lost = i128::from(self.settings.steady_lost_us);
        let still_lost = i128::from(self.settings.still_lost_us);
        let mut remaining = Vec::with_capacity(self.tracks.len());
        for (mut tr, seen) in self.tracks.drain(..).zip(used) {
            if !seen {
                match &mut tr.life {
                    // A refresh counts a miss for a parked track, and for a woken one not seen
                    // since it was woken, so passing motion cannot keep a departed track alive.
                    TrackLife::Gate {
                        parked,
                        misses,
                        woken_us,
                        ..
                    } if refresh && (*parked || tr.last_seen_us < *woken_us) => {
                        *misses = misses.saturating_add(1);
                    }
                    TrackLife::Steady { unmatched, .. } => {
                        *unmatched = unmatched.saturating_add(1);
                    }
                    _ => {}
                }
            }
            let keep = seen
                || match tr.life {
                    TrackLife::Gate { misses, .. } => misses < self.settings.gate_misses,
                    TrackLife::Steady { unmatched, .. } => {
                        let since = elapsed_us(at_us, tr.last_seen_us) + GRID_TOLERANCE_US;
                        tr.hits < confirm_hits
                            || unmatched < self.settings.steady_misses
                            || since < steady_lost
                            || (tr.still.is_some() && since < still_lost)
                    }
                };
            if keep {
                remaining.push(tr);
            } else {
                ended.push((tr.key, tr.end_cause(confirm_hits)));
            }
        }
        self.tracks = remaining;

        for (det, was_matched) in detections.into_iter().zip(det_matched) {
            if !was_matched && det.confidence >= self.settings.strong {
                let Some(next) = self.next_key.checked_add(1) else {
                    continue;
                };
                self.next_key = next;
                let key = TrackKey(next);
                let meas = measurement(det.rect);
                let life = match self.lifetime {
                    Lifetime::Steady => {
                        let [x, y, _, _] = meas;
                        let boosted_until_us = if 1 >= confirm_hits {
                            at_us.saturating_add(self.settings.boost_us)
                        } else {
                            at_us
                        };
                        TrackLife::Steady {
                            unmatched: 0,
                            boosted_until_us,
                            centres: VecDeque::from([(at_us, x, y)]),
                        }
                    }
                    Lifetime::Gate => TrackLife::Gate {
                        last_motion_us: at_us,
                        parked: false,
                        misses: 0,
                        woken_us: at_us,
                    },
                };
                self.tracks.push(Track {
                    key,
                    class: det.class,
                    born_us: at_us,
                    life,
                    last_seen_us: at_us,
                    hits: 1,
                    axes: meas.map(Axis::new),
                    last_rect: det.rect,
                    rect_before: None,
                    still: None,
                    known: false,
                    steady: false,
                });
                matched_out.push(Matched {
                    key,
                    detection: det,
                    strong: true,
                    hits: 1,
                });
            }
        }

        matched_out.sort_by_key(|m| m.key);
        ended.sort_by_key(|(key, _)| *key);

        TrackerUpdate {
            at_us,
            matched: matched_out,
            ended,
        }
    }

    /// Where something moved since the last run, for the next [`Tracker::update`]. On a camera slowed down it lets a track
    /// go on in a box further off than its own width, which is how far somebody walks between two looks.
    pub fn set_moving(&mut self, regions: &[Rect]) {
        self.moving = regions.to_vec();
    }

    /// How well `det` is where the thing `tr` follows can have got to since it was last seen, from 0 (it can't) to 1. Only
    /// on a camera slowed down, for a box of about its size no further off than [`SPEED`] allows, and where something moved
    /// both there and where it was; never for what stands still or stood there at its last two sightings, so a parked car
    /// isn't taken for the next one along.
    fn moved_to(&self, tr: &Track, det: &Detection, at_us: Us) -> f32 {
        let since = elapsed_us(at_us, tr.last_seen_us);
        if !self.looks.slowed_since(tr.last_seen_us)
            || since > i128::from(self.settings.tentative_us)
            || tr.still.is_some()
            || (tr.rect_before).is_some_and(|before| before.iou(tr.last_rect) >= STOOD)
            || matches!(tr.life, TrackLife::Gate { parked: true, .. })
            || !same_parent(tr.class, det.class)
        {
            return 0.0;
        }
        let from = tr.last_rect;
        let (small, large) = (
            from.area().min(det.rect.area()),
            from.area().max(det.rect.area()),
        );
        let moved = |rect: Rect| self.moving.iter().any(|m| m.iou(rect) > 0.0);
        if small < ALIKE * large || !moved(from) || !moved(det.rect) {
            return 0.0;
        }
        // The side of a square of its size, in picture widths.
        let side = (large / MOVEMENT_ASPECT).sqrt();
        let reach = SPEED * side * (since as f64 / 1e6) as f32;
        let gone = aspect_distance(from.centre(), det.rect.centre(), MOVEMENT_ASPECT);
        (1.0 - gone / reach).max(0.0)
    }

    /// Marks which tracks are still, each with its still box (the track report's: the object's extent in its still
    /// period), for the still gate and the still hold (see [`TrackerSettings::still_iou`] and
    /// [`TrackerSettings::still_lost_us`]); every track not named is no longer still. Called after each run with what
    /// the report made of it, so the marks apply from the next run. Only confirmed tracks of the steady lifetime take a
    /// mark; for [`Lifetime::Gate`] this is a no-op (a parked gate track already lasts).
    pub fn mark_still(&mut self, still: &[(TrackKey, Rect)]) {
        let steady = self.lifetime == Lifetime::Steady;
        let confirm_hits = self.settings.confirm_hits;
        for tr in &mut self.tracks {
            tr.still = if steady && tr.hits >= confirm_hits {
                still
                    .iter()
                    .find(|(key, rect)| *key == tr.key && is_valid_rect(*rect))
                    .map(|&(_, rect)| rect)
            } else {
                None
            };
        }
    }

    /// The still box a track is gated by at a run, when the still gate is on and the track is marked still.
    fn still_gate(&self, tr: &Track) -> Option<Rect> {
        let iou = self.settings.still_iou;
        if !(iou.is_finite() && iou > 0.0 && iou <= 1.0) || tr.hits < self.settings.confirm_hits {
            return None;
        }
        match tr.life {
            TrackLife::Steady { .. } => tr.still,
            TrackLife::Gate { .. } => None,
        }
    }

    /// The tracks only the still hold keeps at `at_us`: marked still, confirmed, of the steady lifetime, and past the
    /// rule that ends any other confirmed track (`steady_misses` runs and `steady_lost_us` without a match), in
    /// ascending key order. Their objects are taken to be where they were last seen, unseen; the track report may
    /// let them go ([`Tracker::release`]) when the pictures show the place empty.
    pub fn waiting(&self, at_us: Us) -> Vec<TrackKey> {
        let steady_lost = i128::from(self.settings.steady_lost_us);
        let mut keys: Vec<TrackKey> = self
            .tracks
            .iter()
            .filter(|tr| {
                tr.still.is_some()
                    && tr.hits >= self.settings.confirm_hits
                    && match tr.life {
                        TrackLife::Steady { unmatched, .. } => {
                            unmatched >= self.settings.steady_misses
                                && elapsed_us(at_us, tr.last_seen_us) + GRID_TOLERANCE_US
                                    >= steady_lost
                        }
                        TrackLife::Gate { .. } => false,
                    }
            })
            .map(|tr| tr.key)
            .collect();
        keys.sort();
        keys
    }

    /// Removes the tracks `keys` names at once, reporting no end for them: their owner (the track report) has ended
    /// what they were part of already. Keys not held are ignored.
    pub fn release(&mut self, keys: &[TrackKey]) {
        self.tracks.retain(|tr| !keys.contains(&tr.key));
    }

    /// Motion regions seen at a picture time, replayed before the run (gate lifetime only);
    /// a time at or before the last one applied is ignored.
    ///
    /// Non-finite or empty regions are ignored. Calls on a [`Lifetime::Steady`] tracker are a no-op.
    pub fn pixel_motion(&mut self, at_us: Us, regions: &[Rect]) {
        if self.lifetime != Lifetime::Gate {
            return;
        }
        if self.motion_until_us.is_some_and(|until| at_us <= until) {
            return;
        }
        self.motion_until_us = Some(at_us);
        let confirm_hits = self.settings.confirm_hits;
        let park_after = self.settings.park_after_us;
        for tr in self.tracks.iter_mut().filter(|tr| tr.hits >= confirm_hits) {
            if !matches!(tr.life, TrackLife::Gate { .. }) {
                continue;
            }
            repark(tr, at_us, park_after, &self.looks);
            let pred = tr.predicted(at_us);
            let l = f64::from(pred.x);
            let top = f64::from(pred.y);
            let r = f64::from(pred.right());
            let b = f64::from(pred.bottom());
            let dx = (r - l) * 0.5;
            let dy = (b - top) * 0.5;
            let overlaps = regions.iter().any(|reg| {
                if !is_valid_rect(*reg) {
                    return false;
                }
                let rl = f64::from(reg.x);
                let rt = f64::from(reg.y);
                let rr = f64::from(reg.right());
                let rb = f64::from(reg.bottom());
                rr > l - dx && rl < r + dx && rb > top - dy && rt < b + dy
            });
            if overlaps
                && let TrackLife::Gate {
                    last_motion_us,
                    parked,
                    woken_us,
                    ..
                } = &mut tr.life
            {
                *last_motion_us = at_us;
                if *parked {
                    *woken_us = at_us;
                    *parked = false;
                }
            }
        }
    }

    /// Where every track held is expected at `at_us` (the box it would be matched at), in ascending key order.
    pub fn places(&self, at_us: Us) -> Vec<Place> {
        let mut out: Vec<Place> = self
            .tracks
            .iter()
            .map(|tr| Place {
                key: tr.key,
                rect: tr.still.unwrap_or_else(|| tr.predicted(at_us)),
                class: tr.class,
                confirmed: tr.hits >= self.settings.confirm_hits,
                still: tr.still.is_some(),
                unseen_us: elapsed_us(at_us, tr.last_seen_us),
            })
            .collect();
        out.sort_by_key(|p| p.key);
        out
    }

    /// The vehicle track `key` turned out to be an animal's ([`crate::OneObject`]): it goes on as one.
    pub fn turn_to_animal(&mut self, key: TrackKey) {
        if let Some(tr) = self.tracks.iter_mut().find(|tr| tr.key == key) {
            tr.class = ANIMAL;
        }
    }

    /// Applies parking due at `at_us` without consuming motion.
    ///
    /// Calls on a [`Lifetime::Steady`] tracker are a no-op.
    pub fn settle(&mut self, at_us: Us) {
        if self.lifetime != Lifetime::Gate {
            return;
        }
        let confirm_hits = self.settings.confirm_hits;
        let park_after = self.settings.park_after_us;
        for tr in self.tracks.iter_mut().filter(|tr| tr.hits >= confirm_hits) {
            repark(tr, at_us, park_after, &self.looks);
        }
    }

    /// Class of the lowest-keyed track asking for looks besides the base rate's (steady lifetime only), as many as
    /// [`Tracker::look_every`] says.
    ///
    /// Always returns `None` for [`Lifetime::Gate`].
    pub fn busy_class(&self, at_us: Us) -> Option<ClassCode> {
        self.busy(at_us).min_by_key(|tr| tr.key).map(|tr| tr.class)
    }

    /// The tracks asking for looks at `at_us`: the unconfirmed, and the confirmed that moved in the last second.
    fn busy(&self, at_us: Us) -> impl Iterator<Item = &Track> {
        let confirm_hits = self.settings.confirm_hits;
        let at = i128::from(at_us);
        self.tracks.iter().filter(move |tr| match tr.life {
            TrackLife::Steady {
                boosted_until_us, ..
            } => {
                if tr.hits < confirm_hits {
                    at + GRID_TOLERANCE_US
                        < i128::from(tr.born_us)
                            + self
                                .looks
                                .limit(self.settings.tentative_us, tr.born_us, at_us)
                } else {
                    at + GRID_TOLERANCE_US < i128::from(boosted_until_us)
                }
            }
            TrackLife::Gate { .. } => false,
        })
    }

    /// Marks which tracks are known: confirmed, sure of their name, and nothing about to happen to them that a rule waits
    /// for ([`crate::Report::known_keys`]). Every track not named is no longer known. Called after each run, like
    /// [`Tracker::mark_still`].
    pub fn mark_known(&mut self, known: &[TrackKey]) {
        for tr in &mut self.tracks {
            tr.known = known.contains(&tr.key);
        }
    }

    /// How far apart the looks may be for the tracks asking for them ([`Tracker::busy_class`]): 100 ms while any of them is
    /// not known yet ([`Tracker::mark_known`]), was missed at the last look, or is over or about to be over another thing of
    /// its kind; otherwise as long as the fastest of them takes to cross a third of its own size, 300 ms at most.
    pub fn look_every(&self, at_us: Us) -> Us {
        self.busy(at_us)
            .map(|tr| {
                if !tr.known
                    || !tr.steady
                    || Some(tr.last_seen_us) != self.last_time_us
                    || self.meets(tr, at_us)
                {
                    return EVERY_LOOK_US;
                }
                // A cast from a float keeps to the type's range, so a track that stands gets the longest.
                let apart = (OWN_SIZE / tr.crossing() * 1e6) as Us;
                (apart / EVERY_LOOK_US * EVERY_LOOK_US).clamp(EVERY_LOOK_US, KNOWN_LOOK_US)
            })
            .min()
            .unwrap_or(EVERY_LOOK_US)
    }

    /// Whether `tr` is over another track of its kind, or will be by the look after the next.
    fn meets(&self, tr: &Track, at_us: Us) -> bool {
        [at_us, at_us.saturating_add(KNOWN_LOOK_US)]
            .into_iter()
            .any(|t| {
                let rect = tr.predicted(t);
                self.tracks.iter().any(|other| {
                    other.key != tr.key
                        && same_parent(other.class, tr.class)
                        && other.predicted(t).intersection_area(rect) > 0.0
                })
            })
    }

    /// Whether the burst should go on: outside a burst, a track with fewer than the confirming
    /// hits was seen at this run; inside one, such a track is still alive.
    ///
    /// Inside a burst, a tentative track is alive for either lifetime when `at_us` is at or after
    /// its birth and within `tentative_us + 1 µs` of birth, and at or after its last match and
    /// within `park_after_us + 1 µs` of its last match, both limits longer on a camera slowed down.
    pub fn followup_needed(&self, in_burst: bool, at_us: Us) -> bool {
        let confirm_hits = self.settings.confirm_hits;
        if !in_burst {
            return self
                .tracks
                .iter()
                .any(|tr| tr.hits < confirm_hits && tr.last_seen_us == at_us);
        }
        let within = |fixed_us, since_us| {
            let elapsed = elapsed_us(at_us, since_us);
            elapsed >= 0
                && elapsed <= self.looks.limit(fixed_us, since_us, at_us) + GRID_TOLERANCE_US
        };
        self.tracks.iter().any(|tr| {
            tr.hits < confirm_hits
                && within(self.settings.tentative_us, tr.born_us)
                && within(self.settings.park_after_us, tr.last_seen_us)
        })
    }

    /// Confirmed tracks and their predicted boxes at `at_us` (used by tests and diagnostics),
    /// ordered by ascending key.
    ///
    /// Excludes tracks whose age at `at_us` is negative, and for [`Lifetime::Gate`] excludes
    /// unparked tracks older than `park_after_us + 1 µs` (longer on a camera slowed down).
    pub fn confirmed_at(&self, at_us: Us) -> Vec<(TrackKey, Rect)> {
        let confirm_hits = self.settings.confirm_hits;
        self.tracks
            .iter()
            .filter(|tr| {
                if tr.hits < confirm_hits {
                    return false;
                }
                let age = tr.age_us(at_us);
                let limit = match tr.life {
                    TrackLife::Steady { .. } => return age >= 0,
                    TrackLife::Gate { woken_us, .. } => {
                        let seen_us = tr.last_seen_us.max(woken_us);
                        self.looks
                            .limit(self.settings.park_after_us, seen_us, at_us)
                    }
                };
                age >= 0 && age <= limit + GRID_TOLERANCE_US
            })
            .map(|tr| (tr.key, tr.predicted(at_us)))
            .collect()
    }

    /// Number of active tracks (tentative and confirmed).
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.tracks.len()
    }
}

#[cfg(test)]
mod tests {
    use sw_geom::{PERSON, VEHICLE};

    use super::*;

    fn us(seconds: f64) -> Us {
        (seconds * 1e6).round() as i64
    }

    fn obj(x: f32, confidence: f32) -> Detection {
        Detection {
            rect: Rect::new(x, 0.2, 0.15, 0.2).unwrap(),
            confidence,
            class: PERSON,
        }
    }

    fn box_at(x: f32, class: ClassCode) -> Detection {
        Detection {
            rect: Rect::new(x, 0.3, 0.1, 0.2).unwrap(),
            confidence: 0.8,
            class,
        }
    }

    fn confirmed_box(tr: &Tracker, key: TrackKey, at_us: Us) -> Option<Rect> {
        tr.confirmed_at(at_us)
            .into_iter()
            .find(|(k, _)| *k == key)
            .map(|(_, rect)| rect)
    }

    // --- The prototype's tests, ported (running with TrackerSettings::prototype()) ---

    #[test]
    fn confirmed_track_expires_at_one_second_after_empty_ten_hz_runs() {
        let mut tr = Tracker::new(Lifetime::Steady, TrackerSettings::prototype());
        for i in 0..3 {
            tr.update(us(5.0 + f64::from(i) / 10.0), vec![obj(0.2, 0.8)], false);
        }
        for i in 3..12 {
            let t = us(5.0 + f64::from(i) / 10.0);
            tr.update(t, vec![], false);
            assert!(confirmed_box(&tr, TrackKey(1), t).is_some());
        }
        let upd = tr.update(us(6.2) - 1, vec![], false);
        assert_eq!(upd.ended, vec![(TrackKey(1), EndCause::Lost)]);
        assert!(confirmed_box(&tr, TrackKey(1), us(6.2)).is_none());
    }

    #[test]
    fn movement_hold_ends_one_second_after_the_last_moving_observation() {
        let mut tr = Tracker::new(Lifetime::Steady, TrackerSettings::prototype());
        for i in 0..20 {
            tr.update(
                us(f64::from(i) / 10.0),
                vec![obj(0.1 + 0.006 * i as f32, 0.8)],
                false,
            );
        }
        assert!(tr.busy_class(us(2.89)).is_some());
        assert!(tr.busy_class(us(2.9)).is_none());
        assert_eq!(
            confirmed_box(&tr, TrackKey(1), us(7.0)),
            confirmed_box(&tr, TrackKey(1), us(700.0))
        );
    }

    #[test]
    fn parked_identity_survives_twenty_seconds_and_wakes_locally() {
        for class in [PERSON, VEHICLE] {
            let mut tr = Tracker::new(Lifetime::Gate, TrackerSettings::prototype());
            let make = |x| Detection {
                class,
                ..obj(x, 0.9)
            };
            let mut id = None;
            for n in 0..3 {
                let t = us(f64::from(n) / 10.0);
                let upd = tr.update(t, vec![make(0.3)], false);
                if n == 2 {
                    assert_eq!(upd.matched.len(), 1);
                    assert_eq!(upd.matched[0].hits, 3);
                    id = Some(upd.matched[0].key);
                }
            }
            let id = id.unwrap();
            let mut last_wake = us(0.2);
            let mut runs = 0;
            for n in 5..=405 {
                let t = us(f64::from(n) / 20.0);
                tr.pixel_motion(t, &[]);
                if t - last_wake + 1 >= 5_000_000 {
                    runs += 1;
                    last_wake = t;
                    let upd = tr.update(t, vec![make(0.3)], true);
                    assert_eq!(upd.matched.len(), 1);
                    assert_eq!(upd.matched[0].key, id);
                }
            }
            assert_eq!(runs, 4);
            tr.pixel_motion(
                us(20.3),
                &[Rect::from_corners(0.44, 0.2, 0.5, 0.35).unwrap()],
            );
            let upd = tr.update(us(20.3), vec![make(0.33)], false);
            assert_eq!(upd.matched.len(), 1);
            assert_eq!(upd.matched[0].key, id);
            tr.pixel_motion(us(22.0), &[]);
            tr.update(us(25.0), vec![], true);
            assert!(confirmed_box(&tr, id, us(25.0)).is_some());
            let upd = tr.update(us(30.0), vec![], true);
            assert_eq!(upd.ended, vec![(id, EndCause::Lost)]);
            assert_eq!(tr.len(), 0);
        }
    }

    #[test]
    fn woken_track_missed_on_the_waking_tick_reparks_and_keeps_its_identity() {
        let mut tr = Tracker::new(Lifetime::Gate, TrackerSettings::prototype());
        for t in [0.0, 0.1, 0.2] {
            tr.update(us(t), vec![obj(0.2, 0.9)], false);
        }
        for n in 3..=29 {
            tr.pixel_motion(us(f64::from(n) / 10.0), &[]);
        }
        // Passing motion overlaps the parked box, and the detector misses it on that tick.
        tr.pixel_motion(
            us(3.0),
            &[Rect::from_corners(0.25, 0.25, 0.3, 0.3).unwrap()],
        );
        tr.update(us(3.0), vec![], false);
        for n in 31..=79 {
            tr.pixel_motion(us(f64::from(n) / 10.0), &[]);
        }
        let upd = tr.update(us(8.0), vec![obj(0.2, 0.9)], true);
        assert_eq!(upd.matched.first().map(|m| m.key), Some(TrackKey(1)));
    }

    #[test]
    fn buffered_motion_replayed_twice_is_applied_once() {
        let mut tr = Tracker::new(Lifetime::Gate, TrackerSettings::prototype());
        for t in [0.0, 0.1, 0.2] {
            tr.update(us(t), vec![obj(0.2, 0.9)], false);
        }
        let region = Rect::from_corners(0.25, 0.25, 0.3, 0.3).unwrap();
        tr.pixel_motion(us(1.5), &[region]);
        tr.pixel_motion(us(2.0), &[region]);
        tr.pixel_motion(us(1.5), &[region]);
        let TrackLife::Gate { last_motion_us, .. } = tr.tracks[0].life else {
            panic!("gate track expected");
        };
        assert_eq!(last_motion_us, us(2.0));
    }

    #[test]
    fn refresh_requires_a_fresh_tentative_hit() {
        let mut tr = Tracker::new(Lifetime::Gate, TrackerSettings::prototype());
        tr.update(us(1.0), vec![obj(0.1, 0.9)], false);
        assert!(!tr.followup_needed(false, us(1.1)));
        assert!(tr.followup_needed(true, us(1.1)));
    }

    #[test]
    fn strong_neighbor_keeps_its_tentative_identity() {
        let mut tr = Tracker::new(Lifetime::Gate, TrackerSettings::prototype());
        for t in [0.0, 0.1, 0.2] {
            tr.update(us(t), vec![obj(0.1, 0.9)], false);
        }
        tr.update(us(0.3), vec![obj(0.1, 0.9), obj(0.19, 0.9)], false);
        for t in [0.4, 0.5] {
            let upd = tr.update(us(t), vec![obj(0.19, 0.9)], false);
            if t == 0.5 {
                assert_eq!(upd.matched.len(), 1);
                assert_eq!(upd.matched[0].key, TrackKey(2));
                assert_eq!(upd.matched[0].hits, 3);
            }
        }
    }

    #[test]
    fn tentative_expires_after_one_and_half_seconds() {
        let mut tr = Tracker::new(Lifetime::Gate, TrackerSettings::prototype());
        for t in [0.0, 0.9, 1.8] {
            let upd = tr.update(us(t), vec![obj(0.2, 0.8)], false);
            assert!(tr.confirmed_at(us(t)).is_empty());
            assert!(upd.matched.iter().all(|m| m.hits < 3));
        }
    }

    fn slowed(lifetime: Lifetime, every_us: Us) -> Tracker {
        let mut tr = Tracker::new(lifetime, TrackerSettings::default());
        tr.set_pace(every_us);
        tr
    }

    /// Somebody walks twice their own width between two looks of a slowed camera: one track, confirmed at the third look.
    #[test]
    fn a_slowed_camera_joins_the_boxes_of_a_walker_that_do_not_overlap() {
        // The most sightings one track had in three looks, a second apart at that pace.
        let hits = |pace_s: f64, step: f32, moving: &dyn Fn(Rect) -> Vec<Rect>, last: Detection| {
            let mut tr = Tracker::new(Lifetime::Steady, TrackerSettings::default());
            tr.set_pace(us(pace_s));
            let boxes = [obj(0.1, 0.8), obj(0.1 + step, 0.8), last];
            let mut most = 0;
            for (n, found) in boxes.into_iter().enumerate() {
                // What moved since the look before: here, and where it came from.
                let from = Rect::new((found.rect.x - step).max(0.0), 0.2, 0.15, 0.2).unwrap();
                tr.set_moving(&[moving(found.rect), moving(from)].concat());
                let upd = tr.update(us(n as f64), vec![found], false);
                most = most.max(upd.matched.iter().map(|m| m.hits).max().unwrap_or(0));
            }
            most
        };
        let there = |rect: Rect| vec![rect];
        assert_eq!(hits(1.0, 0.3, &there, obj(0.7, 0.8)), 3);
        assert_eq!(hits(0.1, 0.3, &there, obj(0.7, 0.8)), 1, "at full pace");
        assert_eq!(
            hits(1.0, 0.3, &|_| vec![], obj(0.7, 0.8)),
            1,
            "nothing moved"
        );
        assert_eq!(
            hits(1.0, 0.42, &there, obj(0.7, 0.2)),
            1,
            "too far for a second"
        );
        let mut other = obj(0.7, 0.8);
        other.class = VEHICLE;
        assert_eq!(hits(1.0, 0.3, &there, other), 2, "something else");
        let small = Detection {
            rect: Rect::new(0.7, 0.2, 0.05, 0.1).unwrap(),
            ..obj(0.7, 0.8)
        };
        assert_eq!(hits(1.0, 0.3, &there, small), 2, "another size");
    }

    /// Two parked cars, one missed whenever the other is found, with a third driving past them: neither is the other. It
    /// needn't have stood for long enough to be marked still.
    #[test]
    fn a_slowed_camera_never_takes_a_parked_car_for_its_neighbour() {
        for marked in [true, false] {
            let mut tr = Tracker::new(Lifetime::Steady, TrackerSettings::default());
            tr.set_pace(us(1.0));
            let car = |x: f32| Detection {
                class: VEHICLE,
                ..obj(x, 0.8)
            };
            for n in 0..3 {
                tr.update(us(f64::from(n)), vec![car(0.2)], false);
            }
            if marked {
                tr.mark_still(&[(TrackKey(1), car(0.2).rect)]);
            }
            tr.set_moving(&[Rect::new(0.0, 0.0, 1.0, 1.0).unwrap()]);
            let upd = tr.update(us(3.0), vec![car(0.45)], false);
            assert_eq!(upd.matched.len(), 1);
            assert_eq!(upd.matched[0].key, TrackKey(2), "marked still: {marked}");
        }
    }

    /// Slowed down as far as it goes, with the looks on time or up to 0.3 s late: three good boxes confirm, one miss among
    /// them or not, and the track goes on, on either lifetime.
    #[test]
    fn looks_a_second_or_more_apart_confirm_and_keep_a_track() {
        for lifetime in [Lifetime::Steady, Lifetime::Gate] {
            for every in [1.0, 1.05, 1.2, 1.3] {
                for missed in [None, Some(1), Some(2)] {
                    let mut tr = slowed(lifetime, us(1.0));
                    let mut hits = 0;
                    for n in 0..12 {
                        let t = us(f64::from(n) * every);
                        let seen = Some(n) != missed;
                        // A slow walk, a third of the box's width each look.
                        let boxes = vec![obj(0.2 + 0.05 * n as f32, 0.8)];
                        // Its motion is seen in every picture, whenever the detector looks.
                        for tenth in (0..10).rev() {
                            tr.pixel_motion(t - tenth * 100_000, &[boxes[0].rect]);
                        }
                        let upd = tr.update(t, if seen { boxes } else { vec![] }, false);
                        let case =
                            format!("{lifetime:?}, every {every} s, without {missed:?}, at {t}");
                        assert!(upd.ended.is_empty(), "{case}: {upd:?}");
                        if seen {
                            hits += 1;
                            assert_eq!(upd.matched.len(), 1, "{case}");
                            assert_eq!(
                                (upd.matched[0].key, upd.matched[0].hits),
                                (TrackKey(1), hits),
                                "{case}"
                            );
                        }
                        assert_eq!(tr.confirmed_at(t).len(), usize::from(hits >= 3), "{case}");
                    }
                }
            }
        }
    }

    /// What is gone still ends: at the fourth look without it.
    #[test]
    fn a_slowed_camera_still_lets_go_of_what_is_gone() {
        for lifetime in [Lifetime::Steady, Lifetime::Gate] {
            let mut tr = slowed(lifetime, us(1.0));
            tr.update(0, vec![obj(0.2, 0.8)], false);
            let ends =
                (1..10).find(|&n| !tr.update(us(f64::from(n)), vec![], false).ended.is_empty());
            assert_eq!(ends, Some(4), "{lifetime:?}");
        }
    }

    /// A gap in the pictures, or the 5 s to a gate schedule's next refresh, is not a camera slowed down: a box seen once,
    /// or a moving track of the gate lifetime, is not taken for whatever stands there afterwards.
    #[test]
    fn nothing_waits_across_a_gap() {
        for lifetime in [Lifetime::Steady, Lifetime::Gate] {
            for gap in [2.7, 3.5, 5.0] {
                let mut tr = slowed(lifetime, us(1.0));
                tr.update(0, vec![obj(0.2, 0.8)], true);
                let upd = tr.update(us(gap), vec![obj(0.2, 0.8)], true);
                assert_eq!(upd.ended, vec![(TrackKey(1), EndCause::Expired)], "{gap}");
                assert_eq!(upd.matched[0].hits, 1, "{gap}");
            }
        }
        let mut tr = slowed(Lifetime::Gate, us(1.0));
        for n in 0..3 {
            tr.update(us(f64::from(n)), vec![obj(0.2, 0.8)], false);
        }
        assert_eq!(tr.confirmed_at(us(3.0)).len(), 1);
        assert!(tr.confirmed_at(us(5.5)).is_empty());
        let upd = tr.update(us(5.5), vec![obj(0.2, 0.8)], false);
        assert_eq!(upd.ended, vec![(TrackKey(1), EndCause::Lost)]);
    }

    /// At full pace a gate schedule may not look again for seconds. A false box at one of a burst's last looks is gone by
    /// the next one, as ever, and so is anything after lost pictures.
    #[test]
    fn at_full_pace_looks_far_apart_change_no_limit() {
        for lifetime in [Lifetime::Steady, Lifetime::Gate] {
            for gap in [1.6, 2.3, 3.5] {
                let mut tr = slowed(lifetime, us(0.1));
                tr.update(us(0.0), vec![], true);
                tr.update(us(0.1), vec![], false);
                tr.update(us(0.2), vec![obj(0.2, 0.8)], false);
                assert!(!tr.followup_needed(true, us(0.2 + gap)));
                assert_eq!(tr.busy_class(us(0.2 + gap)), None);
                let upd = tr.update(us(0.2 + gap), vec![obj(0.2, 0.8)], false);
                assert_eq!(upd.ended, vec![(TrackKey(1), EndCause::Expired)], "{gap}");
            }
        }
    }

    /// The pace falls from a second to full while someone is being confirmed, or once they are: the next looks, 0.1 s
    /// apart, find the same track. One that has gone ends within three of them.
    #[test]
    fn a_track_outlives_the_pace_returning_to_full() {
        for lifetime in [Lifetime::Steady, Lifetime::Gate] {
            // Looks a second apart before the pace is back, and how many of the last of them missed.
            for (slow, missed) in [(1, 0), (2, 0), (2, 1), (3, 1), (5, 0), (5, 1)] {
                let case = format!("{lifetime:?}, {slow} slow looks, {missed} missed");
                for stays in [true, false] {
                    let mut tr = slowed(lifetime, us(1.0));
                    let there = obj(0.2, 0.8);
                    let mut ended = Vec::new();
                    for n in 0..slow {
                        let t = us(f64::from(n));
                        tr.pixel_motion(t, &[there.rect]);
                        let boxes = if n < slow - missed {
                            vec![there]
                        } else {
                            vec![]
                        };
                        ended.extend(tr.update(t, boxes, false).ended);
                    }
                    // The first look at the full pace comes as late as the old one had it.
                    tr.set_pace(us(0.1));
                    for n in 0..20 {
                        let t = us(f64::from(slow) + 0.1 * f64::from(n));
                        tr.pixel_motion(t, &[there.rect]);
                        let upd = tr.update(t, if stays { vec![there] } else { vec![] }, false);
                        if stays {
                            assert_eq!(upd.matched[0].key, TrackKey(1), "{case}, {n}");
                            assert!(ended.is_empty() && upd.ended.is_empty(), "{case}, {n}");
                        } else if n == 15 {
                            assert_eq!(tr.len(), 0, "{case}");
                        }
                        let _ = upd;
                    }
                }
            }
        }
    }

    /// A full-pace track that has had its looks and is due to end is not kept by a pace that has just become slow.
    #[test]
    fn a_pace_just_slowed_keeps_nothing_that_was_due_to_end() {
        for lifetime in [Lifetime::Steady, Lifetime::Gate] {
            let mut tr = slowed(lifetime, us(0.1));
            for n in 0..10 {
                let boxes = if n == 0 { vec![obj(0.2, 0.8)] } else { vec![] };
                assert!(
                    tr.update(us(0.1 * f64::from(n)), boxes, false)
                        .ended
                        .is_empty()
                );
            }
            tr.set_pace(us(1.0));
            let upd = tr.update(us(1.9), vec![obj(0.2, 0.8)], false);
            assert_eq!(upd.ended, vec![(TrackKey(1), EndCause::Expired)]);
        }
    }

    /// A gate track confirmed at looks a second apart, last seen at 2 s, whose motion goes on until `motion` tenths; the
    /// looks after 2 s find nothing. Whether it is parked once the motion is over.
    fn parks_after(motion: i64) -> bool {
        let mut tr = slowed(Lifetime::Gate, us(1.0));
        let there = obj(0.2, 0.8);
        for tenth in 0..=motion + 10 {
            let t = tenth * 100_000;
            let moving = [there.rect];
            tr.pixel_motion(t, if tenth <= motion { &moving } else { &[] });
            if tenth % 10 == 0 {
                tr.update(t, if tenth <= 20 { vec![there] } else { vec![] }, false);
            }
        }
        let parked = tr
            .tracks
            .iter()
            .any(|tr| matches!(tr.life, TrackLife::Gate { parked: true, .. }));
        // Parked, it is there at the next refresh; not parked, it is not.
        let next = tr.update((motion + 60) * 100_000, vec![there], true);
        assert_eq!(next.matched[0].key == TrackKey(1), parked);
        parked
    }

    /// What stops moving is parked where it was last seen, though the look at the end missed it. What two looks missed
    /// while it still moved has left, and leaves no parked track behind.
    #[test]
    fn a_slowed_gate_track_parks_after_one_miss_and_not_after_two() {
        for motion in [20, 25, 30, 35, 39] {
            assert!(parks_after(motion), "{motion}");
        }
        for motion in [40, 45, 50, 60] {
            assert!(!parks_after(motion), "{motion}");
        }
    }

    /// A confirmed gate track last seen at 10 s, whose motion goes on without it until `motion`; the looks after 10 s, each
    /// at its pace, find nothing. Whether it is parked by the last of them.
    fn parks_missed(looks: &[(f64, f64)], motion: f64) -> bool {
        let mut tr = Tracker::new(Lifetime::Gate, TrackerSettings::default());
        let there = obj(0.2, 0.8);
        let mut pictures = (0..).map(|n| us(9.8) + n * 50_000).peekable();
        let before = [(9.8, looks[0].1), (9.9, looks[0].1), (10.0, looks[0].1)];
        for &(at, pace) in before.iter().chain(looks) {
            // As the camera's step does: the motion of the pictures up to the run's, then the run.
            while let Some(t) = pictures.next_if(|&t| t <= us(at)) {
                let moving = [there.rect];
                tr.pixel_motion(t, if t <= us(motion) { &moving } else { &[] });
            }
            tr.set_pace(us(pace));
            tr.update(us(at), if at <= 10.0 { vec![there] } else { vec![] }, false);
        }
        tr.tracks
            .iter()
            .any(|tr| matches!(tr.life, TrackLife::Gate { parked: true, .. }))
    }

    /// Missed nine times at full pace and once more as the camera is slowed down: it has left, however wide the pace is now.
    #[test]
    fn a_track_missed_at_full_pace_is_not_parked_once_slowed() {
        let mut looks: Vec<(f64, f64)> =
            (1..10).map(|n| (10.0 + 0.1 * f64::from(n), 0.1)).collect();
        looks.extend([(11.0, 1.0), (12.1, 1.0)]);
        assert!(!parks_missed(&looks, 11.1));
    }

    /// A refresh, which the pace doesn't hold back, gives a third look within the time of two: missed by all, it has left.
    #[test]
    fn a_track_missed_three_times_is_not_parked_however_close_the_looks() {
        assert!(!parks_missed(
            &[(10.5, 1.0), (11.5, 1.0), (12.5, 1.0), (13.5, 1.0)],
            11.9
        ));
        // Two misses, only one of them while it moved: it parks.
        assert!(parks_missed(&[(11.0, 1.0), (12.0, 1.0), (13.0, 1.0)], 11.9));
    }

    /// A slowed look before a track was born says nothing of the track: confirmed at full pace, it parks a second after its
    /// motion, as ever.
    #[test]
    fn a_track_confirmed_at_full_pace_parks_by_its_own_motion() {
        for before in [0.1, 1.0] {
            let mut tr = slowed(Lifetime::Gate, us(before));
            let there = obj(0.2, 0.8);
            tr.update(us(10.0), vec![], true);
            tr.set_pace(us(0.1));
            for t in [14.0, 14.5, 15.4] {
                tr.update(us(t), vec![there], false);
            }
            tr.settle(us(15.5));
            let is = matches!(tr.tracks[0].life, TrackLife::Gate { parked: true, .. });
            assert!(is, "a look at a pace of {before} s before it");
        }
    }

    /// Slowed a little, a track may be confirmed only at its fifth look, when the one it was born at is long forgotten: it is
    /// still not taken to have been still since then.
    #[test]
    fn a_track_confirmed_late_on_a_slowed_camera_is_not_parked_at_once() {
        let mut tr = slowed(Lifetime::Gate, us(0.3));
        let there = obj(0.2, 0.8);
        for (t, seen) in [
            (0.0, true),
            (0.3, false),
            (0.6, false),
            (0.9, true),
            (1.2, true),
        ] {
            tr.update(us(t), if seen { vec![there] } else { vec![] }, false);
        }
        assert_eq!(tr.confirmed_at(us(1.2)).len(), 1);
        for (t, is) in [(1.3, false), (2.1, false), (2.2, true)] {
            tr.settle(us(t));
            let parked = matches!(tr.tracks[0].life, TrackLife::Gate { parked: true, .. });
            assert_eq!(parked, is, "{t}");
        }
    }

    /// Pictures lost while the motion went on: the first one after the gap parks nothing last seen long before it.
    #[test]
    fn a_gap_parks_no_track_last_seen_well_before_its_motion_ended() {
        for (next, parked) in [(4.6, true), (4.7, false), (7.0, false)] {
            let mut tr = slowed(Lifetime::Gate, us(1.0));
            for n in 0..3 {
                tr.update(us(f64::from(n)), vec![obj(0.2, 0.8)], false);
            }
            tr.pixel_motion(us(2.8), &[obj(0.2, 0.8).rect]);
            tr.pixel_motion(us(3.5), &[obj(0.2, 0.8).rect]);
            tr.pixel_motion(us(next), &[]);
            assert_eq!(!tr.confirmed_at(us(next)).is_empty(), parked, "{next}");
        }
    }

    #[test]
    fn a_limit_that_is_off_stays_off_on_a_slowed_camera() {
        let mut tr = Tracker::new(
            Lifetime::Gate,
            TrackerSettings {
                tentative_us: 0,
                park_after_us: 0,
                ..TrackerSettings::default()
            },
        );
        tr.set_pace(us(1.0));
        tr.update(0, vec![obj(0.2, 0.8)], false);
        assert!(!tr.followup_needed(true, us(1.0)));
        let upd = tr.update(us(1.0), vec![obj(0.2, 0.8)], false);
        assert_eq!(upd.ended, vec![(TrackKey(1), EndCause::Expired)]);
    }

    #[test]
    fn refresh_spaced_sightings_confirm() {
        let mut tr = Tracker::new(Lifetime::Gate, TrackerSettings::prototype());
        for t in [0.0, 0.75, 1.50] {
            let upd = tr.update(us(t), vec![obj(0.2, 0.9)], false);
            if t == 1.5 {
                assert_eq!(upd.matched.len(), 1);
                assert_eq!(upd.matched[0].hits, 3);
                assert_eq!(tr.confirmed_at(us(t)).len(), 1);
            }
        }
    }

    #[test]
    fn assignment_recovers_match_lost_by_greedy() {
        let mut a = assignment(&[vec![0.9, 0.7], vec![0.8, 0.0]]);
        a.sort();
        assert_eq!(a, vec![(0, 1), (1, 0)]);
    }

    #[test]
    fn occluded_crossing_preserves_ids() {
        let mut tracker = Tracker::new(Lifetime::Gate, TrackerSettings::prototype());
        for i in 0..14 {
            let x1 = 0.1 + i as f32 * 0.035;
            let x2 = 0.66 - i as f32 * 0.035;
            let mut b = vec![obj(x1, 0.8), obj(x2, 0.8)];
            if i == 7 || i == 8 {
                b.remove(0);
            } else if i % 2 == 1 {
                b.reverse();
            }
            let t = us(f64::from(i) / 10.0);
            let upd = tracker.update(t, b, false);
            if i < 2 {
                assert!(tracker.confirmed_at(t).is_empty());
            } else if i == 7 || i == 8 {
                assert_eq!(upd.matched.len(), 1);
                assert_eq!(upd.matched[0].key, TrackKey(2));
                assert!(upd.matched[0].hits >= 3);
            } else {
                assert_eq!(upd.matched.len(), 2);
                assert_eq!(upd.matched[0].key, TrackKey(1));
                assert_eq!(upd.matched[0].detection.rect.x, x1);
                assert_eq!(upd.matched[1].key, TrackKey(2));
                assert_eq!(upd.matched[1].detection.rect.x, x2);
            }
        }
    }

    #[test]
    fn established_tracks_win_and_weak_boxes_cannot_sustain_tentative() {
        for score in [0.2, 0.9] {
            let mut tr = Tracker::new(Lifetime::Gate, TrackerSettings::prototype());
            for t in [0.0, 0.1, 0.2] {
                tr.update(us(t), vec![obj(0.1, 0.9)], false);
            }
            tr.update(us(0.3), vec![obj(0.1, 0.9), obj(0.17, 0.9)], false);
            let upd = tr.update(us(0.4), vec![obj(0.17, score)], false);
            let confirmed_key = upd.matched.iter().find(|m| m.hits >= 3).map(|m| m.key);
            assert_eq!(
                confirmed_key,
                if score < 0.35 {
                    Some(TrackKey(1))
                } else {
                    None
                }
            );
        }
        let mut tr = Tracker::new(Lifetime::Gate, TrackerSettings::prototype());
        tr.update(us(0.0), vec![obj(0.1, 0.9)], false);
        tr.update(us(0.8), vec![obj(0.1, 0.2)], false);
        assert_eq!(tr.tracks[0].last_seen_us, us(0.0));
    }

    #[test]
    fn overlapping_vehicle_queries_keep_best() {
        let a = Detection {
            class: VEHICLE,
            ..obj(0.3, 0.65)
        };
        let b = Detection {
            class: VEHICLE,
            ..obj(0.305, 0.8)
        };
        let mut boxes = vec![a, b];
        suppress_duplicates(&mut boxes, &TrackerSettings::prototype());
        assert_eq!(boxes.len(), 1);
        assert_eq!(boxes[0].class, VEHICLE);
        assert_eq!(boxes[0].confidence, 0.8);
        assert_eq!(boxes[0].rect, b.rect);
    }

    #[test]
    fn one_vehicle_query_cannot_confirm_two_tracks() {
        let mut tr = Tracker::new(Lifetime::Gate, TrackerSettings::prototype());
        for i in 0..6 {
            let b = vec![
                Detection {
                    class: VEHICLE,
                    ..obj(0.3, 0.8)
                },
                Detection {
                    class: VEHICLE,
                    ..obj(0.3, if i % 2 == 0 { 0.7 } else { 0.9 })
                },
            ];
            let upd = tr.update(us(f64::from(i) / 10.0), b, false);
            if i >= 2 {
                assert_eq!(upd.matched.len(), 1);
                assert_eq!(upd.matched[0].key, TrackKey(1));
                assert!(upd.matched[0].hits >= 3);
            }
        }
    }

    #[test]
    fn floors_confirmation_class_and_time() {
        let mut tr = Tracker::new(Lifetime::Gate, TrackerSettings::prototype());
        for i in 0..3 {
            let t = us(f64::from(i) / 10.0);
            let upd = tr.update(
                t,
                vec![Detection {
                    class: VEHICLE,
                    ..obj(0.2, 0.8)
                }],
                false,
            );
            assert_eq!(tr.confirmed_at(t).len(), usize::from(i == 2));
            assert_eq!(upd.matched.len(), 1);
        }
        let upd = tr.update(us(0.3), vec![obj(0.2, 0.14)], false);
        assert!(upd.matched.is_empty());
        let upd = tr.update(
            us(0.4),
            vec![Detection {
                class: VEHICLE,
                ..obj(0.2, 0.2)
            }],
            false,
        );
        assert_eq!(upd.matched.len(), 1);
        assert_eq!(upd.matched[0].detection.class, VEHICLE);
        assert_eq!(upd.matched[0].key, TrackKey(1));
        let upd = tr.update(us(0.1), vec![obj(0.2, 0.9)], false);
        assert_eq!(upd.ended, vec![(TrackKey(1), EndCause::Reset)]);
        assert!(upd.matched.iter().all(|m| m.hits < 3));
        assert!(confirmed_box(&tr, TrackKey(1), us(0.3)).is_none());
        assert!(confirmed_box(&tr, TrackKey(1), us(0.8)).is_none());
        tr.update(us(0.2), vec![obj(0.2, 0.9)], false);
        tr.update(us(0.3), vec![obj(0.2, 0.9)], false);
        let bb = confirmed_box(&tr, TrackKey(2), us(0.8)).unwrap();
        assert!(bb.right() > bb.x && bb.bottom() > bb.y);
    }

    #[test]
    fn exact_busy_deadlines_share_the_grid_tolerance() {
        let mut tentative = Tracker::new(Lifetime::Steady, TrackerSettings::prototype());
        tentative.update(us(5.0), vec![box_at(0.1, PERSON)], false);
        assert_eq!(tentative.busy_class(us(6.49)), Some(PERSON));
        assert_eq!(tentative.busy_class(us(6.5) - 1), None);

        let mut confirmed = Tracker::new(Lifetime::Steady, TrackerSettings::prototype());
        for t in [5.0, 5.1, 5.2] {
            confirmed.update(us(t), vec![box_at(0.1, PERSON)], false);
        }
        assert_eq!(confirmed.busy_class(us(6.19)), Some(PERSON));
        assert_eq!(confirmed.busy_class(us(6.2) - 1), None);
    }

    // --- Acceptance ---

    #[test]
    fn tentative_hits_are_reported_with_their_count() {
        let mut tr = Tracker::new(Lifetime::Steady, TrackerSettings::default());
        let mut key = None;
        for (idx, t) in [0.0, 0.1, 0.2].into_iter().enumerate() {
            let upd = tr.update(us(t), vec![obj(0.2, 0.8)], false);
            assert_eq!(upd.matched.len(), 1);
            assert_eq!(upd.matched[0].hits, (idx as u32) + 1);
            assert!(upd.matched[0].strong);
            if let Some(k) = key {
                assert_eq!(upd.matched[0].key, k);
            } else {
                key = Some(upd.matched[0].key);
            }
        }
    }

    #[test]
    fn duplicates_same_parent_drop_lower() {
        let mut tr = Tracker::new(Lifetime::Steady, TrackerSettings::default());
        let a = Detection {
            rect: Rect::new(0.1, 0.1, 0.2, 0.4).unwrap(),
            confidence: 0.9,
            class: PERSON,
        };
        let b = Detection {
            rect: Rect::new(0.11, 0.1, 0.2, 0.4).unwrap(),
            confidence: 0.6,
            class: PERSON,
        };
        let upd = tr.update(us(0.0), vec![a, b], false);
        assert_eq!(upd.matched.len(), 1);
        assert_eq!(upd.matched[0].detection.confidence, 0.9);
    }

    #[test]
    fn duplicates_contained_drop_lower() {
        let mut tr = Tracker::new(Lifetime::Steady, TrackerSettings::default());
        let big = Detection {
            rect: Rect::new(0.1, 0.1, 0.3, 0.6).unwrap(),
            confidence: 0.8,
            class: PERSON,
        };
        let small = Detection {
            rect: Rect::new(0.15, 0.15, 0.1, 0.2).unwrap(),
            confidence: 0.5,
            class: PERSON,
        };
        let upd = tr.update(us(0.0), vec![big, small], false);
        assert_eq!(upd.matched.len(), 1);
        assert_eq!(upd.matched[0].detection.confidence, 0.8);
    }

    #[test]
    fn different_parents_are_not_duplicates() {
        let mut tr = Tracker::new(Lifetime::Steady, TrackerSettings::default());
        let person = Detection {
            rect: Rect::new(0.1, 0.1, 0.2, 0.4).unwrap(),
            confidence: 0.9,
            class: PERSON,
        };
        let vehicle = Detection {
            rect: Rect::new(0.105, 0.1, 0.2, 0.4).unwrap(),
            confidence: 0.8,
            class: VEHICLE,
        };
        assert!((person.rect.iou(vehicle.rect) - 0.95).abs() < 0.01);
        let upd = tr.update(us(0.0), vec![person, vehicle], false);
        assert_eq!(upd.matched.len(), 2);
        assert_ne!(upd.matched[0].key, upd.matched[1].key);
    }

    #[test]
    fn species_flip_keeps_the_track() {
        let mut tr = Tracker::new(Lifetime::Steady, TrackerSettings::default());
        let rect = Rect::new(0.2, 0.2, 0.15, 0.2).unwrap();
        let mut first_key = None;
        for (i, class) in [302, 303, 301].into_iter().enumerate() {
            let det = Detection {
                rect,
                confidence: 0.8,
                class,
            };
            let upd = tr.update(us(f64::from(i as u32) / 10.0), vec![det], false);
            assert_eq!(upd.matched.len(), 1);
            assert_eq!(upd.matched[0].hits, (i as u32) + 1);
            if let Some(k) = first_key {
                assert_eq!(upd.matched[0].key, k);
            } else {
                first_key = Some(upd.matched[0].key);
            }
        }
    }

    /// The same for kinds of vehicle: a detector that calls one van a car, a truck and a bus in turn has one track, and
    /// the car and truck boxes it gives at one run for the same vehicle are one box, the more confident one.
    #[test]
    fn a_vehicle_kind_flip_keeps_the_track() {
        let mut tr = Tracker::new(Lifetime::Steady, TrackerSettings::default());
        let at = |x: f32, confidence, class| Detection {
            rect: Rect::new(x, 0.2, 0.15, 0.2).unwrap(),
            confidence,
            class,
        };
        for (i, class) in [201, 205, 201, 204, 205].into_iter().enumerate() {
            let x = 0.2 + 0.01 * i as f32;
            let other = if class == 201 { 205 } else { 201 };
            let dets = vec![at(x, 0.4, other), at(x + 0.002, 0.8, class)];
            let upd = tr.update(us(i as f64 / 10.0), dets, false);
            assert_eq!(upd.matched.len(), 1);
            assert_eq!(upd.matched[0].key, TrackKey(1));
            assert_eq!(upd.matched[0].detection.class, class);
        }
    }

    #[test]
    fn reset_on_backwards_time_ends_everything() {
        let mut tr = Tracker::new(Lifetime::Steady, TrackerSettings::default());
        let det = obj(0.2, 0.8);
        let mut old_key = None;
        for t in [0.0, 0.1, 0.2] {
            let upd = tr.update(us(t), vec![det], false);
            old_key = Some(upd.matched[0].key);
        }
        let old_key = old_key.unwrap();
        let upd = tr.update(us(0.1), vec![det], false);
        assert_eq!(upd.ended, vec![(old_key, EndCause::Reset)]);
        assert_eq!(upd.matched.len(), 1);
        assert_ne!(upd.matched[0].key, old_key);
        assert_eq!(upd.matched[0].hits, 1);
    }

    #[test]
    fn forward_gap_keeps_tracks() {
        let mut tr = Tracker::new(Lifetime::Gate, TrackerSettings::default());
        let det = obj(0.2, 0.9);
        let mut key = None;
        for t in [0.0, 0.1, 0.2] {
            let upd = tr.update(us(t), vec![det], false);
            key = Some(upd.matched[0].key);
        }
        let key = key.unwrap();
        tr.settle(us(1.2));
        let upd = tr.update(us(6.2), vec![det], true);
        assert_eq!(upd.matched.len(), 1);
        assert_eq!(upd.matched[0].key, key);
        assert!(upd.ended.is_empty());
    }

    #[test]
    fn same_time_run_is_ignored() {
        let mut tr = Tracker::new(Lifetime::Steady, TrackerSettings::default());
        let first = tr.update(us(1.0), vec![obj(0.1, 0.9)], false);
        assert_eq!(first.matched.len(), 1);
        assert_eq!(tr.len(), 1);

        let second = tr.update(us(1.0), vec![obj(0.6, 0.9)], false);
        assert_eq!(
            second,
            TrackerUpdate {
                at_us: us(1.0),
                matched: vec![],
                ended: vec![],
            }
        );
        assert_eq!(tr.len(), 1);
    }

    #[test]
    fn weak_box_never_starts_a_track() {
        let mut tr = Tracker::new(Lifetime::Steady, TrackerSettings::default());
        for i in 0..10 {
            let upd = tr.update(us(f64::from(i) / 10.0), vec![obj(0.2, 0.3)], false);
            assert!(upd.matched.is_empty());
            assert_eq!(tr.len(), 0);
        }
    }

    #[test]
    fn expired_tentative_ends_with_cause() {
        let mut tr = Tracker::new(Lifetime::Steady, TrackerSettings::default());
        let first = tr.update(us(0.0), vec![obj(0.2, 0.9)], false);
        let key = first.matched[0].key;
        tr.update(us(0.1), vec![obj(0.2, 0.9)], false);

        let mut ended_at = None;
        for i in 2..=17 {
            let t = us(f64::from(i) / 10.0);
            let upd = tr.update(t, vec![], false);
            if !upd.ended.is_empty() {
                assert_eq!(upd.ended, vec![(key, EndCause::Expired)]);
                assert!(ended_at.is_none());
                ended_at = Some(t);
            }
        }
        assert_eq!(ended_at, Some(us(1.6)));
    }

    #[test]
    fn gate_tentative_aged_out_is_expired() {
        let mut tr = Tracker::new(Lifetime::Gate, TrackerSettings::default());
        let first = tr.update(us(0.0), vec![obj(0.2, 0.9)], false);
        let key = first.matched[0].key;
        tr.update(us(0.1), vec![obj(0.2, 0.9)], false);
        let upd = tr.update(us(1.2), vec![], false);
        assert_eq!(upd.ended, vec![(key, EndCause::Expired)]);
        assert_eq!(tr.len(), 0);
    }

    // --- Additional invariant and edge-case tests ---

    #[test]
    fn reset_returns_ordered_keys_and_never_reuses_them() {
        let mut tr = Tracker::new(Lifetime::Steady, TrackerSettings::default());
        let upd = tr.update(us(1.0), vec![obj(0.1, 0.9), obj(0.6, 0.9)], false);
        assert_eq!(upd.matched.len(), 2);
        let k1 = upd.matched[0].key;
        let k2 = upd.matched[1].key;
        assert!(k1 < k2);

        let ended = tr.reset();
        assert_eq!(ended, vec![k1, k2]);
        assert_eq!(tr.len(), 0);
        assert!(tr.reset().is_empty());

        // After reset, an earlier timestamp starts fresh without emitting Reset again,
        // and issues a strictly newer key.
        let fresh = tr.update(us(0.5), vec![obj(0.1, 0.9)], false);
        assert!(fresh.ended.is_empty());
        assert_eq!(fresh.matched.len(), 1);
        assert!(fresh.matched[0].key > k2);
    }

    #[test]
    fn busy_class_picks_lowest_key_and_is_none_for_gate() {
        let mut gate = Tracker::new(Lifetime::Gate, TrackerSettings::default());
        gate.update(us(0.0), vec![box_at(0.1, PERSON)], false);
        assert_eq!(gate.busy_class(us(0.0)), None);

        let mut steady = Tracker::new(Lifetime::Steady, TrackerSettings::default());
        // Track 1 (PERSON) confirms at 0.2 s (boosted until 1.2 s).
        for t in [0.0, 0.1, 0.2] {
            steady.update(us(t), vec![box_at(0.1, PERSON)], false);
        }
        // Track 2 (VEHICLE) starts at 0.5 s (tentative until 2.0 s).
        steady.update(
            us(0.5),
            vec![box_at(0.1, PERSON), box_at(0.6, VEHICLE)],
            false,
        );
        // At 0.6 s both are busy -> lowest key (Track 1, PERSON) wins.
        assert_eq!(steady.busy_class(us(0.6)), Some(PERSON));
        // At 1.3 s Track 1 is stationary and unboosted, while Track 2 is still tentative -> VEHICLE.
        assert_eq!(steady.busy_class(us(1.3)), Some(VEHICLE));
    }

    #[test]
    fn species_flip_reports_each_runs_own_class() {
        let mut tr = Tracker::new(Lifetime::Steady, TrackerSettings::default());
        let rect = Rect::new(0.2, 0.2, 0.15, 0.2).unwrap();
        let u1 = tr.update(
            us(0.0),
            vec![Detection {
                rect,
                confidence: 0.8,
                class: 302,
            }],
            false,
        );
        let u2 = tr.update(
            us(0.1),
            vec![Detection {
                rect,
                confidence: 0.8,
                class: 303,
            }],
            false,
        );
        assert_eq!(u1.matched.len(), 1);
        assert_eq!(u2.matched.len(), 1);
        assert_eq!(u1.matched[0].key, u2.matched[0].key);
        assert_eq!(u1.matched[0].detection.class, 302);
        assert_eq!(u2.matched[0].detection.class, 303);
        assert_eq!(tr.busy_class(us(0.1)), Some(302));
    }

    #[test]
    fn contained_duplicate_rule_is_one_sided_and_ties_keep_earlier() {
        // Higher-confidence small box inside lower-confidence big box: big is NOT 90% inside small,
        // so both survive.
        let mut tr = Tracker::new(Lifetime::Steady, TrackerSettings::default());
        let small_hi = Detection {
            rect: Rect::new(0.15, 0.15, 0.1, 0.2).unwrap(),
            confidence: 0.9,
            class: PERSON,
        };
        let big_lo = Detection {
            rect: Rect::new(0.1, 0.1, 0.3, 0.6).unwrap(),
            confidence: 0.6,
            class: PERSON,
        };
        let upd = tr.update(us(0.0), vec![big_lo, small_hi], false);
        assert_eq!(upd.matched.len(), 2);

        // Equal-confidence same-parent duplicates: earlier input detection wins.
        let mut tr2 = Tracker::new(Lifetime::Steady, TrackerSettings::default());
        let first = Detection {
            rect: Rect::new(0.1, 0.1, 0.2, 0.4).unwrap(),
            confidence: 0.8,
            class: PERSON,
        };
        let second = Detection {
            rect: Rect::new(0.11, 0.1, 0.2, 0.4).unwrap(),
            confidence: 0.8,
            class: PERSON,
        };
        let upd2 = tr2.update(us(0.0), vec![first, second], false);
        assert_eq!(upd2.matched.len(), 1);
        assert_eq!(upd2.matched[0].detection.rect, first.rect);
    }

    #[test]
    fn established_bonus_breaks_exact_iou_ties_in_favour_of_confirmed_track() {
        let mut tr = Tracker::new(Lifetime::Steady, TrackerSettings::default());
        // Track 1 confirmed at x = 0.2.
        for t in [0.0, 0.1, 0.2] {
            tr.update(us(t), vec![obj(0.2, 0.9)], false);
        }
        // Track 2 born at x = 0.36 (disjoint from Track 1 at 0.2..0.35).
        tr.update(us(0.3), vec![obj(0.2, 0.9), obj(0.36, 0.9)], false);
        // Box at x = 0.28 has identical IoU with 0.2..0.35 (overlap 0.07) and 0.36..0.51 (overlap 0.07).
        let upd = tr.update(us(0.4), vec![obj(0.28, 0.9)], false);
        assert_eq!(upd.matched.len(), 1);
        assert_eq!(upd.matched[0].key, TrackKey(1));
    }

    #[test]
    fn invalid_detections_and_regions_are_ignored() {
        let mut tr = Tracker::new(Lifetime::Gate, TrackerSettings::default());
        let bad = vec![
            Detection {
                rect: Rect {
                    x: f32::NAN,
                    y: 0.1,
                    w: 0.2,
                    h: 0.2,
                },
                confidence: 0.9,
                class: PERSON,
            },
            Detection {
                rect: Rect {
                    x: 0.1,
                    y: 0.1,
                    w: 0.0,
                    h: 0.2,
                },
                confidence: 0.9,
                class: PERSON,
            },
            Detection {
                rect: Rect {
                    x: 0.1,
                    y: 0.1,
                    w: -0.1,
                    h: 0.2,
                },
                confidence: 0.9,
                class: PERSON,
            },
            Detection {
                rect: Rect::new(0.1, 0.1, 0.2, 0.2).unwrap(),
                confidence: f32::NAN,
                class: PERSON,
            },
            Detection {
                rect: Rect::new(0.1, 0.1, 0.2, 0.2).unwrap(),
                confidence: f32::INFINITY,
                class: PERSON,
            },
        ];
        let upd = tr.update(us(0.0), bad, false);
        assert!(upd.matched.is_empty());
        assert_eq!(tr.len(), 0);

        // Confirm one track, park it, then send invalid motion regions — must stay parked.
        for t in [0.1, 0.2, 0.3] {
            tr.update(us(t), vec![obj(0.2, 0.9)], false);
        }
        tr.settle(us(1.3));
        tr.pixel_motion(
            us(2.0),
            &[
                Rect {
                    x: f32::NAN,
                    y: 0.2,
                    w: 0.2,
                    h: 0.2,
                },
                Rect {
                    x: 0.2,
                    y: 0.2,
                    w: 0.0,
                    h: 0.2,
                },
            ],
        );
        let TrackLife::Gate { parked, .. } = tr.tracks[0].life else {
            panic!("gate track expected");
        };
        assert!(parked);
    }

    #[test]
    fn extreme_timestamps_and_degenerate_settings_do_not_overflow_or_panic() {
        // Extreme i64 timestamps and huge forward jump in steady mode.
        let mut tr = Tracker::new(Lifetime::Steady, TrackerSettings::default());
        tr.update(i64::MIN + 100, vec![obj(0.2, 0.9)], false);
        tr.update(i64::MIN + 200_000, vec![obj(0.2, 0.9)], false);
        tr.update(i64::MIN + 400_000, vec![obj(0.2, 0.9)], false);
        let upd = tr.update(i64::MAX - 100, vec![obj(0.2, 0.9)], false);
        assert_eq!(upd.matched.len(), 1);
        let confirmed = tr.confirmed_at(i64::MAX);
        assert_eq!(confirmed.len(), 1);
        assert!(confirmed[0].1.x.is_finite() && confirmed[0].1.w > 0.0);

        // Degenerate settings: confirm_hits = 1, negative/NaN bonus and boost_move, 0 misses.
        let weird = TrackerSettings {
            established_bonus: f32::NAN,
            boost_move: -1.0,
            confirm_hits: 1,
            steady_misses: 0,
            gate_misses: 0,
            ..TrackerSettings::default()
        };
        let mut tr2 = Tracker::new(Lifetime::Steady, weird);
        let u = tr2.update(us(1.0), vec![obj(0.2, 0.9)], false);
        // Matched on this run -> must NOT also end on this run.
        assert_eq!(u.matched.len(), 1);
        assert!(u.ended.is_empty());
        assert_eq!(tr2.busy_class(us(1.5)), Some(PERSON));
    }

    #[test]
    fn ended_is_ordered_when_pre_and_post_association_removals_mix() {
        // Track 1 (confirmed) ends post-association after 3 misses + 1 s;
        // Track 2 (tentative) ends pre-association after 1.5 s.
        // Both end on the same run; ended must be ordered [TrackKey(1), TrackKey(2)].
        let mut tr = Tracker::new(Lifetime::Steady, TrackerSettings::default());
        for t in [0.0, 0.1, 0.2] {
            tr.update(us(t), vec![obj(0.1, 0.9)], false);
        }
        // Track 2 born at 0.3 s; Track 1 kept alive at 0.3..0.8 s.
        tr.update(us(0.3), vec![obj(0.1, 0.9), obj(0.6, 0.9)], false);
        tr.update(us(0.8), vec![obj(0.1, 0.9)], false);
        // Two misses for Track 1 at 1.0 and 1.2 s (Track 2 born at 0.3 expires after 1.8 s).
        tr.update(us(1.0), vec![], false);
        tr.update(us(1.2), vec![], false);
        // At 1.9 s: Track 2 (born 0.3, age 1.6 > 1.5) ends pre-association (Expired),
        // and Track 1 (last_seen 0.8, age 1.1 >= 1.0, misses 3 >= 3) ends post-association (Lost).
        let upd = tr.update(us(1.9), vec![], false);
        assert_eq!(
            upd.ended,
            vec![
                (TrackKey(1), EndCause::Lost),
                (TrackKey(2), EndCause::Expired)
            ]
        );
    }

    #[test]
    fn followup_in_burst_needs_a_recent_sighting_on_both_lifetimes() {
        for lifetime in [Lifetime::Steady, Lifetime::Gate] {
            let mut tr = Tracker::new(lifetime, TrackerSettings::default());
            tr.update(0, vec![obj(0.2, 0.9)], false);
            assert!(tr.followup_needed(true, 1_000_001));
            assert!(!tr.followup_needed(true, 1_000_002));
            assert!(!tr.followup_needed(true, 1_200_000));
        }
    }

    #[test]
    fn movement_window_does_not_follow_boost_us() {
        let settings = TrackerSettings {
            boost_us: 3_000_000,
            ..TrackerSettings::default()
        };
        let mut tr = Tracker::new(Lifetime::Steady, settings);
        // Box is 0.2 x 0.2; with the fixed 16/9 aspect, the shorter aspect-scaled side is the
        // height (0.2 / (16/9) = 0.1125). Drifting vertically by 0.004 per 100 ms moves 0.02 of
        // that shorter side per run: 0.20 over 1 s (< 0.25) and 0.30 over 1.5 s (> 0.25).
        // With the movement lookback window tied to boost_us (3 s), the run at 4.5 s would still
        // see older centres > 0.25 away and busy_class(4.5 s) would answer Some(PERSON).
        for i in 0..=50 {
            let t = us(f64::from(i) / 10.0);
            let det = Detection {
                rect: Rect::new(0.2, 0.05 + 0.004 * i as f32, 0.2, 0.2).unwrap(),
                confidence: 0.9,
                class: PERSON,
            };
            let upd = tr.update(t, vec![det], false);
            assert_eq!(upd.matched.len(), 1);
            assert_eq!(upd.matched[0].key, TrackKey(1));
            if i == 45 {
                assert_eq!(tr.busy_class(t), None);
            }
        }
    }

    // --- Still gate, still hold, waiting and release ---

    /// A steady tracker with a parked vehicle, key 1, seen every half second from 0 to 3 s at x = 0.3.
    fn parked() -> Tracker {
        let mut tr = Tracker::new(Lifetime::Steady, TrackerSettings::default());
        for i in 0..7 {
            tr.update(us(f64::from(i) * 0.5), vec![box_at(0.3, VEHICLE)], false);
        }
        assert!(confirmed_box(&tr, TrackKey(1), us(3.0)).is_some());
        tr
    }

    fn still_mark() -> [(TrackKey, Rect); 1] {
        [(TrackKey(1), box_at(0.3, VEHICLE).rect)]
    }

    #[test]
    fn a_still_track_refuses_a_passing_box_its_prediction_would_take_and_takes_its_own() {
        // A box 0.06 to the right overlaps the parked box by 0.25: over min_iou, so an unmarked track takes it.
        let mut tr = parked();
        let upd = tr.update(us(4.0), vec![box_at(0.36, VEHICLE)], false);
        assert_eq!(upd.matched.len(), 1);
        assert_eq!(upd.matched[0].key, TrackKey(1));

        // Marked still, the track asks 0.5 of its still box, so the passing box starts a track of its own.
        let mut tr = parked();
        tr.mark_still(&still_mark());
        let upd = tr.update(us(4.0), vec![box_at(0.36, VEHICLE)], false);
        assert_eq!(upd.matched.len(), 1);
        assert_eq!(upd.matched[0].key, TrackKey(2));
        assert_eq!(upd.matched[0].hits, 1);
        // Its own box, a little off, it takes.
        let upd = tr.update(us(5.0), vec![box_at(0.31, VEHICLE)], false);
        assert!(upd.matched.iter().any(|m| m.key == TrackKey(1)), "{upd:?}");

        // With still_iou off the mark gates nothing.
        let mut tr = Tracker::new(
            Lifetime::Steady,
            TrackerSettings {
                still_iou: 0.0,
                ..TrackerSettings::default()
            },
        );
        for i in 0..7 {
            tr.update(us(f64::from(i) * 0.5), vec![box_at(0.3, VEHICLE)], false);
        }
        tr.mark_still(&still_mark());
        let upd = tr.update(us(4.0), vec![box_at(0.36, VEHICLE)], false);
        assert_eq!(upd.matched[0].key, TrackKey(1));
    }

    #[test]
    fn a_still_track_is_held_for_still_lost_us_and_waits_once_past_the_ordinary_rule() {
        // Unmarked, the track ends on the ordinary rule: three misses and a second, at 6 s.
        let mut tr = parked();
        let mut ended_at = None;
        for t in 4..20 {
            let upd = tr.update(us(f64::from(t)), vec![], false);
            if upd.ended.contains(&(TrackKey(1), EndCause::Lost)) {
                ended_at = Some(t);
                break;
            }
        }
        assert_eq!(ended_at, Some(6));

        // Marked still, it is held to 10 s after its last match (3 s) and ends, lost, at the 13 s run.
        let mut tr = parked();
        tr.mark_still(&still_mark());
        let mut ended_at = None;
        for t in 4..20 {
            let at_us = us(f64::from(t));
            let upd = tr.update(at_us, vec![], false);
            if upd.ended.contains(&(TrackKey(1), EndCause::Lost)) {
                ended_at = Some(t);
                break;
            }
            assert!(confirmed_box(&tr, TrackKey(1), at_us).is_some(), "{t}");
            // It waits from the run where the ordinary rule would have ended it.
            let waiting = tr.waiting(at_us);
            assert_eq!(waiting.is_empty(), t < 6, "{t}: {waiting:?}");
        }
        assert_eq!(ended_at, Some(13));
    }

    #[test]
    fn a_released_track_goes_without_an_end_and_its_key_is_not_reused() {
        let mut tr = parked();
        tr.mark_still(&still_mark());
        for t in 4..8 {
            tr.update(us(f64::from(t)), vec![], false);
        }
        assert_eq!(tr.waiting(us(8.0)), vec![TrackKey(1)]);
        tr.release(&[TrackKey(1), TrackKey(9)]);
        assert!(tr.waiting(us(8.0)).is_empty());
        let upd = tr.update(us(8.0), vec![box_at(0.3, VEHICLE)], false);
        assert!(upd.ended.is_empty());
        assert_eq!(upd.matched[0].key, TrackKey(2));
    }

    #[test]
    fn marks_are_ignored_for_unconfirmed_tracks_and_on_the_gate_lifetime() {
        // A tentative track takes no mark: the passing box still matches it.
        let mut tr = Tracker::new(Lifetime::Steady, TrackerSettings::default());
        tr.update(0, vec![box_at(0.3, VEHICLE)], false);
        tr.mark_still(&still_mark());
        let upd = tr.update(us(0.5), vec![box_at(0.36, VEHICLE)], false);
        assert_eq!(upd.matched[0].key, TrackKey(1));

        // A confirmed gate track takes none either: nothing gated, nothing waiting.
        let mut tr = Tracker::new(Lifetime::Gate, TrackerSettings::default());
        for t in [0.0, 0.75, 1.5] {
            tr.update(us(t), vec![box_at(0.3, VEHICLE)], false);
        }
        assert_eq!(tr.confirmed_at(us(1.5)).len(), 1);
        tr.mark_still(&still_mark());
        assert!(tr.waiting(us(30.0)).is_empty());
        let upd = tr.update(us(2.25), vec![box_at(0.36, VEHICLE)], false);
        assert_eq!(upd.matched[0].key, TrackKey(1));
    }

    #[test]
    fn places_say_where_each_track_is_expected_confirmed_or_not_still_or_not() {
        let mut tr = parked();
        assert!(
            Tracker::new(Lifetime::Steady, TrackerSettings::default())
                .places(0)
                .is_empty()
        );
        let still = box_at(0.2, VEHICLE).rect;
        tr.mark_still(&[(TrackKey(1), still)]);
        let at = us(10.0);
        tr.update(at, vec![box_at(0.8, PERSON)], false);
        let places = tr.places(at);
        assert_eq!(places.len(), 2);
        assert_eq!(
            places[0],
            Place {
                key: TrackKey(1),
                rect: still,
                class: VEHICLE,
                confirmed: true,
                still: true,
                unseen_us: places[0].unseen_us,
            }
        );
        let person = places[1];
        assert_eq!((person.key, person.class), (TrackKey(2), PERSON));
        assert!(places[0].unseen_us > 0);
        assert_eq!(person.unseen_us, 0);
        assert!(!person.confirmed && !person.still);
        assert!(person.rect.iou(box_at(0.8, PERSON).rect) > 0.99);
    }

    #[test]
    fn the_still_gate_takes_a_box_over_the_still_box_or_over_the_last_box() {
        // The still box (0.2) is not the last box (0.3): one parked car's extent and its latest box.
        let marked = || {
            let mut tr = parked();
            tr.mark_still(&[(TrackKey(1), box_at(0.2, VEHICLE).rect)]);
            tr
        };
        let key_of = |tr: &mut Tracker, x: f32| {
            tr.update(us(4.0), vec![box_at(x, VEHICLE)], false).matched[0].key
        };
        // Over the still box only: taken.
        assert_eq!(key_of(&mut marked(), 0.21), TrackKey(1));
        // Over the last box only: taken.
        assert_eq!(key_of(&mut marked(), 0.31), TrackKey(1));
        // Over neither at 0.5 (0.33 each), though over the prediction at 0.15: refused.
        assert_eq!(key_of(&mut marked(), 0.25), TrackKey(2));
        assert_eq!(key_of(&mut parked(), 0.25), TrackKey(1));
    }

    /// A car followed for 2 s at ten looks a second and marked known, its left edge at `x(seconds)`: how far apart its next
    /// looks may be. `last` changes its box at the last look, or takes it away; `other` is another car's.
    fn apart(
        x: impl Fn(f32) -> f32,
        last: impl Fn(Detection) -> Option<Detection>,
        other: Option<Detection>,
    ) -> Us {
        let mut tr = Tracker::new(Lifetime::Steady, TrackerSettings::default());
        for n in 0..=20 {
            let car = box_at(x(n as f32 / 10.0), VEHICLE);
            let car = if n == 20 { last(car) } else { Some(car) };
            tr.update(n * 100_000, car.into_iter().chain(other).collect(), false);
            let keys: Vec<TrackKey> = tr.tracks.iter().map(|t| t.key).collect();
            if n < 3 {
                assert_eq!(tr.look_every(n * 100_000), EVERY_LOOK_US, "unconfirmed");
                continue;
            }
            tr.mark_known(&keys);
        }
        tr.look_every(us(2.0))
    }

    /// The boxes are 0.1 of the picture wide.
    #[test]
    fn a_known_track_asks_for_looks_by_how_fast_it_crosses_its_own_size() {
        let same = |speed: f32| apart(move |t| 0.1 + speed * t, Some, None);
        assert_eq!(same(0.05), 300_000);
        assert_eq!(same(0.13), 200_000);
        assert_eq!(same(0.3), 100_000);
        // One that comes nearer moves its edges, not its middle.
        let mut tr = Tracker::new(Lifetime::Steady, TrackerSettings::default());
        for n in 0..=20 {
            let w = 0.05 * (0.1 * n as f32).exp();
            let rect = Rect::new(0.4 - w / 2.0, 0.4 - w / 2.0, w, w).unwrap();
            tr.update(
                n * 100_000,
                vec![Detection {
                    rect,
                    ..box_at(0.0, VEHICLE)
                }],
                false,
            );
            tr.mark_known(&[TrackKey(1)]);
        }
        assert!(tr.look_every(us(2.0)) < KNOWN_LOOK_US);
    }

    #[test]
    fn a_known_track_missed_unsure_or_elsewhere_asks_for_every_look() {
        let slow = |t: f32| 0.1 + 0.05 * t;
        assert_eq!(apart(slow, |_| None, None), EVERY_LOOK_US);
        let faint = |d| {
            Some(Detection {
                confidence: 0.45,
                ..d
            })
        };
        assert_eq!(apart(slow, faint, None), EVERY_LOOK_US);
        // Half of it, as when it goes behind something.
        let half = |d: Detection| {
            let rect = Rect::new(d.rect.x, d.rect.y, d.rect.w * 0.45, d.rect.h).unwrap();
            Some(Detection { rect, ..d })
        };
        assert_eq!(apart(slow, half, None), EVERY_LOOK_US);
    }

    #[test]
    fn two_known_tracks_about_to_cross_ask_for_every_look() {
        let slow = |t: f32| 0.1 + 0.05 * t;
        // It ends at 0.2 to 0.3, and goes on by 0.015 until the look after.
        assert_eq!(apart(slow, Some, Some(box_at(0.4, VEHICLE))), KNOWN_LOOK_US);
        assert_eq!(
            apart(slow, Some, Some(box_at(0.31, VEHICLE))),
            EVERY_LOOK_US
        );
        assert_eq!(apart(slow, Some, Some(box_at(0.31, PERSON))), KNOWN_LOOK_US);
    }
}
