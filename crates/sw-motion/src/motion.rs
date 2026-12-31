use std::fmt;

use sw_geom::{CellMask, Polygon, Rect, Us};

use crate::clutter::{Clutter, ClutterFilter};

/// Width of the reduced luma grid in cells.
pub const GRID_W: u16 = 80;
/// Height of the reduced luma grid in cells.
pub const GRID_H: u16 = 45;
/// Width of the 4x4-cell bin map in bins.
pub const BINS_W: u16 = 20;
/// Height of the 4x4-cell bin map in bins.
pub const BINS_H: u16 = 12;

const W: usize = GRID_W as usize;
const H: usize = GRID_H as usize;
const STEP: usize = 4;
const COLS: usize = BINS_W as usize;
const ROWS: usize = BINS_H as usize;
const CELLS: usize = W * H;
const MAX_FAST_TAU_US: Us = 60_000_000;
const MAX_SLOW_TAU_US: Us = 600_000_000;
const MIN_STUCK_AFTER_US: Us = 1_000_000;
const MAX_STUCK_AFTER_US: Us = 600_000_000;
const MIN_RESET_GAP_US: Us = 100_000;
const MAX_RESET_GAP_US: Us = 60_000_000;
const OSD_GROW_BY: f32 = 0.01;

fn dt_seconds(dt_us: Us) -> f32 {
    (dt_us as f64 / 1e6) as f32
}

fn adaptation_rate(dt_s: f32, tau_us: Us) -> f32 {
    -(-dt_s / (tau_us as f32 / 1e6)).exp_m1()
}

/// The share of the foreground threshold a cell must differ by to count as slightly changed ([`MotionDetector::slight`]).
const SLIGHT_SHARE: f32 = 0.5;

/// Tuning parameters for [`MotionDetector`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MotionParams {
    /// Foreground threshold multiplier in standard deviations.
    pub k: f32,
    /// Minimum per-cell luma threshold; also sets the cold-start variance.
    pub t_min: f32,
    /// Maximum per-cell luma threshold.
    pub t_max: f32,
    /// Consecutive pictures a 2x2 bin window must be active (`1` or `2`).
    pub persistence: u8,
    /// Minimum foreground unmasked cells required for a 2x2 bin window to be active.
    pub min_cells: u8,
    /// Exponential time constant in microseconds for background learning.
    pub fast_tau_us: Us,
    /// Exponential time constant in microseconds for slow adaptation of long-lived foreground.
    pub slow_tau_us: Us,
    /// Foreground age in microseconds before slow adaptation begins.
    pub stuck_after_us: Us,
    /// Gap in microseconds above which the background model resets.
    pub reset_gap_us: Us,
    /// The clutter filter that decides [`MotionFrame::subjects`]. Default [`Clutter::Off`]: the subjects are
    /// the regions, as before the filter existed. The server's per-camera default is [`Clutter::Normal`].
    pub clutter: Clutter,
}

impl Default for MotionParams {
    fn default() -> Self {
        Self {
            k: 2.5,
            t_min: 12.0,
            t_max: 30.0,
            persistence: 2,
            min_cells: 4,
            fast_tau_us: 1_600_000,
            slow_tau_us: 6_400_000,
            stuck_after_us: 9_000_000,
            reset_gap_us: 2_000_000,
            clutter: Clutter::Off,
        }
    }
}

impl MotionParams {
    /// Checks that all parameters are within their valid ranges.
    ///
    /// Returns [`MotionError::BadParams`] unless: `k` is finite and `> 0`; `t_min` is finite and
    /// `> 0`; `t_max` is finite and `>= t_min`; `persistence` is `1` or `2`; `min_cells` is in
    /// `1..=64`; `fast_tau_us` is in `1..=60_000_000`; `slow_tau_us` is in
    /// `fast_tau_us..=600_000_000`; `stuck_after_us` is in `1_000_000..=600_000_000`; and
    /// `reset_gap_us` is in `100_000..=60_000_000`.
    pub fn validate(&self) -> Result<(), MotionError> {
        if self.k.is_finite()
            && self.k > 0.0
            && self.t_min.is_finite()
            && self.t_min > 0.0
            && self.t_max.is_finite()
            && self.t_max >= self.t_min
            && matches!(self.persistence, 1 | 2)
            && (1..=64).contains(&self.min_cells)
            && (1..=MAX_FAST_TAU_US).contains(&self.fast_tau_us)
            && (self.fast_tau_us..=MAX_SLOW_TAU_US).contains(&self.slow_tau_us)
            && (MIN_STUCK_AFTER_US..=MAX_STUCK_AFTER_US).contains(&self.stuck_after_us)
            && (MIN_RESET_GAP_US..=MAX_RESET_GAP_US).contains(&self.reset_gap_us)
        {
            Ok(())
        } else {
            Err(MotionError::BadParams)
        }
    }
}

/// A borrowed 8-bit luma plane.
#[derive(Clone, Copy)]
pub struct Luma<'a> {
    /// Raw 8-bit luma samples in row-major order.
    pub data: &'a [u8],
    /// Picture width in pixels.
    pub width: usize,
    /// Picture height in pixels.
    pub height: usize,
    /// Row stride in bytes (at least `width`).
    pub stride: usize,
}

impl fmt::Debug for Luma<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Luma")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("stride", &self.stride)
            .field("data_len", &self.data.len())
            .finish()
    }
}

/// Motion detection output for one picture.
#[derive(Clone, Debug, PartialEq)]
pub struct MotionFrame {
    /// Picture timestamp in microseconds.
    pub at_us: Us,
    /// Foreground unmasked cells / unmasked cells, in `[0, 1]`; `0` when every cell is masked.
    pub score: f32,
    /// One box per active 2x2 window of bins, in window order (row-major).
    pub regions: Vec<Rect>,
    /// 20x12; a bin is set when it holds at least one foreground unmasked cell.
    ///
    /// Bin `(c, r)` covers cell columns `4 * c..=4 * c + 3` and cell rows
    /// `4 * r..=(4 * r + 3).min(44)` of the 80x45 cell grid. Bin rows 0 to 10 each hold 4 cell
    /// rows (`y` from `4 * r / 45` to `(4 * r + 4) / 45`), while bin row 11 is one cell tall
    /// (`y` from `44 / 45` to `1`). These bins are not the even split returned by
    /// [`CellMask::cell_rect`]; code that draws or tests `grid` in picture coordinates must use
    /// this cell mapping rather than `cell_rect`.
    pub grid: CellMask,
    /// The motion that counts as something moving through the scene, as decided by the clutter filter
    /// ([`MotionParams::clutter`]): with [`Clutter::Off`] exactly `regions`; otherwise one box per blob the filter
    /// keeps (in picture fractions, cells an even split as in [`MotionDetector::foreground`]), and always empty when
    /// `regions` is, so the filter only ever leaves motion out.
    pub subjects: Vec<Rect>,
    /// When the motion in `subjects` was first seen, at or before `at_us`: with [`Clutter::Off`] `at_us` whenever
    /// there are subjects; with the filter, the earliest first sighting of a kept blob (where its travel was measured
    /// from, or since when it has been fresh), at most the level's travel window back and never before the run of
    /// pictures with regions this one belongs to, so plain motion starts where its subject did (as with the filter
    /// off) and not where the filter became sure of it. `None` when there are no subjects.
    pub subjects_since: Option<Us>,
}

/// Errors returned by [`MotionParams::validate`], [`MotionDetector`], and [`reduce`].
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum MotionError {
    /// Luma plane dimensions, stride, slice length, or cell-means length are invalid.
    #[error("invalid luma geometry")]
    BadGeometry,
    /// One or more [`MotionParams`] fields are outside their allowed ranges.
    #[error("invalid parameters")]
    BadParams,
    /// A cell mask passed to [`MotionDetector::set_mask`] does not have size 80x45.
    #[error("mask must be 80x45")]
    BadMask,
}

/// Stateful per-camera motion detector operating on an 80x45 reduced luma grid.
pub struct MotionDetector {
    params: MotionParams,
    mask: CellMask,
    /// Per cell, whether the mask leaves it in.
    open: Vec<bool>,
    unmasked_cells: usize,
    background: Vec<f32>,
    foreground: Vec<f32>,
    variance: Vec<f32>,
    residuals: Vec<f32>,
    previous_at_us: Option<Us>,
    /// See [`MotionDetector::bridge_gap`]; taken by the next update.
    bridge_us: Option<Us>,
    previous_frame: Option<MotionFrame>,
    /// Since when every picture has had regions (`None` while the latest had none).
    regions_since: Option<Us>,
    active: [[bool; COLS - 1]; ROWS - 1],
    /// The unmasked foreground cells of the latest update (see [`MotionDetector::foreground`]).
    cells: CellMask,
    /// The unmasked cells of the latest update that changed at least a little (see [`MotionDetector::slight`]).
    slight: CellMask,
    /// Counts the changes of what the background is compared with (see [`MotionDetector::reference`]).
    reference: u64,
    /// The luma plane size of the latest [`MotionDetector::update`].
    size: Option<(usize, usize)>,
    /// Clamped 80x45 reduced cell means of the latest [`MotionDetector::update_means`].
    means: Vec<f32>,
    /// The clutter filter, unless [`Clutter::Off`].
    clutter: Option<ClutterFilter>,
    /// Per cell, how far an unmasked foreground cell differs from the background at the latest update, signed (0 for
    /// every other cell).
    differences: Vec<f32>,
    /// The unmasked foreground cells of the latest update, in row-major order.
    foreground_cells: Vec<u16>,
}

impl fmt::Debug for MotionDetector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MotionDetector")
            .field("params", &self.params)
            .field("unmasked_cells", &self.unmasked_cells)
            .field("previous_at_us", &self.previous_at_us)
            .finish()
    }
}

