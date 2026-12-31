//! The clutter filter: which of a picture's motion is something moving through the scene, and which is clutter
//! (foliage moving in the wind, rain, snow, insects at a lamp, lighting flicker).
//!
//! It reads what the motion model already has for every picture (which unmasked cells are foreground, and by how much
//! each differs from the background) and changes nothing in that model, so the regions that drive the detector are
//! the same with the filter on or off. Its output is the boxes of the motion it keeps, which decide which plain motion
//! incidents are published, and the time that motion was first seen; recording follows the unfiltered motion whatever
//! it keeps. The rule it keeps is that a real subject the unfiltered detector would make an incident of still makes
//! one. Per picture it does five things on the 80×45 cells:
//!
//! 1. **Busy cells.** Each cell learns whether it flickers: it counts how often it turns foreground (onsets per
//!    second over about `rate_s`) and how long it has been foreground without a break. Each onset while it turns
//!    foreground at least `flicker` times a second moves its busy level `step` of the way to 1, and so does every
//!    `rise_s` of foreground without a break past `run_s`; while it is not foreground the level falls (`fall_s`, much
//!    longer, so a calm spell unlearns it slowly). It learns from events rather than time, so a path that people or
//!    cars cross now and then is not busy, while swaying foliage is. A cell whose level is at least `busy` is busy:
//!    its motion counts on its own only where it differs from the background by `strong` times its usual difference
//!    while foreground, the same way (brighter or darker; learned at each onset). Cells of a blob that travels, or of
//!    a track that has travelled lately, learn nothing.
//! 2. **An exposure change** (lights on, the camera switching to infrared) is no event and teaches nothing lasting.
//!    It is told from a subject, however large, by being abrupt, one-signed and spread across the picture: at least
//!    `global` of the unmasked cells are young (turned foreground on this picture or within the last [`YOUNG_S`], so a
//!    step is seen at one picture a second too), at least [`ONE_SIGN`] of them the same way (brighter or darker), and
//!    those reach from one side of the unmasked picture to the other one way and from an edge the other way (each
//!    within a cell). The motion model takes out the picture's overall change in brightness, so an uneven change
//!    stands out as a band across the picture from one of its edges; a subject is a compact blob that reaches across
//!    neither way. The change holds the filter for `global_hold_us` (nothing kept, no track followed, no onset
//!    counted); every cell foreground during the hold is settling until it is next background, at most
//!    [`SETTLE_US`]. A settling cell follows its difference as the model settles there, and counts again only where its
//!    difference moves [`SETTLE_MARGIN`] codes from that, so something crossing it is kept. Nothing is learned from a
//!    settling cell.
//! 3. **Blobs.** The cells that count are joined into 8-connected blobs; a blob smaller than `min_cells` is a speckle
//!    and is dropped. A picture with `speckles` or more speckles is speckled (rain, snow, insects): on it, only blobs
//!    that travel are kept.
//! 4. **Tracks.** Each blob continues the track of the previous picture it overlaps most. A blob that splits passes
//!    its history to every part (the copies are made before the part that continues the track takes it), each moved
//!    by its offset from the whole, so a split is no travel. Blobs that overlap none continue the tracks that nothing
//!    continued, the closest pairs first, measured from where each track was expected (its centre moved on by its
//!    speed), within the larger size plus [`REACH_SPEED`] cells a second of the time between the pictures and at most
//!    [`REACH_MAX`] cells, so a subject seen once a second keeps one track. A blob is kept when it travels: from some
//!    point in the last [`HISTORY_US`] at least `travel_age_us` ago, its centre has moved at least `travel_cells`
//!    cells, nearly in a straight line (at least `straightness` of the path its centre took, sampled every 250 ms,
//!    with no sampled step going back and none making more than [`JUMP`] of the way); or, for a track born touching
//!    the picture's edge, when it has moved [`EDGE_CELLS`] inward that way over at least two sampled steps, none making
//!    more than [`JUMP`] of the way. It is kept too when it is fresh (at least half its cells, and `min_cells` of them,
//!    are not busy) on every picture for `fresh_us`, never on a speckled picture.
//! 5. **Credit.** A track that has travelled on every picture for [`CREDIT_AFTER_US`] is kept for [`CREDIT_US`]
//!    after it last renewed it, through a pause, and its cells learn nothing meanwhile. It renews it only by moving on
//!    [`RENEW_CELLS`] from where it last did, so a subject that stops keeps it for [`CREDIT_US`] from where it stopped.
//!    Near where it is expected next (in a box the size it had when it first travelled, one cell larger each way), busy
//!    cells count wherever the motion model has them foreground, so a subject crossing learned foliage with no more
//!    contrast than the leaves is not cut away.
//!
//! Each kept blob says when its motion was first seen: where its travel was measured from, or since when it has been
//! fresh, no more than `travel_window_us` back. Plain motion starts there, so waiting to be sure of a subject does not
//! shorten its incident.
//!
//! A gap in the pictures ages what the cells learned by the time it lasted and ends every cell's foreground run; a
//! picture whose time goes back, a new source, a change of picture size and a change of mask start the filter cold.

use std::collections::VecDeque;

use sw_geom::{Rect, Us};

const W: usize = crate::motion::GRID_W as usize;
const H: usize = crate::motion::GRID_H as usize;
const CELLS: usize = W * H;
/// A track's centre is sampled for its travel at most this often.
const SAMPLE_US: Us = 250_000;
/// How long a track's sampled centres are kept: a slow subject (a cell every two seconds) travels over this.
const HISTORY_US: Us = 8_000_000;
/// How far one onset moves a cell's usual difference towards its own.
const ONSET_LEARN: f32 = 0.2;
/// A cell that turned foreground on this picture, or less than this before it, is young, in seconds.
const YOUNG_S: f32 = 0.5;
/// The share of young cells that must differ from the background the same way for an exposure change.
const ONE_SIGN: f32 = 0.85;
/// The longest a cell stays settling after an exposure change.
const SETTLE_US: Us = 60_000_000;
/// How far a settling cell's difference must move from where it settled, in luma codes, to count: something crossing
/// it.
const SETTLE_MARGIN: f32 = 20.0;
/// How fast a settling cell follows the model settling on the new picture there, in seconds.
const SETTLE_TAU_S: f32 = 2.0;
/// How long a track that travelled stays kept, and teaches its cells nothing, after it last travelled.
const CREDIT_US: Us = 10_000_000;
/// How long a track must have travelled on every picture before it earns credit: a blob of foliage that passes for
/// travel on a picture or two earns none.
const CREDIT_AFTER_US: Us = 500_000;
/// How far inward a track born touching the picture's edge must move to travel, in cells.
const EDGE_CELLS: f32 = 1.5;
/// How far a track with credit must move on from where it last renewed it, in cells, to renew it: a track that has
/// stopped keeps it for [`CREDIT_US`] from where it stopped.
const RENEW_CELLS: f32 = 1.0;
/// How fast a blob that overlaps nothing may have moved from where the track it continues was expected, in cells a
/// second (beyond its size).
const REACH_SPEED: f32 = 8.0;
/// The furthest a blob that overlaps nothing may be from where the track it continues was expected, in cells.
const REACH_MAX: f32 = 24.0;
/// A step back of more than this along the way, in cells, between sampled centres is not travel.
const BACK: f32 = 0.25;
/// A sampled step that makes more than this share of the way is a jump (a part splitting off, a speckle landing next
/// to another, a blob changing its outline), not travel.
const JUMP: f32 = 0.5;

