use std::fmt;

use sw_geom::{ClassCode, Rect, Us};

use crate::pace::FULL_PACE_US;

const GRID_TOLERANCE_US: Us = 1;
const TICK_US: i128 = 100_000;
const EPOCH_GAP_US: u64 = 2_000_000;
const GATE_REFRESH_US: Us = 5_000_000;
const GATE_FLOOR_REFRESH_US: Us = 1_000_000;
const GATE_HOLD_US: i128 = 1_000_000;
const HISTORY_WINDOW_US: Us = 6_000_000;
const FOLLOWUP_RUNS: u8 = 4;

/// Base detection rate in hertz for a steady schedule (must divide 10).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct BaseRate(u8);

impl BaseRate {
    /// Builds a base rate from `hz`, returning [`CadenceError::BadRate`] unless `hz` divides 10
    /// (`1`, `2`, `5`, or `10`).
    pub fn new(hz: u8) -> Result<BaseRate, CadenceError> {
        if hz > 0 && 10u8.is_multiple_of(hz) {
            Ok(Self(hz))
        } else {
            Err(CadenceError::BadRate)
        }
    }

    /// Returns the base rate in hertz.
    pub fn hz(self) -> u8 {
        self.0
    }
}

/// Detector scheduling policy for one camera.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Schedule {
    /// Motion-gated schedule with a 5-second periodic refresh.
    #[default]
    Gate,
    /// Motion-gated schedule with a 1-second periodic refresh.
    GateFloor1,
    /// Fixed base-rate schedule with optional track and motion-gate boosts.
    Steady {
        /// Base detection rate in hertz.
        base: BaseRate,
        /// Whether motion regions hold a 1-second boost window.
        gate_boost: bool,
    },
}

impl Schedule {
    /// Parses a schedule by name: `gate`, `gate-floor-1`, `steady-1`, `steady-2` (also `steady`),
    /// `steady-1-gate`, `steady-2-gate`, or `always-10`.
    pub fn named(name: &str) -> Result<Schedule, CadenceError> {
        match name {
            "gate" => Ok(Self::Gate),
            "gate-floor-1" => Ok(Self::GateFloor1),
            "steady-1" => Ok(Self::Steady {
                base: BaseRate(1),
                gate_boost: false,
            }),
            "steady" | "steady-2" => Ok(Self::Steady {
                base: BaseRate(2),
                gate_boost: false,
            }),
            "steady-1-gate" => Ok(Self::Steady {
                base: BaseRate(1),
                gate_boost: true,
            }),
            "steady-2-gate" => Ok(Self::Steady {
                base: BaseRate(2),
                gate_boost: true,
            }),
            "always-10" => Ok(Self::Steady {
                base: BaseRate(10),
                gate_boost: false,
            }),
            _ => Err(CadenceError::Unknown(name.to_owned())),
        }
    }

    /// Returns the canonical name of this schedule.
    ///
    /// For non-standard [`Schedule::Steady`] combinations constructed directly from [`BaseRate`],
    /// returns `"steady-5"`, `"steady-5-gate"`, or `"steady-10-gate"`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Gate => "gate",
            Self::GateFloor1 => "gate-floor-1",
            Self::Steady {
                base: BaseRate(1),
                gate_boost: false,
            } => "steady-1",
            Self::Steady {
                base: BaseRate(2),
                gate_boost: false,
            } => "steady-2",
            Self::Steady {
                base: BaseRate(5),
                gate_boost: false,
            } => "steady-5",
            Self::Steady {
                base: BaseRate(10),
                gate_boost: false,
            } => "always-10",
            Self::Steady {
                base: BaseRate(1),
                gate_boost: true,
            } => "steady-1-gate",
            Self::Steady {
                base: BaseRate(2),
                gate_boost: true,
            } => "steady-2-gate",
            Self::Steady {
                base: BaseRate(5),
                gate_boost: true,
            } => "steady-5-gate",
            Self::Steady {
                base: BaseRate(10),
                gate_boost: true,
            } => "steady-10-gate",
            Self::Steady { .. } => "steady",
        }
    }

    /// Returns whether this schedule consumes motion regions to trigger or boost runs.
    pub fn uses_motion(self) -> bool {
        matches!(
            self,
            Self::Gate
                | Self::GateFloor1
                | Self::Steady {
                    gate_boost: true,
                    ..
                }
        )
    }

    /// Returns whether this schedule uses the gate tracker lifetime (`true` for gate schedules,
    /// `false` for steady schedules).
    pub fn gate_lifetime(self) -> bool {
        matches!(self, Self::Gate | Self::GateFloor1)
    }
}

/// Reason a detector ticket was issued.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    /// Motion regions arrived on a gate schedule.
    Motion,
    /// Periodic refresh fell due on a gate schedule.
    Refresh,
    /// Follow-up tick inside a tentative-track burst on a gate schedule.
    FollowUp,
    /// Base-rate tick on a steady schedule.
    Base,
    /// Track-driven boost tick on a steady schedule.
    TrackBoost,
    /// Motion-gate boost tick on a steady schedule.
    GateBoost,
    /// Wake hint from a camera-side event (raises cadence without lowering it).
    Hint,
}

/// Role of a ticket within a gate follow-up burst.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Burst {
    /// Not part of a running follow-up burst; a tentative sighting starts one.
    Normal,
    /// Follow-up tick belonging to the burst started at this cycle time in microseconds.
    Follow(Us),
}

/// One scheduled detector run for a camera.
#[derive(Clone, Debug, PartialEq)]
pub struct Ticket {
    /// Picture timestamp in microseconds.
    pub at_us: Us,
    /// Epoch of the cadence state that issued this ticket.
    pub epoch: u64,
    /// Primary reason this ticket was issued.
    pub cause: Cause,
    /// Whether this ticket carries a periodic refresh.
    pub refresh: bool,
    /// Follow-up burst state of this ticket.
    pub burst: Burst,
    /// Tracker busy class at this tick on a steady schedule, if any.
    pub busy_class: Option<ClassCode>,
    /// Whether the motion-gate boost window was active at this tick on a steady schedule.
    pub gate_busy: bool,
    /// Distinct motion regions accumulated since the previous ticket.
    pub regions: Vec<Rect>,
    /// Motion regions per picture since the last ticket (gate schedules), oldest first.
    pub history: Vec<(Us, Vec<Rect>)>,
    /// The interval between runs asked of the camera when this ticket was issued ([`Cadence::set_pace`]), or the widest
    /// that held a picture back since the ticket before it, or that of a ticket it took in. The run is judged by it,
    /// whatever the pace has become by the time the detector is done.
    pub pace_us: Us,
}

impl Ticket {
    /// Merges an older unrun ticket into `self` (the newer ticket), matching the prototype's
    /// `Ticket::replace`.
    ///
    /// Leaves `self` unchanged if `older.epoch != self.epoch`. Retains `older`'s motion history
    /// entries within 6 seconds of `self.at_us`, preserves `older.refresh` and any distinct
    /// regions, keeps `self.burst` unchanged, promotes `self.cause` to [`Cause::Motion`] if
    /// `older.cause` is [`Cause::Motion`], and promotes [`Cause::FollowUp`] to [`Cause::Refresh`]
    /// when a refresh is carried. Keeps the wider pace of the two.
    pub fn absorb(&mut self, mut older: Ticket) {
        if older.epoch != self.epoch {
            return;
        }
        let cutoff = self.at_us.saturating_sub(HISTORY_WINDOW_US);
        older.history.retain(|(t, _)| *t >= cutoff);
        older.history.append(&mut self.history);
        self.history = older.history;
        // Keep an older refresh, so its parked tracks still count a miss and the refresh timer
        // is not starved, and every motion region from the dropped offer. What the tick is to
        // the burst is always the newer offer's: a newer motion offer is never demoted to an
        // older follow-up, and a newer follow-up merged with a refresh still acts as that
        // follow-up.
        self.refresh |= older.refresh;
        self.pace_us = self.pace_us.max(older.pace_us);
        for region in older.regions {
            if !self.regions.contains(&region) {
                self.regions.push(region);
            }
        }
        if older.cause == Cause::Motion {
            self.cause = Cause::Motion;
        } else if older.cause == Cause::Hint && !self.urgent() {
            self.cause = Cause::Hint;
        } else if self.refresh && self.cause == Cause::FollowUp {
            self.cause = Cause::Refresh;
        }
    }

