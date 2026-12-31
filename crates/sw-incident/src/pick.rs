//! Best-snapshot scoring, snapshot request throttling, and preview picture cadence.

use sw_geom::{ClassCode, Rect, Us};

/// Box area fraction that reaches full size score (`size = 1.0`).
const SIZE_FULL_AREA: f64 = 0.02;

/// Distance from the picture border within which a box receives the edge penalty.
const BORDER_MARGIN: f32 = 0.005;

/// Score factor applied when a box touches the picture border.
const EDGE_PENALTY: f64 = 0.5;

/// Normalised half-diagonal constant (`0.7071`).
#[allow(clippy::approx_constant)]
const CENTRE_DIAG: f64 = 0.7071;

/// Scores a detection as `class_weight × confidence × size × edge × centre`.
///
/// Class weights are looked up through [`sw_geom::parent`]: `1.0` for person, `0.9` for animal,
/// `0.8` for vehicle, and `0.6` otherwise.
///
/// Unusual inputs:
/// - `NaN` or non-positive `confidence` returns `0.0`; `confidence` above `1.0` (including
///   `+inf`) is clamped to `1.0`.
/// - A box with any non-finite coordinate (`x`, `y`, `w`, `h`, `right()`, `bottom()`, or
///   `centre()`) or non-positive width or height returns `0.0`.
/// - The centre term `1 - 0.5 * d / 0.7071` is clamped to `0.0..=1.0`, so hand-built boxes whose
///   centre lies outside the unit square still produce a score in `0.0..=1.0`.
pub fn snapshot_score(class: ClassCode, confidence: f32, rect: Rect) -> f32 {
    if confidence.is_nan() || confidence <= 0.0 {
        return 0.0;
    }
    let right = rect.right();
    let bottom = rect.bottom();
    if !rect.x.is_finite()
        || !rect.y.is_finite()
        || !rect.w.is_finite()
        || !rect.h.is_finite()
        || !right.is_finite()
        || !bottom.is_finite()
        || rect.w <= 0.0
        || rect.h <= 0.0
    {
        return 0.0;
    }

    let centre_pt = rect.centre();
    if !centre_pt.x.is_finite() || !centre_pt.y.is_finite() {
        return 0.0;
    }

    let class_weight = match sw_geom::parent(class) {
        sw_geom::PERSON => 1.0_f64,
        sw_geom::ANIMAL => 0.9_f64,
        sw_geom::VEHICLE => 0.8_f64,
        _ => 0.6_f64,
    };
    let conf = f64::from(confidence.min(1.0));
    let area = f64::from(rect.w) * f64::from(rect.h);
    let size = (area / SIZE_FULL_AREA).min(1.0);
    let edge = if rect.border_edges(BORDER_MARGIN).into_iter().any(|b| b) {
        EDGE_PENALTY
    } else {
        1.0
    };
    let dx = f64::from(centre_pt.x) - 0.5;
    let dy = f64::from(centre_pt.y) - 0.5;
    let d = dx.hypot(dy);
    let centre = (1.0 - 0.5 * d / CENTRE_DIAG).clamp(0.0, 1.0);

    let score = (class_weight * conf * size * edge * centre).clamp(0.0, 1.0) as f32;
    score + 0.0
}

/// Policy for deciding when an open object incident requests a snapshot.
///
/// Defaults: `improve_ratio = 1.25`, `min_gap_us = 2_000_000`, and
/// `max_requests = 4`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SnapshotPolicy {
    /// Minimum ratio `score / best` needed for a replacement snapshot.
    pub improve_ratio: f32,
    /// Minimum time in microseconds between consecutive snapshot requests.
    pub min_gap_us: Us,
    /// Maximum number of snapshot requests for one incident.
    pub max_requests: u8,
}

impl Default for SnapshotPolicy {
    fn default() -> Self {
        Self {
            improve_ratio: 1.25,
            min_gap_us: 2_000_000,
            max_requests: 4,
        }
    }
}

/// One per open object incident.
pub struct SnapshotChooser {
    policy: SnapshotPolicy,
    requests: u8,
    last: Option<(Us, f32)>,
}

