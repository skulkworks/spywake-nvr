//! Left-object and object-removed detection on watched zones over `sw-motion`'s 80×45 luma grid.

use sw_geom::{CellMask, Point, Polygon, Rect, Us};

use crate::motion::{GRID_H, GRID_W, MotionError};

const W: usize = GRID_W as usize;
const H: usize = GRID_H as usize;
const CELLS: usize = W * H;

/// Maximum gap between consecutive pictures for a hold timer or EMA update to carry across (5 s).
const MAX_STEP_GAP_US: Us = 5_000_000;
/// Look-back window for motion foreground or a live track box on or before a change begins (10 s).
const ACTIVITY_WINDOW_US: Us = 10_000_000;
/// Minimum unmasked ring cells with motion foreground required for motion-only onset evidence.
const MIN_RING_MOTION_CELLS: usize = 3;
/// Gap within which consecutive person sightings in a zone are merged into one span (5 s).
const PERSON_SPAN_MERGE_US: Us = 5_000_000;
/// Minimum non-object ring cells around a remembered object required for a certain lighting shift estimate.
const MIN_RING_CELLS: usize = 6;

/// Maximum remembered objects kept per watched zone; past this, the oldest is dropped and counted.
pub const MAX_PRESENT_PER_ZONE: usize = 16;

/// Default hold time before a steady changed blob is reported (30 s).
pub const DEFAULT_LEFT_HOLD_US: Us = 30_000_000;
/// Default per-cell luma difference from the reference to count as changed.
pub const DEFAULT_LEFT_THRESHOLD: f32 = 18.0;
/// Default minimum blob area as a fraction of the picture (0.2%).
pub const DEFAULT_LEFT_MIN_AREA: f32 = 0.002;
/// Default slow reference adaptation time constant (10 minutes).
pub const DEFAULT_LEFT_REFERENCE_TAU_US: Us = 600_000_000;
/// Default fraction of a zone's unmasked non-activity cells changing that triggers a lighting reset (40%).
pub const DEFAULT_LEFT_LIGHTING_ZONE_FRACTION: f32 = 0.40;
/// Default whole-picture mean luminance shift (in 0..255 luma codes) that triggers a lighting reset.
pub const DEFAULT_LEFT_LIGHTING_LUMA_DELTA: f32 = 15.0;
/// Default look-back window before blob appearance for `with_person` (2 minutes).
pub const DEFAULT_LEFT_PERSON_WINDOW_US: Us = 120_000_000;

/// Stable 16-byte identifier of a watched zone (matches `uuid::Uuid::as_bytes`).
pub type ZoneKey = [u8; 16];

/// Tuning parameters for [`LeftObjectDetector`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LeftObjectParams {
    /// Duration a steady eligible blob must persist before raising an event, in microseconds.
    pub hold_us: Us,
    /// Per-cell luminance difference from the zone's reference to count as changed (in `0..255`).
    pub threshold: f32,
    /// Minimum blob area as a fraction of the whole picture (in `(0, 1]`).
    pub min_area: f32,
    /// Exponential time constant in microseconds for slow reference adaptation (around 10 minutes).
    pub reference_tau_us: Us,
    /// Fraction of a zone's unmasked non-activity cells changing that retakes the reference (in `(0, 1]`).
    pub lighting_zone_fraction: f32,
    /// Whole-picture mean luminance move (in `0..255` luma codes) that retakes the reference.
    pub lighting_luma_delta: f32,
    /// Window before a blob appeared during which a person track in the zone sets `with_person`, in microseconds.
    pub person_window_us: Us,
}

impl Default for LeftObjectParams {
    fn default() -> Self {
        Self {
            hold_us: DEFAULT_LEFT_HOLD_US,
            threshold: DEFAULT_LEFT_THRESHOLD,
            min_area: DEFAULT_LEFT_MIN_AREA,
            reference_tau_us: DEFAULT_LEFT_REFERENCE_TAU_US,
            lighting_zone_fraction: DEFAULT_LEFT_LIGHTING_ZONE_FRACTION,
            lighting_luma_delta: DEFAULT_LEFT_LIGHTING_LUMA_DELTA,
            person_window_us: DEFAULT_LEFT_PERSON_WINDOW_US,
        }
    }
}

impl LeftObjectParams {
    /// Checks that all parameters are within valid ranges.
    pub fn validate(&self) -> Result<(), MotionError> {
        if self.hold_us > 0
            && self.threshold.is_finite()
            && self.threshold > 0.0
            && self.threshold <= 255.0
            && self.min_area.is_finite()
            && self.min_area > 0.0
            && self.min_area <= 1.0
            && self.reference_tau_us > 0
            && self.lighting_zone_fraction.is_finite()
            && self.lighting_zone_fraction > 0.0
            && self.lighting_zone_fraction <= 1.0
            && self.lighting_luma_delta.is_finite()
            && self.lighting_luma_delta > 0.0
            && self.lighting_luma_delta <= 255.0
            && self.person_window_us >= 0
        {
            Ok(())
        } else {
            Err(MotionError::BadParams)
        }
    }

    fn steady_delta(&self) -> f32 {
        (self.threshold * 0.5).max(4.0)
    }
}

/// One zone configured with `left_objects = true`.
#[derive(Clone, Debug, PartialEq)]
pub struct WatchedZone {
    /// Zone identifier bytes (`Uuid::as_bytes`).
    pub id: ZoneKey,
    /// Validated polygon in normalised picture coordinates.
    pub polygon: Polygon,
}

/// Kind of event emitted by [`LeftObjectDetector`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeftObjectKind {
    /// Something new appeared in the watched zone and stayed steady for the hold.
    LeftObject,
    /// A remembered present object was taken away and its region returned to the before-patch (or changed after an uncertain lighting refresh).
    ObjectRemoved,
}

/// Event emitted when a blob reaches the hold in a watched zone.
#[derive(Clone, Debug, PartialEq)]
pub struct LeftObjectEvent {
    /// Identifier of the watched zone.
    pub zone: ZoneKey,
    /// Whether an object was left or removed.
    pub kind: LeftObjectKind,
    /// Picture timestamp when the blob (or removal change) first appeared.
    pub appeared_us: Us,
    /// Picture timestamp when the hold completed (for the snapshot).
    pub at_us: Us,
    /// Bounding box of the blob in normalised picture coordinates.
    pub region: Rect,
    /// True when a person track was in the zone within `person_window_us` before `appeared_us`.
    pub with_person: bool,
}

/// Per-zone counters reported by the replay summary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ZoneLeftStats {
    /// Count of `left_object` events raised in this zone.
    pub left_object: u64,
    /// Of those `left_object` events, how many had `with_person = true`.
    pub left_object_with_person: u64,
    /// Count of `object_removed` events raised in this zone.
    pub object_removed: u64,
    /// Of those `object_removed` events, how many had `with_person = true`.
    pub object_removed_with_person: u64,
    /// How many times this zone's reference was retaken for a lighting change.
    pub lighting_resets: u64,
    /// Blobs that reached half the hold (`hold_us / 2`) but did not reach the full hold.
    pub half_hold: u64,
    /// Remembered objects dropped because the zone exceeded [`MAX_PRESENT_PER_ZONE`].
    pub evicted: u64,
    /// Onset groups qualified by a live or recent track box (groups with both track and motion count here).
    pub qualified_by_track: u64,
    /// Onset groups qualified by motion foreground on their 2-cell ring without track evidence.
    pub qualified_by_motion: u64,
    /// Onset groups rejected as local lighting by their 2-cell ring median change.
    pub rejected_ring_lighting: u64,
}

/// Persisted snapshot of one remembered object inside a watched zone (bounds are derived from `cells`).
#[derive(Clone, Debug, PartialEq)]
pub struct SavedPresentObject {
    /// Grid cell indices (`row * 80 + col`) belonging to this object.
    pub cells: Vec<u16>,
    /// Reference luminance of each cell before the object appeared (shifted across lighting refreshes).
    pub before_patch: Vec<f32>,
    /// Remembered luminance of each cell while the object is present.
    pub object_luma: Vec<f32>,
    /// Whether a lighting refresh around this object was uncertain (few ring cells or wide spread).
    pub uncertain: bool,
    /// Timestamp when the object was first remembered.
    pub created_us: Us,
}

/// Persisted snapshot of one watched zone (pending cells are never saved).
#[derive(Clone, Debug, PartialEq)]
pub struct SavedZoneState {
    /// Identifier of the watched zone.
    pub zone: ZoneKey,
    /// `(cell_index, reference_luma)` for the zone's polygon cells.
    pub reference: Vec<(u16, f32)>,
    /// Reference picture-wide mean luminance at the time of saving.
    pub ref_pic_mean: f32,
    /// Remembered objects currently present in the zone (at most [`MAX_PRESENT_PER_ZONE`]).
    pub present: Vec<SavedPresentObject>,
}

/// Per-cell timing state for candidate new objects.
#[derive(Clone, Copy, Debug, Default)]
enum CellStatus {
    /// Within threshold of reference, masked, or owned by a remembered object.
    #[default]
    Normal,
    /// Beyond threshold, but failed the abrupt-start + prior-activity check; ignored until returning within threshold.
    Disqualified,
    /// Qualified changed cell, timing steadiness and track-free eligibility.
    Pending {
        /// Earliest timestamp when this cell crossed beyond `threshold`.
        changed_since_us: Us,
        /// Timestamp when this cell became steady and clear of live track margins (`None` while touched by a track).
        eligible_since_us: Option<Us>,
        /// Reference luma used for the per-cell steadiness check.
        steady_luma: f32,
        /// Whether this cell reached `hold_us / 2` before clearing.
        reached_half: bool,
    },
}

struct PresentObject {
    cells: Vec<u16>,
    region: Rect,
    before_patch: Vec<f32>,
    object_luma: Vec<f32>,
    uncertain: bool,
    created_us: Us,
    change_since_us: Option<Us>,
    change_qualified: bool,
    change_eligible_since_us: Option<Us>,
    change_steady_luma: Vec<f32>,
}

struct ZoneState {
    id: ZoneKey,
    polygon: Polygon,
    /// Cells whose centres lie inside `polygon`.
    polygon_cells: Vec<u16>,
    /// Unmasked cells of `polygon_cells`.
    active_cells: Vec<u16>,
    /// Fast membership table for `active_cells`.
    in_active: Vec<bool>,
    /// Reference luminance per cell across the 80×45 grid.
    reference: Vec<f32>,
    /// Whether `reference[i]` has been initialized for cell `i`.
    ref_valid: Vec<bool>,
    /// Latest timestamp when any live track box overlapped this zone.
    last_track_in_zone_us: Option<Us>,
    /// Per-cell candidate state.
    cell_state: Vec<CellStatus>,
    /// Reference picture-wide mean luminance.
    ref_pic_mean: f32,
    /// True once initialized from the first picture or restored from saved state.
    initialized: bool,
    /// Remembered objects currently present in the zone (oldest first, at most [`MAX_PRESENT_PER_ZONE`]).
    present: Vec<PresentObject>,
    /// Sorted, merged `(start_us, end_us)` spans during which a person track was in this zone.
    person_spans: Vec<(Us, Us)>,
    /// Cumulative counters for replay summary.
    stats: ZoneLeftStats,
}

impl ZoneState {
    fn new(id: ZoneKey, polygon: Polygon, mask: &CellMask) -> Self {
        let polygon_cells = polygon_cell_list(&polygon);
        let active_cells = filter_unmasked(&polygon_cells, mask);
        let mut in_active = vec![false; CELLS];
        for &idx in &active_cells {
            in_active[usize::from(idx)] = true;
        }
        Self {
            id,
            polygon,
            polygon_cells,
            active_cells,
            in_active,
            reference: vec![0.0; CELLS],
            ref_valid: vec![false; CELLS],
            last_track_in_zone_us: None,
            cell_state: vec![CellStatus::Normal; CELLS],
            ref_pic_mean: 0.0,
            initialized: false,
            present: Vec::new(),
            person_spans: Vec::new(),
            stats: ZoneLeftStats::default(),
        }
    }

    /// Reconciles active cells after a polygon or mask edit: ends any remembered object whose cells
    /// are now masked or outside the zone silently, drops pending cells outside `active_cells`,
    /// and returns whether any remembered object ended.
    fn reconcile_geometry(&mut self, polygon: Option<Polygon>, mask: &CellMask) -> bool {
        if let Some(poly) = polygon {
            self.polygon = poly;
            self.polygon_cells = polygon_cell_list(&self.polygon);
        }
        self.active_cells = filter_unmasked(&self.polygon_cells, mask);
        self.in_active.fill(false);
        for &idx in &self.active_cells {
            self.in_active[usize::from(idx)] = true;
        }
        // Drop any pending/disqualified cell no longer in `active_cells`.
        for i in 0..CELLS {
            if !self.in_active[i] {
                self.cell_state[i] = CellStatus::Normal;
            }
        }
        // Shrink remembered objects to their remaining active cells (keeping before_patch and
        // recomputing bounds); retire silently only when no active cell remains.
        let mut changed = false;
        self.present.retain_mut(|obj| {
            let before_len = obj.cells.len();
            let mut new_cells = Vec::with_capacity(before_len);
            let mut new_before = Vec::with_capacity(before_len);
            let mut new_luma = Vec::with_capacity(before_len);
            for ((&idx, &bp), &ol) in obj
                .cells
                .iter()
                .zip(&obj.before_patch)
                .zip(&obj.object_luma)
            {
                if self.in_active[usize::from(idx)] {
                    new_cells.push(idx);
                    new_before.push(bp);
                    new_luma.push(ol);
                }
            }
            if new_cells.len() == before_len {
                return true;
            }
            changed = true;
            if new_cells.is_empty() {
                return false;
            }
            let Some(region) = cells_bounds(&new_cells) else {
                return false;
            };
            obj.cells = new_cells;
            obj.before_patch = new_before;
            obj.object_luma = new_luma;
            obj.region = region;
            obj.change_since_us = None;
            obj.change_qualified = false;
            obj.change_eligible_since_us = None;
            obj.change_steady_luma.clear();
            true
        });
        changed
    }

    /// Clears all pending/disqualified cells, counting each connected pending group once if at least
    /// one cell in the group reached `hold_us / 2`.
    fn drop_pending(&mut self, visited: &mut [bool; CELLS], bfs_queue: &mut Vec<u16>) {
        let mut half_blobs = 0u64;
        for &start in &self.active_cells {
            let si = usize::from(start);
            if visited[si] {
                continue;
            }
            if matches!(self.cell_state[si], CellStatus::Pending { .. }) {
                let mut any_half = false;
                visited[si] = true;
                bfs_queue.clear();
                bfs_queue.push(start);
                let mut head = 0usize;
                while head < bfs_queue.len() {
                    let cur = bfs_queue[head];
                    head += 1;
                    let ci = usize::from(cur);
                    if matches!(
                        self.cell_state[ci],
                        CellStatus::Pending {
                            reached_half: true,
                            ..
                        }
                    ) {
                        any_half = true;
                    }
                    let cc = cur % GRID_W;
                    let cr = cur / GRID_W;
                    let r0 = cr.saturating_sub(1);
                    let r1 = (cr + 1).min(GRID_H - 1);
                    let c0 = cc.saturating_sub(1);
                    let c1 = (cc + 1).min(GRID_W - 1);
                    for nr in r0..=r1 {
                        for nc in c0..=c1 {
                            let nidx = nr * GRID_W + nc;
                            let ni = usize::from(nidx);
                            if !visited[ni]
                                && self.in_active[ni]
                                && matches!(self.cell_state[ni], CellStatus::Pending { .. })
                            {
                                visited[ni] = true;
                                bfs_queue.push(nidx);
                            }
                        }
                    }
                }
                if any_half {
                    half_blobs += 1;
                }
            }
        }
        for &idx in &self.active_cells {
            let i = usize::from(idx);
            visited[i] = false;
            self.cell_state[i] = CellStatus::Normal;
        }
        self.stats.half_hold = self.stats.half_hold.saturating_add(half_blobs);
    }

    /// Inserts a person sighting at `at_us` in sorted order, merging spans within `PERSON_SPAN_MERGE_US`.
    /// No count cap is applied; old spans are pruned in `prune_person_spans` relative to the oldest pending cell.
    fn note_person(&mut self, at_us: Us) {
        let pos = self.person_spans.partition_point(|&(s, _)| s <= at_us);
        self.person_spans.insert(pos, (at_us, at_us));
        // Merge overlapping or nearby spans around `pos`.
        let mut i = pos.saturating_sub(1);
        while i + 1 < self.person_spans.len() {
            let (s0, e0) = self.person_spans[i];
            let (s1, e1) = self.person_spans[i + 1];
            if s1 <= e0.saturating_add(PERSON_SPAN_MERGE_US) {
                self.person_spans[i] = (s0.min(s1), e0.max(e1));
                self.person_spans.remove(i + 1);
            } else if i > pos {
                break;
            } else {
                i += 1;
            }
        }
    }

    fn prune_person_spans(&mut self, at_us: Us, person_window_us: Us) {
        let mut oldest = at_us;
        for &idx in &self.active_cells {
            if let CellStatus::Pending {
                changed_since_us, ..
            } = self.cell_state[usize::from(idx)]
            {
                oldest = oldest.min(changed_since_us);
            }
        }
        for obj in &self.present {
            if let Some(since) = obj.change_since_us {
                oldest = oldest.min(since);
            }
        }
        let cutoff = oldest
            .saturating_sub(person_window_us)
            .saturating_sub(60_000_000);
        let drop_n = self.person_spans.partition_point(|&(_, end)| end < cutoff);
        if drop_n > 0 {
            self.person_spans.drain(..drop_n);
        }
    }

    fn had_person_before(&self, appeared_us: Us, window_us: Us) -> bool {
        let start = appeared_us.saturating_sub(window_us);
        self.person_spans
            .iter()
            .any(|&(s, e)| s <= appeared_us && e >= start)
    }
}