impl MotionDetector {
    /// Creates a new detector after validating `params`.
    pub fn new(params: MotionParams) -> Result<MotionDetector, MotionError> {
        params.validate()?;
        Ok(MotionDetector {
            params,
            mask: CellMask::empty(GRID_W, GRID_H),
            open: vec![true; CELLS],
            unmasked_cells: CELLS,
            background: Vec::new(),
            foreground: Vec::new(),
            variance: Vec::new(),
            residuals: Vec::new(),
            previous_at_us: None,
            bridge_us: None,
            previous_frame: None,
            regions_since: None,
            active: [[false; COLS - 1]; ROWS - 1],
            cells: CellMask::empty(GRID_W, GRID_H),
            slight: CellMask::empty(GRID_W, GRID_H),
            reference: 0,
            size: None,
            means: Vec::new(),
            clutter: ClutterFilter::new(params.clutter),
            differences: vec![0.0; CELLS],
            foreground_cells: Vec::new(),
        })
    }

    /// Sets the 80x45 exclusion mask; a set cell is excluded from shift, score, grid, and regions.
    ///
    /// Keeps the current background model. Returns [`MotionError::BadMask`] if `mask` is not 80x45.
    pub fn set_mask(&mut self, mask: CellMask) -> Result<(), MotionError> {
        if mask.cols() != GRID_W || mask.rows() != GRID_H {
            return Err(MotionError::BadMask);
        }
        self.unmasked_cells = CELLS.saturating_sub(mask.count());
        if mask != self.mask {
            self.reference = self.reference.wrapping_add(1);
            if let Some(filter) = self.clutter.as_mut() {
                filter.reset();
                filter.set_mask(&mask);
            }
        }
        for (i, open) in self.open.iter_mut().enumerate() {
            *open = !mask.get((i % W) as u16, (i / W) as u16);
        }
        self.mask = mask;
        Ok(())
    }

    /// Reduces `luma` into 80x45 cell means and runs one motion step at `at_us`.
    pub fn update(&mut self, at_us: Us, luma: Luma<'_>) -> Result<MotionFrame, MotionError> {
        let mut means = [0.0_f32; CELLS];
        if let Err(e) = reduce(luma, &mut means) {
            // A bridge is for this picture, failed or not.
            self.bridge_us = None;
            return Err(e);
        }
        let size = (luma.width, luma.height);
        if self.size.is_some_and(|before| before != size) {
            self.reference = self.reference.wrapping_add(1);
            if let Some(filter) = self.clutter.as_mut() {
                filter.reset();
            }
        }
        self.size = Some(size);
        self.update_means(at_us, &means)
    }

    /// Runs one motion step at `at_us` on precomputed 80x45 cell means.
    ///
    /// Returns [`MotionError::BadGeometry`] if `means.len() != 3600` or if any entry is not finite,
    /// leaving the background model unchanged (a [`MotionDetector::bridge_gap`] is used up all the same). Finite entries
    /// are clamped to `[0.0, 255.0]` when stored in the background model.
    pub fn update_means(&mut self, at_us: Us, means: &[f32]) -> Result<MotionFrame, MotionError> {
        let bridge_us = self.bridge_us.take();
        if means.len() != CELLS || !means.iter().fold(true, |ok, v| ok & v.is_finite()) {
            return Err(MotionError::BadGeometry);
        }

        if let Some(prior) = self.previous_at_us
            && at_us == prior
            && let Some(prev) = &self.previous_frame
        {
            return Ok(prev.clone());
        }

        self.means.clear();
        self.means
            .extend(means.iter().map(|&v| v.clamp(0.0, 255.0)));

        let reset_gap = self.params.reset_gap_us.max(0);
        let limit = bridge_us.map_or(reset_gap, |us| us.max(reset_gap));
        let dt_us = match self.previous_at_us {
            Some(prior) if at_us > prior => {
                let diff = at_us.abs_diff(prior);
                if diff > limit.unsigned_abs() {
                    None
                } else {
                    // Across a longer, bridged gap the model learns as over the longest gap it carries on through by
                    // itself: nobody saw the cells meanwhile, so the time must not count as foreground age.
                    Some((diff as Us).min(reset_gap))
                }
            }
            _ => None,
        };

        self.cells.clear();
        self.slight.clear();
        let Some(dt_us) = dt_us else {
            self.reference = self.reference.wrapping_add(1);
            self.active = [[false; COLS - 1]; ROWS - 1];
            self.background.clear();
            self.background
                .extend(means.iter().map(|&v| v.clamp(0.0, 255.0)));
            self.foreground.clear();
            self.foreground.resize(CELLS, 0.0);
            let init_var = (self.params.t_min / self.params.k).powi(2);
            self.variance.clear();
            self.variance.resize(CELLS, init_var);
            self.residuals.resize(CELLS, 0.0);
            // The clutter filter ages its learning over a gap; a time going back says nothing of how long passed,
            // so it starts cold.
            if let Some(filter) = self.clutter.as_mut() {
                match self.previous_at_us {
                    Some(prior) if at_us > prior => filter.gap(at_us.saturating_sub(prior)),
                    Some(_) => filter.reset(),
                    None => {}
                }
            }
            let frame = MotionFrame {
                at_us,
                score: 0.0,
                regions: Vec::new(),
                grid: CellMask::empty(BINS_W, BINS_H),
                subjects: Vec::new(),
                subjects_since: None,
            };
            self.previous_at_us = Some(at_us);
            self.previous_frame = Some(frame.clone());
            self.regions_since = None;
            return Ok(frame);
        };

        let dt = dt_seconds(dt_us);
        let stuck_after_s = self.params.stuck_after_us as f32 / 1e6;
        let alpha = adaptation_rate(dt, self.params.fast_tau_us);
        let slow = adaptation_rate(dt, self.params.slow_tau_us);

        self.residuals.clear();
        self.residuals.extend(
            means
                .iter()
                .zip(&self.background)
                .zip(&self.open)
                .filter(|&(_, &open)| open)
                .map(|((&pixel, &bg), _)| pixel - bg),
        );
        let shift = if self.residuals.is_empty() {
            0.0
        } else {
            let middle = self.residuals.len() / 2;
            *self
                .residuals
                .select_nth_unstable_by(middle, f32::total_cmp)
                .1
        };

        // Every cell alike and with no branch, so the compiler does several at a time.
        let mut marks = [0_u8; CELLS];
        let params = self.params;
        for ((((((&mean, &open), bg), variance), fg), difference), mark) in means
            .iter()
            .zip(&self.open)
            .zip(&mut self.background)
            .zip(&mut self.variance)
            .zip(&mut self.foreground)
            .zip(&mut self.differences)
            .zip(&mut marks)
        {
            let shifted = (*bg + shift).clamp(0.0, 255.0);
            let residual = mean - shifted;
            let threshold = (params.k * variance.sqrt()).clamp(params.t_min, params.t_max);
            let still = residual.abs() <= threshold;
            let learned = (1.0 - alpha) * (*variance + alpha * residual * residual);
            *variance = if still { learned } else { *variance };
            *fg = if still { 0.0 } else { *fg + dt };
            let rate = if *fg > stuck_after_s { slow } else { 0.0 };
            let rate = if still { alpha } else { rate };
            *bg = (shifted + rate * residual).clamp(0.0, 255.0);
            *difference = if open & !still { residual } else { 0.0 };
            *mark = u8::from(open & (residual.abs() > SLIGHT_SHARE * threshold));
        }

        // Few cells moved on most pictures: eight at a time are passed over.
        let mut bins = [[0_u8; COLS]; ROWS];
        self.foreground_cells.clear();
        for (n, eight) in marks.as_chunks::<8>().0.iter().enumerate() {
            if *eight == [0; 8] {
                continue;
            }
            for i in (n * 8..)
                .zip(eight)
                .filter(|&(_, &m)| m != 0)
                .map(|(i, _)| i)
            {
                let (x, y) = (i % W, i / W);
                self.slight.set(x as u16, y as u16, true);
                if self.differences[i] != 0.0 {
                    self.cells.set(x as u16, y as u16, true);
                    self.foreground_cells.push(i as u16);
                    bins[y / STEP][x / STEP] += 1;
                }
            }
        }

        let mut grid = CellMask::empty(BINS_W, BINS_H);
        for (by, bin_row) in bins.iter().enumerate() {
            for (bx, &count) in bin_row.iter().enumerate() {
                if count > 0 {
                    grid.set(bx as u16, by as u16, true);
                }
            }
        }

        let min_cells = u16::from(self.params.min_cells);
        let mut regions = Vec::new();
        for (wy, active_row) in self.active.iter_mut().enumerate() {
            for (wx, active_slot) in active_row.iter_mut().enumerate() {
                let sum: u16 = bins
                    .get(wy..wy + 2)
                    .into_iter()
                    .flatten()
                    .flat_map(|row| row.get(wx..wx + 2).into_iter().flatten())
                    .map(|&v| u16::from(v))
                    .sum();
                let is_active = sum >= min_cells;
                let previous = std::mem::replace(active_slot, is_active);
                if is_active && (self.params.persistence == 1 || previous) {
                    let left = ((wx * STEP) as f64 / W as f64) as f32;
                    let top = ((wy * STEP) as f64 / H as f64) as f32;
                    let right = (((wx + 2) * STEP).min(W) as f64 / W as f64) as f32;
                    let bottom = (((wy + 2) * STEP).min(H) as f64 / H as f64) as f32;
                    if let Ok(rect) = Rect::from_corners(left, top, right, bottom) {
                        regions.push(rect);
                    }
                }
            }
        }

        let score = if self.unmasked_cells == 0 {
            0.0
        } else {
            ((self.foreground_cells.len() as f64 / self.unmasked_cells as f64) as f32)
                .clamp(0.0, 1.0)
        };
        self.regions_since = if regions.is_empty() {
            None
        } else {
            Some(self.regions_since.unwrap_or(at_us))
        };
        let (subjects, subjects_since) = match self.clutter.as_mut() {
            None => (regions.clone(), (!regions.is_empty()).then_some(at_us)),
            Some(filter) => {
                let mut kept = Vec::new();
                let since = filter.step(
                    at_us,
                    dt,
                    &self.differences,
                    &self.foreground_cells,
                    self.unmasked_cells,
                    &mut kept,
                );
                // Never earlier than the run of pictures with regions it is part of: the filter only leaves motion out.
                match self.regions_since {
                    _ if regions.is_empty() => (Vec::new(), None),
                    Some(first) => (kept, since.map(|s| s.max(first))),
                    None => (kept, since.map(|_| at_us)),
                }
            }
        };
        let frame = MotionFrame {
            at_us,
            score,
            regions,
            grid,
            subjects,
            subjects_since,
        };
        self.previous_at_us = Some(at_us);
        self.previous_frame = Some(frame.clone());
        Ok(frame)
    }