    /// Returns whether this ticket is a follow-up inside a running burst.
    pub fn in_burst(&self) -> bool {
        matches!(self.burst, Burst::Follow(_))
    }

    /// Returns whether this ticket is urgent (`Motion`, `FollowUp`, `TrackBoost`, `GateBoost`,
    /// `Hint`) rather than routine (`Base`, `Refresh`).
    pub fn urgent(&self) -> bool {
        matches!(
            self.cause,
            Cause::Motion | Cause::FollowUp | Cause::TrackBoost | Cause::GateBoost | Cause::Hint
        )
    }
}

/// Result of feeding one picture into [`Cadence::frame`].
#[derive(Clone, Debug, PartialEq)]
pub struct FrameOutcome {
    /// Whether this picture started a new epoch.
    pub new_epoch: bool,
    /// The detector ticket issued for this picture, if any.
    pub ticket: Option<Ticket>,
    /// This picture would have had a ticket, but it came sooner after the last one than the pace allows
    /// ([`Cadence::set_pace`]).
    pub held: bool,
}

/// Errors returned when constructing rates or schedules.
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum CadenceError {
    /// Base rate does not divide 10.
    #[error("base rate must divide 10")]
    BadRate,
    /// Schedule name is not recognised.
    #[error("unknown schedule {0}")]
    Unknown(String),
}

/// Maps a picture timestamp in microseconds to its 10 Hz tick index: `floor((at_us + 1) / 100_000)`.
pub fn tick(at_us: Us) -> i64 {
    ((i128::from(at_us) + i128::from(GRID_TOLERANCE_US)).div_euclid(TICK_US)) as i64
}

#[derive(Clone, Copy, Debug, Default)]
struct RefreshTimer {
    last_wake: Option<Us>,
}

impl RefreshTimer {
    fn refresh_due(&self, at_us: Us, interval_us: Us) -> bool {
        self.last_wake.is_none_or(|last| {
            at_us < last
                || i128::from(at_us) - i128::from(last) + i128::from(GRID_TOLERANCE_US)
                    >= i128::from(interval_us)
        })
    }

    fn offered(&mut self, at_us: Us) {
        self.last_wake = Some(at_us);
    }

    #[cfg(test)]
    fn should_wake(&self, changed: bool, at_us: Us) -> bool {
        changed || self.refresh_due(at_us, GATE_REFRESH_US)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Followups {
    cycle: Us,
    remaining: u8,
}

impl Followups {
    fn pending(&self) -> bool {
        self.remaining > 0
    }

    /// A due refresh is never swallowed by a follow-up: inside a burst it runs as both, so the
    /// burst loses one run instead of gaining one.
    fn offer(&mut self, refresh: bool) -> (bool, Burst) {
        let burst = if self.remaining > 0 {
            self.remaining -= 1;
            Burst::Follow(self.cycle)
        } else {
            Burst::Normal
        };
        (refresh, burst)
    }

    fn feedback(&mut self, burst: Burst, followup_needed: bool, at_us: Us) {
        match burst {
            // A tentative sighting outside a burst, on motion or on a refresh, starts four
            // bounded follow-ups.
            Burst::Normal if followup_needed && self.remaining == 0 => {
                self.cycle = at_us;
                self.remaining = FOLLOWUP_RUNS;
            }
            // A follow-up, refresh or not, ends its burst only on a result with no tentative
            // track still alive; it never lengthens the burst.
            Burst::Follow(cycle) if cycle == self.cycle && !followup_needed => {
                self.remaining = 0;
            }
            _ => {}
        }
    }
}

/// Per-camera detector cadence state machine.
pub struct Cadence {
    schedule: Schedule,
    phase: i64,
    fixed: bool,
    last_tick: Option<i64>,
    last_frame: Option<Us>,
    /// See [`Cadence::bridge_gap`]; taken by the next picture.
    bridge_us: Option<Us>,
    epoch: u64,
    reset_pending: bool,
    refresh: RefreshTimer,
    follow: Followups,
    regions: Vec<Rect>,
    /// Whether anything moved since the last tick.
    moved: bool,
    history: Vec<(Us, Vec<Rect>)>,
    gate_until: Option<i128>,
    hint_until: Option<i128>,
    /// See [`Cadence::set_pace`].
    pace_us: Us,
    /// The widest pace that held a picture back since the last ticket.
    held_us: Us,
    /// The earliest time of the next paced ticket.
    next_us: Option<i128>,
    /// See [`Cadence::set_boost`].
    boost_us: Us,
    /// The tick of the last ticket on a steady schedule.
    issued_tick: Option<i64>,
    discarded: u64,
}

impl fmt::Debug for Cadence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cadence")
            .field("schedule", &self.schedule)
            .field("phase", &self.phase)
            .field("fixed", &self.fixed)
            .field("last_tick", &self.last_tick)
            .field("last_frame", &self.last_frame)
            .field("bridge_us", &self.bridge_us)
            .field("epoch", &self.epoch)
            .field("reset_pending", &self.reset_pending)
            .field("refresh", &self.refresh)
            .field("follow", &self.follow)
            .field("regions", &self.regions.len())
            .field("history", &self.history.len())
            .field("gate_until", &self.gate_until)
            .field("hint_until", &self.hint_until)
            .field("pace_us", &self.pace_us)
            .field("held_us", &self.held_us)
            .field("next_us", &self.next_us)
            .field("boost_us", &self.boost_us)
            .field("issued_tick", &self.issued_tick)
            .field("discarded", &self.discarded)
            .finish()
    }
}

/// Boost window duration for a camera-event wake hint (1 second).
pub const HINT_WINDOW_US: Us = GATE_HOLD_US as Us;

impl Cadence {
    /// Builds a cadence state machine for `camera` out of `cameras` using `schedule`.
    ///
    /// Phase stagger follows the prototype: `round(camera * 10 / (cameras * base hz))`. A `cameras`
    /// value of `0` is treated as `1`, and `camera` is taken modulo `cameras`, so no input divides
    /// by zero or panics.
    pub fn new(schedule: Schedule, camera: usize, cameras: usize) -> Cadence {
        let cameras = cameras.max(1);
        let camera = camera % cameras;
        let phase = match schedule {
            Schedule::Gate | Schedule::GateFloor1 => 0,
            Schedule::Steady { base, .. } => {
                ((camera as f64 * 10.0) / (cameras as f64 * f64::from(base.hz()))).round() as i64
            }
        };
        Self {
            schedule,
            phase,
            fixed: false,
            last_tick: None,
            last_frame: None,
            bridge_us: None,
            epoch: 0,
            reset_pending: false,
            refresh: RefreshTimer::default(),
            follow: Followups::default(),
            regions: Vec::new(),
            moved: false,
            history: Vec::new(),
            gate_until: None,
            hint_until: None,
            pace_us: FULL_PACE_US,
            held_us: 0,
            next_us: None,
            boost_us: FULL_PACE_US,
            issued_tick: None,
            discarded: 0,
        }
    }

    /// Builds a fixed-load cadence running steady at `base` hertz with boosting disabled.
    pub fn fixed(base: BaseRate, camera: usize, cameras: usize) -> Cadence {
        let mut cadence = Self::new(
            Schedule::Steady {
                base,
                gate_boost: false,
            },
            camera,
            cameras,
        );
        cadence.fixed = true;
        cadence
    }

    /// Returns the schedule this cadence runs.
    pub fn schedule(&self) -> Schedule {
        self.schedule
    }

    /// Returns the current epoch number.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Keeps at least `interval_us` between this camera's tickets on average, from the next picture on; at most
    /// [`FULL_PACE_US`] is no limit. What a schedule promises whatever happens is never held back: a base rate under
    /// 10 a second, and a gate schedule's refresh. The motion of a picture held back goes with the next ticket.
    pub fn set_pace(&mut self, interval_us: Us) {
        self.pace_us = interval_us;
    }

    /// How far apart the looks for the tracker's busy class are at least, from the next picture on: [`FULL_PACE_US`] or less is
    /// one every tick. While the camera is slowed down the wider of this and the pace holds, so what needs fewer looks gives
    /// way to what needs them all, and waits no longer than that. A look for any other reason comes as it would.
    pub fn set_boost(&mut self, every_us: Us) {
        self.boost_us = every_us;
    }

