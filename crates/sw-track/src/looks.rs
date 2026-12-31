//! Time limits that stretch while a camera is slowed down.
//!
//! The tracker's times were chosen for ten looks (detector runs) a second, where a second and a half is fifteen chances to
//! see something again. When the detector can't keep up, the server spaces every camera's looks out, up to a second apart,
//! and a limit in seconds alone would end a track before its next look. [`Looks`] knows the pace each look was asked for
//! at, and stretches a limit until there have been three of them, for no longer than three take at that pace.
//!
//! It goes by the pace asked for, not only by the looks that came: at full pace every limit is what it says, on every
//! schedule, however rarely a quiet camera is looked at. And it stretches nothing across a gap much longer than that
//! pace, where the pictures were lost or nothing asked for a look: what comes after one may be something else.
//!
//! The pace may change between two looks, in either direction and by any amount. What began while the camera was slowed
//! down still gets its three looks, however soon they now come; what has had three gets no more time from a pace that
//! became slow since.

use sw_geom::Us;

/// The pace of a camera that is not slowed down (`sw_cadence::FULL_PACE_US`).
const FULL_US: Us = 100_000;

/// The looks a stretched limit waits for: the two more hits that confirm a track, and one miss.
const ENOUGH: usize = 3;

/// The longest a limit is stretched to. Less than the 5 s between a gate schedule's refreshes: a track last seen at one
/// refresh is not the thing seen at the next unless it was parked.
const LONGEST_US: i128 = 4_000_000;

/// How late a look may come, in tenths of the interval: the picture and the detector both keep it waiting.
fn late(intervals: i128, pace_us: Us) -> i128 {
    intervals * i128::from(pace_us) * 13 / 10
}

/// One look: when, and the interval between looks the server asked for then.
#[derive(Clone, Copy, Debug)]
struct Look {
    at_us: Us,
    pace_us: Us,
}

/// What happened between a moment and a later one, on a camera slowed down.
struct Span {
    /// The widest pace asked for in it.
    pace_us: Us,
    /// The looks after its beginning and before its end, [`ENOUGH`] at most.
    looks: usize,
}

/// The last looks and the pace each was asked for at.
#[derive(Debug, Default)]
pub(crate) struct Looks {
    pace_us: Us,
    /// The last one and the [`ENOUGH`] before it, oldest first.
    last: [Option<Look>; ENOUGH + 1],
}

impl Looks {
    /// Sets the interval between looks asked for when the ones noted from now on were; [`FULL_US`] or less is full pace.
    pub fn set_pace(&mut self, interval_us: Us) {
        self.pace_us = interval_us;
    }

    /// Notes a look. The same one again changes nothing; one earlier than the last starts again.
    pub fn note(&mut self, at_us: Us) {
        if let Some(last) = self.last[ENOUGH] {
            if at_us == last.at_us {
                return;
            }
            if at_us < last.at_us {
                self.clear();
            }
        }
        self.last.rotate_left(1);
        self.last[ENOUGH] = Some(Look {
            at_us,
            pace_us: self.pace_us,
        });
    }

    /// Forgets the looks, for a source that starts again.
    pub fn clear(&mut self) {
        self.last = [None; ENOUGH + 1];
    }

    /// Whether any of the last looks, from `since_us` on, was asked for on a camera slowed down.
    pub fn slowed_since(&self, since_us: Us) -> bool {
        self.last
            .iter()
            .flatten()
            .any(|l| l.at_us >= since_us && l.pace_us > FULL_US)
    }

    /// The time from `since_us` to `at_us`, if the camera was slowed down in it, no two looks were further apart than one
    /// lost look explains, and it began no earlier than the looks still known.
    fn span(&self, since_us: Us, at_us: Us) -> Option<Span> {
        let mut span = Span {
            pace_us: 0,
            looks: 0,
        };
        let mut next = Look { at_us, pace_us: 0 };
        for &look in self.last.iter().rev().flatten() {
            let gap = i128::from(next.at_us) - i128::from(look.at_us);
            if !(0..=late(2, look.pace_us.max(next.pace_us))).contains(&gap) {
                return None;
            }
            span.pace_us = span.pace_us.max(look.pace_us);
            if look.at_us <= since_us {
                return (span.pace_us > FULL_US).then_some(span);
            }
            span.looks += usize::from(look.at_us < at_us);
            next = look;
        }
        // It began before the looks still known: it has had three since, or nothing is known of it.
        None
    }

    /// The longest something may wait for its looks at this pace.
    fn stretched(pace_us: Us) -> i128 {
        late(ENOUGH as i128, pace_us).min(LONGEST_US)
    }