    /// The 80x45 cells that were foreground and unmasked at the latest update (empty before the
    /// first update, at a cold start and after [`MotionDetector::reset`]). Cells are an even
    /// split of the picture: cell `(c, r)` spans `x` from `c / 80` to `(c + 1) / 80` and `y` from
    /// `r / 45` to `(r + 1) / 45`. The report reads it to tell a parked object that left from one
    /// the detector misses.
    pub fn foreground(&self) -> CellMask {
        self.cells.clone()
    }

    /// The 80x45 cells that differed from the background at the latest update by at least half of what makes one
    /// foreground, and were unmasked: [`MotionDetector::foreground`] and the cells that came near it. Too weak to say
    /// that something moved, enough to say where to look closer.
    pub fn slight(&self) -> CellMask {
        self.slight.clone()
    }

    /// The 80x45 reduced cell means clamped to `[0, 255]` from the latest update (empty before
    /// the first update and after [`MotionDetector::reset`]). Reused by left-object detection so
    /// the luma plane is reduced once per picture.
    pub fn means(&self) -> &[f32] {
        &self.means
    }

    /// The 80x45 exclusion mask in force.
    pub fn mask(&self) -> &CellMask {
        &self.mask
    }

    /// A number that changes whenever what the background is compared with changes: at every cold start (the first
    /// picture, a picture whose time goes back, a gap past `reset_gap_us` that was not bridged, after [`MotionDetector::reset`]), when the
    /// mask changes, and when the luma plane given to [`MotionDetector::update`] changes size. Foreground from before
    /// a change says nothing about the picture after it.
    pub fn reference(&self) -> u64 {
        self.reference
    }

    /// The clutter filter, for the filter's own tests.
    #[cfg(test)]
    pub(crate) fn clutter_filter(&self) -> Option<&ClutterFilter> {
        self.clutter.as_ref()
    }

    /// Forgets everything the clutter filter has learned, leaving the motion model as it is: for a new source (the
    /// camera reconnected, or its stream changed), whose view may not be the one the filter learned.
    pub fn forget_clutter(&mut self) {
        if let Some(filter) = self.clutter.as_mut() {
            filter.reset();
        }
    }

    /// Says that the pictures missing before the next one were lost on their way here, not that their source stopped:
    /// the next picture keeps the background across a gap of at most `limit_us`. It never shortens `reset_gap_us`,
    /// holds for one picture (one that fails included), and changes nothing about time going back.
    pub fn bridge_gap(&mut self, limit_us: Us) {
        self.bridge_us = Some(limit_us.max(0));
    }

    /// Resets the temporal background model, variance, foreground timers, persistence state,
    /// and previous frame, while keeping `params` and the configured mask.
    pub fn reset(&mut self) {
        self.background.clear();
        self.foreground.clear();
        self.variance.clear();
        self.residuals.clear();
        self.previous_at_us = None;
        self.bridge_us = None;
        self.previous_frame = None;
        self.regions_since = None;
        self.active = [[false; COLS - 1]; ROWS - 1];
        self.cells.clear();
        self.slight.clear();
        self.means.clear();
        if let Some(filter) = self.clutter.as_mut() {
            filter.reset();
        }
    }
}

/// Averages a luma plane into 80x45 cell means in row-major order.
///
/// Returns [`MotionError::BadGeometry`] when `width == 0`, `height == 0`, `stride < width`,
/// `data` is shorter than `(height - 1) * stride + width`, or `out.len() != 3600`.
pub fn reduce(luma: Luma<'_>, out: &mut [f32]) -> Result<(), MotionError> {
    if luma.width == 0 || luma.height == 0 || luma.stride < luma.width || out.len() != CELLS {
        return Err(MotionError::BadGeometry);
    }
    let required = (luma.height - 1)
        .checked_mul(luma.stride)
        .and_then(|n| n.checked_add(luma.width));
    if !required.is_some_and(|n| n <= luma.data.len()) {
        return Err(MotionError::BadGeometry);
    }

    let width_u128 = luma.width as u128;
    let height_u128 = luma.height as u128;
    let ranges: [(usize, usize); W] = std::array::from_fn(|x| {
        let x_u128 = x as u128;
        let a = (x_u128 * width_u128 / W as u128) as usize;
        let b = ((x_u128 + 1) * width_u128 / W as u128) as usize;
        (a, b.max(a.saturating_add(1)).min(luma.width))
    });

    for (y, out_row) in out.as_chunks_mut::<W>().0.iter_mut().enumerate() {
        let y_u128 = y as u128;
        let y0 = (y_u128 * height_u128 / H as u128) as usize;
        let y1 = (((y_u128 + 1) * height_u128 / H as u128) as usize)
            .max(y0.saturating_add(1))
            .min(luma.height);
        let mut sums = [0_u64; W];
        let rows = (y0..y1).map(|py| &luma.data[py * luma.stride..][..luma.width]);
        if luma.width == 640 && y1 - y0 <= 128 {
            // A cell is 8 bytes of a row: their sum is kept as four 16-bit ones, which 128 rows of 2 × 255 fit.
            const EVEN: u64 = 0x00ff_00ff_00ff_00ff;
            for row in rows {
                for (sum, cell) in sums.iter_mut().zip(row.as_chunks::<8>().0) {
                    let cell = u64::from_le_bytes(*cell);
                    *sum += (cell & EVEN) + ((cell >> 8) & EVEN);
                }
            }
            for sum in &mut sums {
                let pairs = (*sum & 0x0000_ffff_0000_ffff) + ((*sum >> 16) & 0x0000_ffff_0000_ffff);
                *sum = (pairs & 0xffff_ffff) + (pairs >> 32);
            }
        } else {
            for row in rows {
                for (sum, &(a, b)) in sums.iter_mut().zip(&ranges) {
                    *sum += row[a..b].iter().map(|&v| u64::from(v)).sum::<u64>();
                }
            }
        }
        let row_count = y1.saturating_sub(y0) as f64;
        for ((dst, sum), &(a, b)) in out_row.iter_mut().zip(sums).zip(&ranges) {
            let denom = (row_count * b.saturating_sub(a) as f64) as f32;
            *dst = sum as f32 / denom;
        }
    }
    Ok(())
}

/// Builds the 80x45 motion mask for a camera from mask polygons and OSD rectangles.
///
/// A cell is set when its centre lies inside any polygon (via [`CellMask::add_polygon`]) or inside
/// any OSD rectangle grown by `0.01` on every side and clipped to `[0, 1]` (a centre on the edge
/// counts as inside). OSD rectangles with non-finite or non-positive edges are ignored.
pub fn build_mask(polygons: &[Polygon], osd: &[Rect]) -> CellMask {
    let mut mask = CellMask::empty(GRID_W, GRID_H);
    for polygon in polygons {
        mask.add_polygon(polygon);
    }
    let cols_f = f64::from(GRID_W);
    let rows_f = f64::from(GRID_H);
    for &rect in osd {
        let sr = rect.right();
        let sb = rect.bottom();
        if !rect.x.is_finite()
            || !rect.y.is_finite()
            || !rect.w.is_finite()
            || !rect.h.is_finite()
            || !sr.is_finite()
            || !sb.is_finite()
            || rect.w <= 0.0
            || rect.h <= 0.0
            || sr <= rect.x
            || sb <= rect.y
        {
            continue;
        }
        let grown = rect.grown(OSD_GROW_BY);
        let right = grown.right();
        let bottom = grown.bottom();
        if grown.w <= 0.0 || grown.h <= 0.0 || right <= grown.x || bottom <= grown.y {
            continue;
        }
        for row in 0..GRID_H {
            let cy = ((f64::from(row) + 0.5) / rows_f) as f32;
            if cy < grown.y || cy > bottom {
                continue;
            }
            for col in 0..GRID_W {
                let cx = ((f64::from(col) + 0.5) / cols_f) as f32;
                if cx >= grown.x && cx <= right {
                    mask.set(col, row, true);
                }
            }
        }
    }
    mask
}

#[cfg(test)]
mod tests {
    use sw_geom::Point;

    use super::*;

    fn secs_to_us(t: f64) -> Us {
        (t * 1e6).round() as Us
    }

