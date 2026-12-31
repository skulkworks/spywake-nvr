//! The loops over every cell as they were before they were written to be quick (27 December 2026): the reduction of the
//! luma plane, the background model and the clutter filter. The tests run them beside the ones in use, which must give
//! the same to the last bit. Change them only together with what the detector is meant to give.

use super::*;
use crate::motion::{Luma, MotionError, MotionParams};
use sw_geom::CellMask;

pub(crate) fn reduce(luma: Luma<'_>, out: &mut [f32]) -> Result<(), MotionError> {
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
        for py in y0..y1 {
            let Some(row_start) = py.checked_mul(luma.stride) else {
                return Err(MotionError::BadGeometry);
            };
            let Some(row_end) = row_start.checked_add(luma.width) else {
                return Err(MotionError::BadGeometry);
            };
            let Some(row) = luma.data.get(row_start..row_end) else {
                return Err(MotionError::BadGeometry);
            };
            if luma.width == 640 {
                for (sum, cell) in sums.iter_mut().zip(row.as_chunks::<8>().0) {
                    let cell_sum: u64 = cell.iter().map(|&v| u64::from(v)).sum();
                    *sum = sum.saturating_add(cell_sum);
                }
            } else {
                for (sum, &(a, b)) in sums.iter_mut().zip(&ranges) {
                    if let Some(slice) = row.get(a..b) {
                        let cell_sum: u64 = slice.iter().map(|&v| u64::from(v)).sum();
                        *sum = sum.saturating_add(cell_sum);
                    }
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

/// The background model.
pub(crate) struct Model {
    pub(crate) background: Vec<f32>,
    pub(crate) variance: Vec<f32>,
    pub(crate) foreground: Vec<f32>,
    pub(crate) cells: CellMask,
    pub(crate) slight: CellMask,
    pub(crate) differences: Vec<f32>,
}

impl Model {
    pub(crate) fn new(means: &[f32], params: &MotionParams) -> Model {
        Model {
            background: means.to_vec(),
            variance: vec![(params.t_min / params.k).powi(2); CELLS],
            foreground: vec![0.0; CELLS],
            cells: CellMask::empty(W as u16, H as u16),
            slight: CellMask::empty(W as u16, H as u16),
            differences: vec![0.0; CELLS],
        }
    }

    pub(crate) fn step(
        &mut self,
        means: &[f32],
        mask: &CellMask,
        params: &MotionParams,
        (dt, alpha, slow): (f32, f32, f32),
    ) {
        let masked = |i: usize| mask.get((i % W) as u16, (i / W) as u16);
        let mut residuals: Vec<f32> = (0..CELLS)
            .filter(|&i| !masked(i))
            .map(|i| means[i] - self.background[i])
            .collect();
        let middle = residuals.len() / 2;
        let shift = if residuals.is_empty() {
            0.0
        } else {
            *residuals.select_nth_unstable_by(middle, f32::total_cmp).1
        };
        self.cells.clear();
        self.slight.clear();
        self.differences.fill(0.0);
        let stuck_after_s = params.stuck_after_us as f32 / 1e6;
        for (i, (((&mean, bg), variance), fg)) in means
            .iter()
            .zip(&mut self.background)
            .zip(&mut self.variance)
            .zip(&mut self.foreground)
            .enumerate()
        {
            *bg = (*bg + shift).clamp(0.0, 255.0);
            let residual = mean - *bg;
            let threshold = (params.k * variance.sqrt()).clamp(params.t_min, params.t_max);
            if residual.abs() > 0.5 * threshold && !masked(i) {
                self.slight.set((i % W) as u16, (i / W) as u16, true);
            }
            if residual.abs() <= threshold {
                *variance = if alpha >= 1.0 {
                    0.0
                } else {
                    (1.0 - alpha) * (*variance + alpha * residual * residual)
                };
                *bg = (*bg + alpha * residual).clamp(0.0, 255.0);
                *fg = 0.0;
                continue;
            }
            *fg += dt;
            if *fg > stuck_after_s {
                *bg = (*bg + slow * residual).clamp(0.0, 255.0);
            }
            if !masked(i) {
                self.cells.set((i % W) as u16, (i / W) as u16, true);
                self.differences[i] = residual;
            }
        }
    }
}

/// What one cell has learned.
#[derive(Clone, Copy, Debug, Default)]
struct Cell {
    /// How busy it is, 0 to 1.
    busy: f32,
    /// How often it turns foreground, in onsets a second.
    rate: f32,
    /// How long it has been foreground without a break, in seconds (0 while it is not foreground).
    run: f32,
    /// Its usual difference from the background while it is foreground and brighter than it, in luma codes (0 until it
    /// has been).
    brighter: f32,
    /// The same while it is foreground and darker than the background.
    darker: f32,
    /// Settling after an exposure change until it is next background, or until this time (`None`: not settling).
    settle_until: Option<Us>,
    /// While settling, its difference as the model settles there (following it slowly): it counts only where its
    /// difference moves [`SETTLE_MARGIN`] from this.
    settled: f32,
}

/// The clutter filter.
pub(crate) struct Filter {
    tuning: Tuning,
    cells: Vec<Cell>,
    marks: Vec<u8>,
    labels: Vec<u32>,
    owners: Vec<u32>,
    tracks: Vec<Track>,
    next: Vec<Track>,
    blobs: Vec<Blob>,
    slots: Vec<u32>,
    passing: Vec<bool>,
    winners: Vec<(u32, u32)>,
    pairs: Vec<(f32, u32, u32)>,
    copies: Vec<(u32, Track)>,
    tally: Vec<(u32, u32)>,
    stack: Vec<u16>,
    pub(crate) hold_until: Option<Us>,
    extent: [usize; 4],
}

impl Filter {
    pub(crate) fn new(level: Clutter) -> Option<Filter> {
        let tuning = level.tuning()?;
        Some(Filter {
            tuning,
            cells: vec![Cell::default(); CELLS],
            marks: vec![NONE; CELLS],
            labels: vec![0; CELLS],
            owners: vec![0; CELLS],
            tracks: Vec::new(),
            next: Vec::new(),
            blobs: Vec::new(),
            slots: Vec::new(),
            passing: Vec::new(),
            winners: Vec::new(),
            pairs: Vec::new(),
            copies: Vec::new(),
            tally: Vec::new(),
            stack: Vec::new(),
            hold_until: None,
            extent: [0, 0, W - 1, H - 1],
        })
    }

    fn restart(&mut self) {
        self.tracks.clear();
        self.owners.fill(0);
        self.hold_until = None;
    }

    pub(crate) fn gap(&mut self, gap_us: Us) {
        self.restart();
        let t = self.tuning;
        let gap_s = gap_us.max(0) as f32 / 1e6;
        let keep_busy = (-gap_s / t.fall_s).exp();
        let keep_rate = (-gap_s / t.rate_s).exp();
        for cell in &mut self.cells {
            cell.busy *= keep_busy;
            cell.rate *= keep_rate;
            cell.run = 0.0;
            cell.settle_until = None;
        }
    }

    pub(crate) fn step(
        &mut self,
        at_us: Us,
        dt_s: f32,
        residuals: &[f32],
        unmasked: usize,
        out: &mut Vec<Rect>,
    ) -> Option<Us> {
        out.clear();
        let t = self.tuning;

        // Whether the picture is an exposure change: many cells turned foreground just now, nearly all the same way,
        // spread across the picture. A subject, however large, is one compact blob of them, and the light and dark parts
        // of it differ.
        let mut young = [Spread::NONE; 2];
        for (i, (&r, cell)) in residuals.iter().zip(&self.cells).enumerate() {
            if r != 0.0 && (cell.run == 0.0 || cell.run + dt_s < YOUNG_S) {
                young[usize::from(r < 0.0)].add(i % W, i / W);
            }
        }
        let all = young[0].n + young[1].n;
        let main = if young[0].n >= young[1].n {
            young[0]
        } else {
            young[1]
        };
        if unmasked > 0
            && all as f32 >= t.global * unmasked as f32
            && main.n as f32 >= ONE_SIGN * all as f32
            && main.across(self.extent)
        {
            self.hold_until = Some(at_us.saturating_add(t.global_hold_us));
        }
        let held = self.hold_until.is_some_and(|until| at_us < until);

        // How often and how long each cell is foreground (a held picture's onsets are not counted).
        let keep_rate = (-dt_s / t.rate_s).exp();
        let onset = 1.0 / t.rate_s;
        for (&r, cell) in residuals.iter().zip(&mut self.cells) {
            cell.rate *= keep_rate;
            if r == 0.0 {
                cell.run = 0.0;
                cell.settle_until = None;
                continue;
            }
            if cell.run == 0.0 && !held {
                cell.rate += onset;
            }
            cell.run += dt_s;
        }
        let fall = -(-dt_s / t.fall_s).exp_m1();
        if held {
            // Held: nothing is kept or followed, and every foreground cell settles; nothing is learned.
            for (&r, cell) in residuals.iter().zip(&mut self.cells) {
                if r == 0.0 {
                    cell.busy -= fall * cell.busy;
                } else {
                    cell.settle_until = Some(at_us.saturating_add(SETTLE_US));
                    cell.settled = r;
                }
            }
            self.marks.fill(NONE);
            self.tracks.clear();
            self.owners.fill(0);
            return None;
        }

        // What each cell is on this picture, from what it learned before it.
        for ((&r, cell), mark) in residuals.iter().zip(&mut self.cells).zip(&mut self.marks) {
            *mark = if r == 0.0 {
                NONE
            } else if cell.settle_until.is_some_and(|until| until > at_us)
                && (r - cell.settled).abs() < SETTLE_MARGIN
            {
                SETTLING
            } else if cell.busy < t.busy {
                FRESH
            } else if r.abs() >= t.strong * if r > 0.0 { cell.brighter } else { cell.darker } {
                COUNTS
            } else {
                WEAK
            };
        }
        // Busy foreground cells count where a track that travelled is expected now.
        for track in self
            .tracks
            .iter()
            .filter(|k| k.credit_until.is_some_and(|until| until > at_us))
        {
            let (x, y) = track.expected(dt_s);
            let (hw, hh) = (track.core.0 / 2.0 + 1.0, track.core.1 / 2.0 + 1.0);
            let cols = cell_range(x - hw, x + hw, W);
            let rows = cell_range(y - hh, y + hh, H);
            for row in rows {
                for mark in &mut self.marks[row * W + cols.start..row * W + cols.end] {
                    if *mark == WEAK {
                        *mark = COUNTS;
                    }
                }
            }
        }

        self.find_blobs();
        let speckles = self.blobs.iter().filter(|b| b.cells < t.min_cells).count();
        let speckled = speckles >= t.speckles as usize;

        // Each blob continues the track it overlaps most; when several share one, the one overlapping it most
        // continues it and the others take a copy.
        self.winners.clear();
        self.winners.resize(self.tracks.len(), (0, 0));
        for (i, blob) in self.blobs.iter().enumerate() {
            if blob.cells < t.min_cells || blob.parent == 0 {
                continue;
            }
            let w = &mut self.winners[(blob.parent - 1) as usize];
            if blob.overlap > w.1 {
                *w = (i as u32 + 1, blob.overlap);
            }
        }
        // A blob that overlaps none continues a track nothing continued, within reach: the closest pairs to where the
        // tracks were expected first, so a blob that appears near a track does not take it from the blob that moved on
        // to where it was expected.
        self.pairs.clear();
        for (i, blob) in self.blobs.iter().enumerate() {
            if blob.cells < t.min_cells || blob.parent != 0 {
                continue;
            }
            let (cx, cy) = blob.centre();
            let (bw, bh) = blob.size();
            for (slot, track) in self.tracks.iter().enumerate() {
                if self.winners[slot].0 != 0 {
                    continue;
                }
                let reach = (bw.max(bh).max(track.size.0).max(track.size.1) + REACH_SPEED * dt_s)
                    .min(REACH_MAX);
                let (ex, ey) = track.expected(dt_s);
                let d = (cx - ex).hypot(cy - ey);
                if d <= reach {
                    self.pairs.push((d, i as u32, slot as u32));
                }
            }
        }
        self.pairs
            .sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        for &(_, i, slot) in &self.pairs {
            let blob = &mut self.blobs[i as usize];
            let winner = &mut self.winners[slot as usize];
            if blob.parent == 0 && winner.0 == 0 {
                blob.parent = slot + 1;
                *winner = (i + 1, 0);
            }
        }
        // Every part of a split carries the history: the copies are made before the part that continues the track
        // takes it.
        let mut copies = std::mem::take(&mut self.copies);
        copies.clear();
        for (i, blob) in self.blobs.iter().enumerate() {
            let slot = blob.parent.wrapping_sub(1) as usize;
            if blob.cells >= t.min_cells && blob.parent != 0 && self.winners[slot].0 != i as u32 + 1
            {
                copies.push((i as u32, self.tracks[slot].split(blob.centre())));
            }
        }

        let mut next = std::mem::take(&mut self.next);
        next.clear();
        self.slots.clear();
        self.slots.resize(self.blobs.len(), 0);
        self.passing.clear();
        self.passing.resize(self.blobs.len(), false);
        let mut since: Option<Us> = None;
        for (i, blob) in self.blobs.iter().enumerate() {
            if blob.cells < t.min_cells {
                continue;
            }
            let mut track = match blob.parent {
                0 => {
                    let mut track = Track::new();
                    let (cx, cy) = blob.centre();
                    track.edge = blob.inward().map(|(ux, uy)| (at_us, cx, cy, ux, uy));
                    track
                }
                p => {
                    let slot = (p - 1) as usize;
                    if self.winners[slot].0 == i as u32 + 1 {
                        std::mem::replace(&mut self.tracks[slot], Track::new())
                    } else {
                        let k = copies
                            .iter()
                            .position(|&(b, _)| b == i as u32)
                            .expect("a copy for every part split off");
                        copies.swap_remove(k).1
                    }
                }
            };
            let verdict = follow(&mut track, blob, at_us, speckled, &t);
            if let Some(first) = verdict.onset {
                out.push(blob_rect(blob));
                let first = first.max(at_us.saturating_sub(t.travel_window_us));
                since = Some(since.map_or(first, |s| s.min(first)));
            }
            self.passing[i] = verdict.passing;
            next.push(track);
            self.slots[i] = next.len() as u32;
        }
        self.next = std::mem::replace(&mut self.tracks, next);
        self.copies = copies;
        for (owner, &label) in self.owners.iter_mut().zip(&self.labels) {
            *owner = match label {
                0 => 0,
                l => self.slots[(l - 1) as usize],
            };
        }

        // What the cells learn from this picture. They learn from events, not from time: each time a cell turns
        // foreground is one sample of its usual difference and, while it flickers, one step towards busy, so a person
        // standing on a path a while teaches it no more than a raindrop. Only a cell foreground without a break for
        // `run_s` (foliage the background never settles on, a parked object) learns over time. A cell of a blob that
        // travels, or whose track travelled lately, learns nothing: something passing through is not the place's
        // clutter, however often things pass. A settling cell learns nothing either.
        let rise = -(-dt_s / t.rise_s).exp_m1();
        let learn = -(-dt_s / 2.0).exp_m1();
        let settle = -(-dt_s / SETTLE_TAU_S).exp_m1();
        for (((&r, cell), &label), &mark) in residuals
            .iter()
            .zip(&mut self.cells)
            .zip(&self.labels)
            .zip(&self.marks)
        {
            if r == 0.0 {
                cell.busy -= fall * cell.busy;
                continue;
            }
            if mark == SETTLING {
                cell.settled += settle * (r - cell.settled);
            }
            if cell.settle_until.is_some_and(|until| until > at_us)
                || (label != 0 && self.passing[(label - 1) as usize])
            {
                continue;
            }
            let usual = if r > 0.0 {
                &mut cell.brighter
            } else {
                &mut cell.darker
            };
            if cell.run <= dt_s {
                *usual += ONSET_LEARN * (r.abs() - *usual);
                if cell.rate >= t.flicker {
                    cell.busy += t.step * (1.0 - cell.busy);
                }
            } else if cell.run >= t.run_s {
                *usual += learn * (r.abs() - *usual);
                cell.busy += rise * (1.0 - cell.busy);
            }
        }
        since
    }

    fn find_blobs(&mut self) {
        self.blobs.clear();
        self.labels.fill(0);
        let counts = |m: u8| m == COUNTS || m == FRESH;
        for start in 0..CELLS {
            if !counts(self.marks[start]) || self.labels[start] != 0 {
                continue;
            }
            let label = self.blobs.len() as u32 + 1;
            let (x0, y0) = ((start % W) as u16, (start / W) as u16);
            let mut blob = Blob {
                left: x0,
                top: y0,
                right: x0,
                bottom: y0,
                ..Blob::default()
            };
            self.tally.clear();
            self.labels[start] = label;
            self.stack.clear();
            self.stack.push(start as u16);
            while let Some(cell) = self.stack.pop() {
                let i = usize::from(cell);
                let (x, y) = (i % W, i / W);
                blob.cells += 1;
                blob.fresh += u32::from(self.marks[i] == FRESH);
                blob.sum_x += x as u32;
                blob.sum_y += y as u32;
                blob.left = blob.left.min(x as u16);
                blob.right = blob.right.max(x as u16);
                blob.top = blob.top.min(y as u16);
                blob.bottom = blob.bottom.max(y as u16);
                let owner = self.owners[i];
                if owner != 0 {
                    match self.tally.iter_mut().find(|(o, _)| *o == owner) {
                        Some((_, n)) => *n += 1,
                        None => self.tally.push((owner, 1)),
                    }
                }
                for ny in y.saturating_sub(1)..=(y + 1).min(H - 1) {
                    for nx in x.saturating_sub(1)..=(x + 1).min(W - 1) {
                        let j = ny * W + nx;
                        if counts(self.marks[j]) && self.labels[j] == 0 {
                            self.labels[j] = label;
                            self.stack.push(j as u16);
                        }
                    }
                }
            }
            if let Some(&(owner, n)) = self
                .tally
                .iter()
                .max_by_key(|&&(o, n)| (n, std::cmp::Reverse(o)))
            {
                blob.parent = owner;
                blob.overlap = n;
            }
            self.blobs.push(blob);
        }
    }

    /// Panics unless `now` has learned the same and follows the same blobs, to the last bit.
    pub(crate) fn assert_same(&self, now: &ClutterFilter) {
        for (i, old) in self.cells.iter().enumerate() {
            let cell = &now.cells[i];
            let floats = [
                (old.busy, now.busy[i]),
                (old.rate, now.rate[i]),
                (old.run, now.run[i]),
                (old.brighter, cell.brighter),
                (old.darker, cell.darker),
                (old.settled, cell.settled),
            ];
            for (n, (a, b)) in floats.into_iter().enumerate() {
                assert_eq!(a.to_bits(), b.to_bits(), "cell {i}, value {n}");
            }
            let settling = cell.settle_until.filter(|_| now.run[i] > 0.0);
            assert_eq!(old.settle_until, settling, "cell {i}");
        }
        assert_eq!(self.owners, now.owners);
        assert_eq!(self.hold_until, now.hold_until);
        assert_eq!(format!("{:?}", self.tracks), format!("{:?}", now.tracks));
    }
}
