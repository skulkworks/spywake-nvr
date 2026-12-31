//! Per-camera analysis health: its state, its start, delay, rate, model and lost writes.

use std::collections::VecDeque;

use sw_geom::Us;

/// A camera's analysis state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AnalysisState {
    /// Started, restarted after a detector failure, re-enabled or given a new model, and no picture analysed with a
    /// loaded detector since.
    Starting,
    /// Pictures are being analysed with a loaded detector.
    Running,
    /// The newest analysed picture is more than 2 s old while video arrives.
    Behind,
    /// No picture for 2 s (no video).
    Waiting,
    /// Analysis disabled for this camera by setting.
    Paused,
    /// The detector failed, or the camera's decoder could not be made.
    Failed,
}

impl AnalysisState {
    /// The name used in the API (`starting`, `running`, `behind`, `waiting`, `paused`, `failed`).
    pub fn as_str(self) -> &'static str {
        match self {
            AnalysisState::Starting => "starting",
            AnalysisState::Running => "running",
            AnalysisState::Behind => "behind",
            AnalysisState::Waiting => "waiting",
            AnalysisState::Paused => "paused",
            AnalysisState::Failed => "failed",
        }
    }
}

/// A camera's analysis health, read with [`crate::runtime::Runtime::health`]. Maps field for field onto
/// `sw_api::AnalysisHealth` through [`CameraHealth::to_api`].
#[derive(Clone, Debug, PartialEq)]
pub struct CameraHealth {
    /// The current state.
    pub state: AnalysisState,
    /// Wall clock (µs) when the current state began; changes only when the state does.
    pub since_us: Us,
    /// 95th percentile of picture-to-result delay (wall clock at the result minus the picture's `wall_us`,
    /// queueing included) over detector runs that finished in the last 60 s; `None` when there were none.
    pub delay_p95_us: Option<u64>,
    /// Detector runs finished for this camera in the last 60 s, per second (over the time since start when the
    /// runtime is younger than 60 s, and at least 1 s).
    pub runs_per_s: f64,
    /// `name@version` of the loaded detector model, `None` while none is loaded (loading, or failed).
    pub model: Option<String>,
    /// The sink's count of this camera's lost analysis writes ([`crate::runtime::Sink::dropped_writes`]).
    pub dropped_writes: u64,
    /// The detector can't keep up, and this camera is looked at less often, like every other.
    pub slowed: Option<super::Slowed>,
}

impl CameraHealth {
    /// The API value. Fails with [`sw_api::ScalarError::Range`] only for a time or count outside the API's exact
    /// integer range (beyond 2^53), which a wall clock in µs and these counts do not reach.
    pub fn to_api(&self) -> Result<sw_api::AnalysisHealth, sw_api::ScalarError> {
        Ok(sw_api::AnalysisHealth {
            state: self.state.as_str().to_string(),
            since_us: sw_api::TimeUs::try_from(self.since_us)?,
            delay_p95_us: self.delay_p95_us.map(sw_api::Uint::try_from).transpose()?,
            runs_per_s: if self.runs_per_s.is_finite() {
                self.runs_per_s
            } else {
                0.0
            },
            model: self.model.clone(),
            dropped_writes: sw_api::Uint::try_from(self.dropped_writes)?,
            slowed: (self.slowed.as_ref())
                .map(|s| -> Result<_, sw_api::ScalarError> {
                    Ok(sw_api::SlowedDetection {
                        since_us: sw_api::TimeUs::try_from(s.since_us)?,
                        wanted_per_s: s.wanted_per_s,
                        managed_per_s: s.managed_per_s,
                    })
                })
                .transpose()?,
            // The runtime knows only the detector it was given.
            failed_update: None,
            detector: None,
        })
    }
}

/// Picture older than this (by the wall clock) while video arrives makes a camera `behind`; no picture for this
/// long makes it `waiting`.
pub(crate) const LATE_US: Us = 2_000_000;
/// The window of delay and rate figures.
pub(crate) const WINDOW_US: Us = 60_000_000;
/// Most detector runs kept for the window (10 a second for 60 s is 600; this is a hard bound).
const MAX_RUNS: usize = 4_096;

/// What the state is computed from. Held behind the camera's health lock.
#[derive(Debug)]
pub(crate) struct HealthCell {
    state: AnalysisState,
    since_us: Us,
    started_us: Us,
    /// A picture has been analysed since the last (re)start.
    analysed: bool,
    /// The watchdog has called `stall` and no picture came since.
    stalled: bool,
    /// The camera's decoder could not be made.
    decoder_failed: bool,
    last_picture_at_us: Option<Us>,
    last_arrival_us: Option<Us>,
    runs: VecDeque<Answer>,
}