/// How hard the clutter filter works on a camera's plain motion.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Clutter {
    /// No filter: every picture with motion regions counts, as before the filter existed. The default of
    /// [`crate::MotionParams`], so a detector made without a level behaves as it always did.
    #[default]
    Off,
    /// The server's default for a camera: busy cells, speckles and exposure changes are left out, while anything
    /// that travels, or that is new in a place that is usually still, is kept.
    Normal,
    /// For a camera that looks at much foliage or weather: cells count as busy at a lower level (so sooner, and for
    /// longer after a calm spell starts), a busy cell needs a larger difference, more speckles make a picture
    /// speckled, and motion must last longer in place, or travel further, before it counts.
    Strong,
}

impl Clutter {
    /// The level's name: `off`, `normal` or `strong`.
    pub fn name(self) -> &'static str {
        match self {
            Clutter::Off => "off",
            Clutter::Normal => "normal",
            Clutter::Strong => "strong",
        }
    }

    /// The level named `name` (`off`, `normal` or `strong`).
    pub fn named(name: &str) -> Option<Clutter> {
        match name {
            "off" => Some(Clutter::Off),
            "normal" => Some(Clutter::Normal),
            "strong" => Some(Clutter::Strong),
            _ => None,
        }
    }

    fn tuning(self) -> Option<Tuning> {
        match self {
            Clutter::Off => None,
            Clutter::Normal => Some(Tuning {
                rate_s: 10.0,
                flicker: 0.4,
                step: 0.05,
                run_s: 3.0,
                rise_s: 8.0,
                fall_s: 300.0,
                busy: 0.4,
                strong: 2.0,
                global: 1.0 / 3.0,
                global_hold_us: 1_000_000,
                min_cells: 4,
                speckles: 12,
                fresh_us: 400_000,
                travel_cells: 3.0,
                travel_window_us: 2_000_000,
                travel_age_us: 750_000,
                straightness: 0.6,
            }),
            Clutter::Strong => Some(Tuning {
                rate_s: 10.0,
                flicker: 0.25,
                step: 0.08,
                run_s: 2.0,
                rise_s: 8.0,
                fall_s: 300.0,
                busy: 0.25,
                strong: 3.0,
                global: 1.0 / 3.0,
                global_hold_us: 2_000_000,
                min_cells: 6,
                speckles: 8,
                fresh_us: 1_000_000,
                travel_cells: 4.0,
                travel_window_us: 2_000_000,
                travel_age_us: 1_000_000,
                straightness: 0.7,
            }),
        }
    }
}

/// The numbers behind a level (see the module's description for what each does).
#[derive(Clone, Copy, Debug)]
struct Tuning {
    rate_s: f32,
    flicker: f32,
    step: f32,
    run_s: f32,
    rise_s: f32,
    fall_s: f32,
    busy: f32,
    strong: f32,
    global: f32,
    global_hold_us: Us,
    min_cells: u32,
    speckles: u32,
    fresh_us: Us,
    travel_cells: f32,
    travel_window_us: Us,
    travel_age_us: Us,
    straightness: f32,
}

/// One blob followed from picture to picture.
#[derive(Clone, Debug)]
struct Track {
    /// Since when the blob has been fresh on every picture.
    fresh_since: Option<Us>,
    /// Its centre in cells, sampled at most every [`SAMPLE_US`], oldest first; the oldest is the one just past
    /// [`HISTORY_US`], or the first.
    history: VecDeque<(Us, f32, f32)>,
    /// Born touching the picture's edge: when, where, and the way inward (a unit vector).
    edge: Option<(Us, f32, f32, f32, f32)>,
    /// Since when it has travelled on every picture.
    travel_since: Option<Us>,
    /// Kept, whatever else, until this time (it travelled; `None`: never).
    credit_until: Option<Us>,
    /// Its centre when it last renewed its credit.
    credit_from: (f32, f32),
    /// Its size in cells (width, height) when it first travelled.
    core: (f32, f32),
    /// Its centre and size on its latest picture, in cells.
    centre: (f32, f32),
    size: (f32, f32),
    /// Its speed, in cells a second.
    velocity: (f32, f32),
    /// When its motion was first seen, once it has been kept.
    onset: Option<Us>,
}

impl Track {
    fn new() -> Track {
        Track {
            fresh_since: None,
            history: VecDeque::new(),
            edge: None,
            travel_since: None,
            credit_until: None,
            credit_from: (0.0, 0.0),
            core: (0.0, 0.0),
            centre: (0.0, 0.0),
            size: (0.0, 0.0),
            velocity: (0.0, 0.0),
            onset: None,
        }
    }

    /// When its credit ends, if it has any.
    #[cfg(test)]
    fn credit_end(&self) -> Option<Us> {
        self.credit_until
    }

    /// Where its centre is expected `dt_s` after its latest picture, at its speed.
    fn expected(&self, dt_s: f32) -> (f32, f32) {
        (
            self.centre.0 + self.velocity.0 * dt_s,
            self.centre.1 + self.velocity.1 * dt_s,
        )
    }

    /// A copy for a blob split off from it, with its centre at `centre`: its history, moved by where the part is from
    /// the whole's latest centre (so the part has the whole's motion without the jump from the centre of the whole to
    /// its own: a split is no travel), but not its credit (only the part that continues it most carries that).
    fn split(&self, centre: (f32, f32)) -> Track {
        let (dx, dy) = (centre.0 - self.centre.0, centre.1 - self.centre.1);
        let mut copy = Track {
            travel_since: None,
            credit_until: None,
            onset: None,
            ..self.clone()
        };
        for (_, x, y) in &mut copy.history {
            *x += dx;
            *y += dy;
        }
        if let Some((_, x, y, _, _)) = copy.edge.as_mut() {
            *x += dx;
            *y += dy;
        }
        copy.centre = centre;
        copy
    }
}

/// One blob of the current picture.
#[derive(Clone, Copy, Debug, Default)]
struct Blob {
    cells: u32,
    fresh: u32,
    sum_x: u32,
    sum_y: u32,
    left: u16,
    top: u16,
    right: u16,
    bottom: u16,
    /// The previous picture's track it continues, as its slot + 1 (0: none), and by how many cells it overlaps it (0
    /// when it continues it by reach).
    parent: u32,
    overlap: u32,
}

impl Blob {
    fn centre(&self) -> (f32, f32) {
        let n = self.cells as f32;
        (self.sum_x as f32 / n, self.sum_y as f32 / n)
    }

    fn size(&self) -> (f32, f32) {
        (
            f32::from(self.right - self.left + 1),
            f32::from(self.bottom - self.top + 1),
        )
    }

    /// Touching the picture's edge: the way inward from the edges it touches.
    fn inward(&self) -> Option<(f32, f32)> {
        let x = f32::from(u8::from(self.left == 0))
            - f32::from(u8::from(usize::from(self.right) == W - 1));
        let y = f32::from(u8::from(self.top == 0))
            - f32::from(u8::from(usize::from(self.bottom) == H - 1));
        let n = x.hypot(y);
        (n > 0.0).then(|| (x / n, y / n))
    }
}