impl SnapshotChooser {
    /// Creates a chooser with the given snapshot policy.
    pub fn new(policy: SnapshotPolicy) -> SnapshotChooser {
        SnapshotChooser {
            policy,
            requests: 0,
            last: None,
        }
    }

    /// Considers the best member score at a run; returns `true` when the incident should take a
    /// snapshot of this picture.
    ///
    /// Unusual inputs:
    /// - Non-finite or non-positive `score` always returns `false`.
    /// - `policy.max_requests == 0` always returns `false`.
    /// - Negative `policy.min_gap_us` is clamped to `0`, and out-of-order timestamps with
    ///   `at_us < last_us` after the first request return `false`.
    /// - `policy.improve_ratio` below `1.0` is clamped to `1.0` so accepted snapshot scores never
    ///   decrease; a `NaN` or `+inf` ratio rejects all requests after the first.
    /// - The ratio test is `score >= best * ratio` in `f32`, so the boundary is exact only to one
    ///   rounding step: a score that is 1.25 times the best in decimal can fall on either side.
    /// - A finite `score` above `1.0` is taken as given ([`snapshot_score`] never produces one).
    pub fn consider(&mut self, at_us: Us, score: f32) -> bool {
        if self.requests >= self.policy.max_requests || !score.is_finite() || score <= 0.0 {
            return false;
        }
        match self.last {
            None => {
                self.requests = self.requests.saturating_add(1);
                self.last = Some((at_us, score));
                true
            }
            Some((last_us, best)) => {
                let min_gap = self.policy.min_gap_us.max(0);
                let elapsed = i128::from(at_us) - i128::from(last_us);
                if elapsed < i128::from(min_gap) {
                    return false;
                }
                let ratio = self.policy.improve_ratio;
                if ratio.is_nan() {
                    return false;
                }
                let effective_ratio = if ratio < 1.0 { 1.0 } else { ratio };
                if score >= best * effective_ratio {
                    self.requests = self.requests.saturating_add(1);
                    self.last = Some((at_us, score));
                    true
                } else {
                    false
                }
            }
        }
    }

    /// Number of snapshot requests made so far.
    pub fn requests(&self) -> u8 {
        self.requests
    }

    /// Score of the most recently requested snapshot, or `None` if none has been requested yet.
    pub fn best(&self) -> Option<f32> {
        self.last.map(|(_, score)| score)
    }
}

/// Cadence intervals for the per-camera preview picture track.
///
/// Defaults: `quiet_us = 10_000_000` (10 s) and `busy_us = 2_000_000` (2 s).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PreviewPolicy {
    /// Interval in microseconds between preview pictures while the camera is quiet.
    pub quiet_us: Us,
    /// Interval in microseconds between preview pictures while the camera is busy.
    pub busy_us: Us,
}

impl Default for PreviewPolicy {
    fn default() -> Self {
        Self {
            quiet_us: 10_000_000,
            busy_us: 2_000_000,
        }
    }
}

/// Decides when a preview picture is due for a camera. With no policy (stills off) nothing is ever due, the first
/// picture and the first after [`PreviewCadence::reset`] included.
pub struct PreviewCadence {
    policy: Option<PreviewPolicy>,
    last_us: Option<Us>,
}

impl PreviewCadence {
    /// Creates a preview cadence tracker with the given policy, or with stills off for `None`.
    pub fn new(policy: impl Into<Option<PreviewPolicy>>) -> PreviewCadence {
        PreviewCadence {
            policy: policy.into(),
            last_us: None,
        }
    }