/// One of the detector's answers to a camera's picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Answer {
    /// Wall clock (µs) when it came.
    pub at_us: Us,
    /// How long after the picture arrived, decoding included.
    pub delay_us: Us,
    /// How long after the detector was asked.
    pub waited_us: Us,
}

/// Global inputs to a camera's state.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Inputs {
    /// The sink cannot take this camera's lifecycle records: `failed`.
    pub(crate) blocked: bool,
    pub(crate) enabled: bool,
    pub(crate) detector_failed: bool,
    pub(crate) model_loaded: bool,
}

impl HealthCell {
    pub(crate) fn new(now_us: Us, enabled: bool) -> HealthCell {
        HealthCell {
            state: if enabled {
                AnalysisState::Starting
            } else {
                AnalysisState::Paused
            },
            since_us: now_us,
            started_us: now_us,
            analysed: false,
            stalled: false,
            decoder_failed: false,
            last_picture_at_us: None,
            last_arrival_us: None,
            runs: VecDeque::new(),
        }
    }

    pub(crate) fn state(&self) -> AnalysisState {
        self.state
    }

    pub(crate) fn since_us(&self) -> Us {
        self.since_us
    }

    /// A picture went through `CameraStep::picture`.
    pub(crate) fn picture(&mut self, at_us: Us) {
        self.analysed = true;
        self.stalled = false;
        self.last_picture_at_us = Some(at_us);
    }

    /// The bus reader received a picture from the bus.
    pub(crate) fn arrival(&mut self, now_us: Us) {
        self.last_arrival_us = Some(now_us);
    }

    pub(crate) fn set_stalled(&mut self, stalled: bool) {
        self.stalled = stalled;
    }

    pub(crate) fn set_decoder_failed(&mut self, failed: bool) {
        self.decoder_failed = failed;
    }

    /// Back to `starting` after a pause or a detector failure: the next analysed picture makes the camera
    /// `running` again, and a stall is found afresh.
    pub(crate) fn restart(&mut self) {
        self.analysed = false;
        self.stalled = false;
    }

    /// A new model: `starting` until a picture is analysed with it. The video is unchanged, so a stall stays.
    pub(crate) fn new_model(&mut self) {
        self.analysed = false;
    }

    /// A detector run asked for `waited_us` ago finished at `now_us` for a picture at `at_us`.
    pub(crate) fn run(&mut self, now_us: Us, at_us: Us, waited_us: Us) {
        self.runs.push_back(Answer {
            at_us: now_us,
            delay_us: now_us.saturating_sub(at_us).max(0),
            waited_us,
        });
        while self.runs.len() > MAX_RUNS {
            self.runs.pop_front();
        }
        self.prune(now_us);
    }

    fn prune(&mut self, now_us: Us) {
        let from = now_us.saturating_sub(WINDOW_US);
        while self.runs.front().is_some_and(|run| run.at_us <= from) {
            self.runs.pop_front();
        }
    }

    /// The answers from `since_us` on.
    pub(crate) fn answers(&self, since_us: Us) -> Vec<Answer> {
        let from = self.runs.partition_point(|run| run.at_us < since_us);
        self.runs.range(from..).copied().collect()
    }

    /// Runs in the window at `now_us` (pruned first).
    #[cfg(test)]
    pub(crate) fn window_len(&mut self, now_us: Us) -> usize {
        self.prune(now_us);
        self.runs.len()
    }

    /// Recomputes the state; returns true when it changed (and `since_us` moved to `now_us`).
    pub(crate) fn evaluate(&mut self, now_us: Us, inputs: Inputs) -> bool {
        let behind = self
            .last_picture_at_us
            .is_some_and(|at| now_us.saturating_sub(at) > LATE_US)
            && self
                .last_arrival_us
                .is_some_and(|at| now_us.saturating_sub(at) <= LATE_US);
        let state = if !inputs.enabled {
            AnalysisState::Paused
        } else if inputs.detector_failed || self.decoder_failed || inputs.blocked {
            AnalysisState::Failed
        } else if self.stalled {
            AnalysisState::Waiting
        } else if !inputs.model_loaded || !self.analysed {
            AnalysisState::Starting
        } else if behind {
            AnalysisState::Behind
        } else {
            AnalysisState::Running
        };
        if state == self.state {
            return false;
        }
        self.state = state;
        self.since_us = now_us;
        true
    }

