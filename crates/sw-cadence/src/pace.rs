//! Slowing every camera down evenly when the detector can't keep up.
//!
//! Without it an overloaded [`DetectorQueue`](crate::DetectorQueue) keeps each camera's newest picture and drops the
//! one it replaces. Nothing piles up, but every picture waits for the other cameras' first, and which are dropped is
//! chance. [`Pace`] watches what the queue was offered and what it lost, and gives one interval that every camera keeps
//! between its detector runs ([`Cadence::set_pace`](crate::Cadence::set_pace)), so that fewer pictures are asked for
//! and the ones asked for are looked at promptly. A quiet camera asks for so few that the pace leaves them alone; where they
//! alone are more than the detector manages, as on a computer without a graphics card, the queue has movement go first
//! ([`DetectorQueue::set_patience`](crate::DetectorQueue::set_patience)).

use crate::QueueStats;
use sw_geom::Us;

/// The interval of a camera that is not slowed down: one 10 Hz tick.
pub const FULL_PACE_US: Us = 100_000;
/// The longest interval between a busy camera's runs, however overloaded the detector is.
pub const SLOWEST_PACE_US: Us = 1_000_000;

/// How long a camera in front of which nothing moves waits for its next look, while the cameras are slowed down and another
/// has movement ([`DetectorQueue::set_patience`](crate::DetectorQueue::set_patience)). As often as a gate schedule looks at a
/// quiet camera, and half the time an event usually goes on after the last sight of somebody, who may just be standing still.
pub const QUIET_WAIT_US: Us = 5_000_000;

/// How often the load is judged.
const WINDOW_US: Us = 1_000_000;
/// A window that lost more than one ticket in this many was overloaded.
const LOST_ONE_IN: u64 = 20;
/// Overloaded windows in a row before the cameras are slowed down, so that one hiccup changes nothing.
const OVERLOADED_WINDOWS: u32 = 2;
/// The share of the detector's measured rate the cameras are given. The rest keeps the queue short.
const SHARE: f64 = 0.9;
/// How much more the detector is taken to manage after each window without a loss, to find out when it can again.
const REGAIN: f64 = 1.02;
/// The same once it has done more than it did when it was overloaded, by [`FASTER`]: something else has let go of it, and
/// full pace should not be a minute away.
const REGAIN_FAST: f64 = 1.15;
/// The most of its rate the detector is taken to have lost after one overloaded window. The next one in a row is believed
/// whatever it says, so a stall of half a second doesn't slow the cameras to a crawl for the quarter of a minute after it.
const ONE_WINDOW_KEEPS: f64 = 0.8;
/// How far over the rate it was overloaded at is more than the measurements' own scatter.
const FASTER: f64 = 1.05;

/// Counts since the start: what the cameras asked for and what became of it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Load {
    /// Tickets offered to the queue.
    pub offered: u64,
    /// Tickets the detector took.
    pub taken: u64,
    /// Tickets lost because every worker was busy with other cameras: replaced by a newer one, or that waited too long.
    pub lost: u64,
    /// Tickets not issued because of the pace ([`FrameOutcome::held`](crate::FrameOutcome::held)).
    pub held: u64,
}

impl Load {
    /// The queue's counts with the tickets its cameras held back.
    pub fn new(queue: &QueueStats, held: u64) -> Load {
        Load {
            offered: queue.offered,
            taken: queue.taken,
            lost: queue
                .crowded_out
                .saturating_add(queue.stale_urgent)
                .saturating_add(queue.stale_routine),
            held,
        }
    }

    fn since(self, earlier: Load) -> Load {
        Load {
            offered: self.offered.saturating_sub(earlier.offered),
            taken: self.taken.saturating_sub(earlier.taken),
            lost: self.lost.saturating_sub(earlier.lost),
            held: self.held.saturating_sub(earlier.held),
        }
    }
}

/// Works out the interval every camera keeps between its detector runs.
#[derive(Debug, Default)]
pub struct Pace {
    /// When the window under way began, and the counts then.
    window: Option<(Us, Load)>,
    overloaded: u32,
    /// Runs a second the detector is taken to manage, while the cameras are slowed down.
    capacity: Option<f64>,
    /// Runs a second it did when it was last overloaded.
    overloaded_at: f64,
    /// Runs a second the cameras last wanted between them.
    wanted: f64,
    interval_us: Option<Us>,
}

impl Pace {
    /// A pace with no load seen yet: full.
    pub fn new() -> Pace {
        Pace::default()
    }

    /// The interval to keep between a camera's runs: [`FULL_PACE_US`] when the detector keeps up.
    pub fn interval_us(&self) -> Us {
        self.interval_us.unwrap_or(FULL_PACE_US)
    }