/// Stateful per-camera left-object detector across watched zones on the 80×45 luma grid.
pub struct LeftObjectDetector {
    params: LeftObjectParams,
    mask: CellMask,
    zones: Vec<ZoneState>,
    prev_at_us: Option<Us>,
    prev_means: Vec<f32>,
    /// Camera-wide unmasked reference luminance used when an onset group's 2-cell ring reaches outside a zone.
    pic_reference: Vec<f32>,
    pic_ref_valid: bool,
    /// Per-cell flag: whether cell `i` moved by more than `threshold / 2` on the previous picture.
    prev_step_abrupt: [bool; CELLS],
    /// Latest timestamp (including the current picture) when unmasked cell `i` had `motion_fg` true.
    last_fg_us: Vec<Option<Us>>,
    /// Latest timestamp (including the current picture) when cell `i` was covered by a live track box.
    last_track_cell_us: Vec<Option<Us>>,
    /// Cells covered by track boxes that ended due to detector failure (plus 1-cell margin).
    stale_track_margin: [bool; CELLS],
    /// Cell luma when `stale_track_margin[i]` was armed (`NaN` until the first picture after failure).
    stale_luma: [f32; CELLS],
    /// Set whenever a remembered object is added, ended, evicted, or affected by a zone/mask edit.
    state_dirty: bool,
    /// Count of corrupt/invalid saved objects rejected during load.
    rejected_saved_objects: u64,
    // Reusable scratch buffers to keep per-picture allocation at zero in the steady state.
    cur_abrupt: [bool; CELLS],
    under_track_raw: [bool; CELLS],
    under_track_margin: [bool; CELLS],
    present_flag: [bool; CELLS],
    onset_candidate_flag: [bool; CELLS],
    qualified_onset_flag: [bool; CELLS],
    in_group_flag: [bool; CELLS],
    ring_visited: [bool; CELLS],
    changed_flag: [bool; CELLS],
    dropped_half_flag: [bool; CELLS],
    visited: [bool; CELLS],
    bfs_queue: Vec<u16>,
    ring_cells: Vec<u16>,
    deltas: Vec<f32>,
    group_deltas: Vec<f32>,
}

fn polygon_cell_list(polygon: &Polygon) -> Vec<u16> {
    let mut cell_mask = CellMask::empty(GRID_W, GRID_H);
    cell_mask.add_polygon(polygon);
    let mut out = Vec::new();
    for row in 0..GRID_H {
        for col in 0..GRID_W {
            if cell_mask.get(col, row) {
                out.push(row * GRID_W + col);
            }
        }
    }
    out
}

fn filter_unmasked(cells: &[u16], mask: &CellMask) -> Vec<u16> {
    cells
        .iter()
        .copied()
        .filter(|&idx| {
            let col = idx % GRID_W;
            let row = idx / GRID_W;
            !mask.get(col, row)
        })
        .collect()
}

fn adaptation_rate(dt_s: f64, tau_us: Us) -> f32 {
    let tau_s = tau_us as f64 / 1e6;
    (-(-dt_s / tau_s).exp_m1()) as f32
}

fn rect_centre(r: Rect) -> Point {
    Point {
        x: r.x + r.w * 0.5,
        y: r.y + r.h * 0.5,
    }
}

/// Linear-interpolated percentile on a non-empty sorted slice (`p` in `0.0..=1.0`).
fn sorted_percentile(sorted: &[f32], p: f32) -> f32 {
    let n = sorted.len();
    debug_assert!(n > 0);
    if n == 1 {
        return sorted[0];
    }
    let pos = p.clamp(0.0, 1.0) * (n - 1) as f32;
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    let frac = pos - lo as f32;
    sorted[lo] + (sorted[hi] - sorted[lo]) * frac
}

fn cells_bounds(cells: &[u16]) -> Option<Rect> {
    let &first = cells.first()?;
    let mut min_c = first % GRID_W;
    let mut max_c = min_c;
    let mut min_r = first / GRID_W;
    let mut max_r = min_r;
    for &idx in &cells[1..] {
        let c = idx % GRID_W;
        let r = idx / GRID_W;
        min_c = min_c.min(c);
        max_c = max_c.max(c);
        min_r = min_r.min(r);
        max_r = max_r.max(r);
    }
    let left = f32::from(min_c) / W as f32;
    let top = f32::from(min_r) / H as f32;
    let right = f32::from(max_c + 1) / W as f32;
    let bottom = f32::from(max_r + 1) / H as f32;
    Rect::from_corners(left, top, right, bottom).ok()
}

fn count_flagged_components(
    active_cells: &[u16],
    flag: &mut [bool; CELLS],
    visited: &mut [bool; CELLS],
    bfs_queue: &mut Vec<u16>,
) -> u64 {
    let mut count = 0u64;
    for &start in active_cells {
        let si = usize::from(start);
        if !flag[si] || visited[si] {
            continue;
        }
        count += 1;
        visited[si] = true;
        bfs_queue.clear();
        bfs_queue.push(start);
        let mut head = 0usize;
        while head < bfs_queue.len() {
            let cur = bfs_queue[head];
            head += 1;
            let cc = cur % GRID_W;
            let cr = cur / GRID_W;
            let r0 = cr.saturating_sub(1);
            let r1 = (cr + 1).min(GRID_H - 1);
            let c0 = cc.saturating_sub(1);
            let c1 = (cc + 1).min(GRID_W - 1);
            for nr in r0..=r1 {
                for nc in c0..=c1 {
                    let nidx = nr * GRID_W + nc;
                    let ni = usize::from(nidx);
                    if flag[ni] && !visited[ni] {
                        visited[ni] = true;
                        bfs_queue.push(nidx);
                    }
                }
            }
        }
    }
    for &idx in active_cells {
        let i = usize::from(idx);
        flag[i] = false;
        visited[i] = false;
    }
    count
}

impl LeftObjectDetector {
    /// Creates a new detector for `zones` with exclusion `mask` and `params`.
    pub fn new(
        params: LeftObjectParams,
        zones: Vec<WatchedZone>,
        mask: CellMask,
    ) -> Result<Self, MotionError> {
        params.validate()?;
        if mask.cols() != GRID_W || mask.rows() != GRID_H {
            return Err(MotionError::BadMask);
        }
        let mut det = Self {
            params,
            mask,
            zones: Vec::new(),
            prev_at_us: None,
            prev_means: Vec::new(),
            pic_reference: vec![0.0; CELLS],
            pic_ref_valid: false,
            prev_step_abrupt: [false; CELLS],
            last_fg_us: vec![None; CELLS],
            last_track_cell_us: vec![None; CELLS],
            stale_track_margin: [false; CELLS],
            stale_luma: [f32::NAN; CELLS],
            state_dirty: false,
            rejected_saved_objects: 0,
            cur_abrupt: [false; CELLS],
            under_track_raw: [false; CELLS],
            under_track_margin: [false; CELLS],
            present_flag: [false; CELLS],
            onset_candidate_flag: [false; CELLS],
            qualified_onset_flag: [false; CELLS],
            in_group_flag: [false; CELLS],
            ring_visited: [false; CELLS],
            changed_flag: [false; CELLS],
            dropped_half_flag: [false; CELLS],
            visited: [false; CELLS],
            bfs_queue: Vec::with_capacity(64),
            ring_cells: Vec::with_capacity(128),
            deltas: Vec::with_capacity(512),
            group_deltas: Vec::with_capacity(128),
        };
        det.set_zones(zones);
        det.state_dirty = false;
        Ok(det)
    }

    /// Returns whether at least one zone is currently watched.
    pub fn has_zones(&self) -> bool {
        !self.zones.is_empty()
    }

    /// Returns whether persisted state changed since the last call, clearing the dirty flag.
    pub fn take_state_dirty(&mut self) -> bool {
        std::mem::replace(&mut self.state_dirty, false)
    }

    /// Replaces watched zones and exclusion mask atomically, reconciling pending and remembered cells.
    pub fn set_zones_and_mask(
        &mut self,
        zones: Vec<WatchedZone>,
        mask: CellMask,
    ) -> Result<(), MotionError> {
        if mask.cols() != GRID_W || mask.rows() != GRID_H {
            return Err(MotionError::BadMask);
        }
        self.mask = mask;
        let mut old = std::mem::take(&mut self.zones);
        let mut next = Vec::with_capacity(zones.len());
        let mut dirty = false;
        for z in zones {
            if let Some(pos) = old.iter().position(|existing| existing.id == z.id) {
                let mut kept = old.swap_remove(pos);
                let poly_change = (kept.polygon != z.polygon).then_some(z.polygon);
                if kept.reconcile_geometry(poly_change, &self.mask) {
                    dirty = true;
                }
                next.push(kept);
            } else {
                next.push(ZoneState::new(z.id, z.polygon, &self.mask));
            }
        }
        // Any zone removed (its switch turned off or zone deleted) drops its saved state too.
        if !old.is_empty() {
            dirty = true;
        }
        self.zones = next;
        if dirty {
            self.state_dirty = true;
        }
        Ok(())
    }

    /// Replaces the watched zone list, preserving learned state for zones whose id remains watched.
    pub fn set_zones(&mut self, zones: Vec<WatchedZone>) {
        let mask = self.mask.clone();
        let _ = self.set_zones_and_mask(zones, mask);
    }

    /// Replaces the 80×45 exclusion mask, ending any remembered object whose cells become masked
    /// and dropping covered pending cells.
    pub fn set_mask(&mut self, mask: CellMask) -> Result<(), MotionError> {
        if mask.cols() != GRID_W || mask.rows() != GRID_H {
            return Err(MotionError::BadMask);
        }
        if mask != self.mask {
            self.mask = mask;
            for zone in &mut self.zones {
                if zone.reconcile_geometry(None, &self.mask) {
                    self.state_dirty = true;
                }
            }
        }
        Ok(())
    }

    /// Exports the persisted state of every initialized watched zone (excluding pending cells).
    pub fn export_states(&self) -> Vec<SavedZoneState> {
        self.zones
            .iter()
            .filter(|z| z.initialized)
            .map(|z| {
                let reference = z
                    .polygon_cells
                    .iter()
                    .copied()
                    .filter(|&idx| z.ref_valid[usize::from(idx)])
                    .map(|idx| (idx, z.reference[usize::from(idx)]))
                    .collect();
                let present = z
                    .present
                    .iter()
                    .map(|obj| SavedPresentObject {
                        cells: obj.cells.clone(),
                        before_patch: obj.before_patch.clone(),
                        object_luma: obj.object_luma.clone(),
                        uncertain: obj.uncertain,
                        created_us: obj.created_us,
                    })
                    .collect();
                SavedZoneState {
                    zone: z.id,
                    reference,
                    ref_pic_mean: z.ref_pic_mean,
                    present,
                }
            })
            .collect()
    }

    /// Count of saved objects rejected during decode or restore (duplicate/overlapping/out-of-grid cells).
    pub fn rejected_saved_objects(&self) -> u64 {
        self.rejected_saved_objects
    }

    /// Adds decoded-layer rejected saved object count to the detector's load counter.
    pub fn record_rejected_saved_objects(&mut self, count: u64) {
        self.rejected_saved_objects = self.rejected_saved_objects.saturating_add(count);
    }

    /// Restores persisted state for the matching watched zone. Pending cells remain empty and the
    /// next picture will go through the lighting rules as usual. Rejects and counts any saved object
    /// whose cells repeat, overlap another object's cells, or lie outside the 80×45 grid while still
    /// loading the rest of the zone's state. Bounds always derive from surviving active cells.
    pub fn restore_state(&mut self, saved: &SavedZoneState) -> bool {
        let Some(zone) = self.zones.iter_mut().find(|z| z.id == saved.zone) else {
            return false;
        };
        if !saved.ref_pic_mean.is_finite() {
            return false;
        }
        zone.reference.fill(0.0);
        zone.ref_valid.fill(false);
        zone.cell_state.fill(CellStatus::Normal);
        let mut any_valid = false;
        for &(idx, val) in &saved.reference {
            let i = usize::from(idx);
            if i < CELLS && val.is_finite() {
                zone.reference[i] = val.clamp(0.0, 255.0);
                zone.ref_valid[i] = true;
                if zone.in_active[i] {
                    any_valid = true;
                }
            }
        }
        if !any_valid {
            zone.ref_valid.fill(false);
            zone.initialized = false;
            return false;
        }
        zone.ref_pic_mean = saved.ref_pic_mean.clamp(0.0, 255.0);
        zone.present.clear();
        let mut owned = [false; CELLS];
        let mut seen_in_obj = [false; CELLS];
        let mut rejected = 0u64;
        for obj in saved.present.iter().take(MAX_PRESENT_PER_ZONE) {
            if obj.cells.is_empty()
                || obj.before_patch.len() != obj.cells.len()
                || obj.object_luma.len() != obj.cells.len()
                || !obj.before_patch.iter().all(|v| v.is_finite())
                || !obj.object_luma.iter().all(|v| v.is_finite())
            {
                rejected = rejected.saturating_add(1);
                continue;
            }
            let mut valid_obj = true;
            for &idx in &obj.cells {
                let i = usize::from(idx);
                if i >= CELLS || seen_in_obj[i] || owned[i] {
                    valid_obj = false;
                    break;
                }
                seen_in_obj[i] = true;
            }
            for &idx in &obj.cells {
                let i = usize::from(idx);
                if i < CELLS {
                    seen_in_obj[i] = false;
                }
            }
            if !valid_obj {
                rejected = rejected.saturating_add(1);
                continue;
            }
            for &idx in &obj.cells {
                owned[usize::from(idx)] = true;
            }
            let mut cells = Vec::with_capacity(obj.cells.len());
            let mut before_patch = Vec::with_capacity(obj.cells.len());
            let mut object_luma = Vec::with_capacity(obj.cells.len());
            for ((&idx, &bp), &ol) in obj
                .cells
                .iter()
                .zip(&obj.before_patch)
                .zip(&obj.object_luma)
            {
                let i = usize::from(idx);
                if zone.in_active[i] {
                    cells.push(idx);
                    before_patch.push(bp.clamp(0.0, 255.0));
                    object_luma.push(ol.clamp(0.0, 255.0));
                }
            }
            if cells.is_empty() {
                continue;
            }
            let Some(region) = cells_bounds(&cells) else {
                continue;
            };
            for (&idx, &ol) in cells.iter().zip(&object_luma) {
                zone.reference[usize::from(idx)] = ol;
                zone.ref_valid[usize::from(idx)] = true;
            }
            zone.present.push(PresentObject {
                cells,
                region,
                before_patch,
                object_luma,
                uncertain: obj.uncertain,
                created_us: obj.created_us,
                change_since_us: None,
                change_qualified: false,
                change_eligible_since_us: None,
                change_steady_luma: Vec::new(),
            });
        }
        zone.initialized = true;
        self.rejected_saved_objects = self.rejected_saved_objects.saturating_add(rejected);
        true
    }

    /// Records that a person track was observed at `at_us` with bottom-centre `point`.
    pub fn note_person(&mut self, at_us: Us, point: Point) {
        for zone in &mut self.zones {
            if zone.polygon.contains(point) {
                zone.note_person(at_us);
            }
        }
    }

    /// Records the last boxes of tracks ended by a detector failure as stale boxes (with a 1-cell
    /// margin). Pending cells under a stale box cannot start or continue their hold until they change
    /// by more than `threshold / 2`, return to reference, or the detector recovers.
    pub fn set_stale_tracks(&mut self, boxes: &[Rect]) {
        self.stale_track_margin.fill(false);
        self.stale_luma.fill(f32::NAN);
        if boxes.is_empty() {
            return;
        }
        let w_f = W as f32;
        let h_f = H as f32;
        for &rect in boxes {
            let c0 = (rect.x * w_f).floor().max(0.0) as usize;
            let c1 = (rect.right() * w_f).ceil().min(w_f) as usize;
            let r0 = (rect.y * h_f).floor().max(0.0) as usize;
            let r1 = (rect.bottom() * h_f).ceil().min(h_f) as usize;
            for r in r0..r1 {
                let cy = (r as f32 + 0.5) / h_f;
                if cy < rect.y || cy > rect.bottom() {
                    continue;
                }
                for c in c0..c1 {
                    let cx = (c as f32 + 0.5) / w_f;
                    if cx >= rect.x && cx <= rect.right() {
                        let mr0 = r.saturating_sub(1);
                        let mr1 = (r + 1).min(H - 1);
                        let mc0 = c.saturating_sub(1);
                        let mc1 = (c + 1).min(W - 1);
                        for mr in mr0..=mr1 {
                            for mc in mc0..=mc1 {
                                let i = mr * W + mc;
                                self.stale_track_margin[i] = true;
                                if let Some(&pm) = self.prev_means.get(i) {
                                    self.stale_luma[i] = pm;
                                }
                            }
                        }
                    }
                }
            }
        }
        for zone in &mut self.zones {
            for &idx in &zone.active_cells {
                let i = usize::from(idx);
                if self.stale_track_margin[i]
                    && let CellStatus::Pending {
                        ref mut eligible_since_us,
                        ..
                    } = zone.cell_state[i]
                {
                    *eligible_since_us = None;
                }
            }
        }
    }

    /// Clears all stale track boxes once the detector has recovered and the tracker has reported a picture.
    pub fn clear_stale_tracks(&mut self) {
        self.stale_track_margin.fill(false);
        self.stale_luma.fill(f32::NAN);
    }

