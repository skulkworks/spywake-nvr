//! Anchor each uninterrupted RTP timeline to the receiving server's clock.
/// How far a picture's time may run past its arrival before it is held, in microseconds: room for arrival jitter
/// within the live player's budget.
const AHEAD_US: i64 = 20_000;
/// An arrival this much earlier than the last one is the server's clock stepping back, not pictures reordered. A step
/// back of up to this plus one picture's interval is taken like early arrivals: steps are shortened, not slewed.
const STEPPED_BACK_US: i64 = 100_000;
#[derive(Default)]
pub(crate) struct Clock {
    tick: Option<i64>,
    wall: Option<i64>,
    remainder: i64,
    /// The last picture's arrival, to tell when the server's clock steps back.
    arrival: Option<i64>,
    /// How far past `AHEAD_US` a time may still be after its arrival: what the server's clock stepping back (or a
    /// seeded time later than the first arrival) left the timeline ahead by. It shrinks as the slew takes the
    /// timeline down to the new clock, so pictures in a burst are held however far ahead it was, and pictures
    /// arriving late or early meanwhile cut no step short.
    allowance: i64,
}
impl Clock {
    pub fn seeded(wall: Option<i64>) -> Self {
        Self {
            wall,
            ..Default::default()
        }
    }
    pub fn reset(&mut self) {
        self.tick = None;
        self.remainder = 0;
    }
    pub fn map(&mut self, tick: i64, arrival: i64) -> i64 {
        let (wall, allowance) = match (self.tick, self.wall) {
            (Some(old), Some(wall)) => {
                let scaled = (tick - old) * 1_000_000 + self.remainder;
                self.remainder = scaled % 90_000;
                let step = scaled / 90_000;
                // The caller starts a new timeline when ticks go back (lib.rs), so a step is never negative.
                debug_assert!(step >= 0, "tick {tick} before {old}");
                let predicted = wall + step;
                // Slewed toward arrival, so the timeline follows the server's clock while each step stays close to the
                // camera's own: later by at most 0.2% of a step, earlier by up to 2% and more quickly. Some camera
                // clocks (Ring's, through ring-mqtt) run faster than 0.2%, and their times would otherwise creep ahead
                // of the server's until live viewers waited for pictures not yet due.
                let error = arrival - predicted;
                let slewed = predicted
                    + if error < 0 {
                        (error / 8).max(-step / 50)
                    } else {
                        (error / 64).min(step / 500)
                    };
                // The server's clock stepped back: the timeline is now ahead by the step, and slews down to it.
                if let Some(last) = self.arrival
                    && last - arrival > STEPPED_BACK_US
                {
                    self.allowance = self
                        .allowance
                        .saturating_add(last.saturating_add(step) - arrival);
                }
                // A picture is never taken after it arrived. Pictures sent in a burst (a camera or bridge sending
                // what it held when a stream starts) would run ahead of their arrival by the burst's length, so a time
                // more than AHEAD_US (and the allowance) after its arrival is held there, its step shortened. Times
                // still never go back, and move on by at least a microsecond a step.
                let cap = arrival
                    .saturating_add(AHEAD_US)
                    .saturating_add(self.allowance);
                let next = slewed.min(cap).max(wall + step.min(1));
                // The allowance shrinks by what the slew took off the camera's own step, not by how late a picture
                // came, so a late picture during the slew down cuts no later step short. A held picture takes
                // nothing off it: its arrival was early, not the clock.
                let taken = if next == slewed {
                    predicted - slewed
                } else {
                    0
                };
                (next, self.allowance.saturating_sub(taken.max(0)))
            }
            // A seeded or earlier time later than this arrival is kept, and the timeline slews down from it.
            (_, last) => {
                let wall = arrival.max(last.unwrap_or(i64::MIN));
                (wall, wall - arrival)
            }
        };
        // Caught up with the server's clock: nothing more to slew down.
        self.allowance = if wall <= arrival { 0 } else { allowance.max(0) };
        self.wall = Some(wall);
        self.tick = Some(tick);
        self.arrival = Some(arrival);
        wall
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    /// Ticks for `us` microseconds of a camera clock running `ppm` parts per million fast.
    fn ticks(us: i64, ppm: i64) -> i64 {
        (i128::from(us) * 90_000 * i128::from(1_000_000 + ppm) / 1_000_000_000_000) as i64
    }
    /// Whether a picture's time moved on by `delta` for a camera step of `step`: later by at most 0.2%, earlier by
    /// at most 2%.
    fn slewed(step: i64, delta: i64) -> bool {
        delta - step <= step / 500 + 1 && step - delta <= step / 50 + 1
    }
    #[test]
    fn clock_steps_and_session_reset() {
        let mut c = Clock::default();
        assert_eq!(c.map(0, 2_000_000), 2_000_000);
        assert_eq!(c.map(90_000, 200_000_000), 3_002_000);
        assert_eq!(c.map(180_000, 100), 3_982_000);
        assert_eq!(c.map(180_000, 200), 3_982_000);
        c.reset();
        assert_eq!(c.map(-500, 200), 3_982_000);
        // A new timeline after a reset starts from its arrival when that is later.
        c.reset();
        assert_eq!(c.map(7, 5_000_000), 5_000_000);
        assert_eq!(c.map(3_607, 5_040_000), 5_040_000);
    }

    /// Clocks 0.5% fast and 0.5% slow, at 14 pictures a second for ten minutes. No time is more than a few
    /// milliseconds after its arrival (the old slew ended 1.8 s ahead with the fast one), the fast one stays at its
    /// arrivals, times never go back, and each step stays within the slew.
    #[test]
    fn a_camera_clock_running_fast_or_slow_follows_arrival() {
        for ppm in [5_000, -5_000] {
            let mut c = Clock::default();
            let period = 71_428;
            let mut last: Option<(i64, i64)> = None;
            let mut lead = 0;
            for n in 0..(14 * 600) {
                let arrival = 1_000_000 + n * period;
                let tick = ticks(n * period, ppm);
                let wall = c.map(tick, arrival);
                lead = wall - arrival;
                assert!(
                    lead <= 5_000,
                    "{ppm} ppm: time {wall} {lead} µs after its arrival {arrival}"
                );
                if let Some((old_wall, old_tick)) = last {
                    let step = (tick - old_tick) * 1_000_000 / 90_000;
                    let delta = wall - old_wall;
                    assert!(
                        slewed(step, delta),
                        "{ppm} ppm: step {step} µs, delta {delta} µs"
                    );
                }
                last = Some((wall, tick));
            }
            // A fast clock is held at its arrivals; a slow one falls behind by what it loses beyond 0.2%, as before.
            if ppm > 0 {
                assert!(
                    lead > -50_000,
                    "{ppm} ppm: time fell {} µs behind arrival",
                    -lead
                );
            }
        }
    }

    /// A two-second group of pictures sent in 50 ms when a stream starts, two in the same microsecond, then pictures
    /// as they come: no time is more than AHEAD_US after its arrival (give or take the microsecond each step moves
    /// on), times always move on, and once the burst is over they follow the arrivals again within the slew.
    #[test]
    fn a_burst_at_the_start_is_held_near_its_arrival() {
        let mut c = Clock::default();
        let mut last = None;
        for n in 0..600_i64 {
            let arrival = match n {
                0..10 => 1_000_000 + n * 1_000,
                10..50 => 1_000_000 + (n - 1) * 1_000,
                _ => 1_049_000 + (n - 49) * 40_000,
            };
            let wall = c.map(n * 3_600, arrival);
            assert!(
                wall - arrival <= AHEAD_US + 50,
                "picture {n}: {} µs after its arrival",
                wall - arrival
            );
            if let Some(old) = last {
                assert!(wall > old, "picture {n}: time did not move on");
                if n >= 60 {
                    assert!(
                        slewed(40_000, wall - old),
                        "picture {n}: delta {}",
                        wall - old
                    );
                }
            }
            if n >= 500 {
                assert!(
                    (wall - arrival).abs() < 2_000,
                    "picture {n}: {} µs from arrival",
                    wall - arrival
                );
            }
            last = Some(wall);
        }
    }

    /// A first time seeded a second after the first arrival (a restart after the server's clock stepped back), then
    /// a burst: the burst is held near the seeded time, and the timeline slews down to the arrivals.
    #[test]
    fn a_seeded_time_after_the_arrivals_is_slewed_down_and_a_burst_held() {
        let mut c = Clock::seeded(Some(2_000_000));
        let mut last = i64::MIN;
        for n in 0..3_000_i64 {
            let arrival = if n < 50 {
                1_000_000 + n * 1_000
            } else {
                1_049_000 + (n - 49) * 40_000
            };
            let wall = c.map(n * 3_600, arrival);
            assert!(wall > last, "picture {n}: time did not move on");
            if n >= 60 {
                assert!(
                    slewed(40_000, wall - last),
                    "picture {n}: delta {}",
                    wall - last
                );
            }
            assert!(
                wall - arrival <= 1_000_000 + AHEAD_US,
                "picture {n}: {} µs after its arrival",
                wall - arrival
            );
            last = wall;
        }
        assert!(c.allowance < 1_000 && last - c.arrival.unwrap_or(0) <= AHEAD_US);
    }

    /// Arrivals 0 to 40 ms late at random on an accurate clock, with several seeds: times hold near the earliest
    /// arrivals and, once settled, each step stays within the slew.
    #[test]
    fn late_arrivals_move_times_by_little() {
        for start in [7_u64, 11, 12_345, 99_999] {
            let mut c = Clock::default();
            let period = 40_000;
            let mut seed = start;
            let mut last: Option<i64> = None;
            for n in 0..10_000 {
                seed = seed
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                let late = ((seed >> 33) % 40_000) as i64;
                let wall = c.map(n * 3_600, 1_000_000 + n * period + late);
                let ideal = 1_000_000 + n * period;
                // The first picture sets the time from its own arrival, however late, and the next few may be held
                // to theirs; settled, times sit near the earliest arrivals.
                if n >= 200 {
                    assert!(
                        wall - ideal < 10_000 && wall - ideal > -1_000,
                        "seed {start}, picture {n}: {} µs from capture",
                        wall - ideal
                    );
                    if let Some(old) = last {
                        assert!(
                            slewed(period, wall - old),
                            "seed {start}, picture {n}: delta {}",
                            wall - old
                        );
                    }
                }
                last = Some(wall);
            }
        }
    }

    /// The server's clock stepping back an hour or half a second, or forward an hour: times move by exactly the slew
    /// (2% earlier, 0.2% later) until they reach the new clock, with no step cut short when they do, and never go
    /// back.
    #[test]
    fn a_host_clock_step_is_slewed_not_followed() {
        for jump in [-3_600_000_000, -500_000, 3_600_000_000] {
            let mut c = Clock::default();
            let mut last = None;
            for n in 0..1_000 {
                let arrival = 1_000_000 + n * 40_000 + if n >= 100 { jump } else { 0 };
                let wall = c.map(n * 3_600, arrival);
                if let Some(old) = last {
                    let delta = wall - old;
                    if n >= 100 && wall - arrival > AHEAD_US {
                        assert_eq!(delta, 39_200, "{jump}: picture {n}");
                    } else if n >= 100 && jump > 0 {
                        assert_eq!(delta, 40_080, "{jump}: picture {n}");
                    } else {
                        assert!(slewed(40_000, delta), "{jump}: picture {n}: delta {delta}");
                    }
                }
                last = Some(wall);
            }
            if jump == -500_000 {
                assert!(
                    last.is_some_and(|w| (w - (1_000_000 + 999 * 40_000 + jump)).abs() < 2_000)
                );
            }
        }
    }

    /// The server's clock stepping back an hour, with pictures arriving 0 to 70 ms late at random while the timeline
    /// slews down: every step is exactly the 2% slew, none cut short by a late picture followed by an early one.
    #[test]
    fn late_pictures_during_the_slew_down_cut_no_step_short() {
        let mut c = Clock::default();
        let mut seed = 3_u64;
        let mut last = None;
        for n in 0..5_000_i64 {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let late = ((seed >> 33) % 70_000) as i64;
            let arrival = 1_000_000 + n * 40_000 + if n >= 100 { late - 3_600_000_000 } else { 0 };
            let wall = c.map(n * 3_600, arrival);
            if let Some(old) = last
                && n > 100
            {
                assert_eq!(wall - old, 39_200, "picture {n}");
            }
            last = Some(wall);
        }
    }
}