    /// Fixed 50 ms step helper matching the prototype's `Gate::update`.
    fn update_step(
        det: &mut MotionDetector,
        luma: &[u8],
        width: usize,
        height: usize,
        stride: usize,
    ) -> Result<MotionFrame, MotionError> {
        let next_us = det.previous_at_us.map_or(0, |prev| prev + 50_000);
        det.update(
            next_us,
            Luma {
                data: luma,
                width,
                height,
                stride,
            },
        )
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

    // --- The prototype's tests (17), ported ---

    #[test]
    fn cold_start_uses_the_minimum_threshold_without_calibration() {
        let mut gate = MotionDetector::new(MotionParams::default()).unwrap();
        let mut grid = [80.0_f32; CELLS];
        gate.update_means(0, &grid).unwrap();
        grid[..72].fill(100.0);
        gate.update_means(50_000, &grid).unwrap();
        assert!(
            !gate
                .update_means(100_000, &grid)
                .unwrap()
                .regions
                .is_empty()
        );
    }

    #[test]
    fn cold_start_three_second_comparison() {
        for subject in [false, true] {
            let mut counts = [0; 2];
            for (prior, total) in [30.0_f32, 12.0].into_iter().zip(&mut counts) {
                let mut g = MotionDetector::new(MotionParams::default()).unwrap();
                let mut img = vec![80.0_f32; CELLS];
                for n in 0..60 {
                    if subject {
                        if n > 0 {
                            img[..72].fill(100.0);
                        }
                    } else {
                        img[..72].fill(if n / 2 % 2 == 0 { 89.0 } else { 71.0 });
                    }
                    let r = g
                        .update_means(secs_to_us(f64::from(n) / 20.0), &img)
                        .unwrap();
                    if n == 0 {
                        g.variance.fill((prior / g.params.k).powi(2));
                    }
                    *total += usize::from(!r.regions.is_empty());
                }
            }
            assert!(counts[1] > counts[0]);
        }
    }

    #[test]
    fn first_three_seconds_and_timestamp_discontinuities() {
        let mut g = MotionDetector::new(MotionParams::default()).unwrap();
        let mut grid = vec![80.0_f32; CELLS];
        g.update_means(0, &grid).unwrap();
        grid[..72].fill(100.0);
        let mut fired = 0;
        for n in 1..60 {
            let t = secs_to_us(f64::from(n) / 20.0);
            let frame = g.update_means(t, &grid).unwrap();
            let before = g.foreground.clone();
            assert_eq!(frame, g.update_means(t, &grid).unwrap());
            assert_eq!(g.foreground, before);
            fired += usize::from(!frame.regions.is_empty());
        }
        assert_eq!(fired, 58);
        assert!(g.update_means(5_100_000, &grid).unwrap().regions.is_empty());
    }

    #[test]
    fn masked_majority_does_not_set_exposure_and_background_is_bounded() {
        let mut g = MotionDetector::new(MotionParams::default()).unwrap();
        let mut mask = CellMask::empty(GRID_W, GRID_H);
        for row in 0..31 {
            for col in 0..GRID_W {
                mask.set(col, row, true);
            }
        }
        assert_eq!(mask.count(), 2_480);
        g.set_mask(mask).unwrap();
        let mut grid = vec![250.0_f32; CELLS];
        grid[..W * 31].fill(1.0);
        g.update_means(0, &grid).unwrap();
        grid.fill(255.0);
        g.update_means(50_000, &grid).unwrap();
        assert!(g.background[0] < 7.0);
        grid[W * 31..].fill(0.0);
        g.update_means(100_000, &grid).unwrap();
        assert!(g.background.iter().all(|v| (0.0..=255.0).contains(v)));
    }

    #[test]
    fn default_uses_the_selected_continuous_replay_setting() {
        let p = MotionParams::default();
        assert_eq!((p.k, p.t_min, p.t_max, p.persistence), (2.5, 12.0, 30.0, 2));
    }

    #[test]
    fn persistence_requires_consecutive_region_activity() {
        let params = MotionParams {
            persistence: 2,
            ..MotionParams::default()
        };
        let mut g = MotionDetector::new(params).unwrap();
        let mut a = vec![30_u8; CELLS];
        update_step(&mut g, &a, W, H, W).unwrap();
        for (value, open) in [(100, false), (30, false), (100, false), (100, true)] {
            a[..16].fill(value);
            assert_eq!(
                !update_step(&mut g, &a, W, H, W).unwrap().regions.is_empty(),
                open
            );
        }
    }

    // Quiet after three seconds, and a subject on the same cells after five seconds.
    fn flicker_response(params: MotionParams) -> (bool, bool) {
        let mut quiet = true;
        let mut detected = true;
        for fps in [10, 15, 20] {
            for hold in [1, 2, fps / 2] {
                let mut gate = MotionDetector::new(params).unwrap();
                let mut img = vec![80_u8; CELLS];
                for n in 0..fps * 5 {
                    let slow = hold == fps / 2;
                    let phase = if slow { 2 * n / fps } else { n / hold };
                    let amplitude = if slow { 10 } else { 9 };
                    img[..72].fill(if phase % 2 == 0 {
                        80 + amplitude
                    } else {
                        80 - amplitude
                    });
                    let t = secs_to_us(f64::from(n) / f64::from(fps));
                    let frame = gate
                        .update(
                            t,
                            Luma {
                                data: &img,
                                width: W,
                                height: H,
                                stride: W,
                            },
                        )
                        .unwrap();
                    if n == 0 {
                        gate.variance.fill((params.t_max / params.k).powi(2));
                    } // Calibrated-noise control from round five.
                    if n >= 3 * fps {
                        quiet &= frame.regions.is_empty();
                    }
                }
                img[..72].fill(110);
                for n in 0..params.persistence {
                    let t = secs_to_us(5.0 + f64::from(n) / f64::from(fps));
                    let frame = gate
                        .update(
                            t,
                            Luma {
                                data: &img,
                                width: W,
                                height: H,
                                stride: W,
                            },
                        )
                        .unwrap();
                    if n + 1 == params.persistence {
                        detected &= !frame.regions.is_empty();
                    }
                }
            }
        }
        (quiet, detected)
    }

    #[test]
    fn grid_flicker_subjects() {
        for k in [2.5, 3.5] {
            for t_min in [8.0, 12.0, 15.0] {
                for persistence in [1, 2] {
                    let params = MotionParams {
                        k,
                        t_min,
                        t_max: 30.0,
                        persistence,
                        ..MotionParams::default()
                    };
                    let (quiet, detected) = flicker_response(params);
                    assert!(quiet);
                    if k == 2.5 {
                        assert!(detected);
                    }
                }
            }
        }
    }

    #[test]
    fn variance_gate_preserves_subjects_and_learns_jitter() {
        assert_eq!(flicker_response(MotionParams::default()), (true, true));
        for (count, contrast, ramp) in [(72, 30, 6), (1980, 40, 0), (36, 20, 0)] {
            for persistence in [1, 2] {
                let params = MotionParams {
                    persistence,
                    ..MotionParams::default()
                };
                let mut gate = MotionDetector::new(params).unwrap();
                let mut img = vec![50_u8; CELLS];
                for n in 0_u8..80 {
                    img.fill(50 + ramp * n.saturating_sub(70));
                    let t = secs_to_us(f64::from(n) / 20.0);
                    gate.update(
                        t,
                        Luma {
                            data: &img,
                            width: W,
                            height: H,
                            stride: W,
                        },
                    )
                    .unwrap();
                }
                for n in 0..persistence {
                    let background = 50 + ramp * (10 + n);
                    img.fill(background);
                    img[..count].fill(background + contrast);
                    let t = secs_to_us(4.0 + f64::from(n) / 20.0);
                    let frame = gate
                        .update(
                            t,
                            Luma {
                                data: &img,
                                width: W,
                                height: H,
                                stride: W,
                            },
                        )
                        .unwrap();
                    assert_eq!(
                        !frame.regions.is_empty(),
                        n + 1 == persistence,
                        "{count} cells, {persistence} frames"
                    );
                }
            }
        }
    }

    #[test]
    fn sequential_means_match_reference() {
        let (w, h, stride) = (707, 481, 720);
        let img: Vec<u8> = (0..h * stride).map(|i| (i % 251) as u8).collect();
        let mut out = vec![0.0_f32; CELLS];
        reduce(
            Luma {
                data: &img,
                width: w,
                height: h,
                stride,
            },
            &mut out,
        )
        .unwrap();
        for y in 0..H {
            for x in 0..W {
                let (a, b) = (x * w / W, (x + 1) * w / W);
                let (c, d) = (y * h / H, (y + 1) * h / H);
                let sum: u32 = (c..d)
                    .flat_map(|j| img[j * stride + a..j * stride + b].iter().copied())
                    .map(u32::from)
                    .sum();
                assert_eq!(out[y * W + x], sum as f32 / ((d - c) * (b - a)) as f32);
            }
        }
    }

    #[test]
    fn partial_exposure_shift_reports_the_minority_region() {
        let mut gate = MotionDetector::new(MotionParams::default()).unwrap();
        let mut img = vec![30_u8; CELLS];
        update_step(&mut gate, &img, W, H, W).unwrap();
        img[..CELLS * 6 / 10].fill(90);
        assert!(
            update_step(&mut gate, &img, W, H, W)
                .unwrap()
                .regions
                .is_empty()
        );
        let frame = update_step(&mut gate, &img, W, H, W).unwrap();
        assert!(!frame.regions.is_empty());
        assert!(frame.regions.iter().all(|r| r.y > 0.4));
    }

    #[test]
    fn held_flicker_cannot_hide_a_subject() {
        let mut g = MotionDetector::new(MotionParams::default()).unwrap();
        let mut img = vec![24_u8; CELLS];
        for y in 10..14 {
            img[y * W + 12..y * W + 16].fill(42);
        }
        update_step(&mut g, &img, W, H, W).unwrap();
        g.variance.fill((g.params.t_max / g.params.k).powi(2)); // Calibrated held-flicker control.
        for t in 0..48 {
            let level = [24, 25, 61, 61, 60, 24][t % 6];
            for y in 10..14 {
                img[y * W + 12..y * W + 16].fill(level);
            }
            let frame = update_step(&mut g, &img, W, H, W).unwrap();
            if t > 24 {
                assert!(frame.regions.is_empty(), "flicker at {t}");
            }
        }
        for y in 10..14 {
            img[y * W + 12..y * W + 16].fill(150);
        }
        assert!(
            update_step(&mut g, &img, W, H, W)
                .unwrap()
                .regions
                .is_empty()
        );
        assert!(
            !update_step(&mut g, &img, W, H, W)
                .unwrap()
                .regions
                .is_empty()
        );
    }

    #[test]
    fn brightness_step_settles_immediately() {
        let mut g = MotionDetector::new(MotionParams::default()).unwrap();
        update_step(&mut g, &vec![25; 640 * 360], 640, 360, 640).unwrap();
        for _ in 0..4 {
            assert!(
                update_step(&mut g, &vec![80; 640 * 360], 640, 360, 640)
                    .unwrap()
                    .regions
                    .is_empty()
            );
        }
    }

    #[test]
    fn block_flicker_learns_local_noise() {
        let mut g = MotionDetector::new(MotionParams::default()).unwrap();
        let mut img = vec![28_u8; 640 * 360];
        update_step(&mut g, &img, 640, 360, 640).unwrap();
        for i in 0..36 {
            for row in 80..96 {
                img[row * 640 + 80..row * 640 + 96].fill(if i % 2 == 0 { 57 } else { 23 });
            }
            let frame = update_step(&mut g, &img, 640, 360, 640).unwrap();
            if i > 14 {
                assert!(frame.regions.is_empty());
            }
        }
    }

    #[test]
    fn narrow_crossing_and_pause_remain_visible() {
        let mut g = MotionDetector::new(MotionParams::default()).unwrap();
        let mut img = vec![32_u8; 640 * 360];
        update_step(&mut g, &img, 640, 360, 640).unwrap();
        for i in 0..90 {
            img.fill(32);
            let x = 80 + i.min(22);
            for y in 100..151 {
                img[y * 640 + x..y * 640 + x + 3].fill(165);
            }
            assert_eq!(
                update_step(&mut g, &img, 640, 360, 640)
                    .unwrap()
                    .regions
                    .is_empty(),
                i == 0,
                "frame {i}"
            );
        }
    }

    #[test]
    fn idle_refresh_and_invalid_geometry() {
        let mut g = MotionDetector::new(MotionParams::default()).unwrap();
        assert_eq!(
            update_step(&mut g, &[], 0, 4, 8),
            Err(MotionError::BadGeometry)
        );
        assert_eq!(
            update_step(&mut g, &[], 4, 0, 8),
            Err(MotionError::BadGeometry)
        );
    }

    #[test]
    fn night_sensor_noise_stays_quiet() {
        let mut gate = MotionDetector::new(MotionParams::default()).unwrap();
        let mut state = 7_u32;
        let mut img = vec![0_u8; 704 * 480];
        for _ in 0..20 {
            for p in &mut img {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                *p = 15 + (state >> 27) as u8;
            }
            assert!(
                update_step(&mut gate, &img, 704, 480, 704)
                    .unwrap()
                    .regions
                    .is_empty()
            );
        }
    }

    #[test]
    fn padded_night_noise_cross_tile_and_pause() {
        for (w, h) in [(640, 360), (704, 480)] {
            let stride = w + 37;
            let mut data = vec![34_u8; stride * h];
            for row in data.chunks_exact_mut(stride) {
                row[w..].fill(255);
            }
            let mut gate = MotionDetector::new(MotionParams::default()).unwrap();
            assert!(
                update_step(&mut gate, &data, w, h, stride)
                    .unwrap()
                    .regions
                    .is_empty()
            );
            for _ in 0..80 {
                update_step(&mut gate, &data, w, h, stride).unwrap();
            }
            // Isolated hot pixels across adjacent cells have little influence on each cell mean.
            for y in 7..=8 {
                for x in 7..=8 {
                    let cx = (2 * x + 1) * w / (2 * W);
                    let cy = (2 * y + 1) * h / (2 * H);
                    data[cy * stride + cx] = 150;
                }
            }
            assert!(
                update_step(&mut gate, &data, w, h, stride)
                    .unwrap()
                    .regions
                    .is_empty()
            );
            for y in 7..=8 {
                for x in 7..=8 {
                    let cx = (2 * x + 1) * w / (2 * W);
                    let cy = (2 * y + 1) * h / (2 * H);
                    for py in cy - 1..=cy + 1 {
                        data[py * stride + cx - 1..=py * stride + cx + 1].fill(220);
                    }
                }
            }
            for i in 0..150 {
                assert_eq!(
                    update_step(&mut gate, &data, w, h, stride)
                        .unwrap()
                        .regions
                        .is_empty(),
                    i == 0
                );
            }
            let full_mask = build_mask(&[rect_polygon(0.0, 0.0, 1.0, 1.0)], &[]);
            gate.set_mask(full_mask).unwrap();
            assert!(
                update_step(&mut gate, &data, w, h, stride)
                    .unwrap()
                    .regions
                    .is_empty()
            );
        }
    }

    // --- New acceptance tests from brief (5) ---

    #[test]
    fn mask_cells_never_score() {
        let mut det = MotionDetector::new(MotionParams::default()).unwrap();
        let mut mask = CellMask::empty(GRID_W, GRID_H);
        for row in 0..GRID_H {
            for col in 0..40 {
                mask.set(col, row, true);
            }
        }
        det.set_mask(mask).unwrap();

        let mut means = vec![80.0_f32; CELLS];
        let first = det.update_means(0, &means).unwrap();
        assert_eq!(first.score, 0.0);
        assert!(first.regions.is_empty());

        for row in 10..18 {
            for col in 10..18 {
                means[row * W + col] = 220.0;
            }
        }
        for n in 1..=20 {
            let frame = det.update_means(n * 50_000, &means).unwrap();
            assert_eq!(frame.score, 0.0, "frame {n}");
            assert!(frame.regions.is_empty(), "frame {n}");
        }
    }

    #[test]
    fn score_is_fraction_of_unmasked_cells() {
        let mut det = MotionDetector::new(MotionParams::default()).unwrap();
        let mut means = vec![80.0_f32; CELLS];
        for n in 0..=40 {
            det.update_means(n * 50_000, &means).unwrap();
        }
        for row in 0..18 {
            for col in 0..20 {
                means[row * W + col] = 160.0;
            }
        }
        det.update_means(41 * 50_000, &means).unwrap();
        let second = det.update_means(42 * 50_000, &means).unwrap();
        assert!(
            (second.score - 0.1).abs() <= 0.001,
            "expected score ~0.1, got {}",
            second.score
        );
        assert!(!second.regions.is_empty());
    }

    #[test]
    fn grid_marks_bins_with_foreground() {
        let mut det = MotionDetector::new(MotionParams::default()).unwrap();
        let mut means = vec![80.0_f32; CELLS];
        for n in 0..=40 {
            det.update_means(n * 50_000, &means).unwrap();
        }
        for row in 0..8 {
            for col in 0..8 {
                means[row * W + col] = 160.0;
            }
        }
        det.update_means(41 * 50_000, &means).unwrap();
        let second = det.update_means(42 * 50_000, &means).unwrap();
        assert_eq!(second.grid.cols(), BINS_W);
        assert_eq!(second.grid.rows(), BINS_H);
        assert_eq!(second.grid.count(), 4);
        for by in 0..BINS_H {
            for bx in 0..BINS_W {
                let expected = bx < 2 && by < 2;
                assert_eq!(second.grid.get(bx, by), expected, "bin ({bx}, {by})");
            }
        }
    }

    #[test]
    fn foreground_gives_the_unmasked_cells_of_the_latest_update() {
        let mut det = MotionDetector::new(MotionParams::default()).unwrap();
        assert_eq!(det.foreground(), CellMask::empty(GRID_W, GRID_H));
        let mut mask = CellMask::empty(GRID_W, GRID_H);
        mask.set(5, 3, true);
        det.set_mask(mask).unwrap();
        let mut means = vec![80.0_f32; CELLS];
        for n in 0..=40 {
            det.update_means(n * 50_000, &means).unwrap();
        }
        assert_eq!(det.foreground().count(), 0);
        // A 6x4 block changes: every cell of it but the masked one is foreground.
        for row in 1..5 {
            for col in 2..8 {
                means[row * W + col] = 160.0;
            }
        }
        det.update_means(41 * 50_000, &means).unwrap();
        let cells = det.foreground();
        assert_eq!((cells.cols(), cells.rows()), (GRID_W, GRID_H));
        assert_eq!(cells.count(), 23);
        for row in 0..GRID_H {
            for col in 0..GRID_W {
                let expected =
                    (2..8).contains(&col) && (1..5).contains(&row) && (col, row) != (5, 3);
                assert_eq!(cells.get(col, row), expected, "cell ({col}, {row})");
            }
        }
        // A repeated time changes nothing; a reset clears it.
        det.update_means(41 * 50_000, &means).unwrap();
        assert_eq!(det.foreground(), cells);
        det.reset();
        assert_eq!(det.foreground().count(), 0);
    }

    /// Half the threshold (12 on a picture that has been still) is slight, less is nothing, and foreground is slight too.
    #[test]
    fn slight_gives_the_cells_that_come_near_foreground_as_well() {
        let mut det = MotionDetector::new(MotionParams::default()).unwrap();
        assert_eq!(det.slight(), CellMask::empty(GRID_W, GRID_H));
        let mut mask = CellMask::empty(GRID_W, GRID_H);
        mask.set(9, 3, true);
        det.set_mask(mask).unwrap();
        let mut means = vec![80.0_f32; CELLS];
        for n in 0..=40 {
            det.update_means(n * 50_000, &means).unwrap();
        }
        assert_eq!(det.slight().count(), 0);
        for (col, by) in [(3, 5.0), (5, 8.0), (7, -20.0), (9, 8.0)] {
            means[3 * W + col] += by;
        }
        let frame = det.update_means(41 * 50_000, &means).unwrap();
        assert!(frame.regions.is_empty());
        let mut expected = CellMask::empty(GRID_W, GRID_H);
        expected.set(7, 3, true);
        assert_eq!(det.foreground(), expected);
        expected.set(5, 3, true);
        assert_eq!(det.slight(), expected);
        det.reset();
        assert_eq!(det.slight().count(), 0);
    }

    fn plane_luma(data: &[u8], width: usize, height: usize) -> Luma<'_> {
        Luma {
            data,
            width,
            height,
            stride: width,
        }
    }

