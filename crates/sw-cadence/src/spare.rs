//! When work that can wait may use what the detector runs on.
//!
//! Looking at old video again and embedding pictures for the search both run on the engine the cameras need. They go by
//! this one rule, one picture at a time:
//!
//! - **A moment's wait** while a live picture waits or is being looked at, and until [`QUIET_US`] after the last one was
//!   taken: the cameras' pictures come close together, and the next one shouldn't find the engine busy.
//! - **A stop of [`STOP_US`]** when live detection waits longer than usual: a live picture was lost because every worker
//!   was busy, or more than one in ten of the last ten seconds' answers took over [`LATE_US`]. The first rule keeps a
//!   live picture's extra wait to one detection, so this happens when the machine is short of time for another reason,
//!   and then everything that can wait is in the way.
//!
//! [`LATE_US`] is the time between a busy camera's pictures ([`FULL_PACE_US`]). An answer that takes longer is still being
//! worked on when that camera's next picture comes, so it costs that camera a look. Up to there a wait costs nothing but
//! the wait.

use std::collections::VecDeque;

use sw_geom::Us;

use crate::FULL_PACE_US;

/// How long after a live picture was taken the engine is still left alone.
pub const QUIET_US: Us = 30_000;
/// An answer that takes longer than this, from the moment it was asked for, is late.
pub const LATE_US: Us = FULL_PACE_US;
/// How long everything that can wait stops once live detection waits longer than usual.
pub const STOP_US: Us = 60_000_000;
/// The answers judged.
const WINDOW_US: Us = 10_000_000;
/// More than one late answer in this many is longer than usual,
const LATE_ONE_IN: usize = 10;
/// and no fewer than this many: one hiccup of a quiet camera says nothing.
const LATE_LEAST: usize = 3;

/// Why the engine is left to the cameras.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GiveWay {
    /// A live picture is there or was a moment ago: ask again in a few milliseconds.
    Moment,
    /// The cameras need all of it for now: ask again in a second.
    Cameras,
}

/// Says when work that can wait may take a turn, from how live detection does.
#[derive(Debug, Default)]
pub struct Spare {
    /// The last answers: when, and whether late.
    answers: VecDeque<(Us, bool)>,
    /// Live pictures lost so far for want of a worker, as last told.
    lost: Option<u64>,
    stopped_until_us: Option<Us>,
}

impl Spare {
    /// Nothing seen yet.
    pub fn new() -> Spare {
        Spare::default()
    }

    /// A live picture asked about `waited_us` ago was answered at `now_us`. `lost`: live pictures lost so far for want of
    /// a worker ([`Load::lost`](crate::Load)).
    pub fn answered(&mut self, now_us: Us, waited_us: Us, lost: u64) {
        while self
            .answers
            .front()
            .is_some_and(|(at, _)| !(0..WINDOW_US).contains(&now_us.saturating_sub(*at)))
        {
            self.answers.pop_front();
        }
        self.answers.push_back((now_us, waited_us > LATE_US));
        let late = self.answers.iter().filter(|(_, late)| *late).count();
        let lost_more = self.lost.is_some_and(|before| lost > before);
        self.lost = Some(lost);
        if lost_more || late >= LATE_LEAST && late * LATE_ONE_IN > self.answers.len() {
            self.stopped_until_us = Some(now_us.saturating_add(STOP_US));
            // Judged afresh after the stop.
            self.answers.clear();
        }
    }

    /// Whether a turn may begin at `now_us`. `quiet_since`: [`DetectorQueue::quiet_since`](crate::DetectorQueue).
    pub fn may_begin(&self, now_us: Us, quiet_since: Option<Us>) -> Result<(), GiveWay> {
        // A clock set back must not stop anything for longer than it says.
        let left = |until: Us| (1..=STOP_US).contains(&until.saturating_sub(now_us));
        if self.stopped_until_us.is_some_and(left) {
            return Err(GiveWay::Cameras);
        }
        match quiet_since {
            Some(at) if !(0..QUIET_US).contains(&now_us.saturating_sub(at)) => Ok(()),
            _ => Err(GiveWay::Moment),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEC: Us = 1_000_000;

    #[test]
    fn a_turn_waits_for_the_live_picture_and_a_moment_after_it() {
        let spare = Spare::new();
        assert_eq!(spare.may_begin(SEC, None), Err(GiveWay::Moment));
        assert_eq!(spare.may_begin(SEC, Some(SEC)), Err(GiveWay::Moment));
        assert_eq!(
            spare.may_begin(SEC + QUIET_US - 1, Some(SEC)),
            Err(GiveWay::Moment)
        );
        assert_eq!(spare.may_begin(SEC + QUIET_US, Some(SEC)), Ok(()));
        assert_eq!(spare.may_begin(SEC, Some(Us::MIN)), Ok(()));
    }

    #[test]
    fn late_answers_stop_it_for_a_minute() {
        let mut spare = Spare::new();
        // One in ten late is as usual.
        for n in 0..90 {
            let waited = if n % 10 == 9 { LATE_US + 1 } else { 20_000 };
            spare.answered(n * 100_000, waited, 0);
        }
        assert_eq!(spare.may_begin(9 * SEC, Some(0)), Ok(()));
        // Up to the limit isn't late.
        (0..50).for_each(|n| spare.answered(9 * SEC + n, LATE_US, 0));
        assert_eq!(spare.may_begin(10 * SEC, Some(0)), Ok(()));
        let mut at = 30 * SEC;
        for _ in 0..3 {
            assert_eq!(spare.may_begin(at, Some(0)), Ok(()));
            at += 100_000;
            spare.answered(at, LATE_US + 1, 0);
        }
        assert_eq!(spare.may_begin(at, Some(0)), Err(GiveWay::Cameras));
        assert_eq!(
            spare.may_begin(at + STOP_US - 1, Some(0)),
            Err(GiveWay::Cameras)
        );
        assert_eq!(spare.may_begin(at + STOP_US, Some(0)), Ok(()));
    }

    #[test]
    fn a_live_picture_lost_stops_it_at_once() {
        let mut spare = Spare::new();
        // What was lost before anybody looked says nothing about now.
        spare.answered(SEC, 20_000, 7);
        assert_eq!(spare.may_begin(2 * SEC, Some(0)), Ok(()));
        spare.answered(3 * SEC, 20_000, 8);
        assert_eq!(spare.may_begin(4 * SEC, Some(0)), Err(GiveWay::Cameras));
        assert_eq!(spare.may_begin(63 * SEC, Some(0)), Ok(()));
        // A clock set back an hour doesn't leave it stopped for an hour.
        spare.answered(3_700 * SEC, 20_000, 9);
        assert_eq!(spare.may_begin(100 * SEC, Some(0)), Ok(()));
    }
}