    /// True when a preview picture is due: the first picture, the first after `reset()`, or when
    /// `at_us` has reached the last taken time plus `busy_us` (busy) or `quiet_us` (quiet). Never with stills off.
    ///
    /// Unusual inputs:
    /// - Negative `busy_us` or `quiet_us` is clamped to `0`.
    /// - Out-of-order timestamps with `at_us < last_us` return `false` and do not move the last
    ///   taken time backwards.
    /// - When `0 <= busy_us <= quiet_us` and timestamps do not go backwards, `due` returns `true`
    ///   at most once per `busy_us` and at least once per `quiet_us` of pictures.
    /// - With `busy_us` above `quiet_us`, busy pictures come less often than quiet ones and those
    ///   two rate rules cannot both hold; each interval is still applied as given.
    /// - After time goes backwards nothing is due until `at_us` reaches the last taken time again, so
    ///   the caller calls [`PreviewCadence::reset`] whenever the camera's picture clock starts a new
    ///   epoch (a step back or a long gap).
    pub fn due(&mut self, at_us: Us, busy: bool) -> bool {
        let Some(policy) = self.policy else {
            return false;
        };
        let Some(last_us) = self.last_us else {
            self.last_us = Some(at_us);
            return true;
        };
        let interval = if busy {
            policy.busy_us
        } else {
            policy.quiet_us
        }
        .max(0);
        let elapsed = i128::from(at_us) - i128::from(last_us);
        if elapsed >= i128::from(interval) {
            self.last_us = Some(at_us);
            true
        } else {
            false
        }
    }

    /// Clears the last taken time so the next picture is due immediately (with stills on).
    pub fn reset(&mut self) {
        self.last_us = None;
    }

    /// Replaces the policy in place, `None` turning stills off. The last taken time is kept, so the next still follows
    /// the new interval from the last one taken: one already older than the new interval is due at the next picture,
    /// and turning stills on after a time off takes one at once when the last is that old (or none was ever taken).
    pub fn set_policy(&mut self, policy: Option<PreviewPolicy>) {
        self.policy = policy;
    }