    /// Resets short-term continuity after an explicit source boundary (reconnect or stream change),
    /// keeping each zone's reference, `ref_pic_mean`, and `initialized` so the first picture after a
    /// reset goes through the normal lighting check.
    pub fn source_boundary(&mut self) {
        self.prev_at_us = None;
        self.prev_means.clear();
        self.prev_step_abrupt.fill(false);
        self.last_fg_us.fill(None);
        self.last_track_cell_us.fill(None);
        self.stale_track_margin.fill(false);
        self.stale_luma.fill(f32::NAN);
        for zone in &mut self.zones {
            zone.drop_pending(&mut self.visited, &mut self.bfs_queue);
            zone.last_track_in_zone_us = None;
            for obj in &mut zone.present {
                obj.change_since_us = None;
                obj.change_qualified = false;
                obj.change_eligible_since_us = None;
                obj.change_steady_luma.clear();
            }
        }
    }

    /// Finalizes pending cells (counting connected groups that reached half the hold) at the end of a run or replay.
    pub fn finish(&mut self) {
        for zone in &mut self.zones {
            zone.drop_pending(&mut self.visited, &mut self.bfs_queue);
        }
    }

    /// Evaluates evidence and ring-lighting for a group of cells (onset group or remembered object).
    /// Populates `self.ring_cells` with the group's 2-cell unmasked ring (outside the group and
    /// outside remembered objects, reaching outside the zone as needed) before returning:
    /// `(has_track_evidence, has_motion_evidence, is_ring_lighting)`.
    fn evaluate_group_ring(
        &mut self,
        zone_idx: usize,
        cells: &[u16],
        group_delta_fn: impl Fn(usize, &ZoneState) -> f32,
        at_us: Us,
        means: &[f32],
    ) -> (bool, bool, bool) {
        for &idx in cells {
            self.in_group_flag[usize::from(idx)] = true;
        }
        self.ring_cells.clear();
        for &idx in cells {
            let cc = idx % GRID_W;
            let cr = idx / GRID_W;
            let r0 = cr.saturating_sub(2);
            let r1 = (cr + 2).min(GRID_H - 1);
            let c0 = cc.saturating_sub(2);
            let c1 = (cc + 2).min(GRID_W - 1);
            for nr in r0..=r1 {
                for nc in c0..=c1 {
                    let nidx = nr * GRID_W + nc;
                    let ni = usize::from(nidx);
                    if !self.in_group_flag[ni]
                        && !self.ring_visited[ni]
                        && !self.mask.get(nc, nr)
                        && !self.present_flag[ni]
                    {
                        self.ring_visited[ni] = true;
                        self.ring_cells.push(nidx);
                    }
                }
            }
        }

        let in_window = |ts: Option<Us>| -> bool {
            ts.is_some_and(|t| at_us >= t && at_us.saturating_sub(t) <= ACTIVITY_WINDOW_US)
        };
        let has_track = in_window(self.zones[zone_idx].last_track_in_zone_us)
            || cells
                .iter()
                .any(|&idx| in_window(self.last_track_cell_us[usize::from(idx)]))
            || self
                .ring_cells
                .iter()
                .any(|&nidx| in_window(self.last_track_cell_us[usize::from(nidx)]));

        let ring_fg_count = self
            .ring_cells
            .iter()
            .filter(|&&nidx| in_window(self.last_fg_us[usize::from(nidx)]))
            .count();
        let has_motion = ring_fg_count >= MIN_RING_MOTION_CELLS;

        let mut is_ring_lighting = false;
        if (has_track || has_motion) && !self.ring_cells.is_empty() {
            let zone = &self.zones[zone_idx];
            self.group_deltas.clear();
            for &idx in cells {
                self.group_deltas
                    .push(group_delta_fn(usize::from(idx), zone));
            }
            self.deltas.clear();
            for &nidx in &self.ring_cells {
                let ni = usize::from(nidx);
                if zone.in_active[ni] && matches!(zone.cell_state[ni], CellStatus::Pending { .. }) {
                    continue;
                }
                let ref_val = if zone.in_active[ni] && zone.ref_valid[ni] {
                    zone.reference[ni]
                } else {
                    self.pic_reference[ni]
                };
                self.deltas.push(means[ni].clamp(0.0, 255.0) - ref_val);
            }
            if !self.group_deltas.is_empty() && !self.deltas.is_empty() {
                self.group_deltas.sort_unstable_by(f32::total_cmp);
                self.deltas.sort_unstable_by(f32::total_cmp);
                let group_med = sorted_percentile(&self.group_deltas, 0.5);
                let ring_med = sorted_percentile(&self.deltas, 0.5);
                is_ring_lighting = (group_med > 0.0 && ring_med > group_med * 0.5)
                    || (group_med < 0.0 && ring_med < group_med * 0.5);
            }
        }

        for &idx in cells {
            self.in_group_flag[usize::from(idx)] = false;
        }
        for &nidx in &self.ring_cells {
            self.ring_visited[usize::from(nidx)] = false;
        }
        (has_track, has_motion, is_ring_lighting)
    }

    /// Retakes zone reference on a global or zone-fraction lighting shift, updating remembered
    /// objects' before-patches from their 2-cell rings and marking uncertain estimates.
    fn refresh_zone_lighting(
        &mut self,
        zone_idx: usize,
        means: &[f32],
        pic_mean: f32,
        threshold: f32,
    ) -> bool {
        let zone = &mut self.zones[zone_idx];
        zone.stats.lighting_resets = zone.stats.lighting_resets.saturating_add(1);
        zone.drop_pending(&mut self.visited, &mut self.bfs_queue);

        for obj in &mut zone.present {
            self.deltas.clear();
            for &idx in &obj.cells {
                let cc = idx % GRID_W;
                let cr = idx / GRID_W;
                let r0 = cr.saturating_sub(2);
                let r1 = (cr + 2).min(GRID_H - 1);
                let c0 = cc.saturating_sub(2);
                let c1 = (cc + 2).min(GRID_W - 1);
                for nr in r0..=r1 {
                    for nc in c0..=c1 {
                        let nidx = nr * GRID_W + nc;
                        let ni = usize::from(nidx);
                        if zone.in_active[ni] && !self.present_flag[ni] && !self.visited[ni] {
                            self.visited[ni] = true;
                            self.bfs_queue.push(nidx);
                            self.deltas
                                .push(means[ni].clamp(0.0, 255.0) - zone.reference[ni]);
                        }
                    }
                }
            }
            for &nidx in &self.bfs_queue {
                self.visited[usize::from(nidx)] = false;
            }
            self.bfs_queue.clear();

            let (shift, uncertain) = if self.deltas.is_empty() {
                (pic_mean - zone.ref_pic_mean, true)
            } else {
                self.deltas.sort_unstable_by(f32::total_cmp);
                let median = sorted_percentile(&self.deltas, 0.5);
                if self.deltas.len() < MIN_RING_CELLS {
                    (median, true)
                } else {
                    let q1 = sorted_percentile(&self.deltas, 0.25);
                    let q3 = sorted_percentile(&self.deltas, 0.75);
                    (median, (q3 - q1) > threshold)
                }
            };
            for v in &mut obj.before_patch {
                *v = (*v + shift).clamp(0.0, 255.0);
            }
            for (&idx, ol) in obj.cells.iter().zip(&mut obj.object_luma) {
                *ol = means[usize::from(idx)].clamp(0.0, 255.0);
            }
            obj.uncertain |= uncertain;
            obj.change_since_us = None;
            obj.change_qualified = false;
            obj.change_eligible_since_us = None;
            obj.change_steady_luma.clear();
        }

        for &idx in &zone.polygon_cells {
            let i = usize::from(idx);
            zone.reference[i] = means[i].clamp(0.0, 255.0);
            zone.ref_valid[i] = true;
            self.stale_track_margin[i] = false;
            self.stale_luma[i] = f32::NAN;
        }
        zone.ref_pic_mean = pic_mean;
        !zone.present.is_empty()
    }