    /// What a limit of `fixed_us` counted from `since_us` is at `at_us`. One that is off (`0` or below) stays off.
    pub fn limit(&self, fixed_us: Us, since_us: Us, at_us: Us) -> i128 {
        let fixed = i128::from(fixed_us);
        match self.span(since_us, at_us) {
            Some(span) if fixed > 0 && span.looks < ENOUGH => {
                fixed.max(Self::stretched(span.pace_us))
            }
            _ => fixed,
        }
    }

    /// Whether something last seen at `seen_us` was still there when its motion ended at `motion_us`, judged at `at_us`,
    /// for a limit of `fixed_us`: seen within the limit of it, or, on a camera slowed down, less than two looks before, so
    /// that at most one can have missed it, with fewer than three looks since, and no longer ago than a limit is stretched
    /// to.
    pub fn seen_to_the_end(&self, seen_us: Us, motion_us: Us, fixed_us: Us, at_us: Us) -> bool {
        let before = |later: Us| i128::from(later) - i128::from(seen_us);
        before(motion_us) <= i128::from(fixed_us)
            || (fixed_us > 0
                && self.span(seen_us, at_us).is_some_and(|span| {
                    span.looks < ENOUGH
                        && before(motion_us) < 2 * i128::from(span.pace_us)
                        && before(at_us) <= Self::stretched(span.pace_us)
                }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Us = 1_000;

    /// Looks at these times, each asked for at its pace.
    fn paced(looks_ms: &[(i64, i64)]) -> Looks {
        let mut looks = Looks::default();
        for &(at, pace) in looks_ms {
            looks.set_pace(pace * MS);
            looks.note(at * MS);
        }
        looks
    }

    fn looks(pace_ms: i64, at_ms: &[i64]) -> Looks {
        paced(&at_ms.iter().map(|&at| (at, pace_ms)).collect::<Vec<_>>())
    }

    /// What a limit of 1.5 s is.
    fn limit_ms(looks: &Looks, since_ms: i64, at_ms: i64) -> i128 {
        looks.limit(1_500 * MS, since_ms * MS, at_ms * MS) / 1_000
    }

    #[test]
    fn a_limit_stretches_to_three_late_looks_and_no_longer_than_four_seconds() {
        for (pace_ms, limit) in [
            (0, 1_500),
            (100, 1_500),
            (300, 1_500),
            (500, 1_950),
            (1_000, 3_900),
            (1_200, 4_000),
        ] {
            let looks = looks(pace_ms, &[0]);
            assert_eq!(limit_ms(&looks, 0, 100), limit, "{pace_ms} ms");
        }
        let slow = looks(1_000, &[0]);
        for off in [0, -1, Us::MIN] {
            assert_eq!(slow.limit(off, 0, 100 * MS), i128::from(off));
        }
    }

    /// Two looks between are the ones that can still confirm a track or miss it once; after a third there is no more.
    #[test]
    fn three_looks_are_all_it_waits_for() {
        let slow = looks(1_000, &[0, 1_000, 2_000, 3_000]);
        assert_eq!(limit_ms(&slow, 0, 3_000), 3_900);
        assert_eq!(limit_ms(&slow, 0, 3_100), 1_500);
        assert_eq!(limit_ms(&slow, 1_000, 3_100), 3_900);
        // A base rate the pace doesn't hold back brings them sooner.
        let base = looks(1_000, &[0, 500, 1_000, 1_500, 2_000]);
        assert_eq!(limit_ms(&base, 500, 2_000), 3_900);
        assert_eq!(limit_ms(&base, 0, 2_000), 1_500);
    }

    /// At full pace looks are rare too, on a quiet camera or one whose video is slow: every limit is what it says.
    #[test]
    fn at_full_pace_nothing_stretches_however_far_apart_the_looks() {
        for every in [100, 1_000, 2_000, 5_000] {
            let full = looks(100, &[0, every]);
            for at in [every, every + 100, 2 * every] {
                assert_eq!(limit_ms(&full, 0, at), 1_500);
                assert_eq!(
                    full.limit(50 * MS, 0, at * MS),
                    50_000,
                    "a short one neither"
                );
                assert!(!full.seen_to_the_end(0, 1_001 * MS, 1_000 * MS, at * MS));
            }
        }
    }

    #[test]
    fn a_gap_longer_than_a_lost_look_stretches_nothing() {
        let slow = looks(1_000, &[0, 1_000]);
        assert_eq!(limit_ms(&slow, 1_000, 3_600), 3_900);
        assert_eq!(limit_ms(&slow, 1_000, 3_601), 1_500);
        // Nor at the looks that follow the gap, for what began before it.
        let after = looks(1_000, &[0, 1_000, 4_500, 5_500]);
        assert_eq!(limit_ms(&after, 1_000, 4_500), 1_500);
        assert_eq!(limit_ms(&after, 1_000, 5_500), 1_500);
        assert_eq!(limit_ms(&after, 4_500, 5_500), 3_900);
        // The shorter the interval, the shorter the gap.
        assert_eq!(limit_ms(&looks(500, &[0]), 0, 1_300), 1_950);
        assert_eq!(limit_ms(&looks(500, &[0]), 0, 1_301), 1_500);
    }

    /// The pace falls from a second to full at once: what began before gets its three looks, now 0.1 s apart.
    #[test]
    fn what_began_while_slowed_gets_its_looks_after_the_pace_is_back() {
        let back = paced(&[(0, 1_000), (1_000, 1_000), (2_000, 100)]);
        assert_eq!(limit_ms(&back, 0, 2_000), 3_900);
        assert_eq!(limit_ms(&back, 0, 2_100), 3_900);
        let back = paced(&[(0, 1_000), (1_000, 1_000), (2_000, 100), (2_100, 100)]);
        assert_eq!(limit_ms(&back, 0, 2_200), 1_500, "three looks");
        assert_eq!(limit_ms(&back, 1_000, 2_200), 3_900);
        assert_eq!(limit_ms(&back, 2_000, 2_200), 1_500, "all at full pace");
        assert!(back.slowed_since(1_000 * MS));
        assert!(!back.slowed_since(1_001 * MS), "born at full pace");
        let full = paced(&[(0, 1_000), (100, 100), (200, 100), (300, 100), (400, 100)]);
        assert!(!full.slowed_since(0), "long ago");
    }

    /// The other way: a pace that has just become slow gives nothing to what has had its looks at full pace.
    #[test]
    fn a_pace_just_slowed_rescues_nothing_that_had_its_looks() {
        let slowed = paced(&[
            (0, 100),
            (1_300, 100),
            (1_400, 100),
            (1_500, 100),
            (2_500, 1_000),
        ]);
        assert_eq!(limit_ms(&slowed, 0, 2_500), 1_500);
        assert_eq!(limit_ms(&slowed, 1_300, 2_500), 3_900);
    }

    #[test]
    fn a_look_twice_changes_nothing_and_an_earlier_one_starts_again() {
        let twice = looks(1_000, &[0, 0, 1_000, 1_000, 2_000, 2_000]);
        assert_eq!(limit_ms(&twice, 0, 2_500), 3_900, "two looks since");
        let back = looks(1_000, &[8_000, 9_000, 2_000]);
        assert_eq!(
            limit_ms(&back, 1_000, 2_500),
            1_500,
            "it knows nothing before"
        );
        assert_eq!(limit_ms(&back, 2_000, 3_000), 3_900);
        assert_eq!(limit_ms(&back, 1_000, 1_999), 1_500, "before the last look");
        let mut cleared = looks(1_000, &[0, 1_000]);
        cleared.clear();
        assert_eq!(limit_ms(&cleared, 1_000, 1_100), 1_500);
        assert!(!cleared.slowed_since(0));
        assert_eq!(looks(1_000, &[0]).limit(1, 0, Us::MAX), 1);
        assert_eq!(looks(1_000, &[0]).limit(1, Us::MIN, 0), 1);
    }

    #[test]
    fn seen_to_the_end_allows_one_miss_and_not_two() {
        let slow = looks(1_000, &[0, 1_000, 2_000]);
        let there = |motion, at| slow.seen_to_the_end(0, motion * MS, 1_000 * MS, at * MS);
        assert!(there(1_000, 2_000));
        assert!(there(1_999, 3_000));
        assert!(!there(2_000, 3_000), "missed twice");
        assert!(there(1_999, 3_900));
        assert!(!there(1_999, 3_901), "past the stretched limit");
        assert!(there(1_000, 9_000), "within the limit itself");
        // Three looks have missed it, the last of them after the motion or not.
        let refreshed = looks(1_000, &[0, 500, 1_500, 2_500]);
        assert!(!refreshed.seen_to_the_end(0, 1_900 * MS, 1_000 * MS, 2_900 * MS));
        let long = looks(1_000, &[0, 500, 1_000, 1_500, 2_000]);
        assert!(!long.seen_to_the_end(0, 1_900 * MS, 1_000 * MS, 2_100 * MS));
        // Half the pace, half the time.
        let half = looks(600, &[0, 600, 1_200]);
        let there = |at| half.seen_to_the_end(0, 1_100 * MS, 1_000 * MS, at * MS);
        assert!(there(2_340));
        assert!(!there(2_341));
    }
}