    /// The policy in force, `None` with stills off.
    pub fn policy(&self) -> Option<PreviewPolicy> {
        self.policy
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEC: Us = 1_000_000;

    fn assert_close(actual: f32, expected: f32, tol: f32) {
        assert!(
            (actual - expected).abs() <= tol,
            "expected {expected} ± {tol}, got {actual}"
        );
    }

    #[test]
    fn score_person_centre_large() {
        let rect = Rect::new(0.4, 0.4, 0.2, 0.2).unwrap();
        let score = snapshot_score(sw_geom::PERSON, 0.9, rect);
        assert_close(score, 0.9, 1e-6);
    }

    #[test]
    fn score_vehicle_at_edge() {
        let rect = Rect::new(0.0, 0.45, 0.1, 0.1).unwrap();
        let score = snapshot_score(sw_geom::VEHICLE, 1.0, rect);
        assert_close(score, 0.1364, 1e-3);
    }

    #[test]
    fn score_species_uses_parent_weight() {
        let rect = Rect::new(0.4, 0.4, 0.2, 0.2).unwrap();
        assert_close(rect.area(), 0.04, 1e-6);
        let score = snapshot_score(302, 1.0, rect);
        assert_close(score, 0.9, 1e-6);
    }

    #[test]
    fn first_positive_score_requests() {
        let mut chooser = SnapshotChooser::new(SnapshotPolicy::default());
        assert!(chooser.consider(0, 0.2));
        assert_eq!(chooser.requests(), 1);
        assert_eq!(chooser.best(), Some(0.2));
    }

    #[test]
    fn improvement_needs_ratio_and_gap() {
        let mut chooser = SnapshotChooser::new(SnapshotPolicy::default());
        assert!(chooser.consider(0, 0.2));
        assert!(!chooser.consider(SEC, 0.5));
        assert!(!chooser.consider(2_500_000, 0.24));
        assert!(chooser.consider(3 * SEC, 0.5));
        assert_eq!(chooser.requests(), 2);
        assert_eq!(chooser.best(), Some(0.5));
    }

    #[test]
    fn at_most_four_requests() {
        let mut chooser = SnapshotChooser::new(SnapshotPolicy::default());
        let mut score = 0.01_f32;
        let mut taken = 0;
        for step in 0..8 {
            if chooser.consider(step * 3 * SEC, score) {
                taken += 1;
            }
            score *= 2.0;
        }
        assert_eq!(taken, 4);
        assert_eq!(chooser.requests(), 4);
        assert_eq!(chooser.best(), Some(0.08));
    }

    #[test]
    fn preview_quiet_every_ten_seconds() {
        let mut cadence = PreviewCadence::new(PreviewPolicy::default());
        let mut due_at = Vec::new();
        for step in 0..1200 {
            let at_us = step * 50_000;
            if cadence.due(at_us, false) {
                due_at.push(at_us);
            }
        }
        assert_eq!(
            due_at,
            vec![0, 10 * SEC, 20 * SEC, 30 * SEC, 40 * SEC, 50 * SEC]
        );
    }

    #[test]
    fn preview_busy_every_two_seconds() {
        let mut cadence = PreviewCadence::new(PreviewPolicy::default());
        let mut due_at = Vec::new();
        for step in 0..1200 {
            let at_us = step * 50_000;
            let busy = (20 * SEC..=30 * SEC).contains(&at_us);
            if cadence.due(at_us, busy) {
                due_at.push(at_us);
            }
        }
        assert_eq!(
            due_at,
            vec![
                0,
                10 * SEC,
                20 * SEC,
                22 * SEC,
                24 * SEC,
                26 * SEC,
                28 * SEC,
                30 * SEC,
                40 * SEC,
                50 * SEC,
            ]
        );
    }

    #[test]
    fn preview_after_reset() {
        let mut cadence = PreviewCadence::new(PreviewPolicy::default());
        assert!(cadence.due(0, false));
        assert!(!cadence.due(3 * SEC, false));
        cadence.reset();
        assert!(cadence.due(3_050_000, false));
    }

    /// Off takes no still at all, not the first and not the first after a reset.
    #[test]
    fn preview_off_takes_no_still() {
        let mut cadence = PreviewCadence::new(None);
        assert!(!cadence.due(0, false));
        assert!(!cadence.due(0, true));
        assert!(!cadence.due(60 * SEC, true));
        cadence.reset();
        assert!(!cadence.due(61 * SEC, false));
        assert_eq!(cadence.policy(), None);
    }

    /// A new interval counts from the last still taken; off and on again keeps that last still.
    #[test]
    fn preview_policy_changes_in_place() {
        let every = |quiet_us| PreviewPolicy {
            quiet_us,
            busy_us: 2 * SEC,
        };
        let mut cadence = PreviewCadence::new(every(10 * SEC));
        assert!(cadence.due(0, false));
        assert!(!cadence.due(4 * SEC, false));
        // Every 5 s from the still at 0: due at 5 s, not at 4.9 s.
        cadence.set_policy(Some(every(5 * SEC)));
        assert!(!cadence.due(4_900_000, false));
        assert!(cadence.due(5 * SEC, false));
        // Every 60 s from the still at 5 s.
        cadence.set_policy(Some(every(60 * SEC)));
        assert!(!cadence.due(64 * SEC, false));
        assert!(cadence.due(65 * SEC, false));
        // The busy rate stays 2 s whatever the quiet interval.
        assert!(cadence.due(67 * SEC, true));
        // Off, then on again before the interval has passed since the last still (67 s): nothing until it has.
        cadence.set_policy(None);
        assert!(!cadence.due(70 * SEC, true));
        cadence.set_policy(Some(every(10 * SEC)));
        assert!(!cadence.due(76 * SEC, false));
        assert!(cadence.due(77 * SEC, false));
        // Off for longer than the interval: on again, the next picture takes one.
        cadence.set_policy(None);
        assert!(!cadence.due(200 * SEC, false));
        cadence.set_policy(Some(every(10 * SEC)));
        assert!(cadence.due(201 * SEC, false));
        // On after a cadence that never took a still: the next picture is the first.
        let mut never = PreviewCadence::new(None);
        assert!(!never.due(0, false));
        never.set_policy(Some(every(10 * SEC)));
        assert!(never.due(SEC, false));
    }

    #[test]
    fn defaults_and_root_reexports() {
        let sp = crate::SnapshotPolicy::default();
        assert_eq!(
            sp,
            SnapshotPolicy {
                improve_ratio: 1.25,
                min_gap_us: 2 * SEC,
                max_requests: 4,
            }
        );
        let sp_copy = sp;
        assert_eq!(sp, sp_copy);
        assert!(!format!("{sp:?}").is_empty());

        let pp = crate::PreviewPolicy::default();
        assert_eq!(
            pp,
            PreviewPolicy {
                quiet_us: 10 * SEC,
                busy_us: 2 * SEC,
            }
        );
        let pp_copy = pp;
        assert_eq!(pp, pp_copy);
        assert!(!format!("{pp:?}").is_empty());

        let rect = Rect::new(0.4, 0.4, 0.2, 0.2).unwrap();
        assert_eq!(
            crate::snapshot_score(sw_geom::PERSON, 1.0, rect),
            crate::pick::snapshot_score(sw_geom::PERSON, 1.0, rect)
        );
        let mut chooser = crate::SnapshotChooser::new(sp);
        assert!(chooser.consider(0, 0.5));
        let mut cadence = crate::PreviewCadence::new(pp);
        assert!(cadence.due(0, false));
    }

    #[test]
    fn score_class_weights_and_edges() {
        let centre = Rect::new(0.4, 0.4, 0.2, 0.2).unwrap();
        assert_close(snapshot_score(sw_geom::PERSON, 1.0, centre), 1.0, 1e-6);
        assert_close(snapshot_score(101, 1.0, centre), 1.0, 1e-6);
        assert_close(snapshot_score(sw_geom::ANIMAL, 1.0, centre), 0.9, 1e-6);
        assert_close(snapshot_score(399, 1.0, centre), 0.9, 1e-6);
        assert_close(snapshot_score(sw_geom::VEHICLE, 1.0, centre), 0.8, 1e-6);
        assert_close(snapshot_score(205, 1.0, centre), 0.8, 1e-6);
        assert_close(snapshot_score(sw_geom::UNKNOWN, 1.0, centre), 0.6, 1e-6);
        assert_close(snapshot_score(4, 1.0, centre), 0.6, 1e-6);
        assert_close(snapshot_score(401, 1.0, centre), 0.6, 1e-6);
        assert_close(snapshot_score(10_000, 1.0, centre), 0.6, 1e-6);

        // Border margin: touching any single edge applies 0.5 once, and touching two edges still applies 0.5 once.
        let left_touch = Rect::new(0.005, 0.4, 0.2, 0.2).unwrap();
        let left_clear = Rect::new(0.006, 0.4, 0.2, 0.2).unwrap();
        let ratio_left = snapshot_score(sw_geom::PERSON, 1.0, left_touch)
            / snapshot_score(sw_geom::PERSON, 1.0, left_clear);
        assert_close(ratio_left, 0.5, 1e-2);

        let right_touch = Rect::new(0.795, 0.4, 0.2, 0.2).unwrap();
        let right_clear = Rect::new(0.794, 0.4, 0.2, 0.2).unwrap();
        let ratio_right = snapshot_score(sw_geom::PERSON, 1.0, right_touch)
            / snapshot_score(sw_geom::PERSON, 1.0, right_clear);
        assert_close(ratio_right, 0.5, 1e-2);

        let top_touch = Rect::new(0.4, 0.005, 0.2, 0.2).unwrap();
        let top_clear = Rect::new(0.4, 0.006, 0.2, 0.2).unwrap();
        let ratio_top = snapshot_score(sw_geom::PERSON, 1.0, top_touch)
            / snapshot_score(sw_geom::PERSON, 1.0, top_clear);
        assert_close(ratio_top, 0.5, 1e-2);

        let bottom_touch = Rect::new(0.4, 0.795, 0.2, 0.2).unwrap();
        let bottom_clear = Rect::new(0.4, 0.794, 0.2, 0.2).unwrap();
        let ratio_bottom = snapshot_score(sw_geom::PERSON, 1.0, bottom_touch)
            / snapshot_score(sw_geom::PERSON, 1.0, bottom_clear);
        assert_close(ratio_bottom, 0.5, 1e-2);

        assert_close(
            snapshot_score(sw_geom::PERSON, 1.0, top_touch),
            snapshot_score(sw_geom::PERSON, 1.0, bottom_touch),
            1e-5,
        );

        // Corner touches two edges: penalty is still 0.5 (not 0.25).
        let corner = Rect::new(0.0, 0.0, 0.2, 0.2).unwrap();
        // Centre (0.1, 0.1), d = sqrt(0.4^2 + 0.4^2) = 0.5656854, centre = 1 - 0.5 * d / 0.7071 = 0.6.
        let expected_corner =
            1.0 * 1.0 * 1.0 * 0.5 * (1.0 - 0.5 * 0.4_f64.hypot(0.4) / CENTRE_DIAG);
        assert_close(
            snapshot_score(sw_geom::PERSON, 1.0, corner),
            expected_corner as f32,
            1e-5,
        );
    }

    #[test]
    fn score_unusual_inputs_stay_bounded() {
        let centre = Rect::new(0.4, 0.4, 0.2, 0.2).unwrap();
        for bad_conf in [0.0, -0.0, -0.5, f32::NAN, f32::NEG_INFINITY] {
            let s = snapshot_score(sw_geom::PERSON, bad_conf, centre);
            assert_eq!(s.to_bits(), 0.0_f32.to_bits());
        }
        assert_close(snapshot_score(sw_geom::PERSON, 1.5, centre), 1.0, 1e-6);
        assert_close(
            snapshot_score(sw_geom::PERSON, f32::INFINITY, centre),
            1.0,
            1e-6,
        );

        let bad_rects = [
            Rect {
                x: 0.4,
                y: 0.4,
                w: 0.0,
                h: 0.2,
            },
            Rect {
                x: 0.4,
                y: 0.4,
                w: 0.2,
                h: -0.1,
            },
            Rect {
                x: f32::NAN,
                y: 0.4,
                w: 0.2,
                h: 0.2,
            },
            Rect {
                x: 0.4,
                y: f32::INFINITY,
                w: 0.2,
                h: 0.2,
            },
            Rect {
                x: f32::MAX,
                y: 0.4,
                w: f32::MAX,
                h: 0.2,
            },
            Rect {
                x: 10.0,
                y: 10.0,
                w: 0.2,
                h: 0.2,
            },
        ];
        for r in bad_rects {
            let s = snapshot_score(sw_geom::PERSON, 1.0, r);
            assert_eq!(s, 0.0);
        }

        // Large hand-built box whose f32 w*h would overflow still produces a bounded score.
        let huge = Rect {
            x: 0.0,
            y: 0.0,
            w: 1e30,
            h: 1e30,
        };
        let s = snapshot_score(sw_geom::PERSON, 1.0, huge);
        assert!((0.0..=1.0).contains(&s));
    }

    #[test]
    fn chooser_boundaries_and_unusual_inputs() {
        // Non-positive and non-finite scores do not consume the first slot or set a gap anchor.
        let mut chooser = SnapshotChooser::new(SnapshotPolicy::default());
        assert_eq!(chooser.requests(), 0);
        assert_eq!(chooser.best(), None);
        for bad in [0.0, -0.0, -0.5, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(!chooser.consider(0, bad));
        }
        assert_eq!(chooser.requests(), 0);
        assert_eq!(chooser.best(), None);
        assert!(chooser.consider(100, 0.2));
        assert_eq!(chooser.requests(), 1);
        assert_eq!(chooser.best(), Some(0.2));

        // Exact gap and ratio boundaries.
        assert!(!chooser.consider(100 + 2 * SEC - 1, 0.9));
        assert!(!chooser.consider(100 + 2 * SEC, 0.249_999));
        assert!(chooser.consider(100 + 2 * SEC, 0.25));
        assert_eq!(chooser.requests(), 2);
        assert_eq!(chooser.best(), Some(0.25));

        // Exact f32 1.25 steps: 0.4 -> 0.5 and 0.8 -> 1.0.
        let mut exact = SnapshotChooser::new(SnapshotPolicy::default());
        assert!(exact.consider(0, 0.4));
        assert!(exact.consider(2 * SEC, 0.5));
        let mut exact_hi = SnapshotChooser::new(SnapshotPolicy::default());
        assert!(exact_hi.consider(0, 0.8));
        assert!(exact_hi.consider(2 * SEC, 1.0));

        // max_requests == 0 never requests.
        let mut zero_cap = SnapshotChooser::new(SnapshotPolicy {
            max_requests: 0,
            ..SnapshotPolicy::default()
        });
        assert!(!zero_cap.consider(0, 0.9));
        assert_eq!(zero_cap.requests(), 0);
        assert_eq!(zero_cap.best(), None);

        // Negative min_gap_us clamps to 0 and still rejects backwards timestamps.
        let mut neg_gap = SnapshotChooser::new(SnapshotPolicy {
            min_gap_us: -5 * SEC,
            ..SnapshotPolicy::default()
        });
        assert!(neg_gap.consider(10 * SEC, 0.2));
        assert!(!neg_gap.consider(9 * SEC, 0.9));
        assert!(neg_gap.consider(10 * SEC, 0.25));

        // improve_ratio < 1.0 clamps to 1.0; NaN / +inf rejects subsequent requests.
        let mut low_ratio = SnapshotChooser::new(SnapshotPolicy {
            improve_ratio: 0.5,
            min_gap_us: 0,
            max_requests: 4,
        });
        assert!(low_ratio.consider(0, 0.5));
        assert!(!low_ratio.consider(SEC, 0.49));
        assert!(low_ratio.consider(SEC, 0.5));

        for bad_ratio in [f32::NAN, f32::INFINITY] {
            let mut c = SnapshotChooser::new(SnapshotPolicy {
                improve_ratio: bad_ratio,
                min_gap_us: 0,
                max_requests: 4,
            });
            assert!(c.consider(0, 0.1));
            assert!(!c.consider(10 * SEC, 1.0));
        }

        // Extreme i64 timestamps do not overflow or falsely trigger at i64::MAX.
        let mut extreme = SnapshotChooser::new(SnapshotPolicy::default());
        assert!(extreme.consider(i64::MIN, 0.1));
        assert!(extreme.consider(i64::MAX, 0.5));
        assert!(!extreme.consider(i64::MAX, 1.0));
    }

    #[test]
    fn preview_boundaries_and_unusual_inputs() {
        // Exact boundaries and quiet->busy / busy->quiet transitions.
        let mut cadence = PreviewCadence::new(PreviewPolicy::default());
        cadence.reset(); // Reset before first picture is a no-op.
        assert!(cadence.due(0, false));
        assert!(!cadence.due(2 * SEC - 1, true));
        assert!(!cadence.due(4 * SEC, false));
        assert!(cadence.due(5 * SEC, true)); // 5 s >= 2 s busy interval
        assert!(!cadence.due(7 * SEC - 1, true));
        assert!(!cadence.due(7 * SEC, false)); // 2 s < 10 s quiet interval
        assert!(!cadence.due(15 * SEC - 1, false));
        assert!(cadence.due(15 * SEC, false)); // 10 s >= 10 s quiet interval

        // Out-of-order timestamp returns false without moving last_us backwards.
        assert!(!cadence.due(10 * SEC, true));
        assert!(!cadence.due(16 * SEC, true));
        assert!(cadence.due(17 * SEC, true));

        // After reset, even an earlier timestamp is due immediately.
        cadence.reset();
        assert!(cadence.due(1_000, false));

        // Negative intervals clamp to 0; backwards timestamp still returns false.
        let mut neg = PreviewCadence::new(PreviewPolicy {
            quiet_us: -10,
            busy_us: -5,
        });
        assert!(neg.due(100, false));
        assert!(!neg.due(99, true));
        assert!(neg.due(100, false));
        assert!(neg.due(100, true));

        // Extreme i64 timestamps do not overflow or falsely trigger at i64::MAX.
        let mut extreme = PreviewCadence::new(PreviewPolicy::default());
        assert!(extreme.due(i64::MIN, false));
        assert!(extreme.due(i64::MAX, false));
        assert!(!extreme.due(i64::MAX, true));
    }

    struct Rng(u64);

    impl Rng {
        fn next_u32(&mut self) -> u32 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 32) as u32
        }