    /// Whether a ticket at `at_us` comes too soon for the pace.
    fn too_soon(&self, at_us: Us) -> bool {
        self.pace_us > FULL_PACE_US
            && self
                .next_us
                .is_some_and(|next| i128::from(at_us) + i128::from(GRID_TOLERANCE_US) < next)
    }

    /// Notes a ticket at `at_us`. The next is due one interval after this one was, so a grid of pictures that doesn't
    /// match the interval still gives the asked rate; time not used is not saved up.
    fn paced(&mut self, at_us: Us) {
        let (at, every) = (i128::from(at_us), i128::from(self.pace_us));
        self.next_us = Some(match self.next_us {
            Some(next) if next <= at && next + every > at => next + every,
            _ => at + every,
        });
    }

    fn clear_epoch_state(&mut self) {
        self.last_tick = None;
        self.held_us = 0;
        self.next_us = None;
        self.issued_tick = None;
        self.gate_until = None;
        self.hint_until = None;
        self.regions.clear();
        self.moved = false;
        self.history.clear();
        self.refresh = RefreshTimer::default();
        self.follow = Followups::default();
    }

    /// Records a wake hint from a camera-side event at `at_us`, arriving at `now_us`.
    ///
    /// Returns `false` without applying the hint if the event time is already past the 1-second
    /// boost window (`now_us >= at_us + HINT_WINDOW_US`, or the camera's last analysed frame is
    /// already at or past that deadline). Otherwise holds the 1-second boost window on gate and
    /// steady schedules (never lowering cadence, no-op on fixed or 10 Hz schedules) and returns
    /// `true`.
    pub fn hint(&mut self, at_us: Us, now_us: Us) -> bool {
        let effective_at = at_us.min(now_us);
        let until = i128::from(effective_at) + GATE_HOLD_US;
        if i128::from(now_us) >= until
            || self
                .last_frame
                .is_some_and(|last| i128::from(last) >= until)
        {
            return false;
        }
        if !self.fixed {
            self.hint_until = Some(self.hint_until.map_or(until, |prev| prev.max(until)));
        }
        true
    }

    /// Advances the cadence by one picture at `at_us` with motion `regions` and the tracker's
    /// `busy_class` (ignored by gate schedules, fixed cadences, and 10 Hz schedules).
    pub fn frame(
        &mut self,
        at_us: Us,
        regions: &[Rect],
        busy_class: Option<ClassCode>,
    ) -> FrameOutcome {
        let new_epoch = self.starts_epoch(at_us);
        if new_epoch {
            if self.reset_pending {
                self.reset_pending = false;
            } else {
                self.epoch = self.epoch.wrapping_add(1);
            }
            self.clear_epoch_state();
        }
        self.last_frame = Some(at_us);
        self.bridge_us = None;
        if self.schedule.gate_lifetime() {
            self.history.push((at_us, regions.to_vec()));
        }
        for &region in regions {
            if !self.regions.contains(&region) {
                self.regions.push(region);
            }
        }
        if !regions.is_empty() {
            self.moved = true;
            self.gate_until = Some(i128::from(at_us) + GATE_HOLD_US);
        }
        let none = |held| FrameOutcome {
            new_epoch,
            ticket: None,
            held,
        };
        let slot = tick(at_us);
        if self.last_tick.is_some_and(|prev| slot <= prev) {
            return none(false);
        }
        self.last_tick = Some(slot);
        let moved = std::mem::take(&mut self.moved);

        let mut ticket_busy_class = None;
        let mut gate_busy = false;
        let hint_active = self
            .hint_until
            .is_some_and(|until| i128::from(at_us) + i128::from(GRID_TOLERANCE_US) < until);
        let (cause, refresh, burst) = match self.schedule {
            Schedule::Gate | Schedule::GateFloor1 => {
                let motion = !self.regions.is_empty();
                let interval = match self.schedule {
                    Schedule::GateFloor1 => GATE_FLOOR_REFRESH_US,
                    _ => GATE_REFRESH_US,
                };
                let due = self.refresh.refresh_due(at_us, interval);
                if !motion && !hint_active && !due && !self.follow.pending() {
                    return none(false);
                }
                if !due && self.too_soon(at_us) {
                    self.held_us = self.held_us.max(self.pace_us);
                    // Motion held back before this tick waits for the next ticket, and was counted when it was held.
                    return none(moved || hint_active);
                }
                // A due refresh runs as a refresh, carried by a motion offer or standing in for a
                // follow-up, and only a refresh restarts the refresh timer.
                let (refresh, burst) = self.follow.offer(due);
                if refresh {
                    self.refresh.offered(at_us);
                }
                let cause = if motion {
                    Cause::Motion
                } else if hint_active {
                    Cause::Hint
                } else if due {
                    Cause::Refresh
                } else {
                    Cause::FollowUp
                };
                (cause, refresh, burst)
            }
            Schedule::Steady { base, gate_boost } => {
                if !self.fixed && base.hz() < 10 {
                    ticket_busy_class = busy_class;
                }
                let moved_lately = self
                    .gate_until
                    .is_some_and(|until| i128::from(at_us) + i128::from(GRID_TOLERANCE_US) < until);
                gate_busy = gate_boost && moved_lately;
                let period = 10_i128 / i128::from(base.hz());
                let base_due = (i128::from(slot) - i128::from(self.phase)).rem_euclid(period) == 0;
                // Slowed down, the base looks of quiet cameras alone can be more than the detector manages. Movement then
                // says where one is worth most, whatever the schedule: it asks for no more of them, but they go first.
                let first = self.pace_us > FULL_PACE_US && !self.fixed;
                // What is known needs its looks further apart, counted from the last one, whatever that was for. They come more
                // often than the base rate, so its own slots would only add looks between them. One that comes too soon isn't
                // wanted, so the pace holds nothing back.
                let looked_lately = self.issued_tick.is_some_and(|last| {
                    i128::from(slot.saturating_sub(last)) * TICK_US < i128::from(self.boost_us)
                });
                if looked_lately
                    && ticket_busy_class.is_some()
                    && !gate_busy
                    && !hint_active
                    && (!base_due || i128::from(self.boost_us) <= period * TICK_US)
                {
                    return none(false);
                }
                let cause = if base_due && !first {
                    Cause::Base
                } else if ticket_busy_class.is_some() {
                    Cause::TrackBoost
                } else if gate_busy || (base_due && moved_lately) {
                    Cause::GateBoost
                } else if !self.fixed && base.hz() < 10 && hint_active {
                    Cause::Hint
                } else if base_due {
                    Cause::Base
                } else {
                    return none(false);
                };
                if (!base_due || base.hz() == 10) && self.too_soon(at_us) {
                    self.held_us = self.held_us.max(self.pace_us);
                    return none(true);
                }
                self.issued_tick = Some(slot);
                (cause, false, Burst::Normal)
            }
        };

        self.paced(at_us);
        FrameOutcome {
            new_epoch,
            held: false,
            ticket: Some(Ticket {
                at_us,
                epoch: self.epoch,
                cause,
                refresh,
                burst,
                busy_class: ticket_busy_class,
                gate_busy,
                regions: std::mem::take(&mut self.regions),
                history: std::mem::take(&mut self.history),
                pace_us: self.pace_us.max(std::mem::take(&mut self.held_us)),
            }),
        }
    }

    /// Records a finished detector run for `ticket`.
    ///
    /// Returns `false` and ignores the completion when `ticket.epoch != self.epoch` (any stale or
    /// mismatched epoch).
    pub fn complete(&mut self, ticket: &Ticket, followup_needed: bool) -> bool {
        if self.epoch != ticket.epoch {
            return false;
        }
        if self.schedule.gate_lifetime() {
            self.follow
                .feedback(ticket.burst, followup_needed, ticket.at_us);
        }
        true
    }

    /// Records a ticket discarded unrun by the queue without changing scheduling state.
    pub fn discarded(&mut self, ticket: &Ticket) {
        let _ = ticket;
        self.discarded = self.discarded.saturating_add(1);
    }

    /// How many tickets [`Cadence::discarded`] has recorded since this value was made (saturating).
    pub fn discards(&self) -> u64 {
        self.discarded
    }