    /// Advances left-object detection by one picture at `at_us` using `sw-motion`'s 80×45 `means`
    /// and `motion_fg`, plus the boxes of all current live tracks.
    pub fn step(
        &mut self,
        at_us: Us,
        means: &[f32],
        motion_fg: &CellMask,
        track_boxes: &[Rect],
    ) -> Result<Vec<LeftObjectEvent>, MotionError> {
        if means.len() != CELLS || !means.iter().all(|v| v.is_finite()) {
            return Err(MotionError::BadGeometry);
        }
        if motion_fg.cols() != GRID_W || motion_fg.rows() != GRID_H {
            return Err(MotionError::BadMask);
        }
        if self.zones.is_empty() {
            return Ok(Vec::new());
        }
        if self.prev_at_us == Some(at_us) {
            return Ok(Vec::new());
        }

        let dt_us = match self.prev_at_us {
            Some(prev) if at_us > prev => {
                let diff = at_us.saturating_sub(prev);
                if diff <= MAX_STEP_GAP_US {
                    Some(diff)
                } else {
                    None
                }
            }
            _ => None,
        };
        let had_prev_step = dt_us.is_some() && self.prev_means.len() == CELLS;

        // Compute picture-wide mean luminance over unmasked cells.
        let mut pic_sum = 0.0_f64;
        let mut pic_count = 0usize;
        for (i, &m) in means.iter().enumerate() {
            let col = (i % W) as u16;
            let row = (i / W) as u16;
            if !self.mask.get(col, row) {
                pic_sum += f64::from(m.clamp(0.0, 255.0));
                pic_count += 1;
            }
        }
        let pic_mean = if pic_count > 0 {
            (pic_sum / pic_count as f64) as f32
        } else {
            (means
                .iter()
                .map(|&m| f64::from(m.clamp(0.0, 255.0)))
                .sum::<f64>()
                / CELLS as f64) as f32
        };

        // Mark cells covered by any live track box, plus a 1-cell margin around them (Item 7).
        self.under_track_raw.fill(false);
        self.under_track_margin.fill(false);
        if !track_boxes.is_empty() {
            let w_f = W as f32;
            let h_f = H as f32;
            for &rect in track_boxes {
                let c0 = (rect.x * w_f).floor().max(0.0) as usize;
                let c1 = (rect.right() * w_f).ceil().min(w_f) as usize;
                let r0 = (rect.y * h_f).floor().max(0.0) as usize;
                let r1 = (rect.bottom() * h_f).ceil().min(h_f) as usize;
                for r in r0..r1 {
                    let cy = (r as f32 + 0.5) / h_f;
                    if cy < rect.y || cy > rect.bottom() {
                        continue;
                    }
                    for c in c0..c1 {
                        let cx = (c as f32 + 0.5) / w_f;
                        if cx >= rect.x && cx <= rect.right() {
                            self.under_track_raw[r * W + c] = true;
                            let mr0 = r.saturating_sub(1);
                            let mr1 = (r + 1).min(H - 1);
                            let mc0 = c.saturating_sub(1);
                            let mc1 = (c + 1).min(W - 1);
                            for mr in mr0..=mr1 {
                                for mc in mc0..=mc1 {
                                    self.under_track_margin[mr * W + mc] = true;
                                }
                            }
                        }
                    }
                }
            }
        }

        let alpha = dt_us.map_or(0.0_f32, |dt| {
            adaptation_rate(dt as f64 / 1e6, self.params.reference_tau_us)
        });
        let threshold = self.params.threshold;
        let abrupt_delta = threshold * 0.5;
        let steady_delta = self.params.steady_delta();
        let params = self.params;
        let half_hold_us = params.hold_us / 2;

        if !self.pic_ref_valid {
            for (dst, &m) in self.pic_reference.iter_mut().zip(means) {
                *dst = m.clamp(0.0, 255.0);
            }
            self.pic_ref_valid = true;
        }

        // Record same-picture motion foreground and live track boxes so onset evaluation can read
        // both current and recent (<= 10 s) evidence uniformly.
        for row in 0..GRID_H {
            for col in 0..GRID_W {
                let i = usize::from(row * GRID_W + col);
                if !self.mask.get(col, row) && motion_fg.get(col, row) {
                    self.last_fg_us[i] = Some(at_us);
                }
                if self.under_track_raw[i] {
                    self.last_track_cell_us[i] = Some(at_us);
                }
            }
        }
        if !track_boxes.is_empty() {
            for zone in &mut self.zones {
                let touches = zone
                    .active_cells
                    .iter()
                    .any(|&idx| self.under_track_raw[usize::from(idx)])
                    || track_boxes.iter().any(|&r| {
                        zone.polygon.contains(rect_centre(r))
                            || zone.polygon.contains(r.bottom_centre())
                    });
                if touches {
                    zone.last_track_in_zone_us = Some(at_us);
                }
            }
        }

        if had_prev_step {
            for i in 0..CELLS {
                let m = means[i].clamp(0.0, 255.0);
                self.cur_abrupt[i] = (m - self.prev_means[i]).abs() > abrupt_delta;
            }
        } else {
            self.cur_abrupt.fill(false);
        }

        // Release any stale track cell that has visibly changed again (> threshold / 2) since failure.
        for i in 0..CELLS {
            if self.stale_track_margin[i] {
                let m = means[i].clamp(0.0, 255.0);
                if self.stale_luma[i].is_nan() {
                    self.stale_luma[i] = m;
                } else if (m - self.stale_luma[i]).abs() > abrupt_delta {
                    self.stale_track_margin[i] = false;
                    self.stale_luma[i] = f32::NAN;
                }
            }
        }

        enum OnsetOutcome {
            Disqualify(Vec<u16>),
            RingLighting {
                cells: Vec<u16>,
                outer_ring: Vec<u16>,
            },
            Qualify {
                cells: Vec<u16>,
                by_track: bool,
            },
        }

        let mut events = Vec::new();
        let mut state_dirty = false;
        let mut any_pic_lighting = false;

        for zone_idx in 0..self.zones.len() {
            if self.zones[zone_idx].active_cells.is_empty() {
                continue;
            }

            // 1. First picture for an uninitialized zone: take initial reference cleanly.
            if !self.zones[zone_idx].initialized {
                let zone = &mut self.zones[zone_idx];
                for &idx in &zone.polygon_cells {
                    let i = usize::from(idx);
                    zone.reference[i] = means[i].clamp(0.0, 255.0);
                    zone.ref_valid[i] = true;
                }
                zone.ref_pic_mean = pic_mean;
                zone.initialized = true;
                continue;
            }

            // Initialize any cells newly added by a polygon edit.
            {
                let zone = &mut self.zones[zone_idx];
                for &idx in &zone.polygon_cells {
                    let i = usize::from(idx);
                    if !zone.ref_valid[i] {
                        zone.reference[i] = means[i].clamp(0.0, 255.0);
                        zone.ref_valid[i] = true;
                    }
                }
            }

            // Mark remembered objects' cells for this zone.
            self.present_flag.fill(false);
            for obj in &self.zones[zone_idx].present {
                for &idx in &obj.cells {
                    self.present_flag[usize::from(idx)] = true;
                }
            }

            // 2. Picture-wide lighting check (runs on the first picture after restore/gap too).
            let pic_lighting =
                (pic_mean - self.zones[zone_idx].ref_pic_mean).abs() > params.lighting_luma_delta;
            if pic_lighting {
                if self.refresh_zone_lighting(zone_idx, means, pic_mean, threshold) {
                    state_dirty = true;
                }
                any_pic_lighting = true;
                continue;
            }

            // 3. Evaluate abrupt onset groups on this picture before zone-fraction lighting so
            // qualified groups are excluded from the zone-fraction count.
            let mut onset_outcomes: Vec<OnsetOutcome> = Vec::new();
            let mut any_qualified_onset = false;
            if had_prev_step {
                let mut any_onset = false;
                {
                    let zone = &self.zones[zone_idx];
                    for &idx in &zone.active_cells {
                        let i = usize::from(idx);
                        if self.present_flag[i] {
                            continue;
                        }
                        let m = means[i].clamp(0.0, 255.0);
                        if (m - zone.reference[i]).abs() <= threshold {
                            continue;
                        }
                        let abrupt = match zone.cell_state[i] {
                            CellStatus::Normal => self.cur_abrupt[i] || self.prev_step_abrupt[i],
                            CellStatus::Disqualified => self.cur_abrupt[i],
                            CellStatus::Pending { .. } => false,
                        };
                        if abrupt {
                            self.onset_candidate_flag[i] = true;
                            any_onset = true;
                        }
                    }
                }
                if any_onset {
                    let mut onset_groups: Vec<Vec<u16>> = Vec::new();
                    for start_i in 0..self.zones[zone_idx].active_cells.len() {
                        let start = self.zones[zone_idx].active_cells[start_i];
                        let si = usize::from(start);
                        if !self.onset_candidate_flag[si] || self.visited[si] {
                            continue;
                        }
                        self.visited[si] = true;
                        self.bfs_queue.clear();
                        self.bfs_queue.push(start);
                        let mut group = Vec::new();
                        let mut head = 0usize;
                        while head < self.bfs_queue.len() {
                            let cur = self.bfs_queue[head];
                            head += 1;
                            group.push(cur);
                            let cc = cur % GRID_W;
                            let cr = cur / GRID_W;
                            let r0 = cr.saturating_sub(1);
                            let r1 = (cr + 1).min(GRID_H - 1);
                            let c0 = cc.saturating_sub(1);
                            let c1 = (cc + 1).min(GRID_W - 1);
                            for nr in r0..=r1 {
                                for nc in c0..=c1 {
                                    let nidx = nr * GRID_W + nc;
                                    let ni = usize::from(nidx);
                                    if self.onset_candidate_flag[ni] && !self.visited[ni] {
                                        self.visited[ni] = true;
                                        self.bfs_queue.push(nidx);
                                    }
                                }
                            }
                        }
                        onset_groups.push(group);
                    }
                    for &idx in &self.zones[zone_idx].active_cells {
                        let i = usize::from(idx);
                        self.onset_candidate_flag[i] = false;
                        self.visited[i] = false;
                    }

                    for group in onset_groups {
                        let (has_track, has_motion, is_ring_lighting) = self.evaluate_group_ring(
                            zone_idx,
                            &group,
                            |i, z| means[i].clamp(0.0, 255.0) - z.reference[i],
                            at_us,
                            means,
                        );
                        if !has_track && !has_motion {
                            onset_outcomes.push(OnsetOutcome::Disqualify(group));
                        } else if is_ring_lighting {
                            let outer_ring: Vec<u16> = self
                                .ring_cells
                                .iter()
                                .copied()
                                .filter(|&nidx| !self.zones[zone_idx].in_active[usize::from(nidx)])
                                .collect();
                            for &idx in &group {
                                self.qualified_onset_flag[usize::from(idx)] = true;
                            }
                            any_qualified_onset = true;
                            onset_outcomes.push(OnsetOutcome::RingLighting {
                                cells: group,
                                outer_ring,
                            });
                        } else {
                            for &idx in &group {
                                self.qualified_onset_flag[usize::from(idx)] = true;
                            }
                            any_qualified_onset = true;
                            onset_outcomes.push(OnsetOutcome::Qualify {
                                cells: group,
                                by_track: has_track,
                            });
                        }
                    }
                }
            }

            // 4. Zone-fraction lighting check (runs on the first picture after restore/gap too).
            // Excludes remembered objects, qualified onset groups, and already-pending cells.
            let zone_lighting = {
                let zone = &self.zones[zone_idx];
                let mut eligible = 0usize;
                let mut changed = 0usize;
                for &idx in &zone.active_cells {
                    let i = usize::from(idx);
                    if self.present_flag[i]
                        || self.qualified_onset_flag[i]
                        || matches!(zone.cell_state[i], CellStatus::Pending { .. })
                    {
                        continue;
                    }
                    eligible += 1;
                    let m = means[i].clamp(0.0, 255.0);
                    let r = zone.reference[i];
                    let is_changed = if had_prev_step {
                        let pm = self.prev_means[i];
                        (m - pm).abs() > threshold
                            || ((pm - r).abs() <= threshold && (m - r).abs() > threshold)
                    } else {
                        (m - r).abs() > threshold
                    };
                    if is_changed {
                        changed += 1;
                    }
                }
                eligible > 0 && (changed as f32 / eligible as f32) > params.lighting_zone_fraction
            };

            if zone_lighting {
                if any_qualified_onset {
                    for &idx in &self.zones[zone_idx].active_cells {
                        self.qualified_onset_flag[usize::from(idx)] = false;
                    }
                }
                if self.refresh_zone_lighting(zone_idx, means, pic_mean, threshold) {
                    state_dirty = true;
                }
                continue;
            }

            // 5. On a gap, restart, or backwards timestamp (without lighting reset): drop pending
            // cells and clear object change timers without firing.
            if !had_prev_step {
                let zone = &mut self.zones[zone_idx];
                zone.drop_pending(&mut self.visited, &mut self.bfs_queue);
                for obj in &mut zone.present {
                    obj.change_since_us = None;
                    obj.change_qualified = false;
                    obj.change_eligible_since_us = None;
                    obj.change_steady_luma.clear();
                }
                continue;
            }

            // 6. Slow reference adaptation (Item 1): never adapt cells that are currently changed,
            // cells of a remembered object, motion foreground, or under a live track margin.
            if alpha > 0.0 {
                let zone = &mut self.zones[zone_idx];
                for &idx in &zone.active_cells {
                    let i = usize::from(idx);
                    if self.present_flag[i]
                        || self.under_track_margin[i]
                        || self.stale_track_margin[i]
                    {
                        continue;
                    }
                    let col = idx % GRID_W;
                    let row = idx / GRID_W;
                    if motion_fg.get(col, row) {
                        continue;
                    }
                    let m = means[i].clamp(0.0, 255.0);
                    if (m - zone.reference[i]).abs() <= threshold {
                        zone.reference[i] =
                            (zone.reference[i] + alpha * (m - zone.reference[i])).clamp(0.0, 255.0);
                    }
                }
                zone.ref_pic_mean =
                    (zone.ref_pic_mean + alpha * (pic_mean - zone.ref_pic_mean)).clamp(0.0, 255.0);
            }

            // 7. Check remembered present objects for removal or replacement.
            let mut present_idx = 0usize;
            while present_idx < self.zones[zone_idx].present.len() {
                let mut remove_obj = false;
                let mut removed_event = None;
                let total = self.zones[zone_idx].present[present_idx].cells.len().max(1);
                let mut changed = 0usize;
                let mut abrupt_cur = 0usize;
                let mut abrupt_recent = 0usize;
                let mut touches_track = false;
                for (&idx, &ol) in self.zones[zone_idx].present[present_idx]
                    .cells
                    .iter()
                    .zip(&self.zones[zone_idx].present[present_idx].object_luma)
                {
                    let i = usize::from(idx);
                    if self.under_track_margin[i] {
                        touches_track = true;
                    }
                    if (means[i].clamp(0.0, 255.0) - ol).abs() > threshold {
                        changed += 1;
                        if self.cur_abrupt[i] {
                            abrupt_cur += 1;
                        }
                        if self.cur_abrupt[i] || self.prev_step_abrupt[i] {
                            abrupt_recent += 1;
                        }
                    }
                }

                let cur_change_since = self.zones[zone_idx].present[present_idx].change_since_us;
                let cur_change_qualified =
                    self.zones[zone_idx].present[present_idx].change_qualified;
                if changed * 2 < total {
                    let obj = &mut self.zones[zone_idx].present[present_idx];
                    obj.change_since_us = None;
                    obj.change_qualified = false;
                    obj.change_eligible_since_us = None;
                    obj.change_steady_luma.clear();
                } else if cur_change_since.is_none()
                    || (!cur_change_qualified && abrupt_cur * 2 >= changed.max(1))
                {
                    let is_abrupt = if cur_change_since.is_none() {
                        abrupt_recent * 2 >= changed.max(1)
                    } else {
                        abrupt_cur * 2 >= changed.max(1)
                    };
                    let qualified = if is_abrupt {
                        let cells_copy = self.zones[zone_idx].present[present_idx].cells.clone();
                        let obj_luma_copy = self.zones[zone_idx].present[present_idx]
                            .object_luma
                            .clone();
                        let (has_track, has_motion, is_ring_lighting) = self.evaluate_group_ring(
                            zone_idx,
                            &cells_copy,
                            |i, _| {
                                let ol = cells_copy
                                    .iter()
                                    .position(|&c| usize::from(c) == i)
                                    .map_or(0.0, |p| obj_luma_copy[p]);
                                means[i].clamp(0.0, 255.0) - ol
                            },
                            at_us,
                            means,
                        );
                        (has_track || has_motion) && !is_ring_lighting
                    } else {
                        false
                    };
                    let obj = &mut self.zones[zone_idx].present[present_idx];
                    obj.change_since_us = Some(at_us);
                    obj.change_qualified = qualified;
                    if qualified {
                        obj.change_steady_luma.clear();
                        obj.change_steady_luma.extend(
                            obj.cells
                                .iter()
                                .map(|&idx| means[usize::from(idx)].clamp(0.0, 255.0)),
                        );
                        obj.change_eligible_since_us = (!touches_track).then_some(at_us);
                    }
                } else if cur_change_qualified {
                    let obj = &mut self.zones[zone_idx].present[present_idx];
                    if touches_track {
                        obj.change_eligible_since_us = None;
                        obj.change_steady_luma.clear();
                        obj.change_steady_luma.extend(
                            obj.cells
                                .iter()
                                .map(|&idx| means[usize::from(idx)].clamp(0.0, 255.0)),
                        );
                    } else {
                        let unsteady = obj
                            .cells
                            .iter()
                            .zip(&obj.change_steady_luma)
                            .filter(|&(&idx, &sl)| {
                                (means[usize::from(idx)].clamp(0.0, 255.0) - sl).abs()
                                    > steady_delta
                            })
                            .count();
                        if unsteady * 4 > total {
                            obj.change_eligible_since_us = Some(at_us);
                            obj.change_steady_luma.clear();
                            obj.change_steady_luma.extend(
                                obj.cells
                                    .iter()
                                    .map(|&idx| means[usize::from(idx)].clamp(0.0, 255.0)),
                            );
                        } else {
                            let elig = *obj.change_eligible_since_us.get_or_insert(at_us);
                            if at_us.saturating_sub(elig) >= params.hold_us {
                                let mut before_diff_sum = 0.0_f32;
                                let mut within_before = 0usize;
                                for (&idx, &before) in obj.cells.iter().zip(&obj.before_patch) {
                                    let d =
                                        (means[usize::from(idx)].clamp(0.0, 255.0) - before).abs();
                                    before_diff_sum += d;
                                    if d <= threshold {
                                        within_before += 1;
                                    }
                                }
                                let matches_before = (before_diff_sum / total as f32) <= threshold
                                    && within_before * 10 >= total * 7;
                                if matches_before || obj.uncertain {
                                    let appeared_us = obj.change_since_us.unwrap_or(elig);
                                    removed_event = Some((appeared_us, obj.region));
                                }
                                remove_obj = true;
                            }
                        }
                    }
                }
                if remove_obj {
                    let zone = &mut self.zones[zone_idx];
                    let obj = zone.present.remove(present_idx);
                    for &idx in &obj.cells {
                        let i = usize::from(idx);
                        zone.reference[i] = means[i].clamp(0.0, 255.0);
                        zone.cell_state[i] = CellStatus::Normal;
                        self.present_flag[i] = false;
                    }
                    if let Some((appeared_us, region)) = removed_event {
                        let with_person =
                            zone.had_person_before(appeared_us, params.person_window_us);
                        zone.stats.object_removed = zone.stats.object_removed.saturating_add(1);
                        if with_person {
                            zone.stats.object_removed_with_person =
                                zone.stats.object_removed_with_person.saturating_add(1);
                        }
                        events.push(LeftObjectEvent {
                            zone: zone.id,
                            kind: LeftObjectKind::ObjectRemoved,
                            appeared_us,
                            at_us,
                            region,
                            with_person,
                        });
                    }
                    state_dirty = true;
                } else {
                    present_idx += 1;
                }
            }

            // 8. Apply onset group outcomes and update per-cell state for non-present cells.
            if any_qualified_onset {
                for &idx in &self.zones[zone_idx].active_cells {
                    self.qualified_onset_flag[usize::from(idx)] = false;
                }
            }
            let zone = &mut self.zones[zone_idx];
            let mut any_dropped_half = false;
            let mut any_pending = false;

            // Update existing Pending / Normal / Disqualified cells first (before applying new onsets).
            for &idx in &zone.active_cells {
                let i = usize::from(idx);
                if self.present_flag[i] {
                    zone.cell_state[i] = CellStatus::Normal;
                    continue;
                }
                let m = means[i].clamp(0.0, 255.0);
                let diff = (m - zone.reference[i]).abs();
                if diff <= threshold {
                    self.stale_track_margin[i] = false;
                    self.stale_luma[i] = f32::NAN;
                    if matches!(
                        zone.cell_state[i],
                        CellStatus::Pending {
                            reached_half: true,
                            ..
                        }
                    ) {
                        self.dropped_half_flag[i] = true;
                        any_dropped_half = true;
                    }
                    zone.cell_state[i] = CellStatus::Normal;
                } else {
                    match zone.cell_state[i] {
                        CellStatus::Normal => {
                            // Slow drift past threshold (not abrupt) becomes Disqualified.
                            zone.cell_state[i] = CellStatus::Disqualified;
                        }
                        CellStatus::Disqualified => {}
                        CellStatus::Pending {
                            changed_since_us,
                            mut eligible_since_us,
                            mut steady_luma,
                            mut reached_half,
                        } => {
                            if (m - steady_luma).abs() > steady_delta {
                                steady_luma = m;
                                eligible_since_us = None;
                            }
                            if self.under_track_margin[i] || self.stale_track_margin[i] {
                                eligible_since_us = None;
                            } else {
                                let elig = *eligible_since_us.get_or_insert(at_us);
                                if at_us.saturating_sub(elig) >= half_hold_us {
                                    reached_half = true;
                                }
                            }
                            zone.cell_state[i] = CellStatus::Pending {
                                changed_since_us,
                                eligible_since_us,
                                steady_luma,
                                reached_half,
                            };
                            any_pending = true;
                        }
                    }
                }
            }

            // Apply onset group decisions computed in step 3.
            for outcome in onset_outcomes {
                match outcome {
                    OnsetOutcome::Disqualify(cells) => {
                        for idx in cells {
                            let i = usize::from(idx);
                            if !self.present_flag[i] {
                                zone.cell_state[i] = CellStatus::Disqualified;
                            }
                        }
                    }
                    OnsetOutcome::RingLighting { cells, outer_ring } => {
                        zone.stats.rejected_ring_lighting =
                            zone.stats.rejected_ring_lighting.saturating_add(1);
                        for idx in cells {
                            let i = usize::from(idx);
                            if !self.present_flag[i] {
                                let m = means[i].clamp(0.0, 255.0);
                                zone.reference[i] = m;
                                self.pic_reference[i] = m;
                                zone.cell_state[i] = CellStatus::Disqualified;
                            }
                        }
                        for nidx in outer_ring {
                            let ni = usize::from(nidx);
                            self.pic_reference[ni] = means[ni].clamp(0.0, 255.0);
                        }
                    }
                    OnsetOutcome::Qualify { cells, by_track } => {
                        if by_track {
                            zone.stats.qualified_by_track =
                                zone.stats.qualified_by_track.saturating_add(1);
                        } else {
                            zone.stats.qualified_by_motion =
                                zone.stats.qualified_by_motion.saturating_add(1);
                        }
                        for idx in cells {
                            let i = usize::from(idx);
                            if !self.present_flag[i] {
                                let m = means[i].clamp(0.0, 255.0);
                                zone.cell_state[i] = CellStatus::Pending {
                                    changed_since_us: at_us,
                                    eligible_since_us: (!(self.under_track_margin[i]
                                        || self.stale_track_margin[i]))
                                        .then_some(at_us),
                                    steady_luma: m,
                                    reached_half: false,
                                };
                                any_pending = true;
                            }
                        }
                    }
                }
            }
            if any_dropped_half {
                // A cell dropping out of a still-living Pending group counts nothing.
                // Flood-fill from every surviving Pending cell into `dropped_half_flag` to clear
                // dropped cells that belonged to a shrinking group (carrying `reached_half` onto
                // the surviving neighbour so the group is still counted if it later ends without firing).
                if any_pending {
                    self.bfs_queue.clear();
                    for &idx in &zone.active_cells {
                        let i = usize::from(idx);
                        if matches!(zone.cell_state[i], CellStatus::Pending { .. }) {
                            let cc = idx % GRID_W;
                            let cr = idx / GRID_W;
                            let r0 = cr.saturating_sub(1);
                            let r1 = (cr + 1).min(GRID_H - 1);
                            let c0 = cc.saturating_sub(1);
                            let c1 = (cc + 1).min(GRID_W - 1);
                            let mut touched_dropped = false;
                            for nr in r0..=r1 {
                                for nc in c0..=c1 {
                                    let nidx = nr * GRID_W + nc;
                                    let ni = usize::from(nidx);
                                    if self.dropped_half_flag[ni] {
                                        self.dropped_half_flag[ni] = false;
                                        self.bfs_queue.push(nidx);
                                        touched_dropped = true;
                                    }
                                }
                            }
                            if touched_dropped
                                && let CellStatus::Pending {
                                    ref mut reached_half,
                                    ..
                                } = zone.cell_state[i]
                            {
                                *reached_half = true;
                            }
                        }
                    }
                    let mut head = 0usize;
                    while head < self.bfs_queue.len() {
                        let cur = self.bfs_queue[head];
                        head += 1;
                        let cc = cur % GRID_W;
                        let cr = cur / GRID_W;
                        let r0 = cr.saturating_sub(1);
                        let r1 = (cr + 1).min(GRID_H - 1);
                        let c0 = cc.saturating_sub(1);
                        let c1 = (cc + 1).min(GRID_W - 1);
                        for nr in r0..=r1 {
                            for nc in c0..=c1 {
                                let nidx = nr * GRID_W + nc;
                                let ni = usize::from(nidx);
                                if self.dropped_half_flag[ni] {
                                    self.dropped_half_flag[ni] = false;
                                    self.bfs_queue.push(nidx);
                                }
                            }
                        }
                    }
                    self.bfs_queue.clear();
                }
                let dropped = count_flagged_components(
                    &zone.active_cells,
                    &mut self.dropped_half_flag,
                    &mut self.visited,
                    &mut self.bfs_queue,
                );
                zone.stats.half_hold = zone.stats.half_hold.saturating_add(dropped);
            }

            // 9. Group connected Pending cells afresh into blobs and fire qualifying blobs (Items 1, 4, 7, 9).
            if any_pending {
                for &idx in &zone.active_cells {
                    let i = usize::from(idx);
                    self.changed_flag[i] = matches!(zone.cell_state[i], CellStatus::Pending { .. });
                }
                for &start in &zone.active_cells {
                    let si = usize::from(start);
                    if !self.changed_flag[si] || self.visited[si] {
                        continue;
                    }
                    self.visited[si] = true;
                    self.bfs_queue.clear();
                    self.bfs_queue.push(start);
                    let mut cells = Vec::new();
                    let mut touches_track = false;
                    let mut held_cells = 0usize;
                    let mut earliest_changed = Us::MAX;
                    let mut head = 0usize;
                    while head < self.bfs_queue.len() {
                        let cur = self.bfs_queue[head];
                        head += 1;
                        let ci = usize::from(cur);
                        cells.push(cur);
                        if self.under_track_margin[ci] || self.stale_track_margin[ci] {
                            touches_track = true;
                        }
                        if let CellStatus::Pending {
                            changed_since_us,
                            eligible_since_us,
                            ..
                        } = zone.cell_state[ci]
                        {
                            earliest_changed = earliest_changed.min(changed_since_us);
                            if eligible_since_us
                                .is_some_and(|e| at_us.saturating_sub(e) >= params.hold_us)
                            {
                                held_cells += 1;
                            }
                        }
                        let cc = cur % GRID_W;
                        let cr = cur / GRID_W;
                        let r0 = cr.saturating_sub(1);
                        let r1 = (cr + 1).min(GRID_H - 1);
                        let c0 = cc.saturating_sub(1);
                        let c1 = (cc + 1).min(GRID_W - 1);
                        for nr in r0..=r1 {
                            for nc in c0..=c1 {
                                let nidx = nr * GRID_W + nc;
                                let ni = usize::from(nidx);
                                if self.changed_flag[ni] && !self.visited[ni] {
                                    self.visited[ni] = true;
                                    self.bfs_queue.push(nidx);
                                }
                            }
                        }
                    }

                    if touches_track {
                        // Item 7: a blob touching a live track box (including its 1-cell margin) is
                        // not eligible while the track lives; keep `changed_since_us`, reset `eligible_since_us`.
                        for &idx in &cells {
                            let i = usize::from(idx);
                            if let CellStatus::Pending {
                                ref mut eligible_since_us,
                                ..
                            } = zone.cell_state[i]
                            {
                                *eligible_since_us = None;
                            }
                        }
                        continue;
                    }

                    let held_area = held_cells as f32 / CELLS as f32;
                    if held_area < params.min_area {
                        continue;
                    }
                    let Some(region) = cells_bounds(&cells) else {
                        continue;
                    };
                    if !zone.polygon.contains(rect_centre(region)) {
                        continue;
                    }

                    cells.sort_unstable();
                    let appeared_us = earliest_changed;
                    let with_person = zone.had_person_before(appeared_us, params.person_window_us);
                    let mut before_patch = Vec::with_capacity(cells.len());
                    let mut object_luma = Vec::with_capacity(cells.len());
                    for &idx in &cells {
                        let i = usize::from(idx);
                        let cur_luma = means[i].clamp(0.0, 255.0);
                        before_patch.push(zone.reference[i]);
                        object_luma.push(cur_luma);
                        zone.reference[i] = cur_luma;
                        zone.cell_state[i] = CellStatus::Normal;
                    }
                    zone.stats.left_object = zone.stats.left_object.saturating_add(1);
                    if with_person {
                        zone.stats.left_object_with_person =
                            zone.stats.left_object_with_person.saturating_add(1);
                    }
                    events.push(LeftObjectEvent {
                        zone: zone.id,
                        kind: LeftObjectKind::LeftObject,
                        appeared_us,
                        at_us,
                        region,
                        with_person,
                    });
                    zone.present.push(PresentObject {
                        cells,
                        region,
                        before_patch,
                        object_luma,
                        uncertain: false,
                        created_us: at_us,
                        change_since_us: None,
                        change_qualified: false,
                        change_eligible_since_us: None,
                        change_steady_luma: Vec::new(),
                    });
                    while zone.present.len() > MAX_PRESENT_PER_ZONE {
                        let _oldest = zone.present.remove(0);
                        zone.stats.evicted = zone.stats.evicted.saturating_add(1);
                    }
                    state_dirty = true;
                }
                for &idx in &zone.active_cells {
                    let i = usize::from(idx);
                    self.changed_flag[i] = false;
                    self.visited[i] = false;
                }
            }

            // 10. Prune person spans relative to the oldest pending cell (Item 9).
            zone.prune_person_spans(at_us, params.person_window_us);
        }

        if state_dirty {
            self.state_dirty = true;
        }

        // Maintain camera-wide unmasked reference for outer-ring lighting checks.
        if any_pic_lighting {
            for (dst, &m) in self.pic_reference.iter_mut().zip(means) {
                *dst = m.clamp(0.0, 255.0);
            }
        } else if alpha > 0.0 {
            for row in 0..GRID_H {
                for col in 0..GRID_W {
                    if self.mask.get(col, row) || motion_fg.get(col, row) {
                        continue;
                    }
                    let i = usize::from(row * GRID_W + col);
                    if self.under_track_margin[i] {
                        continue;
                    }
                    let m = means[i].clamp(0.0, 255.0);
                    if (m - self.pic_reference[i]).abs() <= threshold {
                        self.pic_reference[i] = (self.pic_reference[i]
                            + alpha * (m - self.pic_reference[i]))
                            .clamp(0.0, 255.0);
                    }
                }
            }
        }

        self.prev_step_abrupt = self.cur_abrupt;
        self.prev_at_us = Some(at_us);
        self.prev_means.clear();
        self.prev_means
            .extend(means.iter().map(|&v| v.clamp(0.0, 255.0)));
        Ok(events)
    }