    #[test]
    fn reference_changes_at_a_cold_start_a_mask_change_and_a_new_picture_size() {
        let mut det = MotionDetector::new(MotionParams::default()).unwrap();
        let plane = |w: usize, h: usize| vec![80_u8; w * h];
        let small = plane(640, 360);
        let large = plane(1280, 720);

        let first = det.reference();
        det.update(0, plane_luma(&small, 640, 360)).unwrap();
        let cold = det.reference();
        assert_ne!(cold, first, "cold start");
        det.update(50_000, plane_luma(&small, 640, 360)).unwrap();
        det.update(50_000, plane_luma(&small, 640, 360)).unwrap();
        assert_eq!(det.reference(), cold, "steady pictures and a repeated time");
        det.set_mask(CellMask::empty(GRID_W, GRID_H)).unwrap();
        assert_eq!(det.reference(), cold, "the same mask");
        let mut mask = CellMask::empty(GRID_W, GRID_H);
        mask.set(1, 1, true);
        det.set_mask(mask.clone()).unwrap();
        assert_eq!(det.mask(), &mask);
        let masked = det.reference();
        assert_ne!(masked, cold, "a new mask");
        det.update(100_000, plane_luma(&large, 1280, 720)).unwrap();
        let resized = det.reference();
        assert_ne!(resized, masked, "a new size");
        det.update(150_000, plane_luma(&large, 1280, 720)).unwrap();
        assert_eq!(det.reference(), resized);
        det.update(5_000_000, plane_luma(&large, 1280, 720))
            .unwrap();
        let gap = det.reference();
        assert_ne!(gap, resized, "a gap past reset_gap_us");
        det.update(4_000_000, plane_luma(&large, 1280, 720))
            .unwrap();
        assert_ne!(det.reference(), gap, "time going back");
    }