    /// Returns whether a picture at `at_us` would start a new epoch: a pending [`Cadence::reset`],
    /// time going backwards (`at_us < prev`), or a gap strictly over `2_000_000` microseconds in
    /// whole microseconds (over the limit given to [`Cadence::bridge_gap`], when that is longer).
    pub fn starts_epoch(&self, at_us: Us) -> bool {
        let limit = self
            .bridge_us
            .map_or(EPOCH_GAP_US, |us| us.unsigned_abs().max(EPOCH_GAP_US));
        self.reset_pending
            || self
                .last_frame
                .is_some_and(|prev| at_us < prev || at_us.abs_diff(prev) > limit)
    }

    /// Says that the pictures missing before the next one were lost on their way here, not that their source stopped:
    /// the next picture continues the epoch across a gap of at most `limit_us`. It never shortens the usual limit,
    /// holds for one picture, and changes nothing about a pending [`Cadence::reset`] or time going backwards.
    pub fn bridge_gap(&mut self, limit_us: Us) {
        self.bridge_us = Some(limit_us.max(0));
    }

    /// Advances the epoch and clears buffered state immediately so in-flight tickets are rejected
    /// right away and the next picture starts the new epoch (`new_epoch: true`) whatever its time.
    ///
    /// Calling `reset` more than once before the next picture advances the epoch once.
    pub fn reset(&mut self) {
        if !self.reset_pending {
            self.epoch = self.epoch.wrapping_add(1);
            self.reset_pending = true;
        }
        self.last_frame = None;
        self.clear_epoch_state();
    }