    /// Returns per-zone counters in zone order.
    pub fn stats(&self) -> Vec<(ZoneKey, ZoneLeftStats)> {
        self.zones.iter().map(|z| (z.id, z.stats)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MotionDetector, MotionParams};

    const SEC: Us = 1_000_000;
    const HOUR: Us = 3_600 * SEC;

    fn zone_key(n: u8) -> ZoneKey {
        let mut k = [0u8; 16];
        k[15] = n;
        k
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

    fn paint_box(
        means: &mut [f32; CELLS],
        col0: usize,
        row0: usize,
        cols: usize,
        rows: usize,
        val: f32,
    ) {
        for r in row0..(row0 + rows).min(H) {
            for c in col0..(col0 + cols).min(W) {
                means[r * W + c] = val;
            }
        }
    }

    fn empty_mask() -> CellMask {
        CellMask::empty(GRID_W, GRID_H)
    }

    fn fg_box(col0: usize, row0: usize, cols: usize, rows: usize) -> CellMask {
        let mut m = empty_mask();
        for r in row0..(row0 + rows).min(H) {
            for c in col0..(col0 + cols).min(W) {
                m.set(c as u16, r as u16, true);
            }
        }
        m
    }

    #[test]
    fn box_appearing_in_watched_zone_fires_after_hold_with_start_at_appearance() {
        let zone = WatchedZone {
            id: zone_key(1),
            polygon: rect_polygon(0.1, 0.1, 0.9, 0.9),
        };
        let mut motion = MotionDetector::new(MotionParams::default()).unwrap();
        let mut left =
            LeftObjectDetector::new(LeftObjectParams::default(), vec![zone], empty_mask()).unwrap();

        let mut grid = [80.0_f32; CELLS];
        // Prime background at t = 0..4s, then approach activity at t = 5s.
        for s in 0..=4 {
            let t = s * SEC;
            motion.update_means(t, &grid).unwrap();
            let ev = left
                .step(t, motion.means(), &motion.foreground(), &[])
                .unwrap();
            assert!(ev.is_empty());
        }
        motion.update_means(5 * SEC, &grid).unwrap();
        left.step(5 * SEC, motion.means(), &fg_box(19, 14, 6, 6), &[])
            .unwrap();

        // Paint a 4x4 cell box (16 cells = 0.44% of picture >= 0.2%) at t = 6s.
        paint_box(&mut grid, 20, 15, 4, 4, 180.0);
        let appear_us = 6 * SEC;
        for s in 6..36 {
            let t = s * SEC;
            motion.update_means(t, &grid).unwrap();
            let ev = left
                .step(t, motion.means(), &motion.foreground(), &[])
                .unwrap();
            assert!(ev.is_empty(), "fired early at t={s}s");
        }

        // At t = 36s (30s after appearance at 6s), incident fires.
        let hold_us = 36 * SEC;
        motion.update_means(hold_us, &grid).unwrap();
        let ev = left
            .step(hold_us, motion.means(), &motion.foreground(), &[])
            .unwrap();
        assert_eq!(ev.len(), 1, "expected one left_object event at hold");
        assert_eq!(ev[0].zone, zone_key(1));
        assert_eq!(ev[0].kind, LeftObjectKind::LeftObject);
        assert_eq!(ev[0].appeared_us, appear_us);
        assert_eq!(ev[0].at_us, hold_us);
        assert!(!ev[0].with_person);
        assert!((ev[0].region.x - 20.0 / 80.0).abs() < 1e-4);
        assert!((ev[0].region.y - 15.0 / 45.0).abs() < 1e-4);
        assert!((ev[0].region.w - 4.0 / 80.0).abs() < 1e-4);
        assert!((ev[0].region.h - 4.0 / 45.0).abs() < 1e-4);

        // Staying longer does not fire a second left_object (remembered object).
        for s in 37..75 {
            let t = s * SEC;
            motion.update_means(t, &grid).unwrap();
            let ev = left
                .step(t, motion.means(), &motion.foreground(), &[])
                .unwrap();
            assert!(ev.is_empty(), "unexpected repeat at t={s}s");
        }
    }

    #[test]
    fn box_leaving_within_hold_raises_nothing_and_counts_half_hold() {
        let zone = WatchedZone {
            id: zone_key(1),
            polygon: rect_polygon(0.1, 0.1, 0.9, 0.9),
        };
        let mut motion = MotionDetector::new(MotionParams::default()).unwrap();
        let mut left =
            LeftObjectDetector::new(LeftObjectParams::default(), vec![zone], empty_mask()).unwrap();

        let base = [80.0_f32; CELLS];
        let mut with_box = base;
        paint_box(&mut with_box, 20, 15, 4, 4, 180.0);

        for s in 0..=1 {
            let t = s * SEC;
            motion.update_means(t, &base).unwrap();
            assert!(
                left.step(t, motion.means(), &motion.foreground(), &[])
                    .unwrap()
                    .is_empty()
            );
        }
        motion.update_means(2 * SEC, &base).unwrap();
        left.step(2 * SEC, motion.means(), &fg_box(19, 14, 6, 6), &[])
            .unwrap();

        // Present for 20s (>= 15s half-hold, < 30s hold).
        for s in 3..=23 {
            let t = s * SEC;
            motion.update_means(t, &with_box).unwrap();
            assert!(
                left.step(t, motion.means(), &motion.foreground(), &[])
                    .unwrap()
                    .is_empty()
            );
        }
        // Removed before 30s hold.
        for s in 24..=45 {
            let t = s * SEC;
            motion.update_means(t, &base).unwrap();
            assert!(
                left.step(t, motion.means(), &motion.foreground(), &[])
                    .unwrap()
                    .is_empty()
            );
        }
        let stats = left.stats();
        assert_eq!(stats[0].1.left_object, 0);
        assert_eq!(stats[0].1.half_hold, 1);
    }

    #[test]
    fn person_track_standing_still_over_box_raises_nothing() {
        let zone = WatchedZone {
            id: zone_key(1),
            polygon: rect_polygon(0.1, 0.1, 0.9, 0.9),
        };
        let mut motion = MotionDetector::new(MotionParams::default()).unwrap();
        let mut left =
            LeftObjectDetector::new(LeftObjectParams::default(), vec![zone], empty_mask()).unwrap();

        let mut grid = [80.0_f32; CELLS];
        motion.update_means(0, &grid).unwrap();
        left.step(0, motion.means(), &motion.foreground(), &[])
            .unwrap();

        paint_box(&mut grid, 20, 15, 4, 4, 180.0);
        let person_box = Rect::new(20.0 / 80.0, 15.0 / 45.0, 4.0 / 80.0, 4.0 / 45.0).unwrap();
        for s in 1..=45 {
            let t = s * SEC;
            motion.update_means(t, &grid).unwrap();
            let ev = left
                .step(t, motion.means(), &motion.foreground(), &[person_box])
                .unwrap();
            assert!(ev.is_empty(), "tracked person raised left_object at t={s}s");
        }
    }

    #[test]
    fn box_outside_watched_zone_raises_nothing() {
        let zone = WatchedZone {
            id: zone_key(1),
            polygon: rect_polygon(0.1, 0.1, 0.4, 0.4),
        };
        let mut motion = MotionDetector::new(MotionParams::default()).unwrap();
        let mut left =
            LeftObjectDetector::new(LeftObjectParams::default(), vec![zone], empty_mask()).unwrap();

        let mut grid = [80.0_f32; CELLS];
        motion.update_means(0, &grid).unwrap();
        left.step(0, motion.means(), &fg_box(47, 26, 10, 7), &[])
            .unwrap();

        // Box at (0.6..0.7, 0.6..0.7) is outside the watched zone.
        paint_box(&mut grid, 48, 27, 8, 5, 200.0);
        for s in 1..=45 {
            let t = s * SEC;
            motion.update_means(t, &grid).unwrap();
            let ev = left
                .step(t, motion.means(), &motion.foreground(), &[])
                .unwrap();
            assert!(ev.is_empty());
        }
    }

    #[test]
    fn lighting_step_retakes_reference_drops_pending_keeps_present_with_refreshed_before_patch() {
        let zone = WatchedZone {
            id: zone_key(1),
            polygon: rect_polygon(0.1, 0.1, 0.9, 0.9),
        };
        let mut motion = MotionDetector::new(MotionParams::default()).unwrap();
        let mut left =
            LeftObjectDetector::new(LeftObjectParams::default(), vec![zone], empty_mask()).unwrap();

        // 1. Place box A with activity and let it fire at t = 31s.
        let mut grid = [80.0_f32; CELLS];
        motion.update_means(0, &grid).unwrap();
        left.step(0, motion.means(), &fg_box(15, 11, 6, 6), &[])
            .unwrap();
        paint_box(&mut grid, 16, 12, 4, 4, 180.0);
        let mut fired_a = false;
        for s in 1..=35 {
            let t = s * SEC;
            motion.update_means(t, &grid).unwrap();
            let fg = if s == 35 {
                fg_box(47, 23, 6, 6)
            } else {
                motion.foreground()
            };
            let ev = left.step(t, motion.means(), &fg, &[]).unwrap();
            if !ev.is_empty() {
                assert_eq!(ev[0].kind, LeftObjectKind::LeftObject);
                fired_a = true;
            }
        }
        assert!(fired_a);

        // 2. Start timing box B at t = 36s for 10s (not yet at hold).
        paint_box(&mut grid, 48, 24, 4, 4, 180.0);
        for s in 36..=46 {
            let t = s * SEC;
            motion.update_means(t, &grid).unwrap();
            assert!(
                left.step(t, motion.means(), &motion.foreground(), &[])
                    .unwrap()
                    .is_empty()
            );
        }

        // 3. Sudden uniform lighting step (+40 luma everywhere) at t = 47s.
        for v in &mut grid {
            *v = (*v + 40.0).min(255.0);
        }
        for s in 47..=84 {
            let t = s * SEC;
            motion.update_means(t, &grid).unwrap();
            let ev = left
                .step(t, motion.means(), &motion.foreground(), &[])
                .unwrap();
            assert!(
                ev.is_empty(),
                "lighting step or dropped box B should raise nothing at t={s}s"
            );
        }
        assert!(left.stats()[0].1.lighting_resets >= 1);

        // 4. Activity at t = 85s, then remove box A under the new lighting (back to 120.0).
        motion.update_means(85 * SEC, &grid).unwrap();
        left.step(85 * SEC, motion.means(), &fg_box(15, 11, 6, 6), &[])
            .unwrap();
        paint_box(&mut grid, 16, 12, 4, 4, 120.0);
        let mut removed_a = false;
        for s in 86..=120 {
            let t = s * SEC;
            motion.update_means(t, &grid).unwrap();
            let ev = left
                .step(t, motion.means(), &motion.foreground(), &[])
                .unwrap();
            if !ev.is_empty() {
                assert_eq!(ev.len(), 1);
                assert_eq!(ev[0].kind, LeftObjectKind::ObjectRemoved);
                assert_eq!(ev[0].appeared_us, 86 * SEC);
                removed_a = true;
            }
        }
        assert!(
            removed_a,
            "present object A should raise object_removed after lighting refresh"
        );
    }

    #[test]
    fn zone_lighting_step_over_40_percent_retakes_reference() {
        let zone = WatchedZone {
            id: zone_key(1),
            polygon: rect_polygon(0.1, 0.1, 0.3, 0.3), // 4% of picture
        };
        let mut motion = MotionDetector::new(MotionParams::default()).unwrap();
        let mut left =
            LeftObjectDetector::new(LeftObjectParams::default(), vec![zone], empty_mask()).unwrap();

        let mut grid = [80.0_f32; CELLS];
        motion.update_means(0, &grid).unwrap();
        left.step(0, motion.means(), &motion.foreground(), &[])
            .unwrap();

        // Turn on a local porch light inside just the 4% zone (+60 luma) with no prior activity.
        paint_box(&mut grid, 8, 4, 16, 10, 140.0);
        for s in 1..=40 {
            let t = s * SEC;
            motion.update_means(t, &grid).unwrap();
            let ev = left
                .step(t, motion.means(), &motion.foreground(), &[])
                .unwrap();
            assert!(
                ev.is_empty(),
                "local lighting step raised an event at t={s}s"
            );
        }
        assert_eq!(left.stats()[0].1.lighting_resets, 1);
    }

    #[test]
    fn object_taken_away_raises_object_removed_and_changed_to_something_else_raises_nothing() {
        let zone = WatchedZone {
            id: zone_key(1),
            polygon: rect_polygon(0.1, 0.1, 0.9, 0.9),
        };
        let mut motion = MotionDetector::new(MotionParams::default()).unwrap();
        let mut left =
            LeftObjectDetector::new(LeftObjectParams::default(), vec![zone], empty_mask()).unwrap();

        let mut grid = [80.0_f32; CELLS];
        motion.update_means(0, &grid).unwrap();
        let mut act = fg_box(15, 11, 6, 6);
        for r in 23..29 {
            for c in 47..53 {
                act.set(c, r, true);
            }
        }
        left.step(0, motion.means(), &act, &[]).unwrap();

        // Place two boxes: A at (16, 12) and B at (48, 24).
        paint_box(&mut grid, 16, 12, 4, 4, 180.0);
        paint_box(&mut grid, 48, 24, 4, 4, 180.0);
        let mut left_events = Vec::new();
        for s in 1..=35 {
            let t = s * SEC;
            motion.update_means(t, &grid).unwrap();
            let fg = if s == 35 {
                act.clone()
            } else {
                motion.foreground()
            };
            left_events.extend(left.step(t, motion.means(), &fg, &[]).unwrap());
        }
        assert_eq!(left_events.len(), 2);

        // At t = 36s: take A away (back to 80.0), replace B with something else (20.0, certain -> ends silently).
        paint_box(&mut grid, 16, 12, 4, 4, 80.0);
        paint_box(&mut grid, 48, 24, 4, 4, 20.0);
        let mut after_events = Vec::new();
        for s in 36..=110 {
            let t = s * SEC;
            motion.update_means(t, &grid).unwrap();
            after_events.extend(
                left.step(t, motion.means(), &motion.foreground(), &[])
                    .unwrap(),
            );
        }
        assert_eq!(
            after_events.len(),
            1,
            "only A removal should emit an event, got {after_events:?}"
        );
        assert_eq!(after_events[0].kind, LeftObjectKind::ObjectRemoved);
        assert_eq!(after_events[0].appeared_us, 36 * SEC);
        assert!((after_events[0].region.x - 16.0 / 80.0).abs() < 1e-4);
    }

    #[test]
    fn with_person_tracks_two_minute_window_before_appearance() {
        let zone = WatchedZone {
            id: zone_key(1),
            polygon: rect_polygon(0.1, 0.1, 0.9, 0.9),
        };
        let mut motion = MotionDetector::new(MotionParams::default()).unwrap();
        let mut left =
            LeftObjectDetector::new(LeftObjectParams::default(), vec![zone], empty_mask()).unwrap();

        let mut grid = [80.0_f32; CELLS];
        motion.update_means(0, &grid).unwrap();
        left.step(0, motion.means(), &motion.foreground(), &[])
            .unwrap();

        // Person in zone at t = 10s.
        left.note_person(10 * SEC, Point { x: 0.5, y: 0.5 });

        // Box 1 appears at t = 100s (90s after person -> within 120s window -> with_person = true).
        for s in 1..100 {
            let t = s * SEC;
            motion.update_means(t, &grid).unwrap();
            let fg = if s == 99 {
                fg_box(15, 11, 6, 6)
            } else {
                motion.foreground()
            };
            left.step(t, motion.means(), &fg, &[]).unwrap();
        }
        paint_box(&mut grid, 16, 12, 4, 4, 180.0);
        let mut ev1 = Vec::new();
        for s in 100..=135 {
            let t = s * SEC;
            motion.update_means(t, &grid).unwrap();
            ev1.extend(
                left.step(t, motion.means(), &motion.foreground(), &[])
                    .unwrap(),
            );
        }
        assert_eq!(ev1.len(), 1);
        assert!(
            ev1[0].with_person,
            "person 90s before appearance should set with_person"
        );

        // Box 2 appears at t = 150s (140s after person -> outside 120s window -> with_person = false).
        for s in 136..150 {
            let t = s * SEC;
            motion.update_means(t, &grid).unwrap();
            let fg = if s == 149 {
                fg_box(47, 23, 6, 6)
            } else {
                motion.foreground()
            };
            left.step(t, motion.means(), &fg, &[]).unwrap();
        }
        paint_box(&mut grid, 48, 24, 4, 4, 180.0);
        let mut ev2 = Vec::new();
        for s in 150..=185 {
            let t = s * SEC;
            motion.update_means(t, &grid).unwrap();
            ev2.extend(
                left.step(t, motion.means(), &motion.foreground(), &[])
                    .unwrap(),
            );
        }
        assert_eq!(ev2.len(), 1);
        assert!(
            !ev2[0].with_person,
            "person 140s before appearance should not set with_person"
        );
    }

    #[test]
    fn growing_blob_fires_once_with_whole_region() {
        let zone = WatchedZone {
            id: zone_key(1),
            polygon: rect_polygon(0.1, 0.1, 0.9, 0.9),
        };
        let mut left =
            LeftObjectDetector::new(LeftObjectParams::default(), vec![zone], empty_mask()).unwrap();
        let mut grid = [80.0_f32; CELLS];
        left.step(0, &grid, &empty_mask(), &[]).unwrap();

        // Approach activity at t = 9s over the parcel area.
        let act = fg_box(19, 14, 8, 6);
        left.step(9 * SEC, &grid, &act, &[]).unwrap();

        // 4x4 = 16 cells appear at t = 10s.
        paint_box(&mut grid, 20, 15, 4, 4, 180.0);
        let mut events = Vec::new();
        for s in 10..=38 {
            let fg = if s == 38 {
                fg_box(23, 14, 4, 6)
            } else {
                empty_mask()
            };
            events.extend(left.step(s * SEC, &grid, &fg, &[]).unwrap());
        }
        // 1 second before hold completes (t = 39s), 8 connected cells join -> 24 total cells.
        paint_box(&mut grid, 24, 15, 2, 4, 180.0);
        for s in 39..=80 {
            events.extend(left.step(s * SEC, &grid, &empty_mask(), &[]).unwrap());
        }
        assert_eq!(
            events.len(),
            1,
            "growing parcel must emit exactly one event, got {events:?}"
        );
        assert_eq!(events[0].kind, LeftObjectKind::LeftObject);
        assert_eq!(events[0].appeared_us, 10 * SEC);
        assert_eq!(events[0].at_us, 40 * SEC);
        assert!(
            (events[0].region.w - 6.0 / 80.0).abs() < 1e-4,
            "expected whole 6-cell width, got {:?}",
            events[0].region
        );
    }

    #[test]
    fn split_blob_keeps_per_cell_timers_and_fires_once_when_halves_qualify() {
        let zone = WatchedZone {
            id: zone_key(1),
            polygon: rect_polygon(0.1, 0.1, 0.9, 0.9),
        };
        let mut left =
            LeftObjectDetector::new(LeftObjectParams::default(), vec![zone], empty_mask()).unwrap();
        let mut grid = [80.0_f32; CELLS];
        left.step(0, &grid, &empty_mask(), &[]).unwrap();
        left.step(9 * SEC, &grid, &fg_box(19, 19, 13, 3), &[])
            .unwrap();

        // 11-cell horizontal line at cols 20..31, row 20 appears at t = 10s.
        paint_box(&mut grid, 20, 20, 11, 1, 180.0);
        let mut events = Vec::new();
        for s in 10..=24 {
            events.extend(left.step(s * SEC, &grid, &empty_mask(), &[]).unwrap());
        }
        // Centre cell (col 25) drops out at t = 25..26s, splitting into two 5-cell halves (< min_area each).
        paint_box(&mut grid, 25, 20, 1, 1, 80.0);
        for s in 25..=26 {
            let fg = if s == 26 {
                fg_box(24, 19, 3, 3)
            } else {
                empty_mask()
            };
            events.extend(left.step(s * SEC, &grid, &fg, &[]).unwrap());
        }
        // Centre cell returns at t = 27s; the 10 outer cells kept their t = 10s timers and qualify at t = 40s.
        paint_box(&mut grid, 25, 20, 1, 1, 180.0);
        for s in 27..=42 {
            events.extend(left.step(s * SEC, &grid, &empty_mask(), &[]).unwrap());
        }
        assert_eq!(
            events.len(),
            1,
            "expected 1 event when halves reconnect, got {events:?}"
        );
        assert_eq!(events[0].appeared_us, 10 * SEC);
        assert_eq!(events[0].at_us, 40 * SEC);
    }

    #[test]
    fn low_contrast_80_to_98_5_fires_at_hold_and_present_reference_does_not_adapt() {
        let zone = WatchedZone {
            id: zone_key(1),
            polygon: rect_polygon(0.1, 0.1, 0.9, 0.9),
        };
        let mut left =
            LeftObjectDetector::new(LeftObjectParams::default(), vec![zone], empty_mask()).unwrap();
        let mut grid = [80.0_f32; CELLS];
        left.step(0, &grid, &empty_mask(), &[]).unwrap();
        left.step(9 * SEC, &grid, &fg_box(19, 14, 6, 6), &[])
            .unwrap();

        // Low-contrast 80 -> 98.5 (+18.5, just over threshold 18.0) with empty motion_fg after arrival.
        paint_box(&mut grid, 20, 15, 4, 4, 98.5);
        let mut fired_at = None;
        for s in 10..=45 {
            for ev in left.step(s * SEC, &grid, &empty_mask(), &[]).unwrap() {
                assert_eq!(ev.kind, LeftObjectKind::LeftObject);
                fired_at = Some(ev.at_us);
            }
        }
        assert_eq!(
            fired_at,
            Some(40 * SEC),
            "80->98.5 low-contrast patch must fire at the 30s hold"
        );

        // Long wait (20 minutes) with parcel in place -> reference never adapts, then remove with activity.
        for step in 1..=240 {
            let t = 45 * SEC + step * 5 * SEC;
            assert!(left.step(t, &grid, &empty_mask(), &[]).unwrap().is_empty());
        }
        let t_base = 45 * SEC + 240 * 5 * SEC;
        left.step(t_base + SEC, &grid, &fg_box(19, 14, 6, 6), &[])
            .unwrap();
        paint_box(&mut grid, 20, 15, 4, 4, 80.0);
        let mut removed = Vec::new();
        for s in 2..=36 {
            removed.extend(
                left.step(t_base + s * SEC, &grid, &empty_mask(), &[])
                    .unwrap(),
            );
        }
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].kind, LeftObjectKind::ObjectRemoved);
    }