/// What one cell has learned, besides what changes on every picture ([`ClutterFilter::busy`], `rate` and `run`).
#[derive(Clone, Copy, Debug, Default)]
struct Cell {
    /// Its usual difference from the background while it is foreground and brighter than it, in luma codes (0 until it
    /// has been).
    brighter: f32,
    /// The same while it is foreground and darker than the background.
    darker: f32,
    /// Settling after an exposure change until it is next background, or until this time (`None`: not settling). Left
    /// as it was while the cell is background, and cleared when it next turns foreground.
    settle_until: Option<Us>,
    /// While settling, its difference as the model settles there (following it slowly): it counts only where its
    /// difference moves [`SETTLE_MARGIN`] from this.
    settled: f32,
}

/// Where the young cells of one sign are: how many, and the box they span (inclusive, in cells).
#[derive(Clone, Copy, Debug)]
struct Spread {
    n: usize,
    left: usize,
    top: usize,
    right: usize,
    bottom: usize,
}

impl Spread {
    const NONE: Spread = Spread {
        n: 0,
        left: usize::MAX,
        top: usize::MAX,
        right: 0,
        bottom: 0,
    };

    fn add(&mut self, x: usize, y: usize) {
        self.n += 1;
        self.left = self.left.min(x);
        self.right = self.right.max(x);
        self.top = self.top.min(y);
        self.bottom = self.bottom.max(y);
    }

    /// Whether it spreads across `extent` (the box of the unmasked cells, inclusive) as an exposure change does: from
    /// one side to the other one way, and from an edge the other way (each within a cell). The motion model takes out
    /// the picture's overall change in brightness, so where a change is uneven (infrared lighting the near ground more
    /// than the far), what stands out is a band across the picture from one of its edges, or the whole picture.
    fn across(&self, extent: [usize; 4]) -> bool {
        if self.n == 0 {
            return false;
        }
        let [left, top, right, bottom] = extent;
        let (at_left, at_right) = (self.left <= left + 1, self.right + 1 >= right);
        let (at_top, at_bottom) = (self.top <= top + 1, self.bottom + 1 >= bottom);
        (at_left && at_right && (at_top || at_bottom))
            || (at_top && at_bottom && (at_left || at_right))
    }
}

/// What a cell is on the current picture: nothing.
const NONE: u8 = 0;
/// Counts, and is busy.
const COUNTS: u8 = 1;
/// Counts, and is not busy.
const FRESH: u8 = 2;
/// Busy and foreground, but not past its usual difference: counts only where a track that travelled is expected.
const WEAK: u8 = 3;
/// Settling after an exposure change.
const SETTLING: u8 = 4;

/// The clutter filter's state for one camera (see the module's description).
pub(crate) struct ClutterFilter {
    tuning: Tuning,
    /// How busy each cell is, 0 to 1.
    busy: Vec<f32>,
    /// How often each cell turns foreground, in onsets a second.
    rate: Vec<f32>,
    /// How long each cell has been foreground without a break, in seconds (0 while it is not foreground).
    run: Vec<f32>,
    /// What else each cell has learned.
    cells: Vec<Cell>,
    /// What each cell is on the current picture ([`NONE`], [`COUNTS`], [`FRESH`], [`WEAK`], [`SETTLING`]).
    marks: Vec<u8>,
    /// The blob of each cell on the current picture, as its index + 1 (0: none).
    labels: Vec<u32>,
    /// The track of each cell on the previous picture, as its slot + 1 (0: none).
    owners: Vec<u32>,
    tracks: Vec<Track>,
    /// The tracks of the picture being made (kept between pictures to keep its buffer).
    next: Vec<Track>,
    blobs: Vec<Blob>,
    /// Per blob, its slot in the new tracks + 1 (0: not followed).
    slots: Vec<u32>,
    /// Per blob, whether its cells learn nothing (it travels, or its track has credit).
    passing: Vec<bool>,
    /// Per previous track, the blob that continues it (+ 1) and by how many cells.
    winners: Vec<(u32, u32)>,
    /// Blobs that overlap nothing and the previous tracks within their reach: how far from where the track was
    /// expected, the blob and the track's slot.
    pairs: Vec<(f32, u32, u32)>,
    /// The copies of the previous tracks for the blobs split off them, by blob.
    copies: Vec<(u32, Track)>,

    /// Per blob being joined, the previous tracks it overlaps and by how many cells.
    tally: Vec<(u32, u32)>,
    stack: Vec<u16>,
    /// Pictures before this time keep nothing (after an exposure change).
    hold_until: Option<Us>,
    /// The box of the unmasked cells (left, top, right, bottom, inclusive).
    extent: [usize; 4],
}