    /// `(delay_p95_us, runs_per_s)` at `now_us`.
    pub(crate) fn figures(&mut self, now_us: Us) -> (Option<u64>, f64) {
        self.prune(now_us);
        let mut delays: Vec<Us> = self.runs.iter().map(|run| run.delay_us).collect();
        delays.sort_unstable();
        let p95 = if delays.is_empty() {
            None
        } else {
            // Nearest rank: the smallest value with at least 95% of the values at or below it.
            let rank = delays.len().saturating_mul(95).div_ceil(100).max(1);
            delays
                .get(rank.saturating_sub(1))
                .map(|&d| u64::try_from(d).unwrap_or(0))
        };
        let span = now_us
            .saturating_sub(self.started_us)
            .clamp(1_000_000, WINDOW_US);
        #[allow(clippy::cast_precision_loss)]
        // Counts and spans are small enough to be exact in f64.
        let rate = self.runs.len() as f64 / (span as f64 / 1e6);
        (p95, rate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON: Inputs = Inputs {
        blocked: false,
        enabled: true,
        detector_failed: false,
        model_loaded: true,
    };

    #[test]
    fn states_follow_their_inputs_and_since_moves_only_on_change() {
        let mut h = HealthCell::new(0, true);
        assert_eq!(h.state(), AnalysisState::Starting);
        assert!(!h.evaluate(10, ON));
        assert_eq!(h.since_us(), 0);
        h.arrival(100);
        h.picture(100);
        assert!(h.evaluate(100, ON));
        assert_eq!((h.state(), h.since_us()), (AnalysisState::Running, 100));
        assert!(!h.evaluate(200, ON));
        assert_eq!(h.since_us(), 100);
        // Video arrives, the newest analysed picture is 2 s + 1 µs old.
        h.arrival(2_000_101);
        assert!(h.evaluate(2_000_101, ON));
        assert_eq!(h.state(), AnalysisState::Behind);
        h.set_stalled(true);
        assert!(h.evaluate(2_000_200, ON));
        assert_eq!(h.state(), AnalysisState::Waiting);
        assert!(h.evaluate(
            2_000_300,
            Inputs {
                detector_failed: true,
                ..ON
            }
        ));
        assert_eq!(h.state(), AnalysisState::Failed);
        assert!(h.evaluate(
            2_000_400,
            Inputs {
                enabled: false,
                ..ON
            }
        ));
        assert_eq!(h.state(), AnalysisState::Paused);
        h.restart();
        assert!(h.evaluate(2_000_500, ON));
        assert_eq!(h.state(), AnalysisState::Starting);
        assert!(!h.evaluate(
            2_000_600,
            Inputs {
                model_loaded: false,
                ..ON
            }
        ));
    }

    #[test]
    fn figures_cover_the_last_sixty_seconds() {
        let mut h = HealthCell::new(0, true);
        assert_eq!(h.figures(0), (None, 0.0));
        // 2 runs a second for 120 s, each 100 ms late except every 20th, 900 ms late (5%).
        for n in 0..240_i64 {
            let at = n * 500_000;
            let delay = if n % 20 == 0 { 900_000 } else { 100_000 };
            h.run(at + delay, at, delay);
        }
        let now = 239 * 500_000 + 100_000;
        let (p95, rate) = h.figures(now);
        assert_eq!(p95, Some(100_000));
        assert!((rate - 2.0).abs() < 0.05, "{rate}");
        assert!(h.window_len(now) <= 121);
        // A minute later with no runs: nothing left.
        assert_eq!(h.figures(now + WINDOW_US), (None, 0.0));
    }

    #[test]
    fn to_api_maps_every_field() {
        let health = CameraHealth {
            state: AnalysisState::Behind,
            since_us: 1_700_000_000_000_000,
            delay_p95_us: Some(120_000),
            runs_per_s: 2.5,
            model: Some("fake@0".to_string()),
            dropped_writes: 3,
            slowed: Some(crate::runtime::Slowed {
                interval_us: 200_000,
                since_us: 1_700_000_000_000_001,
                wanted_per_s: 80.0,
                managed_per_s: 46.0,
            }),
        };
        let api = health.to_api().unwrap();
        assert_eq!(api.state, "behind");
        assert_eq!(i64::from(api.since_us), 1_700_000_000_000_000);
        assert_eq!(api.delay_p95_us.map(u64::from), Some(120_000));
        assert!((api.runs_per_s - 2.5).abs() < f64::EPSILON);
        assert_eq!(api.model.as_deref(), Some("fake@0"));
        assert_eq!(u64::from(api.dropped_writes), 3);
        let slowed = api.slowed.unwrap();
        assert_eq!(i64::from(slowed.since_us), 1_700_000_000_000_001);
        assert_eq!((slowed.wanted_per_s, slowed.managed_per_s), (80.0, 46.0));
    }
}