    /// Motion regions buffered since the last ticket (gate schedules), oldest first.
    pub fn pending_history(&self) -> &[(Us, Vec<Rect>)] {
        &self.history
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn us(seconds: f64) -> Us {
        (seconds * 1e6).round() as Us
    }

    fn rect(left: f32, top: f32, right: f32, bottom: f32) -> Rect {
        Rect::from_corners(left, top, right, bottom).unwrap()
    }

    fn make_ticket(at_us: Us, region: Rect, cause: Cause, refresh: bool, burst: Burst) -> Ticket {
        Ticket {
            at_us,
            epoch: 0,
            cause,
            refresh,
            burst,
            busy_class: None,
            gate_busy: false,
            regions: vec![region],
            history: vec![(at_us, vec![region])],
            pace_us: FULL_PACE_US,
        }
    }

    // --- The scheduler ---

    #[test]
    fn a_replaced_ticket_keeps_its_refresh_and_regions() {
        let (a, b) = (rect(0.0, 0.0, 0.1, 0.1), rect(0.5, 0.5, 0.6, 0.6));
        let older = make_ticket(us(1.0), a, Cause::Refresh, true, Burst::Normal);
        let mut newer = make_ticket(us(1.1), b, Cause::Motion, false, Burst::Normal);
        newer.absorb(older);
        assert!(newer.refresh);
        assert_eq!(newer.burst, Burst::Normal);
        assert_eq!(newer.regions, [b, a]);
        assert_eq!(newer.history.len(), 2);
        assert_eq!(newer.cause, Cause::Motion);
    }

    #[test]
    fn a_newer_motion_offer_is_never_demoted_to_an_older_follow_up() {
        let (a, b) = (rect(0.0, 0.0, 0.1, 0.1), rect(0.5, 0.5, 0.6, 0.6));
        let older = make_ticket(us(1.0), a, Cause::FollowUp, false, Burst::Follow(us(0.6)));
        let mut newer = make_ticket(us(1.1), b, Cause::Motion, false, Burst::Normal);
        newer.absorb(older);
        assert!(!newer.refresh);
        assert_eq!(newer.burst, Burst::Normal);
        // Its tentative sighting arms follow-ups, as an unmerged motion offer would.
        let mut follow = Followups::default();
        follow.feedback(newer.burst, true, us(1.1));
        assert!(follow.pending());
    }

    #[test]
    fn a_follow_up_merged_into_an_older_refresh_still_cancels_its_burst() {
        let (a, b) = (rect(0.0, 0.0, 0.1, 0.1), rect(0.5, 0.5, 0.6, 0.6));
        let mut follow = Followups::default();
        follow.feedback(Burst::Normal, true, us(1.5));
        let (_, Burst::Follow(cycle)) = follow.offer(false) else {
            panic!("expected a follow-up");
        };
        let older = make_ticket(us(1.0), a, Cause::Refresh, true, Burst::Normal);
        let mut newer = make_ticket(us(1.6), b, Cause::FollowUp, false, Burst::Follow(cycle));
        newer.absorb(older);
        assert!(newer.refresh);
        assert_eq!(newer.burst, Burst::Follow(cycle));
        assert_eq!(newer.cause, Cause::Refresh);
        follow.feedback(newer.burst, false, us(1.6));
        assert!(!follow.pending());
    }

    #[test]
    fn only_divisors_of_ten_are_accepted() {
        for rate in 0..=16 {
            assert_eq!(BaseRate::new(rate).is_ok(), matches!(rate, 1 | 2 | 5 | 10));
        }
    }

    #[test]
    fn diagnostic_five_hz_offers_use_the_same_tick_grid() {
        let mut s = Cadence::fixed(BaseRate::new(5).unwrap(), 0, 1);
        let ticks = (0..60)
            .filter_map(|i| {
                let t = us(f64::from(i) / 15.0);
                s.frame(t, &[], None).ticket.map(|_| tick(t))
            })
            .collect::<Vec<_>>();
        assert_eq!(ticks, (0..40).step_by(2).collect::<Vec<_>>());
    }

    #[test]
    fn defaults_select_gate_and_two_hz_when_steady_is_requested() {
        assert!(matches!(Schedule::default(), Schedule::Gate));
        assert!(matches!(
            Schedule::named("steady").unwrap(),
            Schedule::Steady {
                base: BaseRate(2),
                gate_boost: false
            }
        ));
    }

    #[test]
    fn empty_hour_is_exact_and_staggered() {
        for hz in [1, 2] {
            let mut total = [0; 10];
            for camera in 0..10 {
                let mut s = Cadence::new(
                    Schedule::Steady {
                        base: BaseRate::new(hz).unwrap(),
                        gate_boost: false,
                    },
                    camera,
                    10,
                );
                let mut n = 0;
                for i in 0..36000 {
                    if s.frame(us(i as f64 / 10.0), &[], None).ticket.is_some() {
                        n += 1;
                        if let Some(count) = total.get_mut(i) {
                            *count += 1;
                        }
                    }
                }
                assert_eq!(n, 3600 * i32::from(hz));
            }
            assert!(total.iter().all(|&v| v == i32::from(hz)));
        }
    }

    #[test]
    fn tile_regions_carry_to_base_offer_without_boost() {
        let mut s = Cadence::new(Schedule::named("steady-2").unwrap(), 0, 1);
        s.frame(us(0.0), &[], None);
        let region = rect(0.0, 0.0, 0.4, 0.4);
        assert!(s.frame(us(0.05), &[region], None).ticket.is_none());
        assert!(s.frame(us(0.1), &[], None).ticket.is_none());
        let job = s.frame(us(0.5), &[], None).ticket.unwrap();
        assert_eq!(job.cause, Cause::Base);
        assert_eq!(job.regions, [region]);
    }

    // --- Motion ---

    #[test]
    fn unoffered_frame_keeps_refresh_due() {
        let refresh = RefreshTimer::default();
        assert!(refresh.should_wake(true, us(0.05)));
        assert!(refresh.should_wake(false, us(0.1)));
    }

    #[test]
    fn static_scene_refreshes_every_five_seconds() {
        let mut g = RefreshTimer::default();
        assert!(g.should_wake(false, us(0.0)));
        g.offered(us(0.0));
        assert!(!g.should_wake(false, us(0.5)));
        assert!(!g.should_wake(false, us(0.76)));
        assert!(g.should_wake(true, us(0.8)));
        g.offered(us(0.8));
        assert!(!g.should_wake(false, us(1.1)));
    }

    // --- Acceptance ---

    #[test]
    fn gate_quiet_scene_refreshes_every_five_seconds() {
        let mut c = Cadence::new(Schedule::named("gate").unwrap(), 0, 1);
        let mut tickets = Vec::new();
        for i in 0..1200 {
            let at_us = i * 50_000;
            if let Some(ticket) = c.frame(at_us, &[], None).ticket {
                assert!(c.complete(&ticket, false));
                tickets.push(ticket);
            }
        }
        let times: Vec<Us> = tickets.iter().map(|t| t.at_us).collect();
        let expected_times: Vec<Us> = (0..12).map(|k| k * 5_000_000).collect();
        assert_eq!(times, expected_times);
        assert!(tickets.iter().all(|t| t.cause == Cause::Refresh));
    }

    #[test]
    fn gate_floor_refreshes_every_second() {
        let mut c = Cadence::new(Schedule::named("gate-floor-1").unwrap(), 0, 1);
        let mut tickets = Vec::new();
        for i in 0..1200 {
            let at_us = i * 50_000;
            if let Some(ticket) = c.frame(at_us, &[], None).ticket {
                assert!(c.complete(&ticket, false));
                tickets.push(ticket);
            }
        }
        assert_eq!(tickets.len(), 60);
        let times: Vec<Us> = tickets.iter().map(|t| t.at_us).collect();
        let expected_times: Vec<Us> = (0..60).map(|k| k * 1_000_000).collect();
        assert_eq!(times, expected_times);
        assert!(tickets.iter().all(|t| t.cause == Cause::Refresh));
    }

    #[test]
    fn gate_motion_tickets_each_tick() {
        let mut c = Cadence::new(Schedule::named("gate").unwrap(), 0, 1);
        let region = rect(0.1, 0.1, 0.3, 0.3);
        let mut tickets = Vec::new();
        for i in 0..40 {
            let at_us = i * 50_000;
            if let Some(ticket) = c.frame(at_us, &[region], None).ticket {
                tickets.push(ticket);
            }
        }
        assert_eq!(tickets.len(), 20);
        assert!(tickets.iter().all(|t| t.cause == Cause::Motion));
        assert!(tickets[0].refresh);
        assert!(tickets[1..].iter().all(|t| !t.refresh));
    }

    #[test]
    fn follow_ups_after_a_tentative_hit() {
        let mut c = Cadence::new(Schedule::named("gate").unwrap(), 0, 1);
        let first = c.frame(0, &[], None).ticket.unwrap();
        assert_eq!(first.cause, Cause::Refresh);
        assert!(c.complete(&first, true));

        let mut tickets = Vec::new();
        for i in 1..=100 {
            let at_us = i * 50_000;
            if let Some(ticket) = c.frame(at_us, &[], None).ticket {
                let followup_needed = ticket.cause == Cause::FollowUp;
                assert!(c.complete(&ticket, followup_needed));
                tickets.push(ticket);
            }
        }
        assert_eq!(tickets.len(), 5);
        for (idx, ticket) in tickets[..4].iter().enumerate() {
            assert_eq!(ticket.at_us, (idx as Us + 1) * 100_000);
            assert_eq!(ticket.cause, Cause::FollowUp);
            assert_eq!(ticket.burst, Burst::Follow(0));
            assert!(!ticket.refresh);
        }
        assert_eq!(tickets[4].at_us, 5_000_000);
        assert_eq!(tickets[4].cause, Cause::Refresh);
        assert_eq!(tickets[4].burst, Burst::Normal);
    }

    #[test]
    fn burst_ends_on_a_clean_follow_up() {
        let mut c = Cadence::new(Schedule::named("gate").unwrap(), 0, 1);
        let first = c.frame(0, &[], None).ticket.unwrap();
        assert_eq!(first.cause, Cause::Refresh);
        assert!(c.complete(&first, true));

        let mut tickets = Vec::new();
        for i in 1..100 {
            let at_us = i * 50_000;
            if let Some(ticket) = c.frame(at_us, &[], None).ticket {
                assert!(c.complete(&ticket, false));
                tickets.push(ticket);
            }
        }
        assert_eq!(tickets.len(), 1);
        assert_eq!(tickets[0].at_us, 100_000);
        assert_eq!(tickets[0].cause, Cause::FollowUp);
        assert_eq!(tickets[0].burst, Burst::Follow(0));
    }

    #[test]
    fn steady_two_hz_offers() {
        let mut c = Cadence::new(Schedule::named("steady-2").unwrap(), 0, 1);
        let mut tickets = Vec::new();
        for i in 0..200 {
            let at_us = i * 50_000;
            if let Some(ticket) = c.frame(at_us, &[], None).ticket {
                tickets.push(ticket);
            }
        }
        assert_eq!(tickets.len(), 20);
        assert!(tickets.iter().all(|t| t.cause == Cause::Base));
        let ticks: Vec<i64> = tickets.iter().map(|t| tick(t.at_us)).collect();
        let expected: Vec<i64> = (0..20).map(|k| k * 5).collect();
        assert_eq!(ticks, expected);
    }

    #[test]
    fn steady_track_boost() {
        let mut c = Cadence::new(Schedule::named("steady-2").unwrap(), 0, 1);
        let mut boosted_ticks = Vec::new();
        for i in 0..100 {
            let at_us = i * 50_000;
            let busy = if (2_000_000..=3_000_000).contains(&at_us) {
                Some(1)
            } else {
                None
            };
            if let Some(ticket) = c.frame(at_us, &[], busy).ticket
                && ticket.cause == Cause::TrackBoost
            {
                assert_eq!(ticket.busy_class, Some(1));
                boosted_ticks.push(tick(ticket.at_us));
            }
        }
        assert_eq!(boosted_ticks, vec![21, 22, 23, 24, 26, 27, 28, 29]);
    }

    #[test]
    fn steady_gate_boost() {
        let mut c = Cadence::new(Schedule::named("steady-1-gate").unwrap(), 0, 1);
        let region = rect(0.2, 0.2, 0.4, 0.4);
        let mut boosted_ticks = Vec::new();
        for i in 0..120 {
            let at_us = i * 50_000;
            let regions: &[Rect] = if at_us == 4_000_000 { &[region] } else { &[] };
            if let Some(ticket) = c.frame(at_us, regions, None).ticket
                && ticket.cause == Cause::GateBoost
            {
                assert!(ticket.gate_busy);
                boosted_ticks.push(tick(ticket.at_us));
            }
        }
        assert_eq!(boosted_ticks, vec![41, 42, 43, 44, 45, 46, 47, 48, 49]);
    }

    #[test]
    fn stagger_across_cameras() {
        let sched = Schedule::named("steady-1").unwrap();
        for camera in 0..10 {
            let mut c = Cadence::new(sched, camera, 10);
            let mut first_base = None;
            for i in 0..20 {
                let at_us = i * 100_000;
                if let Some(ticket) = c.frame(at_us, &[], None).ticket
                    && ticket.cause == Cause::Base
                {
                    first_base = Some(tick(ticket.at_us));
                    break;
                }
            }
            assert_eq!(first_base, Some(camera as i64));
        }
    }

    #[test]
    fn gap_starts_a_new_epoch() {
        let mut c = Cadence::new(Schedule::named("gate").unwrap(), 0, 1);
        let first = c.frame(1_000_000, &[], None);
        assert!(!first.new_epoch);
        let ticket = first.ticket.unwrap();

        let after_gap = c.frame(3_100_000, &[], None);
        assert!(after_gap.new_epoch);
        assert!(!c.complete(&ticket, false));
    }

    #[test]
    fn absorb_across_epochs_is_ignored() {
        let (a, b) = (rect(0.0, 0.0, 0.1, 0.1), rect(0.5, 0.5, 0.6, 0.6));
        let mut older = make_ticket(us(1.0), a, Cause::Refresh, true, Burst::Normal);
        older.epoch = 1;
        let mut newer = make_ticket(us(3.2), b, Cause::FollowUp, false, Burst::Follow(us(3.0)));
        newer.epoch = 2;
        let expected = newer.clone();

        newer.absorb(older);
        assert_eq!(newer, expected);
    }

    // --- Additional edge-case and invariant tests ---

    #[test]
    fn schedule_names_and_predicates() {
        let cases = [
            ("gate", "gate", true, true),
            ("gate-floor-1", "gate-floor-1", true, true),
            ("steady-1", "steady-1", false, false),
            ("steady-2", "steady-2", false, false),
            ("steady", "steady-2", false, false),
            ("steady-1-gate", "steady-1-gate", true, false),
            ("steady-2-gate", "steady-2-gate", true, false),
            ("always-10", "always-10", false, false),
        ];
        for (input, canonical, uses_motion, gate_lifetime) in cases {
            let s = Schedule::named(input).unwrap();
            assert_eq!(s.name(), canonical);
            assert_eq!(s.uses_motion(), uses_motion);
            assert_eq!(s.gate_lifetime(), gate_lifetime);
            assert_eq!(Schedule::named(s.name()).unwrap(), s);
        }

        assert_eq!(
            Schedule::named("steady-5"),
            Err(CadenceError::Unknown("steady-5".to_owned()))
        );
        assert_eq!(
            Schedule::Steady {
                base: BaseRate::new(5).unwrap(),
                gate_boost: false,
            }
            .name(),
            "steady-5"
        );
        assert_eq!(
            Schedule::Steady {
                base: BaseRate::new(5).unwrap(),
                gate_boost: true,
            }
            .name(),
            "steady-5-gate"
        );
        assert_eq!(
            Schedule::Steady {
                base: BaseRate::new(10).unwrap(),
                gate_boost: true,
            }
            .name(),
            "steady-10-gate"
        );
        assert_eq!(BaseRate::new(0), Err(CadenceError::BadRate));
        assert_eq!(BaseRate::new(5).unwrap().hz(), 5);
    }

    #[test]
    fn ticket_urgent_and_in_burst() {
        let r = rect(0.1, 0.1, 0.2, 0.2);
        let cases = [
            (Cause::Motion, true),
            (Cause::FollowUp, true),
            (Cause::TrackBoost, true),
            (Cause::GateBoost, true),
            (Cause::Base, false),
            (Cause::Refresh, false),
        ];
        for (cause, urgent) in cases {
            let normal = make_ticket(0, r, cause, false, Burst::Normal);
            assert_eq!(normal.urgent(), urgent);
            assert!(!normal.in_burst());

            let follow = make_ticket(100_000, r, cause, false, Burst::Follow(0));
            assert_eq!(follow.urgent(), urgent);
            assert!(follow.in_burst());
        }
    }

    #[test]
    fn absorb_prunes_history_older_than_six_seconds_and_deduplicates_regions() {
        let (a, b) = (rect(0.0, 0.0, 0.1, 0.1), rect(0.5, 0.5, 0.6, 0.6));
        let mut older = make_ticket(us(1.0), a, Cause::Refresh, true, Burst::Normal);
        older.regions.push(b);
        older.history = vec![(us(0.9), vec![a]), (us(1.0), vec![a]), (us(2.0), vec![b])];
        let mut newer = make_ticket(us(7.0), b, Cause::Motion, false, Burst::Normal);
        newer.absorb(older);

        assert_eq!(newer.regions, vec![b, a]);
        assert_eq!(
            newer.history,
            vec![(us(1.0), vec![a]), (us(2.0), vec![b]), (us(7.0), vec![b])]
        );
    }

    #[test]
    fn new_sanitizes_zero_cameras_and_wraps_camera_index() {
        let sched = Schedule::named("steady-1").unwrap();
        let mut zero_cams = Cadence::new(sched, 5, 0);
        assert_eq!(zero_cams.schedule(), sched);
        assert_eq!(
            zero_cams.frame(0, &[], None).ticket.unwrap().cause,
            Cause::Base
        );

        let mut wrapped = Cadence::new(sched, 13, 10);
        let mut direct = Cadence::new(sched, 3, 10);
        for i in 0..20 {
            let at_us = i * 100_000;
            assert_eq!(
                wrapped.frame(at_us, &[], None),
                direct.frame(at_us, &[], None)
            );
        }
    }

    #[test]
    fn fixed_ignores_busy_class_and_regions() {
        let mut c = Cadence::fixed(BaseRate::new(2).unwrap(), 0, 1);
        let r = rect(0.1, 0.1, 0.3, 0.3);
        let mut causes = Vec::new();
        for i in 0..20 {
            let at_us = i * 100_000;
            if let Some(ticket) = c.frame(at_us, &[r], Some(1)).ticket {
                assert_eq!(ticket.busy_class, None);
                assert!(!ticket.gate_busy);
                causes.push((tick(ticket.at_us), ticket.cause));
            }
        }
        assert_eq!(
            causes,
            vec![
                (0, Cause::Base),
                (5, Cause::Base),
                (10, Cause::Base),
                (15, Cause::Base),
            ]
        );
    }

    #[test]
    fn reset_invalidates_inflight_tickets_and_starts_new_epoch() {
        let mut c = Cadence::new(Schedule::Gate, 0, 1);
        assert_eq!(c.epoch(), 0);
        assert!(!c.starts_epoch(0));

        let t0 = c.frame(0, &[], None).ticket.unwrap();
        assert_eq!(t0.epoch, 0);
        assert!(c.frame(50_000, &[], None).ticket.is_none());
        assert_eq!(c.pending_history().len(), 1);

        c.reset();
        assert_eq!(c.epoch(), 1);
        assert!(c.pending_history().is_empty());
        assert!(c.starts_epoch(50_000));
        assert!(c.starts_epoch(100_000));
        assert!(!c.complete(&t0, true));

        // Second reset before a picture keeps the same new epoch.
        c.reset();
        assert_eq!(c.epoch(), 1);

        let after = c.frame(100_000, &[], None);
        assert!(after.new_epoch);
        let t1 = after.ticket.unwrap();
        assert_eq!(t1.epoch, 1);
        assert_eq!(t1.cause, Cause::Refresh);
        assert!(c.complete(&t1, false));
        assert!(!c.starts_epoch(150_000));
    }

    #[test]
    fn a_bridged_gap_stays_in_the_epoch_up_to_its_limit_and_for_one_picture() {
        const LIMIT: Us = 10_000_000;
        let start = 1_000_000;
        let after = |gap: Us, bridged: bool| {
            let mut c = Cadence::new(Schedule::named("steady-1").unwrap(), 0, 1);
            c.frame(start, &[], None);
            if bridged {
                c.bridge_gap(LIMIT);
            }
            let starts = c.starts_epoch(start + gap);
            let out = c.frame(start + gap, &[], None);
            assert_eq!(out.new_epoch, starts);
            assert_eq!(c.epoch(), u64::from(starts));
            (c, starts)
        };
        assert!(after(2_500_000, false).1, "a plain gap");
        assert!(!after(2_500_000, true).1);
        assert!(!after(LIMIT, true).1, "exactly the limit");
        assert!(after(LIMIT + 1, true).1, "over the limit");
        assert!(after(-1, true).1, "time going backwards");

        // The bridge was for that one picture: the next gap is a plain one.
        let (mut c, _) = after(2_500_000, true);
        assert!(c.frame(start + 5_000_000, &[], None).new_epoch);

        // It never shortens the usual limit, and never undoes a reset.
        c.bridge_gap(0);
        assert!(!c.starts_epoch(start + 7_000_000));
        c.reset();
        c.bridge_gap(LIMIT);
        assert!(c.frame(start + 7_000_000, &[], None).new_epoch);
    }

    #[test]
    fn exact_two_second_gap_stays_in_epoch_and_backwards_starts_new_epoch() {
        let mut c = Cadence::new(Schedule::Gate, 0, 1);
        assert!(!c.frame(1_000_000, &[], None).new_epoch);
        assert!(!c.starts_epoch(1_000_000));
        assert!(!c.starts_epoch(3_000_000));
        assert!(c.starts_epoch(3_000_001));
        assert!(c.starts_epoch(999_999));

        // Exactly 2 s stays in epoch 0.
        let at_2s = c.frame(3_000_000, &[], None);
        assert!(!at_2s.new_epoch);
        assert_eq!(c.epoch(), 0);

        // Going backwards by 1 us starts epoch 1.
        let back = c.frame(2_999_999, &[], None);
        assert!(back.new_epoch);
        assert_eq!(c.epoch(), 1);
        assert!(back.ticket.unwrap().refresh);
    }

    #[test]
    fn due_refresh_inside_burst_is_not_swallowed() {
        let mut c = Cadence::new(Schedule::Gate, 0, 1);
        let t0 = c.frame(0, &[], None).ticket.unwrap();
        assert!(c.complete(&t0, false));

        // Keep the stream alive without a 2 s gap until 4.8 s.
        for s in [1_500_000, 3_000_000, 4_500_000] {
            assert!(c.frame(s, &[], None).ticket.is_none());
        }

        // Motion at 4.8 s arms four follow-ups (4.9, 5.0, 5.1, 5.2).
        let region = rect(0.8, 0.3, 0.9, 0.5);
        let t48 = c.frame(4_800_000, &[region], None).ticket.unwrap();
        assert_eq!(t48.cause, Cause::Motion);
        assert!(!t48.refresh);
        assert!(c.complete(&t48, true));

        let t49 = c.frame(4_900_000, &[], None).ticket.unwrap();
        assert_eq!(t49.cause, Cause::FollowUp);
        assert!(!t49.refresh);
        assert_eq!(t49.burst, Burst::Follow(4_800_000));
        assert!(c.complete(&t49, true));

        // At 5.0 s the periodic refresh falls due inside the burst: runs as both.
        let t50 = c.frame(5_000_000, &[], None).ticket.unwrap();
        assert_eq!(t50.cause, Cause::Refresh);
        assert!(t50.refresh);
        assert_eq!(t50.burst, Burst::Follow(4_800_000));
        assert!(c.complete(&t50, true));

        // Remaining two follow-ups run, then none at 5.3 s.
        for t in [5_100_000, 5_200_000] {
            let follow = c.frame(t, &[], None).ticket.unwrap();
            assert_eq!(follow.cause, Cause::FollowUp);
            assert!(!follow.refresh);
            assert!(c.complete(&follow, true));
        }
        assert!(c.frame(5_300_000, &[], None).ticket.is_none());
    }

    #[test]
    fn discarded_leaves_state_unchanged() {
        let mut c = Cadence::new(Schedule::Gate, 0, 1);
        let t0 = c.frame(0, &[], None).ticket.unwrap();
        assert!(c.complete(&t0, true));
        let t1 = c.frame(100_000, &[], None).ticket.unwrap();
        c.discarded(&t1);
        assert_eq!(c.epoch(), 0);
        // Remaining follow-ups are still scheduled as normal.
        let t2 = c.frame(200_000, &[], None).ticket.unwrap();
        assert_eq!(t2.cause, Cause::FollowUp);
        assert_eq!(t2.burst, Burst::Follow(0));
        assert_eq!(c.discards(), 1);
    }

    #[test]
    fn pending_history_accumulates_for_gate_and_stays_empty_for_steady() {
        let r = rect(0.1, 0.2, 0.3, 0.4);
        let mut gate = Cadence::new(Schedule::Gate, 0, 1);
        let t0 = gate.frame(0, &[], None).ticket.unwrap();
        assert_eq!(t0.history, vec![(0, vec![])]);
        assert!(gate.pending_history().is_empty());

        assert!(gate.frame(50_000, &[], None).ticket.is_none());
        assert!(gate.frame(100_000, &[], None).ticket.is_none());
        assert_eq!(
            gate.pending_history(),
            &[(50_000, vec![]), (100_000, vec![])]
        );

        let t2 = gate.frame(200_000, &[r], None).ticket.unwrap();
        assert_eq!(
            t2.history,
            vec![(50_000, vec![]), (100_000, vec![]), (200_000, vec![r])]
        );
        assert!(gate.pending_history().is_empty());

        let mut steady = Cadence::new(Schedule::named("steady-2").unwrap(), 0, 1);
        let s0 = steady.frame(0, &[r], None).ticket.unwrap();
        assert!(s0.history.is_empty());
        assert!(steady.frame(50_000, &[r], None).ticket.is_none());
        assert!(steady.pending_history().is_empty());
    }

    #[test]
    fn extreme_timestamps_do_not_overflow() {
        assert_eq!(tick(i64::MIN), -92_233_720_368_548);
        assert_eq!(tick(i64::MAX), 92_233_720_368_547);
        assert_eq!(tick(-2), -1);
        assert_eq!(tick(-1), 0);
        assert_eq!(tick(0), 0);
        assert_eq!(tick(99_998), 0);
        assert_eq!(tick(99_999), 1);

        let r = rect(0.0, 0.0, 0.1, 0.1);
        let mut c = Cadence::new(Schedule::named("steady-1-gate").unwrap(), 0, 1);
        let _ = c.frame(i64::MIN, &[r], Some(1));
        assert!(c.starts_epoch(i64::MAX));
        let out = c.frame(i64::MAX, &[r], Some(1));
        assert!(out.new_epoch);

        let mut newer = make_ticket(i64::MIN, r, Cause::Motion, false, Burst::Normal);
        let older = make_ticket(i64::MIN, r, Cause::Refresh, true, Burst::Normal);
        newer.absorb(older);
        assert!(newer.refresh);
        assert_eq!(newer.history.len(), 2);
    }

    #[test]
    fn crate_root_reexports_match_module_paths() {
        let _: fn(Us) -> i64 = crate::tick;
        let _: fn(Us) -> i64 = crate::cadence::tick;
        let a: crate::Schedule = crate::cadence::Schedule::Gate;
        assert_eq!(a, Schedule::Gate);
    }

    // --- Pace ---

    /// The times of the tickets a 20-pictures-a-second camera gets from `from` to `to` seconds, and how many were held.
    fn paced_times(c: &mut Cadence, from: i64, to: i64, busy: bool) -> (Vec<Us>, usize) {
        let (mut at, mut held) = (Vec::new(), 0);
        for i in from * 20..to * 20 {
            let t = i * 50_000;
            let out = c.frame(t, &[], busy.then_some(1));
            at.extend(out.ticket.map(|t| t.at_us));
            held += usize::from(out.held);
        }
        (at, held)
    }

    #[test]
    fn a_pace_spreads_a_busy_camera_s_runs_evenly_and_counts_the_ones_held() {
        let mut c = Cadence::new(Schedule::named("steady-1").unwrap(), 0, 1);
        let (full, held) = paced_times(&mut c, 0, 10, true);
        assert_eq!((full.len(), held), (100, 0));
        // 174 ms is 5.75 a second, between the 100 ms ticks: every gap is one tick or two, or one short for the base
        // run, and the rate is right. The base runs, one a second, are never held.
        c.set_pace(174_000);
        let (slow, held) = paced_times(&mut c, 10, 40, true);
        assert_eq!(slow.len() + held, 300);
        assert!((165..=195).contains(&slow.len()), "{}", slow.len());
        assert!(slow.windows(2).all(|w| w[1] - w[0] <= 200_000));
        assert_eq!(slow.iter().filter(|t| *t % 1_000_000 == 0).count(), 30);
        // Full pace again.
        c.set_pace(FULL_PACE_US);
        assert_eq!(paced_times(&mut c, 40, 50, true).0.len(), 100);
    }

    #[test]
    fn the_slowest_pace_leaves_a_quiet_camera_and_a_low_base_rate_alone() {
        for name in ["steady-1", "steady-2"] {
            let mut free = Cadence::new(Schedule::named(name).unwrap(), 0, 1);
            let mut slow = Cadence::new(Schedule::named(name).unwrap(), 0, 1);
            slow.set_pace(crate::SLOWEST_PACE_US);
            assert_eq!(
                paced_times(&mut slow, 0, 20, false),
                paced_times(&mut free, 0, 20, false)
            );
        }
        let mut always = Cadence::new(Schedule::named("always-10").unwrap(), 0, 1);
        always.set_pace(500_000);
        assert_eq!(paced_times(&mut always, 0, 10, false).0.len(), 20);
    }

    /// Slowed down, the looks of a camera with movement go before the quiet cameras' on every schedule, and there are no more
    /// of them for it. At full pace it changes nothing.
    #[test]
    fn slowed_down_movement_makes_a_steady_camera_s_looks_urgent() {
        let moving = [rect(0.4, 0.4, 0.5, 0.6)];
        for (name, base_a_second) in [("steady-1", 1), ("steady-2", 2), ("always-10", 10)] {
            let tickets = |pace_us, moving: &[Rect]| {
                let mut c = Cadence::new(Schedule::named(name).unwrap(), 0, 1);
                c.set_pace(pace_us);
                (0..200)
                    .filter_map(|i| c.frame(i * 50_000, moving, None).ticket)
                    .collect::<Vec<_>>()
            };
            let full = tickets(FULL_PACE_US, &moving);
            assert_eq!(full.len(), 10 * base_a_second, "{name}");
            assert!(full.iter().all(|t| t.cause == Cause::Base && !t.gate_busy));

            let slowed = tickets(400_000, &moving);
            let quiet = tickets(400_000, &[]);
            assert!(slowed.iter().all(Ticket::urgent), "{name}");
            assert!(!quiet.iter().any(Ticket::urgent), "{name}");
            let at = |tickets: &[Ticket]| tickets.iter().map(|t| t.at_us).collect::<Vec<_>>();
            assert_eq!(at(&slowed), at(&quiet), "{name}");
        }
    }

    /// The pace snaps back before the next ticket: that ticket still says how long the camera was held back, whether it
    /// comes after held pictures or takes in an older ticket that never ran. The one after it is at full pace.
    #[test]
    fn a_ticket_carries_the_widest_pace_it_waited_for() {
        for name in ["gate", "always-10"] {
            let mut c = Cadence::new(Schedule::named(name).unwrap(), 0, 1);
            let moving = [rect(0.1, 0.1, 0.2, 0.2)];
            let at = |c: &mut Cadence, ms: i64| c.frame(ms * 1_000, &moving, None);
            c.set_pace(crate::SLOWEST_PACE_US);
            assert_eq!(
                at(&mut c, 0).ticket.unwrap().pace_us,
                crate::SLOWEST_PACE_US
            );
            assert!(at(&mut c, 500).held);
            c.set_pace(400_000);
            assert!(at(&mut c, 900).held);
            c.set_pace(FULL_PACE_US);
            let next = at(&mut c, 1_100).ticket.unwrap();
            assert_eq!(next.pace_us, crate::SLOWEST_PACE_US, "{name}");
            let mut after = at(&mut c, 1_200).ticket.unwrap();
            assert_eq!(after.pace_us, FULL_PACE_US, "{name}");
            after.absorb(next.clone());
            assert_eq!(after.pace_us, crate::SLOWEST_PACE_US, "{name}");
            // The other way round as well: the wider of the two.
            let mut slow = next;
            slow.absorb(at(&mut c, 1_300).ticket.unwrap());
            assert_eq!(slow.pace_us, crate::SLOWEST_PACE_US);
            // What was held before the source started again is forgotten.
            c.set_pace(crate::SLOWEST_PACE_US);
            assert!(at(&mut c, 1_400).ticket.is_none() || at(&mut c, 1_500).held);
            c.reset();
            c.set_pace(FULL_PACE_US);
            assert_eq!(at(&mut c, 1_600).ticket.unwrap().pace_us, FULL_PACE_US);
        }
    }

    #[test]
    fn a_gate_schedule_counts_motion_held_back_once() {
        let mut free = Cadence::new(Schedule::Gate, 0, 1);
        let mut slow = Cadence::new(Schedule::Gate, 0, 1);
        slow.set_pace(crate::SLOWEST_PACE_US);
        let (mut full, mut issued, mut held) = (0, 0, 0);
        for i in 0..200i64 {
            // Something moves in one picture of every five.
            let moving = [rect(0.1, 0.1, 0.2, 0.2)];
            let regions = if i % 5 == 0 { &moving[..] } else { &[] };
            full += usize::from(free.frame(i * 100_000, regions, None).ticket.is_some());
            let out = slow.frame(i * 100_000, regions, None);
            issued += usize::from(out.ticket.is_some());
            held += usize::from(out.held);
        }
        // What the slowed camera says it wanted is no more than it would have had.
        assert!(
            held > 10 && issued + held <= full,
            "{issued} + {held} of {full}"
        );
    }

    #[test]
    fn a_gate_schedule_keeps_the_motion_of_held_pictures_and_its_refresh() {
        let mut c = Cadence::new(Schedule::Gate, 0, 1);
        c.set_pace(400_000);
        let mut tickets = Vec::new();
        for i in 0..60i64 {
            // A new region each picture, so what a ticket carries can be counted.
            let x = i as f32 / 100.0;
            let out = c.frame(i * 100_000, &[rect(x, 0.0, x + 0.01, 0.1)], None);
            tickets.extend(out.ticket);
        }
        assert_eq!(tickets.len(), 15 + 1, "every 400 ms, and the refresh");
        assert_eq!(tickets.iter().filter(|t| t.refresh).count(), 2);
        let regions: usize = tickets.iter().map(|t| t.regions.len()).sum();
        let history: usize = tickets.iter().map(|t| t.history.len()).sum();
        let last = usize::try_from(tickets.last().unwrap().at_us / 100_000).unwrap() + 1;
        assert_eq!((regions, history), (last, last));
    }

    /// The ticks of the tickets while a track is busy from 0 to `until_s`, asking for `boost_us(second)`; and how many were
    /// held back.
    fn busy_ticks(pace_us: Us, until_s: i64, boost_us: impl Fn(f64) -> Us) -> (Vec<i64>, usize) {
        let mut c = Cadence::new(Schedule::named("steady-1").unwrap(), 0, 1);
        let (mut ticks, mut held) = (Vec::new(), 0);
        // 15 pictures a second, never quite on time.
        for n in 0..until_s * 15 {
            let at_us = n * 66_667 + [0, 9_000, 4_000, 13_000, 2_000][n as usize % 5];
            c.set_pace(pace_us);
            c.set_boost(boost_us(at_us as f64 / 1e6));
            let out = c.frame(at_us, &[], Some(1));
            held += usize::from(out.held);
            ticks.extend(out.ticket.map(|t| tick(t.at_us)));
        }
        (ticks, held)
    }

    #[test]
    fn a_boost_with_fewer_looks_keeps_its_interval_and_ends_at_once() {
        // The base looks at 10 and 20 would only come between these.
        let (ticks, held) =
            busy_ticks(FULL_PACE_US, 3, |s| if s < 2.0 { 300_000 } else { 100_000 });
        assert_eq!(ticks[..7], [0, 3, 6, 9, 12, 15, 18]);
        assert_eq!(ticks[7..], [20, 21, 22, 23, 24, 25, 26, 27, 28, 29]);
        assert_eq!(held, 0);
    }

    #[test]
    fn a_hint_is_looked_at_every_tick_whatever_the_boost() {
        let mut c = Cadence::new(Schedule::named("steady-1").unwrap(), 0, 1);
        c.set_boost(300_000);
        assert!(c.hint(0, 0));
        let looks = (0..10).filter(|n| c.frame(n * 100_000, &[], Some(1)).ticket.is_some());
        assert_eq!(looks.count(), 10);
    }

    /// Slowed down, a boost with fewer looks keeps the wider of its interval and the pace: it gives way while the pace is the
    /// shorter, and never waits longer than any other camera.
    #[test]
    fn slowed_down_a_boost_with_fewer_looks_gives_way_and_waits_no_longer_than_the_pace() {
        for pace_us in [150_000, 200_000, 400_000, 700_000, 1_000_000] {
            let (all, all_held) = busy_ticks(pace_us, 9, |_| 100_000);
            let (few, few_held) = busy_ticks(pace_us, 9, |_| 300_000);
            let widest = |ticks: &[i64]| ticks.windows(2).map(|t| t[1] - t[0]).max();
            assert!(
                widest(&few) <= widest(&all).max(Some(3)),
                "{pace_us}: {few:?}"
            );
            if pace_us < 300_000 {
                assert!(few.windows(2).all(|t| t[1] - t[0] == 3), "{few:?}");
            }
            assert!(few.len() <= all.len());
            assert!(few.len() + few_held <= all.len() + all_held, "{pace_us}");
        }
        // Something new on it waits no longer than the pace.
        let (ticks, _) = busy_ticks(200_000, 3, |s| if s < 1.55 { 300_000 } else { 100_000 });
        assert!(ticks.contains(&15) && ticks.contains(&17), "{ticks:?}");
    }

    /// A base look right after a boost's is that look, on a slowed camera too, and on one with two base looks a second.
    #[test]
    fn no_base_look_comes_right_after_a_look_at_what_is_known() {
        for (name, pace_us) in [
            ("steady-1", 200_000),
            ("steady-2", 200_000),
            ("steady-2", 350_000),
        ] {
            let mut c = Cadence::new(Schedule::named(name).unwrap(), 0, 1);
            c.set_pace(pace_us);
            c.set_boost(300_000);
            let ticks: Vec<i64> = (0..90)
                .filter(|n| c.frame(n * 100_000, &[], Some(1)).ticket.is_some())
                .collect();
            let gaps = || ticks.windows(2).map(|t| t[1] - t[0]);
            assert!(
                gaps().all(|gap| (3..=5).contains(&gap)),
                "{name} {pace_us}: {ticks:?}"
            );
        }
    }
}