    #[test]
    fn shadow_and_lighting_scenes_match_rulings() {
        // 1. Local shadow ramp that settles -> nothing.
        {
            let zone = WatchedZone {
                id: zone_key(1),
                polygon: rect_polygon(0.1, 0.1, 0.9, 0.9),
            };
            let mut motion = MotionDetector::new(MotionParams::default()).unwrap();
            let mut left =
                LeftObjectDetector::new(LeftObjectParams::default(), vec![zone], empty_mask())
                    .unwrap();
            let mut grid = [80.0_f32; CELLS];
            motion.update_means(0, &grid).unwrap();
            left.step(0, motion.means(), &motion.foreground(), &[])
                .unwrap();
            for s in 1..=30 {
                let v = 80.0 - (s as f32) * (40.0 / 30.0);
                paint_box(&mut grid, 20, 15, 4, 4, v);
                motion.update_means(s * SEC, &grid).unwrap();
                let ev = left
                    .step(s * SEC, motion.means(), &motion.foreground(), &[])
                    .unwrap();
                assert!(
                    ev.is_empty(),
                    "local shadow ramp fired during ramp at t={s}s"
                );
            }
            for s in 31..=75 {
                motion.update_means(s * SEC, &grid).unwrap();
                let ev = left
                    .step(s * SEC, motion.means(), &motion.foreground(), &[])
                    .unwrap();
                assert!(
                    ev.is_empty(),
                    "local shadow ramp fired after settling at t={s}s"
                );
            }
        }

        // 2. Sudden local 40-luma shadow over 16 of 100 cells with no activity -> nothing on drop or lift.
        {
            let zone = WatchedZone {
                id: zone_key(2),
                polygon: rect_polygon(0.1, 0.1, 0.225, 0.3223), // ~10x10 = 100 cells
            };
            let mut motion = MotionDetector::new(MotionParams::default()).unwrap();
            let mut left =
                LeftObjectDetector::new(LeftObjectParams::default(), vec![zone], empty_mask())
                    .unwrap();
            let mut grid = [80.0_f32; CELLS];
            for s in 0..=5 {
                motion.update_means(s * SEC, &grid).unwrap();
                assert!(
                    left.step(s * SEC, motion.means(), &motion.foreground(), &[])
                        .unwrap()
                        .is_empty()
                );
            }
            // Sudden 40-luma drop on 4x4 = 16 cells with NO prior activity.
            paint_box(&mut grid, 10, 6, 4, 4, 40.0);
            for s in 6..=45 {
                motion.update_means(s * SEC, &grid).unwrap();
                let ev = left
                    .step(s * SEC, motion.means(), &motion.foreground(), &[])
                    .unwrap();
                assert!(
                    ev.is_empty(),
                    "sudden shadow with no activity fired at t={s}s"
                );
            }
            // Shadow lifts back to 80.0.
            paint_box(&mut grid, 10, 6, 4, 4, 80.0);
            for s in 46..=85 {
                motion.update_means(s * SEC, &grid).unwrap();
                let ev = left
                    .step(s * SEC, motion.means(), &motion.foreground(), &[])
                    .unwrap();
                assert!(ev.is_empty(), "lifting shadow fired at t={s}s");
            }
        }

        // 3. Parcel placed with activity covering 50 of 100 cells in a tight zone -> left_object, not a reset.
        {
            let zone = WatchedZone {
                id: zone_key(3),
                polygon: rect_polygon(0.1, 0.1, 0.225, 0.3223), // ~10x10 = 100 cells
            };
            let mut left =
                LeftObjectDetector::new(LeftObjectParams::default(), vec![zone], empty_mask())
                    .unwrap();
            let mut grid = [80.0_f32; CELLS];
            left.step(0, &grid, &empty_mask(), &[]).unwrap();
            left.step(5 * SEC, &grid, &fg_box(8, 5, 10, 6), &[])
                .unwrap();
            paint_box(&mut grid, 8, 5, 10, 5, 180.0);
            let mut events = Vec::new();
            for s in 6..=40 {
                events.extend(left.step(s * SEC, &grid, &empty_mask(), &[]).unwrap());
            }
            assert_eq!(
                left.stats()[0].1.lighting_resets,
                0,
                "tight-zone parcel must not trigger lighting reset"
            );
            assert_eq!(events.len(), 1, "tight-zone parcel must fire left_object");
            assert_eq!(events[0].kind, LeftObjectKind::LeftObject);
        }

        // 4. Uniform lighting step -> reset, 0 events.
        {
            let zone = WatchedZone {
                id: zone_key(4),
                polygon: rect_polygon(0.1, 0.1, 0.9, 0.9),
            };
            let mut left =
                LeftObjectDetector::new(LeftObjectParams::default(), vec![zone], empty_mask())
                    .unwrap();
            let mut grid = [80.0_f32; CELLS];
            left.step(0, &grid, &empty_mask(), &[]).unwrap();
            grid.fill(140.0);
            for s in 1..=40 {
                assert!(
                    left.step(s * SEC, &grid, &empty_mask(), &[])
                        .unwrap()
                        .is_empty()
                );
            }
            assert_eq!(left.stats()[0].1.lighting_resets, 1);
        }

        // 5. Cloud ramp (-30 luma over 5s across whole picture) -> nothing raised.
        {
            let zone = WatchedZone {
                id: zone_key(5),
                polygon: rect_polygon(0.1, 0.1, 0.9, 0.9),
            };
            let mut left =
                LeftObjectDetector::new(LeftObjectParams::default(), vec![zone], empty_mask())
                    .unwrap();
            let mut grid = [120.0_f32; CELLS];
            left.step(0, &grid, &empty_mask(), &[]).unwrap();
            for s in 1..=45 {
                let v = if s <= 5 { 120.0 - 6.0 * s as f32 } else { 90.0 };
                grid.fill(v);
                assert!(
                    left.step(s * SEC, &grid, &empty_mask(), &[])
                        .unwrap()
                        .is_empty()
                );
            }
        }
    }

    #[test]
    fn uneven_ir_marks_uncertain_and_raises_object_removed_while_certain_replacement_ends_silently()
    {
        let zone = WatchedZone {
            id: zone_key(1),
            polygon: rect_polygon(0.1, 0.1, 0.9, 0.9),
        };
        let mut left =
            LeftObjectDetector::new(LeftObjectParams::default(), vec![zone], empty_mask()).unwrap();
        let mut grid = [80.0_f32; CELLS];
        left.step(0, &grid, &empty_mask(), &[]).unwrap();
        left.step(5 * SEC, &grid, &fg_box(15, 11, 6, 6), &[])
            .unwrap();
        // Parcel A at (16..20, 12..16).
        paint_box(&mut grid, 16, 12, 4, 4, 180.0);
        let mut ev_a = Vec::new();
        for s in 6..=40 {
            ev_a.extend(left.step(s * SEC, &grid, &empty_mask(), &[]).unwrap());
        }
        assert_eq!(ev_a.len(), 1);

        // Uneven IR switch: whole picture shifts bright (+40 overall), and around parcel A's ring
        // the left half jumps +60 while the right half jumps +5 (IQR > 18 -> uncertain!),
        // while parcel A itself stays bright (220).
        for r in 0..H {
            for c in 0..W {
                let shift = if c < 18 { 60.0 } else { 30.0 };
                grid[r * W + c] = (grid[r * W + c] + shift).min(255.0);
            }
        }
        for r in 10..18 {
            for c in 18..22 {
                if !(12..16).contains(&r) || !(16..20).contains(&c) {
                    grid[r * W + c] = 85.0;
                }
            }
        }
        paint_box(&mut grid, 16, 12, 4, 4, 220.0);
        for s in 41..=50 {
            assert!(
                left.step(s * SEC, &grid, &empty_mask(), &[])
                    .unwrap()
                    .is_empty()
            );
        }
        assert!(left.stats()[0].1.lighting_resets >= 1);

        // Now parcel A is picked up with activity, revealing floor at 85.
        left.step(51 * SEC, &grid, &fg_box(15, 11, 6, 6), &[])
            .unwrap();
        paint_box(&mut grid, 16, 12, 4, 4, 85.0);
        let mut removed = Vec::new();
        for s in 52..=86 {
            removed.extend(left.step(s * SEC, &grid, &empty_mask(), &[]).unwrap());
        }
        assert_eq!(
            removed.len(),
            1,
            "uncertain uneven IR pickup must raise object_removed"
        );
        assert_eq!(removed[0].kind, LeftObjectKind::ObjectRemoved);
    }