impl ClutterFilter {
    /// The filter at `level`, or `None` for [`Clutter::Off`].
    pub(crate) fn new(level: Clutter) -> Option<ClutterFilter> {
        let tuning = level.tuning()?;
        Some(ClutterFilter {
            tuning,
            busy: vec![0.0; CELLS],
            rate: vec![0.0; CELLS],
            run: vec![0.0; CELLS],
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

    /// The motion model's mask (a set cell is excluded): an exposure change spreads across the cells it leaves.
    pub(crate) fn set_mask(&mut self, mask: &sw_geom::CellMask) {
        let mut spread = Spread::NONE;
        for y in 0..H {
            for x in 0..W {
                if !mask.get(x as u16, y as u16) {
                    spread.add(x, y);
                }
            }
        }
        self.extent = if spread.n == 0 {
            [0, 0, W - 1, H - 1]
        } else {
            [spread.left, spread.top, spread.right, spread.bottom]
        };
    }

    /// Forgets the blobs it follows and any exposure change in progress.
    fn restart(&mut self) {
        self.tracks.clear();
        self.owners.fill(0);
        self.hold_until = None;
    }

    /// A gap of `gap_us` with no picture (the motion model starts cold after it): what the cells learned ages as it
    /// would have over a calm gap, and every cell's foreground run ends. The blobs followed are forgotten.
    pub(crate) fn gap(&mut self, gap_us: Us) {
        self.restart();
        let t = self.tuning;
        let gap_s = gap_us.max(0) as f32 / 1e6;
        let keep_busy = (-gap_s / t.fall_s).exp();
        let keep_rate = (-gap_s / t.rate_s).exp();
        self.busy.iter_mut().for_each(|b| *b *= keep_busy);
        self.rate.iter_mut().for_each(|r| *r *= keep_rate);
        self.run.fill(0.0);
    }

    /// Forgets everything, as a new filter (a new source, picture size or mask, or a time going back: what was
    /// learned says nothing about the pictures after).
    pub(crate) fn reset(&mut self) {
        self.restart();
        self.busy.fill(0.0);
        self.rate.fill(0.0);
        self.run.fill(0.0);
        self.cells.fill(Cell::default());
    }

    /// One picture at `at_us`, `dt_s` after the previous one: `residuals` holds, per cell in row-major order, how far
    /// an unmasked foreground cell differs from the background, signed (picture minus background; 0 for every other
    /// cell), `foreground` those cells in the same order, and `unmasked` how many cells are unmasked. The boxes of the
    /// blobs it keeps go into `out` (cleared first), in picture fractions; it returns when the earliest of their
    /// motion was first seen (`None` when it keeps none).
    pub(crate) fn step(
        &mut self,
        at_us: Us,
        dt_s: f32,
        residuals: &[f32],
        foreground: &[u16],
        unmasked: usize,
        out: &mut Vec<Rect>,
    ) -> Option<Us> {
        out.clear();
        let t = self.tuning;

        // Whether the picture is an exposure change: many cells turned foreground just now, nearly all the same way,
        // spread across the picture. A subject, however large, is one compact blob of them, and the light and dark parts
        // of it differ.
        let mut young = [Spread::NONE; 2];
        let foreground = foreground.iter().map(|&i| usize::from(i));
        for i in foreground.clone() {
            if self.run[i] == 0.0 || self.run[i] + dt_s < YOUNG_S {
                young[usize::from(residuals[i] < 0.0)].add(i % W, i / W);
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
        self.rate.iter_mut().for_each(|rate| *rate *= keep_rate);
        for i in foreground.clone().filter(|&i| self.run[i] == 0.0) {
            self.cells[i].settle_until = None;
            if !held {
                self.rate[i] += onset;
            }
        }
        let fall = -(-dt_s / t.fall_s).exp_m1();
        for ((&r, run), busy) in residuals.iter().zip(&mut self.run).zip(&mut self.busy) {
            *run = if r == 0.0 { 0.0 } else { *run + dt_s };
            *busy -= if r == 0.0 { fall * *busy } else { 0.0 };
        }
        if held {
            // Held: nothing is kept or followed, and every foreground cell settles; nothing is learned.
            for i in foreground {
                self.cells[i].settle_until = Some(at_us.saturating_add(SETTLE_US));
                self.cells[i].settled = residuals[i];
            }
            self.tracks.clear();
            self.owners.fill(0);
            return None;
        }

        // What each cell is on this picture, from what it learned before it.
        self.marks.fill(NONE);
        for i in foreground.clone() {
            let (r, cell) = (residuals[i], &self.cells[i]);
            self.marks[i] = if cell.settle_until.is_some_and(|until| until > at_us)
                && (r - cell.settled).abs() < SETTLE_MARGIN
            {
                SETTLING
            } else if self.busy[i] < t.busy {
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

        self.find_blobs(foreground.clone());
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
        self.owners.fill(0);
        for i in foreground.clone().filter(|&i| self.labels[i] != 0) {
            self.owners[i] = self.slots[(self.labels[i] - 1) as usize];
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
        for i in foreground {
            let (r, label, cell) = (residuals[i], self.labels[i], &mut self.cells[i]);
            let (busy, run) = (&mut self.busy[i], self.run[i]);
            if self.marks[i] == SETTLING {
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
            if run <= dt_s {
                *usual += ONSET_LEARN * (r.abs() - *usual);
                if self.rate[i] >= t.flicker {
                    *busy += t.step * (1.0 - *busy);
                }
            } else if run >= t.run_s {
                *usual += learn * (r.abs() - *usual);
                *busy += rise * (1.0 - *busy);
            }
        }
        since
    }

    /// Joins the cells of `foreground` that count into 8-connected blobs, with each blob's size, centre, box and the
    /// previous picture's track it overlaps most.
    fn find_blobs(&mut self, foreground: impl Iterator<Item = usize>) {
        self.blobs.clear();
        self.labels.fill(0);
        let counts = |m: u8| m == COUNTS || m == FRESH;
        for start in foreground {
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
}

/// The cells from `from` to `to` (fractional cell coordinates), clipped to `0..n`.
fn cell_range(from: f32, to: f32, n: usize) -> std::ops::Range<usize> {
    let start = from.floor().max(0.0) as usize;
    let end = (to.ceil().max(0.0) as usize).min(n);
    start.min(end)..end
}

/// What [`follow`] makes of a blob.
struct Verdict {
    /// Kept, and when its motion was first seen.
    onset: Option<Us>,
    /// Its cells learn nothing: it travels, or its track has credit.
    passing: bool,
}

/// Moves `track` on to `blob` at `at_us` and judges the blob: kept when it travels, when its track has credit, or
/// when it has been fresh for `fresh_us` (freshness never counts on a speckled picture).
fn follow(track: &mut Track, blob: &Blob, at_us: Us, speckled: bool, t: &Tuning) -> Verdict {
    let fresh = !speckled && blob.fresh >= t.min_cells && 2 * blob.fresh >= blob.cells;
    track.fresh_since = if fresh {
        Some(track.fresh_since.unwrap_or(at_us))
    } else {
        None
    };

    let (cx, cy) = blob.centre();
    if track
        .history
        .back()
        .is_none_or(|&(t0, _, _)| at_us.saturating_sub(t0) >= SAMPLE_US)
    {
        track.history.push_back((at_us, cx, cy));
    }
    while track
        .history
        .get(1)
        .is_some_and(|&(t1, _, _)| at_us.saturating_sub(t1) >= HISTORY_US)
    {
        track.history.pop_front();
    }
    // Its speed: from the oldest sample of the last second (at least a fifth of a second old).
    if let Some(&(t0, x0, y0)) = track
        .history
        .iter()
        .find(|&&(t0, _, _)| at_us.saturating_sub(t0) <= 1_000_000)
        && at_us.saturating_sub(t0) >= 200_000
    {
        let s = at_us.saturating_sub(t0) as f32 / 1e6;
        track.velocity = ((cx - x0) / s, (cy - y0) / s);
    }
    track.centre = (cx, cy);
    track.size = blob.size();

    // It travels when, from some sample at least `travel_age_us` old (the oldest first), its centre has moved on far
    // enough, nearly straight, at every sampled step: a merge or a split earlier on does not hide a steady walk since.
    let mut travelled_from = (0..track.history.len().saturating_sub(1)).find_map(|from| {
        let &(t0, x0, y0) = track.history.get(from)?;
        if at_us.saturating_sub(t0) < t.travel_age_us {
            return None;
        }
        let net = (cx - x0).hypot(cy - y0);
        if net < t.travel_cells {
            return None;
        }
        let (ux, uy) = ((cx - x0) / net, (cy - y0) / net);
        let (path, longest, _) = steady(track.history.range(from..), (cx, cy), (ux, uy))?;
        // No one step makes most of the way: a blob that jumps (a part splitting off, a speckle landing next to
        // another) has not travelled.
        (net >= t.straightness * path && longest <= JUMP * net).then_some(t0)
    });
    // Born at the picture's edge, it travels once it has come in far enough, steadily: over more than one sampled
    // step, none making most of the way (a jump inward is not coming in).
    if travelled_from.is_none()
        && let Some((t0, x0, y0, ux, uy)) = track.edge
        && at_us.saturating_sub(t0) >= t.travel_age_us
        && let inward = (cx - x0) * ux + (cy - y0) * uy
        && inward >= EDGE_CELLS
        && let Some(from) = track.history.iter().position(|&(t1, _, _)| t1 >= t0)
        && let Some((_, longest, moves)) = steady(track.history.range(from..), (cx, cy), (ux, uy))
        && moves >= 2
        && longest <= JUMP * inward
    {
        travelled_from = Some(t0);
    }
    track.travel_since = travelled_from.map(|_| track.travel_since.unwrap_or(at_us));
    if track
        .travel_since
        .is_some_and(|since| at_us.saturating_sub(since) >= CREDIT_AFTER_US)
    {
        if track.core == (0.0, 0.0) {
            track.core = blob.size();
        }
        // Renewed only by new movement: from where it last renewed it, not by old travel still in its history.
        let (fx, fy) = track.credit_from;
        if track.credit_until.is_none() || (cx - fx).hypot(cy - fy) >= RENEW_CELLS {
            track.credit_until = Some(at_us.saturating_add(CREDIT_US));
            track.credit_from = (cx, cy);
        }
    }
    let credited = track.credit_until.is_some_and(|until| until > at_us);
    let lasting = track
        .fresh_since
        .filter(|&since| at_us.saturating_sub(since) >= t.fresh_us);
    let onset = match (travelled_from, lasting) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    let kept = onset.is_some() || credited;
    let onset = if kept {
        Some(*track.onset.get_or_insert(onset.unwrap_or(at_us)))
    } else {
        track.onset = None;
        None
    };
    Verdict {
        onset,
        passing: travelled_from.is_some() || credited,
    }
}

/// Whether the sampled centres from the first of `samples` on to `now` move steadily along `(ux, uy)`: no step goes
/// back more than [`BACK`]. The length of the path, its longest step and how many steps go on more than [`BACK`], when
/// they do.
fn steady<'a>(
    mut samples: impl Iterator<Item = &'a (Us, f32, f32)>,
    now: (f32, f32),
    (ux, uy): (f32, f32),
) -> Option<(f32, f32, u32)> {
    let &(_, x0, y0) = samples.next()?;
    let mut path = 0.0;
    let mut longest = 0.0_f32;
    let mut moves = 0;
    let mut last = (x0, y0);
    for (x, y) in samples.map(|&(_, x, y)| (x, y)).chain([now]) {
        let (dx, dy) = (x - last.0, y - last.1);
        let on = dx * ux + dy * uy;
        if on < -BACK {
            return None;
        }
        moves += u32::from(on > BACK);
        let step = dx.hypot(dy);
        path += step;
        longest = longest.max(step);
        last = (x, y);
    }
    Some((path, longest, moves))
}

/// A blob's box in picture fractions (cells are an even split: cell `(c, r)` spans `x` from `c / 80` to
/// `(c + 1) / 80` and `y` from `r / 45` to `(r + 1) / 45`).
fn blob_rect(blob: &Blob) -> Rect {
    let x = |c: u16| (f64::from(c) / W as f64) as f32;
    let y = |r: u16| (f64::from(r) / H as f64) as f32;
    Rect::from_corners(
        x(blob.left),
        y(blob.top),
        x(blob.right + 1),
        y(blob.bottom + 1),
    )
    .unwrap_or(Rect {
        x: x(blob.left),
        y: y(blob.top),
        w: 1.0 / W as f32,
        h: 1.0 / H as f32,
    })
}

#[cfg(test)]
#[path = "before.rs"]
pub(crate) mod before;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::motion::{MotionDetector, MotionFrame, MotionParams};
    use sw_geom::CellMask;

    const FRAME_US: Us = 50_000;
    const BASE: f32 = 60.0;

    fn detector(clutter: Clutter) -> MotionDetector {
        MotionDetector::new(MotionParams {
            clutter,
            ..MotionParams::default()
        })
        .unwrap()
    }

    /// A small deterministic generator for the synthetic pictures.
    struct Lcg(u32);

    impl Lcg {
        fn next(&mut self) -> u32 {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            self.0 >> 8
        }

        fn below(&mut self, n: u32) -> u32 {
            self.next() % n
        }
    }

    /// The textured background every scene starts from.
    fn background() -> Vec<f32> {
        let mut rng = Lcg(3);
        (0..CELLS).map(|_| BASE + rng.below(9) as f32).collect()
    }

    /// Foliage: in the cells of columns `cols` and rows `rows`, each cell swings between 40 codes below and above its
    /// background, each with its own period (0.3 to 1 s) and phase, so the patch flickers in place with no travel.
    struct Foliage {
        cells: Vec<(usize, Us, Us)>,
    }

    impl Foliage {
        fn new(cols: std::ops::Range<usize>, rows: std::ops::Range<usize>) -> Foliage {
            let mut rng = Lcg(11);
            let mut cells = Vec::new();
            for y in rows {
                for x in cols.clone() {
                    let period = 300_000 + Us::from(rng.below(700_000));
                    let phase = Us::from(rng.below(1_000_000));
                    cells.push((y * W + x, period, phase));
                }
            }
            Foliage { cells }
        }

        fn draw(&self, means: &mut [f32], bg: &[f32], at_us: Us) {
            for &(i, period, phase) in &self.cells {
                let up = (at_us + phase) % period < period / 2;
                means[i] = bg[i] + if up { 40.0 } else { -40.0 };
            }
        }
    }

    /// A walker: a block of 4 by 8 cells 140 codes brighter than the background, its left edge at `x` cells.
    fn draw_walker(means: &mut [f32], x: f32, top: usize) {
        let left = x.floor() as usize;
        for y in top..top + 8 {
            for col in left..(left + 4).min(W) {
                means[y * W + col] = BASE + 140.0;
            }
        }
    }

    fn kept(frame: &MotionFrame) -> bool {
        !frame.subjects.is_empty()
    }

    /// How long the scene `draw` keeps subjects (filter on) and regions (both) over `[from_us, to_us)`, picture by
    /// picture `step_us` apart: the times of the pictures with subjects and with regions.
    fn run(
        det: &mut MotionDetector,
        from_us: Us,
        to_us: Us,
        step_us: Us,
        mut draw: impl FnMut(&mut [f32], Us),
    ) -> (Vec<Us>, Vec<Us>) {
        let bg = background();
        let mut means = bg.clone();
        let (mut subjects, mut regions) = (Vec::new(), Vec::new());
        let mut at = from_us;
        while at < to_us {
            means.copy_from_slice(&bg);
            draw(&mut means, at);
            let frame = det.update_means(at, &means).unwrap();
            if kept(&frame) {
                subjects.push(at);
            }
            if !frame.regions.is_empty() {
                regions.push(at);
            }
            at += step_us;
        }
        (subjects, regions)
    }

    const SEC: Us = 1_000_000;

    #[test]
    fn foliage_is_kept_until_learned_and_again_after_a_calm_spell_only_if_it_still_moves() {
        let bg = background();
        let foliage = Foliage::new(40..60, 10..30);
        let sway = |m: &mut [f32], at: Us| foliage.draw(m, &bg, at);

        // Without the filter the swaying is motion the whole minute.
        let mut off = detector(Clutter::Off);
        let (_, regions) = run(&mut off, 0, 60 * SEC, FRAME_US, sway);
        assert!(
            regions.iter().filter(|&&t| t >= 40 * SEC).count() > 300,
            "the foliage moves in every second for the old detector"
        );

        // A minute of swaying, then twenty calm minutes (a picture every half second).
        let learned_then_calm = |level| {
            let mut det = detector(level);
            let (kept, _) = run(&mut det, 0, 60 * SEC, FRAME_US, sway);
            let (calm, _) = run(&mut det, 60 * SEC, 1_260 * SEC, SEC / 2, |_, _| {});
            (det, kept, calm)
        };
        for level in [Clutter::Normal, Clutter::Strong] {
            let (mut still, kept, calm) = learned_then_calm(level);
            assert!(
                kept.iter().all(|&t| t < 20 * SEC),
                "{level:?}: learned within 20 s: {:?}",
                kept.last()
            );
            assert!(calm.is_empty(), "{level:?}: a calm spell keeps nothing");
            let (kept, _) = run(&mut still, 1_260 * SEC, 1_320 * SEC, FRAME_US, |_, _| {});
            assert!(kept.is_empty(), "{level:?}: still calm keeps nothing");

            // A calm spell of only a minute does not unlearn it.
            let mut short = detector(level);
            run(&mut short, 0, 60 * SEC, FRAME_US, sway);
            run(&mut short, 60 * SEC, 120 * SEC, SEC / 2, |_, _| {});
            let (kept, _) = run(&mut short, 120 * SEC, 180 * SEC, FRAME_US, sway);
            assert!(
                kept.is_empty(),
                "{level:?}: still learned after a short lull"
            );
        }

        // At the default level new swaying is kept at first, until learned, and again once a calm spell has unlearned
        // it. (Strong learns flicker before in-place motion has lasted long enough to count.)
        let (_, kept, _) = learned_then_calm(Clutter::Normal);
        assert!(
            kept.first().is_some_and(|&t| t < 2 * SEC),
            "new swaying is kept at first: {:?}",
            kept.first()
        );
        let (mut again, _, _) = learned_then_calm(Clutter::Normal);
        let (kept, _) = run(&mut again, 1_260 * SEC, 1_320 * SEC, FRAME_US, sway);
        assert!(
            kept.first().is_some_and(|&t| t < 1_262 * SEC),
            "unlearned swaying is kept again: {:?}",
            kept.first()
        );
        assert!(
            kept.iter().all(|&t| t < 1_280 * SEC),
            "and learned again: {:?}",
            kept.last()
        );
    }

    #[test]
    fn a_door_opening_in_a_still_place_is_kept() {
        // A block of 6 by 12 cells turns 60 codes darker over half a second and stays so: in place, but new.
        for level in [Clutter::Normal, Clutter::Strong] {
            let mut det = detector(level);
            run(&mut det, 0, 5 * SEC, FRAME_US, |_, _| {});
            let (kept, regions) = run(&mut det, 5 * SEC, 15 * SEC, FRAME_US, |m, at| {
                let open = ((at - 5 * SEC) as f32 / 500_000.0).min(1.0);
                for y in 10..22 {
                    for x in 30..36 {
                        m[y * W + x] -= 60.0 * open;
                    }
                }
            });
            let first = kept.first().copied();
            assert!(
                first.is_some_and(|t| t - regions[0] <= SEC + SEC / 10),
                "{level:?}: kept from {first:?}, regions from {:?}",
                regions.first()
            );
        }
    }

    #[test]
    fn scattered_speckles_are_never_kept() {
        let mut rng = Lcg(5);
        let mut speckles = |m: &mut [f32], _at: Us| {
            // 40 speckles a picture, each of 1 to 4 cells (a 2 by 2 block at most), anywhere, gone by the next.
            for _ in 0..40 {
                let x = rng.below(W as u32 - 1) as usize;
                let y = rng.below(H as u32 - 1) as usize;
                let (w, h) = (1 + rng.below(2) as usize, 1 + rng.below(2) as usize);
                for yy in y..y + h {
                    for xx in x..x + w {
                        m[yy * W + xx] = BASE + 120.0;
                    }
                }
            }
        };
        let mut off = detector(Clutter::Off);
        let (_, regions) = run(&mut off, 0, 30 * SEC, FRAME_US, &mut speckles);
        assert!(!regions.is_empty(), "the old detector sees motion in them");
        for level in [Clutter::Normal, Clutter::Strong] {
            let mut det = detector(level);
            let (kept, _) = run(&mut det, 0, 30 * SEC, FRAME_US, &mut speckles);
            assert!(kept.is_empty(), "{level:?}: {} pictures kept", kept.len());
        }
    }

    /// The longest stretch with no subject between the first picture with one and the last picture with regions.
    fn longest_gap(kept: &[Us], regions: &[Us]) -> Us {
        let (Some(&first), Some(&last)) = (kept.first(), regions.last()) else {
            return 0;
        };
        let mut gap = 0;
        let mut prev = first;
        for &t in kept.iter().chain([&last]) {
            gap = gap.max(t - prev);
            prev = t;
        }
        gap
    }

    #[test]
    fn a_walker_is_kept_within_a_second_also_through_busy_foliage() {
        let bg = background();
        let foliage = Foliage::new(30..50, 5..40);
        for level in [Clutter::Normal, Clutter::Strong] {
            // On a still scene, at 6 cells a second.
            let mut det = detector(level);
            run(&mut det, 0, 5 * SEC, FRAME_US, |_, _| {});
            let (kept, regions) = run(&mut det, 5 * SEC, 17 * SEC, FRAME_US, |m, at| {
                draw_walker(m, 2.0 + 6.0 * (at - 5 * SEC) as f32 / 1e6, 20)
            });
            let late = kept[0] - regions[0];
            assert!(late <= SEC, "{level:?}: kept {late} µs after the regions");
            assert!(longest_gap(&kept, &regions) <= SEC / 2, "{level:?}");

            // Through foliage learned for a minute: from the left edge across it, and starting inside it.
            for start in [2.0_f32, 36.0] {
                let mut det = detector(level);
                let sway = |m: &mut [f32], at: Us| foliage.draw(m, &bg, at);
                let (before, _) = run(&mut det, 0, 60 * SEC, FRAME_US, sway);
                assert!(before.iter().all(|&t| t < 30 * SEC), "{level:?}: learned");
                let (kept, regions) = run(&mut det, 60 * SEC, 70 * SEC, FRAME_US, |m, at| {
                    foliage.draw(m, &bg, at);
                    let x = start + 6.0 * (at - 60 * SEC) as f32 / 1e6;
                    if x < 76.0 {
                        draw_walker(m, x, 20);
                    }
                });
                // The foliage's regions run all along: the walker's first picture is the reference.
                assert!(regions.first() == Some(&(60 * SEC)));
                let first = kept.first().copied();
                assert!(
                    first.is_some_and(|t| t <= 61 * SEC),
                    "{level:?} from {start}: first kept at {first:?}"
                );
                let walking: Vec<Us> = kept
                    .iter()
                    .copied()
                    .filter(|&t| {
                        let x = start + 6.0 * (t - 60 * SEC) as f32 / 1e6;
                        x < 76.0
                    })
                    .collect();
                assert!(
                    longest_gap(&walking, &[walking[0], walking[walking.len() - 1]]) <= SEC,
                    "{level:?} from {start}: kept all the way: {walking:?}"
                );
                // Gone with the walker: the foliage alone is not kept.
                let left = 60 * SEC + ((76.0 - start) / 6.0 * 1e6) as Us;
                assert!(
                    kept.iter().all(|&t| t < left + SEC),
                    "{level:?} from {start}: kept after the walker left"
                );
            }
        }
    }

    #[test]
    fn a_walker_in_the_rain_is_kept() {
        for level in [Clutter::Normal, Clutter::Strong] {
            let mut rng = Lcg(21);
            let mut det = detector(level);
            let rain = |m: &mut [f32], rng: &mut Lcg| {
                for _ in 0..40 {
                    let i = rng.below(CELLS as u32) as usize;
                    m[i] = BASE + 120.0;
                }
            };
            run(&mut det, 0, 30 * SEC, FRAME_US, |m, _| rain(m, &mut rng));
            let (kept, regions) = run(&mut det, 30 * SEC, 42 * SEC, FRAME_US, |m, at| {
                rain(m, &mut rng);
                let x = 2.0 + 6.0 * (at - 30 * SEC) as f32 / 1e6;
                if x < 76.0 {
                    draw_walker(m, x, 20);
                }
            });
            let walking: Vec<Us> = kept.iter().copied().filter(|&t| t < 42 * SEC).collect();
            eprintln!(
                "{level:?}: regions {} kept {} first {:?} {:?}",
                regions.len(),
                kept.len(),
                regions.first(),
                kept.first()
            );
            assert!(
                kept.first().is_some_and(|&t| t <= 31 * SEC + SEC / 2),
                "{level:?}: first kept at {:?}",
                kept.first()
            );
            assert!(
                longest_gap(&walking, &[42 * SEC - SEC]) <= SEC,
                "{level:?}: {walking:?}"
            );
        }
    }

    #[test]
    fn a_large_sudden_change_is_not_kept() {
        for level in [Clutter::Normal, Clutter::Strong] {
            // A whole-picture step is no motion even for the old detector.
            let mut det = detector(level);
            run(&mut det, 0, 5 * SEC, FRAME_US, |_, _| {});
            let (kept, regions) = run(&mut det, 5 * SEC, 30 * SEC, FRAME_US, |m, _| {
                m.iter_mut().for_each(|v| *v += 60.0)
            });
            assert!(kept.is_empty() && regions.is_empty(), "{level:?}");

            // The top three fifths brighten by 70 and the rest by 10 (infrared switching on): the old detector sees
            // the bottom as motion for seconds; the filter keeps nothing.
            let switch = |m: &mut [f32], _: Us| {
                for (i, v) in m.iter_mut().enumerate() {
                    *v += if i / W < 27 { 70.0 } else { 10.0 };
                }
            };
            let mut off = detector(Clutter::Off);
            run(&mut off, 0, 5 * SEC, FRAME_US, |_, _| {});
            let (_, regions) = run(&mut off, 5 * SEC, 30 * SEC, FRAME_US, switch);
            assert!(regions.len() > 40, "the old detector: {}", regions.len());
            let mut det = detector(level);
            run(&mut det, 0, 5 * SEC, FRAME_US, |_, _| {});
            let (kept, _) = run(&mut det, 5 * SEC, 30 * SEC, FRAME_US, switch);
            assert!(kept.is_empty(), "{level:?}: {kept:?}");
        }
    }

    #[test]
    fn off_keeps_every_region() {
        let bg = background();
        let foliage = Foliage::new(40..60, 10..30);
        let mut det = detector(Clutter::Off);
        let mut means = bg.clone();
        for n in 0..400 {
            means.copy_from_slice(&bg);
            foliage.draw(&mut means, &bg, n * FRAME_US);
            draw_walker(&mut means, (n as f32 * 0.2) % 70.0, 2);
            let frame = det.update_means(n * FRAME_US, &means).unwrap();
            assert_eq!(frame.subjects, frame.regions);
        }
    }

    /// A vehicle covering 40% of the picture, coming in from the left at 20 cells a second, is
    /// kept and never starts a hold; an infrared switch does, and once the background has settled the cells it
    /// touched are neither busy nor settling.
    #[test]
    fn a_large_subject_is_no_exposure_change_and_an_exposure_change_teaches_nothing() {
        for level in [Clutter::Normal, Clutter::Strong] {
            let mut det = detector(level);
            run(&mut det, 0, 5 * SEC, FRAME_US, |_, _| {});
            let bg = background();
            let mut means = bg.clone();
            let mut kept_on = 0;
            for n in 0..120 {
                let at = 5 * SEC + n * FRAME_US;
                means.copy_from_slice(&bg);
                let left = -36.0 + 20.0 * (n * FRAME_US) as f32 / 1e6;
                for y in 2..42 {
                    for x in left.max(0.0) as usize..((left + 36.0).max(0.0) as usize).min(W) {
                        means[y * W + x] = BASE + 100.0;
                    }
                }
                let frame = det.update_means(at, &means).unwrap();
                kept_on += usize::from(kept(&frame));
                let filter = det.clutter_filter().unwrap();
                assert!(filter.hold_until.is_none(), "{level:?}: a hold at {at}");
            }
            assert!(kept_on > 90, "{level:?}: kept on {kept_on} of 120 pictures");

            let mut det = detector(level);
            run(&mut det, 0, 5 * SEC, FRAME_US, |_, _| {});
            let switch = |m: &mut [f32], _: Us| {
                for (i, v) in m.iter_mut().enumerate() {
                    *v += if i / W < 27 { 70.0 } else { 10.0 };
                }
            };
            run(&mut det, 5 * SEC, 5 * SEC + FRAME_US, FRAME_US, switch);
            assert!(
                det.clutter_filter().unwrap().hold_until.is_some(),
                "{level:?}"
            );
            run(&mut det, 5 * SEC + FRAME_US, 60 * SEC, FRAME_US, switch);
            let filter = det.clutter_filter().unwrap();
            assert!(
                (0..CELLS).all(|i| filter.busy[i] < 0.05
                    && (filter.run[i] == 0.0 || filter.cells[i].settle_until.is_none())),
                "{level:?}: the switch taught nothing"
            );
        }
    }

    /// Learned foliage ages over a gap as a calm spell of that length would age it, every cell's
    /// foreground run ends, and a time going back, a new picture size or a new mask start the filter cold.
    #[test]
    fn learning_ages_over_a_gap_and_starts_cold_after_a_discontinuity() {
        let bg = background();
        let foliage = Foliage::new(40..60, 10..30);
        let sway = |m: &mut [f32], at: Us| foliage.draw(m, &bg, at);
        let busiest = |det: &MotionDetector| {
            det.clutter_filter()
                .unwrap()
                .busy
                .iter()
                .copied()
                .fold(0.0_f32, f32::max)
        };
        let learned = || {
            let mut det = detector(Clutter::Normal);
            run(&mut det, 0, 60 * SEC, FRAME_US, sway);
            assert!(busiest(&det) > 0.9);
            det
        };

        // Ten minutes with no picture: busy falls by e^(-600/300), as over a calm spell.
        let mut det = learned();
        let before = busiest(&det);
        det.update_means(60 * SEC + 600 * SEC, &bg).unwrap();
        let after = busiest(&det);
        assert!(
            (after / before - (-2.0_f32).exp()).abs() < 0.01,
            "{before} -> {after}"
        );
        assert!(
            det.clutter_filter()
                .unwrap()
                .run
                .iter()
                .all(|&run| run == 0.0)
        );

        // A gap of 3 s ages it a little, and keeps it learned.
        let mut det = learned();
        det.update_means(63 * SEC, &bg).unwrap();
        assert!(busiest(&det) > 0.9);

        // Time going back.
        let mut det = learned();
        det.update_means(30 * SEC, &bg).unwrap();
        assert_eq!(busiest(&det), 0.0);

        // A new mask (the same mask again changes nothing).
        let mut det = learned();
        det.set_mask(CellMask::empty(crate::GRID_W, crate::GRID_H))
            .unwrap();
        assert!(busiest(&det) > 0.9);
        let mut mask = CellMask::empty(crate::GRID_W, crate::GRID_H);
        mask.set(0, 0, true);
        det.set_mask(mask).unwrap();
        assert_eq!(busiest(&det), 0.0);

        // A new picture size.
        let mut det = MotionDetector::new(MotionParams {
            clutter: Clutter::Normal,
            ..MotionParams::default()
        })
        .unwrap();
        let picture = |scale: usize, means: &[f32]| {
            let width = W * scale;
            let data: Vec<u8> = (0..width * H * scale)
                .map(|i| means[(i / width / scale) * W + i % width / scale] as u8)
                .collect();
            (data, width)
        };
        let mut means = bg.clone();
        for n in 0..1_200 {
            means.copy_from_slice(&bg);
            sway(&mut means, n * FRAME_US);
            let (data, width) = picture(1, &means);
            let luma = crate::Luma {
                data: &data,
                width,
                height: H,
                stride: width,
            };
            det.update(n * FRAME_US, luma).unwrap();
        }
        assert!(busiest(&det) > 0.9);
        let (data, width) = picture(2, &bg);
        let luma = crate::Luma {
            data: &data,
            width,
            height: H * 2,
            stride: width,
        };
        det.update(60 * SEC, luma).unwrap();
        assert_eq!(busiest(&det), 0.0);
    }

    /// Draws a block of `w` by `h` cells with its left edge at column `x` and top at row `y`, at `value`.
    fn rect(means: &mut [f32], x: usize, y: usize, w: usize, h: usize, value: f32) {
        for row in y..y + h {
            for col in x..(x + w).min(W) {
                means[row * W + col] = value;
            }
        }
    }

    /// At one picture a second an infrared switch still starts a hold (a new foreground cell's run
    /// is already a second long), and the held picture changes no cell's onset rate.
    #[test]
    fn an_exposure_change_at_one_picture_a_second_holds_and_counts_no_onset() {
        let mut det = detector(Clutter::Normal);
        run(&mut det, 0, 10 * SEC, SEC, |_, _| {});
        let rates: Vec<f32> = det.clutter_filter().unwrap().rate.to_vec();
        run(&mut det, 10 * SEC, 11 * SEC, SEC, |m, _| {
            for (i, v) in m.iter_mut().enumerate() {
                *v += if i / W < 27 { 70.0 } else { 10.0 };
            }
        });
        let filter = det.clutter_filter().unwrap();
        assert!(filter.hold_until.is_some(), "a hold");
        let keep = (-1.0_f32 / 10.0).exp();
        assert!(
            filter
                .rate
                .iter()
                .zip(&rates)
                .all(|(rate, &r)| (rate - r * keep).abs() < 1e-6),
            "no onset counted on the held picture"
        );
    }

    /// At one picture a second, a credited walker moves on 4 cells while a counting leaf blob
    /// appears 6.5 cells from where it was; neither overlaps it. The walker, closest to where it was expected, keeps its
    /// track and credit; the leaf takes nothing.
    #[test]
    fn the_blob_closest_to_where_a_track_is_expected_continues_it() {
        let mut det = detector(Clutter::Normal);
        let bg = background();
        run(&mut det, 0, 10 * SEC, SEC, |_, _| {});
        let mut means = bg.clone();
        for k in 0..4 {
            means.copy_from_slice(&bg);
            rect(&mut means, 4 + 4 * k, 16, 4, 8, BASE + 140.0);
            det.update_means(10 * SEC + k as Us * SEC, &means).unwrap();
        }
        let filter = det.clutter_filter().unwrap();
        assert!(
            filter.tracks.iter().any(|k| k.credit_end().is_some()),
            "the walker has earned credit"
        );
        means.copy_from_slice(&bg);
        rect(&mut means, 20, 16, 4, 8, BASE + 140.0);
        rect(&mut means, 16, 12, 3, 3, BASE + 140.0);
        let frame = det.update_means(14 * SEC, &means).unwrap();
        assert_eq!(frame.subjects.len(), 1, "{:?}", frame.subjects);
        assert!(
            frame.subjects[0].x >= 20.0 / W as f32,
            "{:?}",
            frame.subjects
        );
    }

    /// A travelling walker splits into two pieces, the larger first in scan order; both pieces carry
    /// the walker's history.
    #[test]
    fn every_piece_of_a_split_carries_the_history() {
        let mut det = detector(Clutter::Normal);
        let bg = background();
        run(&mut det, 0, 5 * SEC, FRAME_US, |_, _| {});
        let mut means = bg.clone();
        let mut at = 5 * SEC;
        while at < 8 * SEC {
            means.copy_from_slice(&bg);
            let x = 2 + ((at - 5 * SEC) * 6 / SEC) as usize;
            rect(&mut means, x, 16, 4, 8, BASE + 140.0);
            det.update_means(at, &means).unwrap();
            at += FRAME_US;
        }
        means.copy_from_slice(&bg);
        let x = 2 + ((at - 5 * SEC) * 6 / SEC) as usize;
        rect(&mut means, x, 16, 4, 6, BASE + 140.0);
        rect(&mut means, x, 23, 4, 1, BASE + 140.0);
        det.update_means(at, &means).unwrap();
        let filter = det.clutter_filter().unwrap();
        assert_eq!(filter.tracks.len(), 2);
        for track in &filter.tracks {
            assert!(track.history.len() > 2, "{:?}", track.history);
        }
    }

    /// Credit is renewed only by new movement. A walker that stops keeps its credit for
    /// [`CREDIT_US`] after it stopped, not after its old movement leaves the history; a blob born at the edge that jumps
    /// two cells inward in one step and then sits still earns none.
    #[test]
    fn credit_needs_new_movement() {
        let mut det = detector(Clutter::Normal);
        let bg = background();
        run(&mut det, 0, 5 * SEC, FRAME_US, |_, _| {});
        let mut means = bg.clone();
        let mut at = 5 * SEC;
        let stop = 8 * SEC;
        while at < 14 * SEC {
            means.copy_from_slice(&bg);
            let x = 2 + ((at.min(stop) - 5 * SEC) * 6 / SEC) as usize;
            rect(&mut means, x, 16, 4, 8, BASE + 140.0);
            det.update_means(at, &means).unwrap();
            at += FRAME_US;
        }
        let ends: Vec<Option<Us>> = det
            .clutter_filter()
            .unwrap()
            .tracks
            .iter()
            .map(Track::credit_end)
            .collect();
        assert!(
            ends.iter()
                .all(|e| e.is_some_and(|t| t <= stop + CREDIT_US + SEC / 2)),
            "credit from the last movement: {ends:?}"
        );

        let mut det = detector(Clutter::Normal);
        run(&mut det, 0, 5 * SEC, FRAME_US, |_, _| {});
        let mut at = 5 * SEC;
        while at < 8 * SEC {
            means.copy_from_slice(&bg);
            let x = if at < 5 * SEC + 300_000 { 0 } else { 2 };
            rect(&mut means, x, 16, 4, 8, BASE + 140.0);
            det.update_means(at, &means).unwrap();
            assert!(
                det.clutter_filter()
                    .unwrap()
                    .tracks
                    .iter()
                    .all(|k| k.credit_end().is_none()),
                "no credit at {at}"
            );
            at += FRAME_US;
        }
    }

    /// A forward gap from the earliest time there is, and a walk at negative times, as the motion
    /// model takes them.
    #[test]
    fn any_time_the_motion_model_takes_works() {
        let mut det = detector(Clutter::Normal);
        det.update_means(Us::MIN, &background()).unwrap();
        det.update_means(0, &background()).unwrap();

        let mut det = detector(Clutter::Normal);
        let (kept, _) = run(&mut det, -60 * SEC, -40 * SEC, FRAME_US, |m, at| {
            if at >= -55 * SEC {
                draw_walker(m, 2.0 + 6.0 * (at + 55 * SEC) as f32 / 1e6, 20);
            }
        });
        assert!(
            kept.first().is_some_and(|&t| t <= -54 * SEC) && kept.len() > 150,
            "{} kept from {:?}",
            kept.len(),
            kept.first()
        );
    }

    #[test]
    fn levels_are_named() {
        for level in [Clutter::Off, Clutter::Normal, Clutter::Strong] {
            assert_eq!(Clutter::named(level.name()), Some(level));
        }
        assert_eq!(Clutter::named("Normal"), None);
        assert_eq!(Clutter::default(), Clutter::Off);
    }
}