    #[test]
    fn build_mask_grows_osd() {
        let osd = Rect::new(0.64, 0.0, 0.36, 0.11).unwrap();
        let mask = build_mask(&[], &[osd]);
        assert_eq!(mask.cols(), GRID_W);
        assert_eq!(mask.rows(), GRID_H);
        assert!(mask.get(50, 0));
        assert!(!mask.get(49, 0));
        assert!(mask.get(79, 4));
        assert!(!mask.get(79, 5));
    }

    #[test]
    fn reduce_rejects_bad_geometry() {
        let mut out = vec![0.0_f32; CELLS];
        assert_eq!(
            reduce(
                Luma {
                    data: &[0; 16],
                    width: 0,
                    height: 4,
                    stride: 4,
                },
                &mut out,
            ),
            Err(MotionError::BadGeometry)
        );
        assert_eq!(
            reduce(
                Luma {
                    data: &[0; 32],
                    width: 8,
                    height: 4,
                    stride: 4,
                },
                &mut out,
            ),
            Err(MotionError::BadGeometry)
        );
        assert_eq!(
            reduce(
                Luma {
                    data: &[0; 29],
                    width: 8,
                    height: 4,
                    stride: 8,
                },
                &mut out,
            ),
            Err(MotionError::BadGeometry)
        );
    }

    // --- Additional unit tests ---

    #[test]
    fn params_validate_boundaries() {
        assert_eq!(MotionParams::default().validate(), Ok(()));

        let min_valid = MotionParams {
            k: f32::MIN_POSITIVE,
            t_min: f32::MIN_POSITIVE,
            t_max: f32::MIN_POSITIVE,
            persistence: 1,
            min_cells: 1,
            fast_tau_us: 1,
            slow_tau_us: 1,
            stuck_after_us: 1_000_000,
            reset_gap_us: 100_000,
            clutter: Clutter::Off,
        };
        assert_eq!(min_valid.validate(), Ok(()));
        assert!(MotionDetector::new(min_valid).is_ok());

        let max_valid = MotionParams {
            k: 100.0,
            t_min: 100.0,
            t_max: 255.0,
            persistence: 2,
            min_cells: 64,
            fast_tau_us: 60_000_000,
            slow_tau_us: 600_000_000,
            stuck_after_us: 600_000_000,
            reset_gap_us: 60_000_000,
            clutter: Clutter::Strong,
        };
        assert_eq!(max_valid.validate(), Ok(()));
        assert!(MotionDetector::new(max_valid).is_ok());

        let base = MotionParams::default();
        let invalid_cases = [
            MotionParams { k: 0.0, ..base },
            MotionParams { k: -1.0, ..base },
            MotionParams {
                k: f32::NAN,
                ..base
            },
            MotionParams {
                k: f32::INFINITY,
                ..base
            },
            MotionParams { t_min: 0.0, ..base },
            MotionParams {
                t_min: -1.0,
                ..base
            },
            MotionParams {
                t_min: f32::NAN,
                ..base
            },
            MotionParams {
                t_min: f32::INFINITY,
                ..base
            },
            MotionParams {
                t_max: base.t_min - 0.1,
                ..base
            },
            MotionParams {
                t_max: f32::NAN,
                ..base
            },
            MotionParams {
                t_max: f32::INFINITY,
                ..base
            },
            MotionParams {
                persistence: 0,
                ..base
            },
            MotionParams {
                persistence: 3,
                ..base
            },
            MotionParams {
                min_cells: 0,
                ..base
            },
            MotionParams {
                min_cells: 65,
                ..base
            },
            MotionParams {
                fast_tau_us: 0,
                ..base
            },
            MotionParams {
                fast_tau_us: 60_000_001,
                ..base
            },
            MotionParams {
                slow_tau_us: base.fast_tau_us - 1,
                ..base
            },
            MotionParams {
                slow_tau_us: 600_000_001,
                ..base
            },
            MotionParams {
                stuck_after_us: 999_999,
                ..base
            },
            MotionParams {
                stuck_after_us: 600_000_001,
                ..base
            },
            MotionParams {
                reset_gap_us: 99_999,
                ..base
            },
            MotionParams {
                reset_gap_us: 60_000_001,
                ..base
            },
        ];
        for bad in invalid_cases {
            assert_eq!(bad.validate(), Err(MotionError::BadParams), "{bad:?}");
            assert_eq!(
                MotionDetector::new(bad).unwrap_err(),
                MotionError::BadParams,
                "{bad:?}"
            );
        }
    }

    #[test]
    fn set_mask_validates_size_and_keeps_model() {
        let mut det = MotionDetector::new(MotionParams {
            persistence: 1,
            ..MotionParams::default()
        })
        .unwrap();

        let mut means = vec![80.0_f32; CELLS];
        det.update_means(0, &means).unwrap();

        assert_eq!(
            det.set_mask(CellMask::empty(BINS_W, BINS_H)),
            Err(MotionError::BadMask)
        );
        assert_eq!(
            det.set_mask(CellMask::empty(GRID_W - 1, GRID_H)),
            Err(MotionError::BadMask)
        );
        assert_eq!(
            det.set_mask(CellMask::empty(GRID_W, GRID_H - 1)),
            Err(MotionError::BadMask)
        );
        assert_eq!(
            det.set_mask(CellMask::empty(0, 0)),
            Err(MotionError::BadMask)
        );

        // Mask the left half while keeping the background model established at t = 0.
        let mut mask = CellMask::empty(GRID_W, GRID_H);
        for row in 0..GRID_H {
            for col in 0..40 {
                mask.set(col, row, true);
            }
        }
        det.set_mask(mask).unwrap();

        // Motion on the unmasked right half is immediately detected without cold start.
        for row in 0..8 {
            for col in 40..48 {
                means[row * W + col] = 180.0;
            }
        }
        let frame = det.update_means(50_000, &means).unwrap();
        assert!(!frame.regions.is_empty());
        assert!(frame.score > 0.0);
    }

    #[test]
    fn reset_clears_model_and_keeps_mask() {
        let mut det = MotionDetector::new(MotionParams {
            persistence: 1,
            ..MotionParams::default()
        })
        .unwrap();
        let mut mask = CellMask::empty(GRID_W, GRID_H);
        for row in 0..GRID_H {
            for col in 0..40 {
                mask.set(col, row, true);
            }
        }
        det.set_mask(mask).unwrap();

        let mut means = vec![80.0_f32; CELLS];
        det.update_means(0, &means).unwrap();
        for row in 0..8 {
            for col in 40..48 {
                means[row * W + col] = 180.0;
            }
        }
        let active = det.update_means(50_000, &means).unwrap();
        assert!(!active.regions.is_empty());

        det.reset();

        // First frame after reset is a cold start even at the same timestamp.
        let cold = det.update_means(50_000, &vec![80.0_f32; CELLS]).unwrap();
        assert_eq!(cold.score, 0.0);
        assert!(cold.regions.is_empty());
        assert_eq!(cold.grid.count(), 0);

        // Mask is still in effect after reset: bright patch in masked left half produces no score.
        let mut left_bright = vec![80.0_f32; CELLS];
        for row in 0..8 {
            for col in 0..8 {
                left_bright[row * W + col] = 200.0;
            }
        }
        let after = det.update_means(100_000, &left_bright).unwrap();
        assert_eq!(after.score, 0.0);
        assert!(after.regions.is_empty());
        assert_eq!(after.grid.count(), 0);
    }

    #[test]
    fn repeated_timestamp_returns_full_previous_frame_without_updating() {
        let mut det = MotionDetector::new(MotionParams {
            persistence: 1,
            ..MotionParams::default()
        })
        .unwrap();
        let base = vec![80.0_f32; CELLS];
        let cold = det.update_means(100, &base).unwrap();
        assert_eq!(
            det.update_means(100, &vec![200.0_f32; CELLS]).unwrap(),
            cold
        );

        let mut bright = base.clone();
        for row in 0..8 {
            for col in 0..8 {
                bright[row * W + col] = 200.0;
            }
        }
        let frame = det.update_means(50_100, &bright).unwrap();
        assert!(frame.score > 0.0);
        assert!(!frame.regions.is_empty());
        assert_eq!(frame.grid.count(), 4);

        let bg_before = det.background.clone();
        let var_before = det.variance.clone();
        let fg_before = det.foreground.clone();
        let repeated = det.update_means(50_100, &base).unwrap();
        assert_eq!(repeated, frame);
        assert_eq!(det.background, bg_before);
        assert_eq!(det.variance, var_before);
        assert_eq!(det.foreground, fg_before);
    }