        fn next_unit(&mut self) -> f32 {
            let bits = self.next_u32() >> 8;
            (bits as f32) / ((1u32 << 24) as f32)
        }
    }

    #[test]
    fn randomized_invariants_hold() {
        let mut rng = Rng(0x91C8_0000_0000_0008);

        // 1. snapshot_score is always in [0, 1] for confidence in [0, 1].
        let classes = [0, 1, 2, 3, 4, 101, 202, 302, 405, 10_000];
        for _ in 0..5_000 {
            let class = classes[(rng.next_u32() as usize) % classes.len()];
            let conf = rng.next_unit();
            let x = rng.next_unit();
            let y = rng.next_unit();
            let w = rng.next_unit().max(1e-4);
            let h = rng.next_unit().max(1e-4);
            if let Ok(rect) = Rect::new(x, y, w, h) {
                let s = snapshot_score(class, conf, rect);
                assert!(s.is_finite() && (0.0..=1.0).contains(&s), "score={s}");
            }
        }

        // 2. SnapshotChooser obeys max_requests, min_gap_us, and monotonic best.
        for _ in 0..200 {
            let policy = SnapshotPolicy {
                improve_ratio: 1.0 + rng.next_unit() * 0.5,
                min_gap_us: Us::from(rng.next_u32() % 5_000_000),
                max_requests: (rng.next_u32() % 8) as u8,
            };
            let mut chooser = SnapshotChooser::new(policy);
            let mut t: Us = 0;
            let mut accepted: Vec<(Us, f32)> = Vec::new();
            for _ in 0..100 {
                t += Us::from(rng.next_u32() % 3_000_000);
                let score = rng.next_unit();
                let had_none = accepted.is_empty();
                let taken = chooser.consider(t, score);
                if had_none && policy.max_requests > 0 && score > 0.0 {
                    assert!(taken, "first positive score must request");
                }
                if taken {
                    if let Some(&(prev_t, prev_s)) = accepted.last() {
                        assert!(t - prev_t >= policy.min_gap_us);
                        assert!(score >= prev_s);
                    }
                    accepted.push((t, score));
                } else if let Some(&(prev_t, prev_s)) = accepted.last() {
                    // A refusal after the first request has a reason: the cap, the gap, the ratio, or the score.
                    assert!(
                        accepted.len() >= usize::from(policy.max_requests)
                            || t - prev_t < policy.min_gap_us
                            || score < prev_s * policy.improve_ratio
                            || score <= 0.0,
                        "refused without a reason: t={t} score={score} prev=({prev_t}, {prev_s})"
                    );
                }
            }
            assert!(accepted.len() <= usize::from(policy.max_requests));
            assert_eq!(usize::from(chooser.requests()), accepted.len());
            assert_eq!(chooser.best(), accepted.last().map(|&(_, s)| s));
        }

        // 3. PreviewCadence obeys busy_us floor and quiet_us ceiling.
        for _ in 0..200 {
            let busy_us = Us::from(100_000 + rng.next_u32() % 3_000_000);
            let quiet_us = busy_us + Us::from(rng.next_u32() % 10_000_000);
            let mut cadence = PreviewCadence::new(PreviewPolicy { quiet_us, busy_us });
            let mut t: Us = 0;
            let mut last_due: Option<Us> = None;
            for _ in 0..200 {
                let busy = (rng.next_u32() & 1) == 1;
                let due = cadence.due(t, busy);
                match last_due {
                    None => {
                        assert!(due, "first picture must be due");
                        last_due = Some(t);
                    }
                    Some(prev) => {
                        if due {
                            assert!(t - prev >= busy_us, "fired faster than busy_us");
                            last_due = Some(t);
                        } else {
                            assert!(t - prev < quiet_us, "missed quiet_us ceiling");
                        }
                    }
                }
                t += Us::from(rng.next_u32() % 500_000);
            }
        }
    }
}