    #[test]
    fn remembered_object_survives_24_hours_and_restart_and_evicts_oldest_past_16() {
        let zone = WatchedZone {
            id: zone_key(1),
            polygon: rect_polygon(0.05, 0.05, 0.95, 0.95),
        };
        let mut left = LeftObjectDetector::new(
            LeftObjectParams::default(),
            vec![zone.clone()],
            empty_mask(),
        )
        .unwrap();
        let mut grid = [80.0_f32; CELLS];
        left.step(0, &grid, &empty_mask(), &[]).unwrap();
        left.step(5 * SEC, &grid, &fg_box(15, 11, 6, 6), &[])
            .unwrap();
        paint_box(&mut grid, 16, 12, 4, 4, 180.0);
        let mut created_at = None;
        for s in 6..=40 {
            for ev in left.step(s * SEC, &grid, &empty_mask(), &[]).unwrap() {
                assert_eq!(ev.kind, LeftObjectKind::LeftObject);
                created_at = Some(ev.at_us);
            }
        }
        let created_at = created_at.expect("left_object should fire");
        assert!(left.take_state_dirty());

        // Export state, restore into a brand new detector (simulating server restart), and jump past 24 hours.
        let saved = left.export_states();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].present.len(), 1);

        let mut restored = LeftObjectDetector::new(
            LeftObjectParams::default(),
            vec![zone.clone()],
            empty_mask(),
        )
        .unwrap();
        assert!(restored.restore_state(&saved[0]));

        let after_25h = created_at + 25 * HOUR;
        // First picture after restore under same lighting -> no reset, no event.
        assert!(
            restored
                .step(after_25h, &grid, &empty_mask(), &[])
                .unwrap()
                .is_empty()
        );
        assert_eq!(restored.stats()[0].1.lighting_resets, 0);

        // Pick up the parcel after 25h -> must raise ONLY object_removed and NO left_object for the revealed floor!
        restored
            .step(after_25h + SEC, &grid, &fg_box(15, 11, 6, 6), &[])
            .unwrap();
        paint_box(&mut grid, 16, 12, 4, 4, 80.0);
        let mut seq = Vec::new();
        for s in 2..=80 {
            seq.extend(
                restored
                    .step(after_25h + s * SEC, &grid, &empty_mask(), &[])
                    .unwrap(),
            );
        }
        assert_eq!(
            seq.len(),
            1,
            "complete sequence after restart+25h must be only object_removed, got {seq:?}"
        );
        assert_eq!(seq[0].kind, LeftObjectKind::ObjectRemoved);

        // Max 16 remembered objects per zone: placing 17 distinct 3x3 boxes evicts the oldest and counts `evicted == 1`.
        let mut cap_det =
            LeftObjectDetector::new(LeftObjectParams::default(), vec![zone], empty_mask()).unwrap();
        let mut g = [80.0_f32; CELLS];
        cap_det.step(0, &g, &empty_mask(), &[]).unwrap();
        let mut t = SEC;
        for idx in 0..17usize {
            let col = 6 + (idx % 6) * 10;
            let row = 4 + (idx / 6) * 10;
            cap_det
                .step(t, &g, &fg_box(col - 1, row - 1, 5, 5), &[])
                .unwrap();
            t += SEC;
            paint_box(&mut g, col, row, 3, 3, 180.0);
            for _ in 0..32 {
                cap_det.step(t, &g, &empty_mask(), &[]).unwrap();
                t += SEC;
            }
        }
        assert_eq!(cap_det.stats()[0].1.left_object, 17);
        assert_eq!(cap_det.stats()[0].1.evicted, 1);
        assert_eq!(
            cap_det.export_states()[0].present.len(),
            MAX_PRESENT_PER_ZONE
        );
    }

    #[test]
    fn mask_edit_ends_covered_remembered_object_and_drops_covered_pending_cells() {
        let zone = WatchedZone {
            id: zone_key(1),
            polygon: rect_polygon(0.1, 0.1, 0.9, 0.9),
        };
        let mut left =
            LeftObjectDetector::new(LeftObjectParams::default(), vec![zone], empty_mask()).unwrap();
        let mut grid = [80.0_f32; CELLS];
        left.step(0, &grid, &empty_mask(), &[]).unwrap();
        left.step(5 * SEC, &grid, &fg_box(15, 11, 6, 6), &[])
            .unwrap();
        paint_box(&mut grid, 16, 12, 4, 4, 180.0);
        let mut ev = Vec::new();
        for s in 6..=40 {
            ev.extend(left.step(s * SEC, &grid, &empty_mask(), &[]).unwrap());
        }
        assert_eq!(ev.len(), 1);

        // Start a second pending blob at cols 40..46, rows 20..24 (6x4 = 24 cells).
        left.step(41 * SEC, &grid, &fg_box(39, 19, 8, 6), &[])
            .unwrap();
        paint_box(&mut grid, 40, 20, 6, 4, 180.0);
        for s in 42..=55 {
            assert!(
                left.step(s * SEC, &grid, &empty_mask(), &[])
                    .unwrap()
                    .is_empty()
            );
        }

        // Add a motion mask covering the remembered parcel (16..20, 12..16) AND the left 2 cols of pending (40..42, 20..24).
        let mut mask = fg_box(16, 12, 4, 4);
        for r in 20..24 {
            for c in 40..42 {
                mask.set(c, r, true);
            }
        }
        left.set_mask(mask).unwrap();
        assert!(left.take_state_dirty());

        // Remove the first parcel with activity -> must NOT emit object_removed because it was ended by the mask!
        // Meanwhile the unmasked 4x4 portion of the second pending blob (cols 42..46) completes with bounds excluding masked cols 40..42!
        left.step(56 * SEC, &grid, &fg_box(15, 11, 6, 6), &[])
            .unwrap();
        paint_box(&mut grid, 16, 12, 4, 4, 80.0);
        let mut out = Vec::new();
        for s in 57..=95 {
            out.extend(left.step(s * SEC, &grid, &empty_mask(), &[]).unwrap());
        }
        assert_eq!(
            out.len(),
            1,
            "only unmasked second parcel should fire, got {out:?}"
        );
        assert_eq!(out[0].kind, LeftObjectKind::LeftObject);
        assert!(
            (out[0].region.x - 42.0 / 80.0).abs() < 1e-4,
            "reported bounds must exclude masked cols 40..42: {:?}",
            out[0].region
        );
    }

    #[test]
    fn track_box_margin_suppresses_ring_delays_adjacent_parcel_and_allows_parcel_two_cells_away() {
        // 1. 4x4 tight track box centred over a 6x6 changed patch -> 20-cell ring gives nothing while track lives.
        {
            let zone = WatchedZone {
                id: zone_key(1),
                polygon: rect_polygon(0.1, 0.1, 0.9, 0.9),
            };
            let mut left =
                LeftObjectDetector::new(LeftObjectParams::default(), vec![zone], empty_mask())
                    .unwrap();
            let mut grid = [80.0_f32; CELLS];
            left.step(0, &grid, &empty_mask(), &[]).unwrap();
            left.step(5 * SEC, &grid, &fg_box(19, 14, 8, 8), &[])
                .unwrap();
            paint_box(&mut grid, 20, 15, 6, 6, 180.0);
            let tight_box = Rect::new(21.0 / 80.0, 16.0 / 45.0, 4.0 / 80.0, 4.0 / 45.0).unwrap();
            for s in 6..=45 {
                let ev = left
                    .step(s * SEC, &grid, &empty_mask(), &[tight_box])
                    .unwrap();
                assert!(ev.is_empty(), "ring around tight track box fired at t={s}s");
            }
        }

        // 2. Parcel next to standing person fires 30s after person's track ends, with start at appearance.
        {
            let zone = WatchedZone {
                id: zone_key(2),
                polygon: rect_polygon(0.1, 0.1, 0.9, 0.9),
            };
            let mut left =
                LeftObjectDetector::new(LeftObjectParams::default(), vec![zone], empty_mask())
                    .unwrap();
            let mut grid = [80.0_f32; CELLS];
            left.step(0, &grid, &empty_mask(), &[]).unwrap();
            let person_box = Rect::new(16.0 / 80.0, 15.0 / 45.0, 4.0 / 80.0, 4.0 / 45.0).unwrap();
            left.step(5 * SEC, &grid, &empty_mask(), &[person_box])
                .unwrap();
            // Parcel at cols 20..24 touches person's 1-cell margin (col 20).
            paint_box(&mut grid, 20, 15, 4, 4, 180.0);
            for s in 6..=19 {
                let ev = left
                    .step(s * SEC, &grid, &empty_mask(), &[person_box])
                    .unwrap();
                assert!(
                    ev.is_empty(),
                    "parcel next to live person fired early at t={s}s"
                );
            }
            // Person leaves at t = 20s -> parcel becomes eligible at t = 20s and fires at t = 50s!
            let mut fired = Vec::new();
            for s in 20..=55 {
                fired.extend(left.step(s * SEC, &grid, &empty_mask(), &[]).unwrap());
            }
            assert_eq!(fired.len(), 1);
            assert_eq!(fired[0].appeared_us, 6 * SEC);
            assert_eq!(fired[0].at_us, 50 * SEC);
        }

        // 3. Parcel 2 cells away from parked car fires normally at 30s.
        {
            let zone = WatchedZone {
                id: zone_key(3),
                polygon: rect_polygon(0.1, 0.1, 0.9, 0.9),
            };
            let mut left =
                LeftObjectDetector::new(LeftObjectParams::default(), vec![zone], empty_mask())
                    .unwrap();
            let mut grid = [80.0_f32; CELLS];
            let car_box = Rect::new(10.0 / 80.0, 15.0 / 45.0, 8.0 / 80.0, 4.0 / 45.0).unwrap();
            left.step(0, &grid, &empty_mask(), &[car_box]).unwrap();
            left.step(5 * SEC, &grid, &fg_box(19, 14, 6, 6), &[car_box])
                .unwrap();
            // Car covers cols 10..18 (cells 10..=17), 1-cell margin covers 9..=18.
            // Parcel starts at col 20 (2 empty cells away from car) -> fires at t = 36s!
            paint_box(&mut grid, 20, 15, 4, 4, 180.0);
            let mut fired = Vec::new();
            for s in 6..=40 {
                fired.extend(
                    left.step(s * SEC, &grid, &empty_mask(), &[car_box])
                        .unwrap(),
                );
            }
            assert_eq!(fired.len(), 1);
            assert_eq!(fired[0].at_us, 36 * SEC);
        }
    }

    #[test]
    fn with_person_survives_400s_hold_with_65_later_sightings_and_late_detector_result() {
        let zone = WatchedZone {
            id: zone_key(1),
            polygon: rect_polygon(0.1, 0.1, 0.9, 0.9),
        };
        let params = LeftObjectParams {
            hold_us: 400 * SEC,
            ..Default::default()
        };
        let mut left = LeftObjectDetector::new(params, vec![zone.clone()], empty_mask()).unwrap();
        let mut grid = [80.0_f32; CELLS];
        left.step(0, &grid, &empty_mask(), &[]).unwrap();
        // Qualifying person sighting right before parcel appears at t = 10s.
        left.note_person(9 * SEC, Point { x: 0.5, y: 0.5 });
        left.step(9 * SEC, &grid, &fg_box(19, 14, 6, 6), &[])
            .unwrap();
        paint_box(&mut grid, 20, 15, 4, 4, 180.0);

        let mut fired = Vec::new();
        for s in 10..=415 {
            let t = s * SEC;
            // 65 separate person sightings at 6-second intervals during the 400s hold.
            if s >= 16 && (s - 16) % 6 == 0 && (s - 16) / 6 < 65 {
                left.note_person(t, Point { x: 0.7, y: 0.7 });
            }
            fired.extend(left.step(t, &grid, &empty_mask(), &[]).unwrap());
        }
        assert_eq!(fired.len(), 1);
        assert!(
            fired[0].with_person,
            "65 later sightings must not evict the qualifying span before a 400s hold completes"
        );

        // Also test a late detector sighting dated before onset arriving mid-hold.
        let mut late_det =
            LeftObjectDetector::new(LeftObjectParams::default(), vec![zone], empty_mask()).unwrap();
        let mut g2 = [80.0_f32; CELLS];
        late_det.step(0, &g2, &empty_mask(), &[]).unwrap();
        late_det
            .step(9 * SEC, &g2, &fg_box(19, 14, 6, 6), &[])
            .unwrap();
        paint_box(&mut g2, 20, 15, 4, 4, 180.0);
        let mut ev_late = Vec::new();
        for s in 10..=42 {
            if s == 25 {
                // Late detector result dated t = 5s (before onset at t = 10s).
                late_det.note_person(5 * SEC, Point { x: 0.5, y: 0.5 });
            }
            ev_late.extend(late_det.step(s * SEC, &g2, &empty_mask(), &[]).unwrap());
        }
        assert_eq!(ev_late.len(), 1);
        assert!(
            ev_late[0].with_person,
            "late detector sighting dated before onset must still count"
        );
    }

    #[test]
    fn tiny_blob_below_min_area_and_flickering_blob_raise_nothing() {
        let zone = WatchedZone {
            id: zone_key(1),
            polygon: rect_polygon(0.1, 0.1, 0.9, 0.9),
        };
        let mut motion = MotionDetector::new(MotionParams::default()).unwrap();
        let mut left =
            LeftObjectDetector::new(LeftObjectParams::default(), vec![zone], empty_mask()).unwrap();

        let mut grid = [80.0_f32; CELLS];
        motion.update_means(0, &grid).unwrap();
        let mut act = fg_box(15, 11, 4, 4);
        for r in 19..25 {
            for c in 39..45 {
                act.set(c, r, true);
            }
        }
        left.step(0, motion.means(), &act, &[]).unwrap();

        // 2x2 cells = 4/3600 = 0.11% < 0.2% min_area.
        paint_box(&mut grid, 16, 12, 2, 2, 200.0);
        // 4x4 cells flickering between 140 and 220 every second (not steady).
        for s in 1..=45 {
            let t = s * SEC;
            paint_box(
                &mut grid,
                40,
                20,
                4,
                4,
                if s % 2 == 0 { 140.0 } else { 220.0 },
            );
            motion.update_means(t, &grid).unwrap();
            let ev = left
                .step(t, motion.means(), &motion.foreground(), &[])
                .unwrap();
            assert!(ev.is_empty(), "tiny or flickering blob fired at t={s}s");
        }
    }

    #[test]
    fn params_validation_rejects_invalid_values() {
        let valid = LeftObjectParams::default();
        assert!(valid.validate().is_ok());

        let mut bad = valid;
        bad.hold_us = 0;
        assert_eq!(bad.validate(), Err(MotionError::BadParams));

        let mut bad = valid;
        bad.threshold = 0.0;
        assert_eq!(bad.validate(), Err(MotionError::BadParams));

        let mut bad = valid;
        bad.min_area = 0.0;
        assert_eq!(bad.validate(), Err(MotionError::BadParams));

        let mut bad = valid;
        bad.lighting_zone_fraction = 1.5;
        assert_eq!(bad.validate(), Err(MotionError::BadParams));

        let mut bad = valid;
        bad.lighting_luma_delta = f32::NAN;
        assert_eq!(bad.validate(), Err(MotionError::BadParams));
    }

    /// Helper: advances the real MotionDetector and LeftObjectDetector with no injected foreground.
    fn real_step(
        motion: &mut MotionDetector,
        left: &mut LeftObjectDetector,
        at_us: Us,
        grid: &[f32; CELLS],
        tracks: &[Rect],
    ) -> Vec<LeftObjectEvent> {
        motion.update_means(at_us, grid).unwrap();
        left.step(at_us, motion.means(), &motion.foreground(), tracks)
            .unwrap()
    }

    #[test]
    fn ir_drift_then_parcel_fires_once() {
        let mut motion = MotionDetector::new(MotionParams::default()).unwrap();
        let zone = WatchedZone {
            id: zone_key(101),
            polygon: rect_polygon(0.1, 0.1, 0.9, 0.9),
        };
        let mut left = LeftObjectDetector::new(
            LeftObjectParams::default(),
            vec![zone],
            CellMask::empty(80, 45),
        )
        .unwrap();

        let mut grid = [80.0_f32; CELLS];
        // Prime steady floor at 80 for 3 s.
        for s in 0..=3 {
            assert!(real_step(&mut motion, &mut left, s * SEC, &grid, &[]).is_empty());
        }
        // IR warms the floor slowly from 80 to 88 over 12 s (t = 4..=15s).
        for s in 4..=15 {
            let v = 80.0 + 8.0 * ((s - 3) as f32 / 12.0);
            grid.fill(v);
            assert!(real_step(&mut motion, &mut left, s * SEC, &grid, &[]).is_empty());
        }
        // Hold at 88 for another 12 s so reference is well behind 88 (past any old 4.5-luma gate).
        for s in 16..=27 {
            grid.fill(88.0);
            assert!(real_step(&mut motion, &mut left, s * SEC, &grid, &[]).is_empty());
        }

        // At t = 28s, a 4x4 parcel at 110 appears with a person track beside it (2 cells away, leaves at t = 29s).
        let person = Rect::new(35.0 / 80.0, 20.0 / 45.0, 3.0 / 80.0, 6.0 / 45.0).unwrap();
        paint_box(&mut grid, 30, 20, 4, 4, 110.0);
        let mut events = Vec::new();
        for s in 28..=70 {
            let tracks: &[Rect] = if s == 28 { &[person] } else { &[] };
            events.extend(real_step(&mut motion, &mut left, s * SEC, &grid, tracks));
        }
        assert_eq!(
            events.len(),
            1,
            "parcel at 110 after IR floor drift 80->88 must fire once: {events:?}"
        );
        assert_eq!(events[0].kind, LeftObjectKind::LeftObject);
        assert!(left.stats()[0].1.qualified_by_track >= 1);
    }

    #[test]
    fn lost_track_parcel_with_ring_foreground_on_onset_fires() {
        let mut motion = MotionDetector::new(MotionParams::default()).unwrap();
        // Broad zone covering cols 20..60, rows 10..35.
        let zone = WatchedZone {
            id: zone_key(102),
            polygon: rect_polygon(20.0 / 80.0, 10.0 / 45.0, 60.0 / 80.0, 35.0 / 45.0),
        };
        let mut left = LeftObjectDetector::new(
            LeftObjectParams::default(),
            vec![zone],
            CellMask::empty(80, 45),
        )
        .unwrap();

        let mut grid = [80.0_f32; CELLS];
        for s in 0..=4 {
            assert!(real_step(&mut motion, &mut left, s * SEC, &grid, &[]).is_empty());
        }

        // Track was seen outside the zone and > 2 cells away at t = 5s, then lost.
        let far_track = Rect::new(5.0 / 80.0, 20.0 / 45.0, 4.0 / 80.0, 6.0 / 45.0).unwrap();
        assert!(real_step(&mut motion, &mut left, 5 * SEC, &grid, &[far_track]).is_empty());

        // On onset picture (t = 6s), a 4x4 parcel appears at cols 30..34, rows 20..24 AND
        // transient motion (4 cells at col 28, rows 20..24 — in the parcel's 2-cell ring without
        // touching the parcel itself) produces real motion foreground on the ring ON the onset
        // picture itself (disappearing at t = 7s).
        let mut events = Vec::new();
        for s in 6..=45 {
            grid.fill(80.0);
            paint_box(&mut grid, 30, 20, 4, 4, 190.0);
            if s == 6 {
                paint_box(&mut grid, 28, 20, 1, 4, 170.0);
            }
            events.extend(real_step(&mut motion, &mut left, s * SEC, &grid, &[]));
        }
        let stats = left.stats()[0].1;
        assert_eq!(
            events.len(),
            1,
            "parcel with real ring foreground on onset picture (lost far track) must fire: {events:?}, stats={stats:?}"
        );
        assert_eq!(events[0].kind, LeftObjectKind::LeftObject);
        assert_eq!(stats.qualified_by_track, 0);
        assert!(stats.qualified_by_motion >= 1);
    }

    #[test]
    fn tight_zone_50_cell_parcel_with_track_fires_without_reset() {
        let mut motion = MotionDetector::new(MotionParams::default()).unwrap();
        // Tight 10x10 = 100-cell zone: cols 30..40, rows 15..25.
        let zone = WatchedZone {
            id: zone_key(103),
            polygon: rect_polygon(30.0 / 80.0, 15.0 / 45.0, 40.0 / 80.0, 25.0 / 45.0),
        };
        let mut left = LeftObjectDetector::new(
            LeftObjectParams::default(),
            vec![zone],
            CellMask::empty(80, 45),
        )
        .unwrap();

        let mut grid = [80.0_f32; CELLS];
        for s in 0..=4 {
            assert!(real_step(&mut motion, &mut left, s * SEC, &grid, &[]).is_empty());
        }

        // Track box beside the zone (cols 27..29, rows 15..25) on onset picture t = 5s; leaves at t = 6s.
        let beside = Rect::new(27.0 / 80.0, 15.0 / 45.0, 2.0 / 80.0, 10.0 / 45.0).unwrap();
        // 50-cell parcel (5x10) inside the 100-cell tight zone: cols 30..35, rows 15..25.
        paint_box(&mut grid, 30, 15, 5, 10, 190.0);
        let mut events = Vec::new();
        for s in 5..=45 {
            let tracks: &[Rect] = if s == 5 { &[beside] } else { &[] };
            events.extend(real_step(&mut motion, &mut left, s * SEC, &grid, tracks));
        }
        let stats = left.stats()[0].1;
        assert_eq!(
            events.len(),
            1,
            "50-cell parcel in 100-cell tight zone with track beside it must fire: {events:?}, stats={stats:?}"
        );
        assert_eq!(
            stats.lighting_resets, 0,
            "tight-zone parcel must not reset lighting"
        );
    }

    #[test]
    fn shadow_with_one_ring_motion_cell_does_not_fire() {
        let mut motion = MotionDetector::new(MotionParams::default()).unwrap();
        let zone = WatchedZone {
            id: zone_key(104),
            polygon: rect_polygon(0.1, 0.1, 0.9, 0.9),
        };
        let mut left = LeftObjectDetector::new(
            LeftObjectParams::default(),
            vec![zone],
            CellMask::empty(80, 45),
        )
        .unwrap();

        let mut grid = [80.0_f32; CELLS];
        for s in 0..=4 {
            assert!(real_step(&mut motion, &mut left, s * SEC, &grid, &[]).is_empty());
        }

        // At t = 5s, ONE single cell in the shadow's 2-cell ring flashes (producing at most 1 fg cell).
        grid[20 * W + 29] = 180.0;
        assert!(real_step(&mut motion, &mut left, 5 * SEC, &grid, &[]).is_empty());
        grid[20 * W + 29] = 80.0;

        // At t = 6s, a 16-cell (4x4) shadow appears at cols 30..34, rows 20..24 with no track.
        paint_box(&mut grid, 30, 20, 4, 4, 40.0);
        let mut events = Vec::new();
        for s in 6..=45 {
            events.extend(real_step(&mut motion, &mut left, s * SEC, &grid, &[]));
        }
        assert!(
            events.is_empty(),
            "16-cell shadow with only 1 motion cell in its ring must not fire: {events:?}"
        );
    }

    #[test]
    fn porch_light_lifting_tight_zone_and_surroundings_rejected_by_ring_lighting() {
        let mut motion = MotionDetector::new(MotionParams::default()).unwrap();
        // Tight 10x10 = 100-cell zone: cols 30..40, rows 15..25.
        let zone = WatchedZone {
            id: zone_key(105),
            polygon: rect_polygon(30.0 / 80.0, 15.0 / 45.0, 40.0 / 80.0, 25.0 / 45.0),
        };
        let mut left = LeftObjectDetector::new(
            LeftObjectParams::default(),
            vec![zone],
            CellMask::empty(80, 45),
        )
        .unwrap();

        let mut grid = [80.0_f32; CELLS];
        for s in 0..=4 {
            assert!(real_step(&mut motion, &mut left, s * SEC, &grid, &[]).is_empty());
        }

        // Porch light lifts a 20x20 patch (cols 25..45, rows 10..30: 400 cells, pic mean delta = 5.5 < 15)
        // by +50 luma, covering the entire tight zone AND the surrounding area.
        paint_box(&mut grid, 25, 10, 20, 20, 130.0);
        let mut events = Vec::new();
        for s in 5..=45 {
            events.extend(real_step(&mut motion, &mut left, s * SEC, &grid, &[]));
        }
        let stats = left.stats()[0].1;
        assert!(
            events.is_empty(),
            "porch light lifting tight zone and surroundings must not fire: {events:?}"
        );
        assert!(
            stats.rejected_ring_lighting >= 1,
            "porch light must be rejected by ring lighting: {stats:?}"
        );
    }

    #[test]
    fn headlight_patch_80_95_120_with_sweep_foreground() {
        let mut motion = MotionDetector::new(MotionParams::default()).unwrap();
        let zone = WatchedZone {
            id: zone_key(107),
            polygon: rect_polygon(0.1, 0.1, 0.9, 0.9),
        };
        let mut left = LeftObjectDetector::new(
            LeftObjectParams::default(),
            vec![zone],
            CellMask::empty(80, 45),
        )
        .unwrap();

        let mut grid = [80.0_f32; CELLS];
        for s in 0..=4 {
            assert!(real_step(&mut motion, &mut left, s * SEC, &grid, &[]).is_empty());
        }

        // t = 5s: headlight sweeps across adjacent ring cells (cols 28..30, rows 20..24 = 8 ring cells)
        // while the 4x4 patch (cols 30..34, rows 20..24) steps 80 -> 95 (within 18 luma threshold).
        grid.fill(80.0);
        paint_box(&mut grid, 28, 20, 2, 4, 130.0);
        paint_box(&mut grid, 30, 20, 4, 4, 95.0);
        assert!(real_step(&mut motion, &mut left, 5 * SEC, &grid, &[]).is_empty());

        // t = 6..45s: sweep leaves the ring (back to 80) while the 4x4 patch steps 95 -> 120 and stays.
        // Because >= 3 ring cells had motion foreground at t = 5s and the ring returned to 80 at t = 6s,
        // the motion-only evidence path qualifies this headlight patch (counted in `qualified_by_motion`).
        grid.fill(80.0);
        paint_box(&mut grid, 30, 20, 4, 4, 120.0);
        let mut events = Vec::new();
        for s in 6..=45 {
            events.extend(real_step(&mut motion, &mut left, s * SEC, &grid, &[]));
        }
        let stats = left.stats()[0].1;
        assert_eq!(
            events.len(),
            1,
            "headlight patch with >= 3 ring sweep foreground cells qualifies via motion-only evidence: {events:?}, stats={stats:?}"
        );
        assert_eq!(stats.qualified_by_track, 0);
        assert!(stats.qualified_by_motion >= 1);
    }

    #[test]
    fn parcel_placed_on_disqualified_shadow_fires() {
        let mut motion = MotionDetector::new(MotionParams::default()).unwrap();
        let zone = WatchedZone {
            id: zone_key(106),
            polygon: rect_polygon(0.1, 0.1, 0.9, 0.9),
        };
        let mut left = LeftObjectDetector::new(
            LeftObjectParams::default(),
            vec![zone],
            CellMask::empty(80, 45),
        )
        .unwrap();

        let mut grid = [80.0_f32; CELLS];
        for s in 0..=4 {
            assert!(real_step(&mut motion, &mut left, s * SEC, &grid, &[]).is_empty());
        }

        // Quiet 4x4 shadow drops from 80 to 40 with no activity -> disqualified.
        paint_box(&mut grid, 30, 20, 4, 4, 40.0);
        for s in 5..=40 {
            assert!(
                real_step(&mut motion, &mut left, s * SEC, &grid, &[]).is_empty(),
                "quiet shadow must not fire at t={s}s"
            );
        }

        // At t = 41s, a parcel at luma 160 is placed directly on top of the disqualified shadow
        // with a person track beside it.
        let person = Rect::new(35.0 / 80.0, 20.0 / 45.0, 3.0 / 80.0, 6.0 / 45.0).unwrap();
        paint_box(&mut grid, 30, 20, 4, 4, 160.0);
        let mut events = Vec::new();
        for s in 41..=85 {
            let tracks: &[Rect] = if s == 41 { &[person] } else { &[] };
            events.extend(real_step(&mut motion, &mut left, s * SEC, &grid, tracks));
        }
        assert_eq!(
            events.len(),
            1,
            "parcel placed on top of a disqualified shadow must fire: {events:?}"
        );
        assert_eq!(events[0].kind, LeftObjectKind::LeftObject);
    }

    #[test]
    fn partial_mask_shrinks_remembered_object_and_pickup_emits_object_removed() {
        let mut motion = MotionDetector::new(MotionParams::default()).unwrap();
        let zone = WatchedZone {
            id: zone_key(201),
            polygon: rect_polygon(0.1, 0.1, 0.9, 0.9),
        };
        let mut left = LeftObjectDetector::new(
            LeftObjectParams::default(),
            vec![zone.clone()],
            CellMask::empty(80, 45),
        )
        .unwrap();

        let mut grid = [80.0_f32; CELLS];
        for s in 0..=4 {
            assert!(real_step(&mut motion, &mut left, s * SEC, &grid, &[]).is_empty());
        }

        // Report a 4x4 parcel at cols 30..34, rows 20..24 with a person beside it at t = 5s.
        let person = Rect::new(35.0 / 80.0, 20.0 / 45.0, 3.0 / 80.0, 6.0 / 45.0).unwrap();
        paint_box(&mut grid, 30, 20, 4, 4, 190.0);
        let mut arrived = Vec::new();
        for s in 5..=40 {
            let tracks: &[Rect] = if s == 5 { &[person] } else { &[] };
            arrived.extend(real_step(&mut motion, &mut left, s * SEC, &grid, tracks));
        }
        assert_eq!(arrived.len(), 1);
        assert_eq!(arrived[0].kind, LeftObjectKind::LeftObject);

        // Mask one column (col 30) of the 4x4 parcel, leaving 3x4 = 12 active cells.
        let mut mask = CellMask::empty(80, 45);
        for r in 20..24 {
            mask.set(30, r, true);
        }
        motion.set_mask(mask.clone()).unwrap();
        left.set_zones_and_mask(vec![zone], mask).unwrap();

        // Run a few pictures with the parcel still present.
        for s in 41..=45 {
            assert!(real_step(&mut motion, &mut left, s * SEC, &grid, &[]).is_empty());
        }

        // Pick up the parcel at t = 46s with a person beside it.
        grid.fill(80.0);
        let mut after = Vec::new();
        for s in 46..=90 {
            let tracks: &[Rect] = if s == 46 { &[person] } else { &[] };
            after.extend(real_step(&mut motion, &mut left, s * SEC, &grid, tracks));
        }
        let removed: Vec<_> = after
            .iter()
            .filter(|e| e.kind == LeftObjectKind::ObjectRemoved)
            .collect();
        let left_new: Vec<_> = after
            .iter()
            .filter(|e| e.kind == LeftObjectKind::LeftObject)
            .collect();
        assert_eq!(
            removed.len(),
            1,
            "picking up a partially masked parcel must emit one object_removed, got {after:?}"
        );
        assert!(
            left_new.is_empty(),
            "picking up a partially masked parcel must not emit a new left_object, got {after:?}"
        );
        assert!(
            (removed[0].region.w - 3.0 / 80.0).abs() < 1e-4,
            "shrunk parcel bounds must exclude masked column: {:?}",
            removed[0].region
        );
    }

    #[test]
    fn source_reset_across_lighting_shift_refreshes_and_detects_removal() {
        let mut motion = MotionDetector::new(MotionParams::default()).unwrap();
        let zone = WatchedZone {
            id: zone_key(41),
            polygon: rect_polygon(0.1, 0.1, 0.9, 0.9),
        };
        let mut left = LeftObjectDetector::new(
            LeftObjectParams::default(),
            vec![zone],
            CellMask::empty(80, 45),
        )
        .unwrap();

        let mut grid = [80.0_f32; CELLS];
        for s in 0..=4 {
            assert!(real_step(&mut motion, &mut left, s * SEC, &grid, &[]).is_empty());
        }

        // Remember a 4x4 parcel at luma 180 on a floor of 80 with a person beside it.
        let person = Rect::new(35.0 / 80.0, 20.0 / 45.0, 3.0 / 80.0, 6.0 / 45.0).unwrap();
        paint_box(&mut grid, 30, 20, 4, 4, 180.0);
        let mut arrived = Vec::new();
        for s in 5..=40 {
            let tracks: &[Rect] = if s == 5 { &[person] } else { &[] };
            arrived.extend(real_step(&mut motion, &mut left, s * SEC, &grid, tracks));
        }
        assert_eq!(arrived.len(), 1);
        assert_eq!(arrived[0].kind, LeftObjectKind::LeftObject);

        // Source reset (reconnect) while the whole picture brightens by +40 (floor 120, parcel 220).
        left.source_boundary();
        grid.fill(120.0);
        paint_box(&mut grid, 30, 20, 4, 4, 220.0);
        for s in 41..=48 {
            assert!(
                real_step(&mut motion, &mut left, s * SEC, &grid, &[]).is_empty(),
                "settling after source reset + lighting shift must not fire at t={s}s"
            );
        }

        // Pick the parcel up (floor revealed at 120) with a person beside it -> expect one object_removed.
        grid.fill(120.0);
        let mut after = Vec::new();
        for s in 49..=95 {
            let tracks: &[Rect] = if s == 49 { &[person] } else { &[] };
            after.extend(real_step(&mut motion, &mut left, s * SEC, &grid, tracks));
        }
        let removed: Vec<_> = after
            .iter()
            .filter(|e| e.kind == LeftObjectKind::ObjectRemoved)
            .collect();
        assert_eq!(
            removed.len(),
            1,
            "pickup after source reset + 40-luma brightening must emit one object_removed, got {after:?}"
        );
        assert_eq!(
            after.len(),
            1,
            "expected only object_removed, got {after:?}"
        );
    }

    #[test]
    fn shrinking_blob_edge_cell_returning_at_16s_counts_zero_half_hold() {
        let mut motion = MotionDetector::new(MotionParams::default()).unwrap();
        let zone = WatchedZone {
            id: zone_key(61),
            polygon: rect_polygon(0.1, 0.1, 0.9, 0.9),
        };
        let mut left = LeftObjectDetector::new(
            LeftObjectParams::default(),
            vec![zone],
            CellMask::empty(80, 45),
        )
        .unwrap();

        let mut grid = [80.0_f32; CELLS];
        for s in 0..=4 {
            assert!(real_step(&mut motion, &mut left, s * SEC, &grid, &[]).is_empty());
        }

        // 4x4 group placed at t = 5s with a person track beside it.
        let person = Rect::new(35.0 / 80.0, 20.0 / 45.0, 3.0 / 80.0, 6.0 / 45.0).unwrap();
        paint_box(&mut grid, 30, 20, 4, 4, 190.0);
        let mut events = Vec::new();
        for s in 5..=40 {
            if s == 21 {
                // 16 s into the hold (past half-hold 15 s), one edge cell returns to reference.
                grid[20 * W + 30] = 80.0;
            }
            let tracks: &[Rect] = if s == 5 { &[person] } else { &[] };
            events.extend(real_step(&mut motion, &mut left, s * SEC, &grid, tracks));
        }
        let stats = left.stats()[0].1;
        assert_eq!(
            events.len(),
            1,
            "remaining 15 cells must fire once at 30 s hold: {events:?}"
        );
        assert_eq!(
            stats.half_hold, 0,
            "edge cell returning to reference from a group that fires must count 0 half_hold: {stats:?}"
        );
    }
}