    #[test]
    fn time_discontinuities_and_extreme_timestamps() {
        let params = MotionParams {
            persistence: 1,
            reset_gap_us: 2_000_000,
            ..MotionParams::default()
        };
        let mut det = MotionDetector::new(params).unwrap();
        let base = vec![80.0_f32; CELLS];
        let mut bright = base.clone();
        for row in 0..8 {
            for col in 0..8 {
                bright[row * W + col] = 200.0;
            }
        }

        // Exact reset_gap_us does not reset.
        det.update_means(1_000_000, &base).unwrap();
        let at_limit = det.update_means(3_000_000, &bright).unwrap();
        assert!(!at_limit.regions.is_empty());

        // reset_gap_us + 1 resets.
        let over_limit = det.update_means(5_000_001, &base).unwrap();
        assert_eq!(over_limit.score, 0.0);
        assert!(over_limit.regions.is_empty());
        assert_eq!(over_limit.grid.count(), 0);

        // Backwards timestamp resets.
        det.update_means(5_050_001, &bright).unwrap();
        let back = det.update_means(5_050_000, &base).unwrap();
        assert_eq!(back.score, 0.0);
        assert!(back.regions.is_empty());

        // Negative timestamps and i64::MIN <-> i64::MAX jumps do not overflow.
        det.reset();
        det.update_means(-1_000_000, &base).unwrap();
        let neg_step = det.update_means(-950_000, &bright).unwrap();
        assert!(!neg_step.regions.is_empty());

        det.reset();
        det.update_means(i64::MIN, &base).unwrap();
        let jump_up = det.update_means(i64::MAX, &bright).unwrap();
        assert_eq!(jump_up.score, 0.0);
        assert!(jump_up.regions.is_empty());
        let jump_down = det.update_means(i64::MIN, &base).unwrap();
        assert_eq!(jump_down.score, 0.0);
        assert!(jump_down.regions.is_empty());
    }

    #[test]
    fn a_bridged_gap_keeps_the_background_up_to_its_limit_and_for_one_picture() {
        const LIMIT: Us = 10_000_000;
        let start = 1_000_000;
        let base = vec![80.0_f32; CELLS];
        // Not far above the background: learned as over the whole 10 s it would be within the threshold at once.
        let mut bright = base.clone();
        for row in 0..8 {
            for col in 0..8 {
                bright[row * W + col] = 100.0;
            }
        }
        // Whether the background was kept over `gap`: something that came meanwhile is then foreground.
        let after = |gap: Us, bridged: bool| {
            let mut det = MotionDetector::new(MotionParams {
                persistence: 1,
                ..MotionParams::default()
            })
            .unwrap();
            det.update_means(start, &base).unwrap();
            let reference = det.reference();
            if bridged {
                det.bridge_gap(LIMIT);
            }
            let out = det.update_means(start + gap, &bright).unwrap();
            let kept = det.reference() == reference;
            assert_eq!(!out.regions.is_empty(), kept);
            (det, kept)
        };
        assert!(!after(2_500_000, false).1, "a plain gap");
        assert!(after(2_500_000, true).1);
        assert!(after(LIMIT, true).1, "exactly the limit");
        assert!(!after(LIMIT + 1, true).1, "over the limit");
        assert!(!after(-1, true).1, "time going back");

        // What came during the longest gap is not taken for old foreground and learned away at once.
        let (mut det, _) = after(LIMIT, true);
        let next = det.update_means(start + LIMIT + 50_000, &bright).unwrap();
        assert!(!next.regions.is_empty());

        // The bridge was for that one picture, a repeated time included: the next gap is a plain one.
        det.bridge_gap(LIMIT);
        det.update_means(start + LIMIT + 50_000, &bright).unwrap();
        let reference = det.reference();
        det.update_means(start + LIMIT + 2_600_000, &bright)
            .unwrap();
        assert_ne!(det.reference(), reference);
    }

    #[test]
    fn a_picture_that_fails_uses_the_bridge_up() {
        const LIMIT: Us = 10_000_000;
        let base = vec![80.0_f32; CELLS];
        let bad_luma = Luma {
            data: &[],
            width: 640,
            height: 360,
            stride: 640,
        };
        // A luma plane the reduction refuses, and means that are not all finite.
        let fails: [fn(&mut MotionDetector, Luma<'_>); 2] = [
            |det, bad| assert!(det.update(2_000_000, bad).is_err()),
            |det, _| assert!(det.update_means(2_000_000, &[f32::NAN; CELLS]).is_err()),
        ];
        for fail in fails {
            let mut det = MotionDetector::new(MotionParams::default()).unwrap();
            det.update_means(1_000_000, &base).unwrap();
            let reference = det.reference();
            det.bridge_gap(LIMIT);
            fail(&mut det, bad_luma);
            det.update_means(3_500_000, &base).unwrap();
            assert_ne!(det.reference(), reference, "the gap is a plain one");
        }
    }

    #[test]
    fn all_masked_gives_zero_score_and_no_regions() {
        let mut det = MotionDetector::new(MotionParams {
            persistence: 1,
            ..MotionParams::default()
        })
        .unwrap();
        let mut mask = CellMask::empty(GRID_W, GRID_H);
        for row in 0..GRID_H {
            for col in 0..GRID_W {
                mask.set(col, row, true);
            }
        }
        det.set_mask(mask).unwrap();
        det.update_means(0, &vec![40.0_f32; CELLS]).unwrap();
        let frame = det.update_means(50_000, &vec![220.0_f32; CELLS]).unwrap();
        assert_eq!(frame.score, 0.0);
        assert!(frame.regions.is_empty());
        assert_eq!(frame.grid.count(), 0);
    }

    #[test]
    fn stuck_foreground_adapts_slowly_after_stuck_after_us() {
        let params = MotionParams {
            persistence: 1,
            stuck_after_us: 1_000_000,
            slow_tau_us: 1_600_000,
            ..MotionParams::default()
        };
        let mut det = MotionDetector::new(params).unwrap();
        let mut means = vec![80.0_f32; CELLS];
        det.update_means(0, &means).unwrap();
        for row in 0..8 {
            for col in 0..8 {
                means[row * W + col] = 160.0;
            }
        }

        // Still active throughout the first second before stuck_after_us.
        for n in 1..=20 {
            let frame = det.update_means(n * 50_000, &means).unwrap();
            assert!(!frame.regions.is_empty(), "expected motion at step {n}");
        }

        // After enough time past stuck_after_us, slow adaptation absorbs the parked object.
        let mut settled = false;
        for n in 21..=200 {
            let frame = det.update_means(n * 50_000, &means).unwrap();
            if frame.regions.is_empty() {
                settled = true;
                break;
            }
        }
        assert!(settled, "parked foreground did not adapt into background");
    }

    #[test]
    fn min_cells_controls_window_threshold() {
        let params = MotionParams {
            persistence: 1,
            min_cells: 16,
            ..MotionParams::default()
        };
        let mut det = MotionDetector::new(params).unwrap();
        let mut means = vec![80.0_f32; CELLS];
        det.update_means(0, &means).unwrap();

        // 3x3 = 9 foreground cells: score > 0 and grid set, but below min_cells = 16.
        for row in 0..3 {
            for col in 0..3 {
                means[row * W + col] = 200.0;
            }
        }
        let below = det.update_means(50_000, &means).unwrap();
        assert!(below.score > 0.0);
        assert_eq!(below.grid.count(), 1);
        assert!(below.regions.is_empty());

        // Expand to 4x4 = 16 cells: now meets min_cells.
        for row in 0..4 {
            for col in 0..4 {
                means[row * W + col] = 200.0;
            }
        }
        let at_threshold = det.update_means(100_000, &means).unwrap();
        assert!(!at_threshold.regions.is_empty());
    }

    #[test]
    fn regions_are_row_major_valid_rects() {
        let mut det = MotionDetector::new(MotionParams {
            persistence: 1,
            ..MotionParams::default()
        })
        .unwrap();
        let mut means = vec![80.0_f32; CELLS];
        det.update_means(0, &means).unwrap();
        for row in 0..4 {
            for col in 0..4 {
                means[row * W + col] = 200.0;
            }
        }
        for row in 40..45 {
            for col in 76..80 {
                means[row * W + col] = 200.0;
            }
        }
        let frame = det.update_means(50_000, &means).unwrap();
        assert!(frame.regions.len() >= 2);
        for r in &frame.regions {
            assert!(r.x >= 0.0 && r.right() <= 1.0 && r.right() > r.x);
            assert!(r.y >= 0.0 && r.bottom() <= 1.0 && r.bottom() > r.y);
        }
        for pair in frame.regions.windows(2) {
            assert!(
                pair[0].y < pair[1].y || (pair[0].y == pair[1].y && pair[0].x < pair[1].x),
                "regions not row-major: {:?}",
                frame.regions
            );
        }
    }

    #[test]
    fn build_mask_combines_polygons_and_osd_and_ignores_invalid_osd() {
        let poly = rect_polygon(0.0, 0.0, 0.1, 0.1);
        let osd_valid = Rect::new(0.0, 0.0, 0.49, 0.09).unwrap(); // grows to bottom = 0.1 (exact centre of row 4)
        let osd_invalid = [
            Rect {
                x: f32::NAN,
                y: 0.0,
                w: 0.1,
                h: 0.1,
            },
            Rect {
                x: 0.5,
                y: 0.5,
                w: 0.0,
                h: 0.1,
            },
            Rect {
                x: 0.5,
                y: 0.5,
                w: -0.1,
                h: 0.1,
            },
            Rect {
                x: 1.5,
                y: 0.5,
                w: 0.1,
                h: 0.1,
            },
        ];

        let mask = build_mask(&[poly], &[osd_valid]);
        // Cell (39, 4): cx = 39.5/80 = 0.49375 <= 0.5, cy = 4.5/45 = 0.1 <= 0.1 -> on edge -> inside.
        assert!(mask.get(39, 4));
        assert!(!mask.get(40, 4));
        assert!(!mask.get(39, 5));

        let mask_with_bad = build_mask(&[], &osd_invalid);
        assert_eq!(mask_with_bad.count(), 0);
    }

    #[test]
    fn reduce_and_update_means_edge_cases() {
        let mut out = vec![0.0_f32; CELLS];
        // height == 0
        assert_eq!(
            reduce(
                Luma {
                    data: &[0; 16],
                    width: 4,
                    height: 0,
                    stride: 4,
                },
                &mut out,
            ),
            Err(MotionError::BadGeometry)
        );
        // out wrong length
        assert_eq!(
            reduce(
                Luma {
                    data: &[42; 16],
                    width: 4,
                    height: 4,
                    stride: 4,
                },
                &mut out[..10],
            ),
            Err(MotionError::BadGeometry)
        );
        // overflow in (height - 1) * stride
        assert_eq!(
            reduce(
                Luma {
                    data: &[0; 16],
                    width: 4,
                    height: usize::MAX,
                    stride: usize::MAX,
                },
                &mut out,
            ),
            Err(MotionError::BadGeometry)
        );
        // 1x1 tiny luma plane
        reduce(
            Luma {
                data: &[42],
                width: 1,
                height: 1,
                stride: 1,
            },
            &mut out,
        )
        .unwrap();
        assert!(out.iter().all(|&v| v == 42.0));

        // update_means rejects bad length and non-finite entries without changing state.
        let mut det = MotionDetector::new(MotionParams::default()).unwrap();
        let base = vec![80.0_f32; CELLS];
        det.update_means(0, &base).unwrap();
        assert_eq!(
            det.update_means(50_000, &base[..CELLS - 1]),
            Err(MotionError::BadGeometry)
        );
        for bad_val in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut bad = base.clone();
            bad[123] = bad_val;
            assert_eq!(
                det.update_means(50_000, &bad),
                Err(MotionError::BadGeometry)
            );
        }
        assert_eq!(det.previous_at_us, Some(0));
    }