    /// Whether the cameras are slowed down.
    pub fn slowed(&self) -> bool {
        self.interval_us() > FULL_PACE_US
    }

    /// Runs a second the cameras want between them, and how many of those they get, always fewer; `None` at full pace.
    pub fn figures(&self) -> Option<(f64, f64)> {
        let given = self.wanted * FULL_PACE_US as f64 / self.interval_us() as f64;
        // At the slowest pace the cameras may still ask for more than the detector manages.
        self.capacity
            .filter(|_| self.slowed())
            .map(|capacity| (self.wanted, given.min(capacity)))
    }

    /// Forgets the load seen, for a detector that was just loaded or replaced: its first moments say nothing.
    pub fn restart(&mut self) {
        *self = Pace::default();
    }

    /// Takes the counts at `now_us`; call it often. Returns whether the interval changed, which it may once a second.
    pub fn observe(&mut self, now_us: Us, load: Load) -> bool {
        let Some((since, before)) = self.window else {
            self.window = Some((now_us, load));
            return false;
        };
        let length = now_us.saturating_sub(since);
        if (0..WINDOW_US).contains(&length) {
            return false;
        }
        self.window = Some((now_us, load));
        // A clock set back, or a gap in which nobody looked, is no measurement.
        if !(0..=3 * WINDOW_US).contains(&length) {
            return false;
        }
        let seen = load.since(before);
        // Asked and nothing done: stalled, or stopped, which says nothing about how fast it is when it runs.
        if seen.offered > 0 && seen.taken == 0 {
            return false;
        }
        let per_s = |n: u64| n as f64 * 1e6 / length as f64;
        if seen.lost.saturating_mul(LOST_ONE_IN) > seen.offered {
            self.overloaded = self.overloaded.saturating_add(1);
            if self.overloaded >= OVERLOADED_WINDOWS || self.slowed() {
                let least = match self.capacity {
                    Some(c) if self.overloaded < OVERLOADED_WINDOWS => c * ONE_WINDOW_KEEPS,
                    _ => 0.0,
                };
                self.overloaded_at = per_s(seen.taken).max(least);
                self.capacity = Some(self.overloaded_at);
            }
        } else {
            self.overloaded = 0;
            let regain = if per_s(seen.taken) > FASTER * self.overloaded_at {
                REGAIN_FAST
            } else {
                REGAIN
            };
            self.capacity = self.capacity.map(|c| c * regain);
        }
        let Some(capacity) = self.capacity else {
            return false;
        };
        let wanted = per_s(seen.offered.saturating_add(seen.held));
        self.wanted = wanted;
        let interval = FULL_PACE_US as f64 * wanted / (SHARE * capacity);
        let interval = (interval as Us).clamp(FULL_PACE_US, SLOWEST_PACE_US);
        if interval == FULL_PACE_US {
            self.capacity = None;
        }
        let before = self.interval_us();
        self.interval_us = Some(interval);
        interval != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cameras that each want `wanted` runs a second between them, and a detector that manages `capacity`: what each
    /// second offers, takes and loses at the pace of the moment.
    struct Sim {
        pace: Pace,
        load: Load,
        now: Us,
    }

    impl Sim {
        fn new() -> Sim {
            let mut pace = Pace::new();
            pace.observe(0, Load::default());
            Sim {
                pace,
                load: Load::default(),
                now: 0,
            }
        }

        fn second(&mut self, wanted: u64, capacity: u64) -> (u64, u64) {
            let offered = (wanted as f64 * FULL_PACE_US as f64 / self.pace.interval_us() as f64)
                .round() as u64;
            let taken = offered.min(capacity);
            self.load.offered += offered;
            self.load.held += wanted - offered;
            self.load.taken += taken;
            self.load.lost += offered - taken;
            self.now += WINDOW_US;
            self.pace.observe(self.now, self.load);
            (offered, taken)
        }
    }

    #[test]
    fn a_ticket_that_waited_for_its_own_camera_is_not_a_lost_one() {
        let stats = QueueStats {
            offered: 100,
            replaced: 60,
            crowded_out: 10,
            taken: 40,
            stale_urgent: 1,
            stale_routine: 2,
            ..QueueStats::default()
        };
        let load = Load::new(&stats, 5);
        assert_eq!(
            (load.offered, load.taken, load.lost, load.held),
            (100, 40, 13, 5)
        );
    }

    #[test]
    fn a_detector_that_keeps_up_is_never_slowed() {
        let mut sim = Sim::new();
        for _ in 0..100 {
            assert_eq!(sim.second(40, 46), (40, 40));
            assert!(!sim.pace.slowed());
        }
    }

    #[test]
    fn overload_slows_the_cameras_to_what_the_detector_manages_and_stays_there() {
        let mut sim = Sim::new();
        for _ in 0..3 {
            sim.second(80, 46);
        }
        let (mut lost, mut taken) = (0, 0);
        for _ in 0..120 {
            let (offered, ran) = sim.second(80, 46);
            assert!(sim.pace.slowed());
            lost += offered - ran;
            taken += ran;
        }
        let (wanted, managed) = sim.pace.figures().unwrap();
        assert!((wanted - 80.0).abs() < 1.0, "{wanted}");
        assert!((38.0..52.0).contains(&managed), "{managed}");
        // Nearly all of the detector's rate is used, and hardly a ticket is lost.
        assert!(taken > 120 * 41, "{taken}");
        assert!(lost * 50 < taken, "{lost} lost of {taken}");
    }

    /// On the way back to full pace too, where the detector is taken to manage more than the cameras are given.
    #[test]
    fn the_cameras_never_get_more_than_they_want_while_slowed() {
        let mut sim = Sim::new();
        for _ in 0..5 {
            sim.second(48, 30);
        }
        let mut seen = 0;
        while let Some((wanted, given)) = sim.pace.figures() {
            assert!(given > 0.0 && given < wanted, "{given} of {wanted}");
            sim.second(48, 200);
            seen += 1;
        }
        assert!(seen > 3, "{seen}");
        // Slower than the slowest pace can help with: what the detector does, not what it is asked for.
        for _ in 0..5 {
            sim.second(1000, 20);
        }
        let (wanted, given) = sim.pace.figures().unwrap();
        assert!((wanted, given) == (1000.0, 20.0), "{given} of {wanted}");
    }

    #[test]
    fn a_full_stall_while_slowed_does_not_quicken_the_pace() {
        let mut sim = Sim::new();
        for _ in 0..10 {
            sim.second(80, 46);
        }
        let before = sim.pace.interval_us();
        for _ in 0..20 {
            sim.second(80, 0);
        }
        assert_eq!(sim.pace.interval_us(), before);
    }

    #[test]
    fn full_pace_returns_at_once_when_the_cameras_want_less() {
        let mut sim = Sim::new();
        for _ in 0..10 {
            sim.second(80, 46);
        }
        assert!(sim.pace.slowed());
        sim.second(20, 46);
        assert!(!sim.pace.slowed());
        assert_eq!(sim.pace.figures(), None);
        // And it takes a new overload to slow them again.
        sim.second(40, 46);
        assert!(!sim.pace.slowed());
    }

    #[test]
    fn full_pace_returns_when_the_detector_has_recovered() {
        let mut sim = Sim::new();
        for _ in 0..5 {
            sim.second(40, 10);
        }
        assert!(sim.pace.slowed());
        let seconds = (1..=60).find(|_| {
            sim.second(40, 200);
            !sim.pace.slowed()
        });
        // From a quarter of full pace, well inside half a minute.
        assert!(seconds.is_some_and(|s| s <= 25), "{seconds:?}");
    }

    #[test]
    fn one_stall_while_slowed_slows_them_little_and_a_lasting_one_at_once() {
        let mut sim = Sim::new();
        for _ in 0..10 {
            sim.second(80, 46);
        }
        let before = sim.pace.interval_us();
        sim.second(80, 10);
        assert!(sim.pace.interval_us() < before * 3 / 2);
        for _ in 0..12 {
            sim.second(80, 46);
        }
        let after = sim.pace.interval_us();
        assert!(after < before * 6 / 5, "{before} then {after}");
        sim.second(80, 10);
        sim.second(80, 10);
        assert!(sim.pace.interval_us() > before * 3);
    }

    #[test]
    fn one_hiccup_changes_nothing() {
        let mut sim = Sim::new();
        sim.second(40, 46);
        sim.second(40, 5);
        assert!(!sim.pace.slowed());
        sim.second(40, 46);
        assert!(!sim.pace.slowed());
    }

    #[test]
    fn the_interval_has_a_limit_and_a_stopped_detector_or_a_clock_change_is_no_measurement() {
        let mut sim = Sim::new();
        for _ in 0..10 {
            sim.second(1000, 1);
        }
        assert_eq!(sim.pace.interval_us(), SLOWEST_PACE_US);
        // Nothing taken at all: loading or failed, which is for others to say.
        let mut sim = Sim::new();
        for _ in 0..10 {
            sim.second(40, 0);
        }
        assert!(!sim.pace.slowed());
        // Time going back, and a long gap, start a new window.
        let mut pace = Pace::new();
        let bad = Load {
            offered: 100,
            taken: 1,
            lost: 99,
            held: 0,
        };
        for now in [10_000_000, 5_000_000, 50_000_000, 100_000_000] {
            pace.observe(now, bad);
            assert!(!pace.slowed());
        }
        sim.pace.restart();
        assert_eq!(sim.pace.interval_us(), FULL_PACE_US);
    }
}