    #[test]
    fn determinism_and_reexports() {
        let p: crate::MotionParams = crate::motion::MotionParams::default();
        let mut a: crate::MotionDetector = crate::motion::MotionDetector::new(p).unwrap();
        let mut b: crate::motion::MotionDetector = crate::MotionDetector::new(p).unwrap();

        let mut means = vec![50.0_f32; CELLS];
        for n in 0..10 {
            if n >= 3 {
                for row in 4..12 {
                    for col in 8..16 {
                        means[row * W + col] = 170.0;
                    }
                }
            }
            let fa = a.update_means(n * 50_000, &means).unwrap();
            let fb = b.update_means(n * 50_000, &means).unwrap();
            assert_eq!(fa, fb);
        }
    }

    #[test]
    fn slow_adaptation_starts_on_the_180th_picture_at_20_fps() {
        let mut det = MotionDetector::new(MotionParams::default()).unwrap();
        let mut means = vec![80.0_f32; CELLS];
        let mut t: Us = 0;
        for _ in 0..20 {
            det.update_means(t, &means).unwrap();
            t += 50_000;
        }
        assert_eq!(det.background[0], 80.0);

        means[0] = 160.0;
        for step in 1..=179 {
            det.update_means(t, &means).unwrap();
            t += 50_000;
            assert_eq!(
                det.background[0], 80.0,
                "background moved early at step {step}"
            );
        }
        det.update_means(t, &means).unwrap();
        assert!(
            det.background[0] > 80.0,
            "background did not move on 180th foreground picture: {}",
            det.background[0]
        );
    }

    #[test]
    fn slow_adaptation_starts_on_the_91st_picture_at_10_fps() {
        let mut det = MotionDetector::new(MotionParams::default()).unwrap();
        let mut means = vec![80.0_f32; CELLS];
        let mut t: Us = 0;
        for _ in 0..10 {
            det.update_means(t, &means).unwrap();
            t += 100_000;
        }
        assert_eq!(det.background[0], 80.0);

        means[0] = 160.0;
        for step in 1..=90 {
            det.update_means(t, &means).unwrap();
            t += 100_000;
            assert_eq!(
                det.background[0], 80.0,
                "background moved early at step {step}"
            );
        }
        det.update_means(t, &means).unwrap();
        assert!(
            det.background[0] > 80.0,
            "background did not move on 91st foreground picture: {}",
            det.background[0]
        );
    }

    #[test]
    fn adaptation_rate_matches_the_spike_at_50_ms() {
        let params = MotionParams::default();
        let alpha = adaptation_rate(dt_seconds(50_000), params.fast_tau_us);
        let expected = -(-0.05_f32 / 1.6_f32).exp_m1();
        assert_eq!(alpha.to_bits(), expected.to_bits());
    }

    #[test]
    fn last_bin_row_holds_only_cell_row_44() {
        let base = vec![80.0_f32; CELLS];

        let mut det = MotionDetector::new(MotionParams::default()).unwrap();
        det.update_means(0, &base).unwrap();
        let mut row44 = base.clone();
        row44[44 * W..45 * W].fill(200.0);
        let frame44 = det.update_means(50_000, &row44).unwrap();
        assert_eq!(frame44.grid.count(), usize::from(BINS_W));
        for by in 0..BINS_H {
            for bx in 0..BINS_W {
                assert_eq!(
                    frame44.grid.get(bx, by),
                    by == 11,
                    "row 44 bin ({bx}, {by})"
                );
            }
        }

        let mut det = MotionDetector::new(MotionParams::default()).unwrap();
        det.update_means(0, &base).unwrap();
        let mut row43 = base;
        row43[43 * W..44 * W].fill(200.0);
        let frame43 = det.update_means(50_000, &row43).unwrap();
        assert_eq!(frame43.grid.count(), usize::from(BINS_W));
        for by in 0..BINS_H {
            for bx in 0..BINS_W {
                assert_eq!(
                    frame43.grid.get(bx, by),
                    by == 10,
                    "row 43 bin ({bx}, {by})"
                );
            }
        }
    }

    /// The quick loops give what the plain ones they replaced gave (`before.rs`), to the last bit: every size of plane,
    /// with and without a mask, over a scene with a walker, foliage, noise, a slow brightening, a parked block, lights
    /// going on, a lost second and a still picture.
    #[test]
    fn the_quick_loops_give_what_the_plain_ones_did() {
        use crate::clutter::before;
        let mut seed = 5_u32;
        let mut next = move |n: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) % n
        };
        let bits = |v: &[f32]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
        let sizes = [
            (640, 360),
            (640, 480),
            (704, 480),
            (707, 481),
            (640, 7),
            (640, 5_800),
        ];
        for (w, h) in sizes {
            let stride = w + next(3) as usize * 16;
            for full in [false, true] {
                let data: Vec<u8> = (0..stride * h)
                    .map(|_| if full { 255 } else { next(256) as u8 })
                    .collect();
                let luma = Luma {
                    data: &data,
                    width: w,
                    height: h,
                    stride,
                };
                let (mut old, mut new) = ([0.0; CELLS], [0.0; CELLS]);
                before::reduce(luma, &mut old).unwrap();
                reduce(luma, &mut new).unwrap();
                assert_eq!(bits(&old), bits(&new), "{w}x{h}");
            }
        }

        for (case, clutter) in [Clutter::Normal, Clutter::Strong].into_iter().enumerate() {
            let params = MotionParams {
                clutter,
                ..MotionParams::default()
            };
            let mut det = MotionDetector::new(params).unwrap();
            if case > 0 {
                let mut mask = CellMask::empty(GRID_W, GRID_H);
                mask.add_rect(Rect {
                    x: 0.1,
                    y: 0.0,
                    w: 0.33,
                    h: 0.5,
                });
                det.set_mask(mask).unwrap();
            }
            let mask = det.mask().clone();
            let still: Vec<f32> = (0..CELLS)
                .map(|_| 60.0 + next(2_304) as f32 / 64.0)
                .collect();
            let mut filter = before::Filter::new(clutter).unwrap();
            let mut plain: Option<before::Model> = None;
            let (mut at, mut kept_pictures, mut held_pictures) = (0, 0, 0);
            for n in 0..420_usize {
                let gap = if n == 390 {
                    3_000_000
                } else {
                    50_000 + Us::from(next(20_000))
                };
                at += gap;
                let mut means = still.clone();
                for (i, v) in means.iter_mut().enumerate() {
                    let (x, y) = (i % W, i / W);
                    *v += (next(512) as f32 / 64.0 - 4.0) + n as f32 / 100.0;
                    if (50..70).contains(&x) && y < 18 && next(3) == 0 {
                        *v += 60.0;
                    }
                    if n > 20
                        && (n / 4 % 100..n / 4 % 100 + 5).contains(&x)
                        && (25..34).contains(&y)
                    {
                        *v = 170.0;
                    }
                    if n > 60 && (4..12).contains(&x) && y > 38 {
                        *v = 20.0;
                    }
                    if (260..330).contains(&n) && y > 20 {
                        *v += 70.0;
                    }
                    *v = v.clamp(0.0, 255.0);
                }
                let frame = det.update_means(at, &means).unwrap();
                let now = det.clutter_filter().unwrap();
                match plain.as_mut().filter(|_| gap <= params.reset_gap_us) {
                    None => {
                        if plain.is_some() {
                            filter.gap(gap);
                        }
                        plain = Some(before::Model::new(&means, &params));
                    }
                    Some(plain) => {
                        let dt = dt_seconds(gap);
                        let rates = (
                            dt,
                            adaptation_rate(dt, params.fast_tau_us),
                            adaptation_rate(dt, params.slow_tau_us),
                        );
                        plain.step(&means, &mask, &params, rates);
                        let mut kept = Vec::new();
                        let open = CELLS - mask.count();
                        filter.step(at, dt, &plain.differences, open, &mut kept);
                        if !frame.regions.is_empty() {
                            assert_eq!(frame.subjects, kept, "picture {n}");
                        }
                        kept_pictures += usize::from(!kept.is_empty());
                        held_pictures +=
                            usize::from(filter.hold_until.is_some_and(|until| at < until));
                        assert_eq!(det.foreground(), plain.cells, "picture {n}");
                        assert_eq!(det.slight(), plain.slight, "picture {n}");
                        assert_eq!(
                            bits(&det.differences),
                            bits(&plain.differences),
                            "picture {n}"
                        );
                    }
                }
                filter.assert_same(now);
                let plain = plain.as_ref().unwrap();
                assert_eq!(
                    bits(&det.background),
                    bits(&plain.background),
                    "picture {n}"
                );
                assert_eq!(bits(&det.variance), bits(&plain.variance), "picture {n}");
                assert_eq!(
                    bits(&det.foreground),
                    bits(&plain.foreground),
                    "picture {n}"
                );
            }
            // The scene reaches what it is for.
            assert!(kept_pictures > 100, "{kept_pictures}");
            assert!(held_pictures > 10, "{held_pictures}");
        }
    }
}
