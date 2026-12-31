//! Native-resolution tiles of the main stream (tiled replay and close-up looks): where a detector run's tiles go, and
//! one list of boxes from them and the full picture. The live runtime and the replay both use this module, through
//! [`crate::CameraStep::plan_tiles`], [`cut`] and [`detect`], so a replay describes what a live camera gets.
//!
//! The rule:
//!
//! 1. Tiles go first where a small person or animal is being tracked, so one found in a tile is still seen when it
//!    stops moving; then where the picture moved since the last run. Nothing is looked at where nothing happens.
//! 2. Boxes one tile can hold are looked at together ([`groups`]), the group of the most boxes first.
//! 3. A tile sits on a fixed grid ([`GRID_PX`]), so the same place is cut the same way run after run. A tile that
//!    followed its subject exactly gave parked cars at its edges a slightly different box each run.
//! 4. A run that asked for fewer tiles than it may have spends the rest where the picture changed too little to count as
//!    motion ([`Stirs`]): a person far off covers a cell or two of the motion
//!    grid, so nothing else would ever ask for a tile over them. What changes slightly all the time (a clock on the picture,
//!    lights, a branch) is learned and left out. Such a tile finds people, animals and two-wheelers only.
//! 5. A box cut by a tile's inner edge is dropped ([`merge_detections`]): the tile was placed around something else, and
//!    the full picture sees anything large.

use std::collections::VecDeque;
use std::time::Instant;

use sw_geom::{BICYCLE, CellMask, ClassCode, MOTORCYCLE, Rect, VEHICLE, parent, same_parent};
use sw_vision::{ClassMap, Detector, Picture, RawDetection, VisionError};

/// Native tile side in pixels (640×640).
pub const TILE_SIDE: u16 = 640;
/// Maximum tiles allowed per detector run.
pub const MAX_TILES: u8 = 4;
/// The most native pixels between two neighbouring places a tile may take, across and down.
pub const GRID_PX: u16 = 160;
/// Room left around a tracked box, in native pixels, for it to move before the run.
const TRACK_MARGIN_PX: f64 = 32.0;
/// Boxes considered for placing one run's tiles; more than this is motion all over the picture.
const MAX_WANTS: usize = 64;
/// Distance in native pixels from an inner tile edge that marks a detection as edge-cut.
pub const EDGE_CUT_PX: f64 = 4.0;
/// Room a tile must leave between what it is placed for and its inner edges, in native pixels: past [`EDGE_CUT_PX`], where
/// the box would be dropped as cut.
const CLEAR_PX: f64 = EDGE_CUT_PX + 1.0;
/// Room each thing has when several share a tile, or when it is left to a tile placed for another: what is found is often
/// a little larger than what moved. Something that needs a tile's whole width still has one of its own, with [`CLEAR_PX`].
const SHARE_PX: f64 = 16.0;
/// IoU of one class's boxes in two views above which duplicate detections merge, keeping the higher confidence.
pub const MERGE_IOU: f32 = 0.5;

/// One native-resolution tile cut from a decoded main-stream picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TilePlacement {
    /// Even left edge in native pixels.
    pub x: u16,
    /// Even top edge in native pixels.
    pub y: u16,
    /// Even tile width in native pixels (640 unless the native picture is narrower).
    pub width: u16,
    /// Even tile height in native pixels (640 unless the native picture is shorter).
    pub height: u16,
    /// Native picture width in pixels.
    pub native_width: u16,
    /// Native picture height in pixels.
    pub native_height: u16,
    /// Whether nothing asked for this tile: it is a run's spare one, over a change too small to count
    /// as motion ([`Stirs::look`]).
    pub spare: bool,
}

/// Which picture produced a detection during a tiled detector run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DetectionSource {
    /// The scaled full-frame analysis picture.
    Full,
    /// Native-resolution tile `index`.
    Tile(usize),
}

/// A raw detection mapped into analysis-picture coordinates together with its source and inner-edge flag.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TaggedDetection {
    /// Detection in normalised analysis-picture coordinates.
    pub raw: RawDetection,
    /// Full picture or tile index.
    pub source: DetectionSource,
    /// True when the detection lies within [`EDGE_CUT_PX`] native pixels of an inner edge of its tile.
    pub edge_cut: bool,
}

/// Native pixel rectangle used internally while planning tiles.
#[derive(Clone, Copy, Debug)]
struct PixelBox {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

impl PixelBox {
    fn from_rect(r: Rect, native_width: u16, native_height: u16) -> Self {
        let nw = f64::from(native_width);
        let nh = f64::from(native_height);
        let x0 = (f64::from(r.x) * nw).clamp(0.0, nw);
        let y0 = (f64::from(r.y) * nh).clamp(0.0, nh);
        let x1 = (f64::from(r.right()) * nw).clamp(x0, nw);
        let y1 = (f64::from(r.bottom()) * nh).clamp(y0, nh);
        Self { x0, y0, x1, y1 }
    }

    fn width(self) -> f64 {
        self.x1 - self.x0
    }

    fn height(self) -> f64 {
        self.y1 - self.y0
    }

    fn area(self) -> f64 {
        self.width() * self.height()
    }

    /// Grown by `by` pixels on every side, within the picture.
    fn grown(self, by: f64, native_width: u16, native_height: u16) -> Self {
        Self {
            x0: (self.x0 - by).max(0.0),
            y0: (self.y0 - by).max(0.0),
            x1: (self.x1 + by).min(f64::from(native_width)),
            y1: (self.y1 + by).min(f64::from(native_height)),
        }
    }

    fn union(self, other: Self) -> Self {
        Self {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
    }

    fn covered_by(self, tile: &TilePlacement) -> bool {
        let (w, h) = (tile.native_width, tile.native_height);
        shows(self.x0, self.x1, tile.x, tile.width, w, SHARE_PX)
            && shows(self.y0, self.y1, tile.y, tile.height, h, SHARE_PX)
    }
}

/// Precision slack in native pixels for converting normalised `f32` box coordinates.
fn coord_tol(native_side: u16) -> f64 {
    (4.0 * f64::from(f32::EPSILON) * f64::from(native_side)).max(1e-3)
}

/// Whether a tile of `tile` pixels at `at`, along a side of `native` pixels, starts and ends inside the picture rather
/// than at its edge. Tiles are even, so the last one of an odd side stops a pixel short and counts as reaching the edge.
fn inner_ends(at: u16, tile: u16, native: u16) -> (bool, bool) {
    let end = u32::from(at) + u32::from(tile);
    (at > 0, end + 1 < u32::from(native))
}

/// Whether a tile of `tile` pixels at `at`, along a side of `native` pixels, shows all of `[r0, r1]` with
/// `clear` pixels to spare at each end inside the picture, so a box found there is not cut.
fn shows(r0: f64, r1: f64, at: u16, tile: u16, native: u16, clear: f64) -> bool {
    let tol = coord_tol(native);
    let (inner_start, inner_end) = inner_ends(at, tile, native);
    let start = f64::from(at) + if inner_start { clear } else { 0.0 };
    let end = if inner_end {
        f64::from(at) + f64::from(tile) - clear
    } else {
        f64::from(native)
    };
    r0 >= start - tol && r1 <= end + tol
}

/// The place on the grid for a tile of `tile` pixels along a side of `native` pixels that holds `[r0, r1]` and is nearest
/// to centred on it; `None` when no place holds it. Places are even, at most [`GRID_PX`] apart, and take in both ends of
/// the side.
fn grid_origin(r0: f64, r1: f64, tile: u16, native: u16) -> Option<u16> {
    // Even, so a place at the far end is even too: a picture with an odd side loses its last pixel.
    let last = native.saturating_sub(tile) & !1;
    let steps = last.div_ceil(GRID_PX).max(1);
    let ideal = (r0 + r1) * 0.5 - f64::from(tile) * 0.5;
    let mut best: Option<(f64, u16)> = None;
    for i in 0..=steps {
        let at = (u32::from(last) * u32::from(i) / u32::from(steps)) as u16 & !1;
        let off = (f64::from(at) - ideal).abs();
        if shows(r0, r1, at, tile, native, CLEAR_PX) && best.is_none_or(|(b, _)| off < b) {
            best = Some((off, at));
        }
    }
    best.map(|(_, at)| at)
}

/// The longest stretch some place on the grid shows with [`SHARE_PX`] to spare wherever it lies, for a tile of `tile` pixels along a side of
/// `native` pixels. Where the tile takes in the whole side there is one place, and it shows everything.
fn always_shown(tile: u16, native: u16) -> f64 {
    let last = native.saturating_sub(tile) & !1;
    if last == 0 {
        f64::from(native)
    } else {
        f64::from(tile) - f64::from(last.min(GRID_PX)) - 2.0 * SHARE_PX + coord_tol(native)
    }
}

/// Gathers `boxes` into groups a `tile` (width, height) can hold wherever the grid puts it on a `native` picture, joining
/// the two whose union is smallest until no two fit together. Boxes no place holds are left out: the full picture
/// sees them. The group of the most boxes comes first, then the largest.
fn groups(
    boxes: impl Iterator<Item = PixelBox>,
    tile: (u16, u16),
    native: (u16, u16),
) -> Vec<PixelBox> {
    let most = (
        always_shown(tile.0, native.0),
        always_shown(tile.1, native.1),
    );
    let mut out: Vec<(PixelBox, usize)> = boxes
        .filter(|b| {
            b.width() > 0.0
                && b.height() > 0.0
                && grid_origin(b.x0, b.x1, tile.0, native.0).is_some()
                && grid_origin(b.y0, b.y1, tile.1, native.1).is_some()
        })
        .take(MAX_WANTS)
        .map(|b| (b, 1))
        .collect();
    loop {
        let mut best: Option<(f64, usize, usize)> = None;
        for i in 0..out.len() {
            for j in (i + 1)..out.len() {
                let union = out[i].0.union(out[j].0);
                if union.width() <= most.0
                    && union.height() <= most.1
                    && best.is_none_or(|(area, _, _)| union.area() < area)
                {
                    best = Some((union.area(), i, j));
                }
            }
        }
        let Some((_, i, j)) = best else { break };
        // `j` is after `i`, so removing it leaves `i` where it was.
        let (other, count) = out.swap_remove(j);
        out[i] = (out[i].0.union(other), out[i].1 + count);
    }
    out.sort_by(|(a, n), (b, m)| {
        m.cmp(n)
            .then_with(|| b.area().total_cmp(&a.area()))
            .then_with(|| a.y0.total_cmp(&b.y0))
            .then_with(|| a.x0.total_cmp(&b.x0))
    });
    out.into_iter().map(|(b, _)| b).collect()
}

/// Places up to `max_tiles` tiles (at most [`MAX_TILES`]) on a `native_width`×`native_height` picture: over the `tracks`
/// boxes first, then over the motion `regions`, both in fractions of the picture. A place an earlier tile holds is not
/// looked at twice, and with nothing to look at there are no tiles. A picture no larger than one tile gets none: the
/// full picture already shows it.
pub fn plan_tiles(
    native_width: u16,
    native_height: u16,
    max_tiles: u8,
    tracks: &[Rect],
    regions: &[Rect],
) -> Vec<TilePlacement> {
    let limit = usize::from(max_tiles.min(MAX_TILES));
    let mut tiles: Vec<TilePlacement> = Vec::with_capacity(limit);
    let Some(side) = tile_side(native_width, native_height).filter(|_| limit > 0) else {
        return tiles;
    };
    let native = (native_width, native_height);
    let pixels = |r: &Rect| PixelBox::from_rect(*r, native.0, native.1);
    let tracked = groups(
        tracks
            .iter()
            .map(|r| pixels(r).grown(TRACK_MARGIN_PX, native.0, native.1)),
        side,
        native,
    );
    let moved = groups(regions.iter().map(pixels), side, native);
    let wants = tracked.iter().chain(&moved);
    place(wants, side, native, limit, false, &mut tiles);
    tiles
}

/// A tile's width and height on a `native_width`×`native_height` picture; `None` when the picture is no larger than one tile.
fn tile_side(native_width: u16, native_height: u16) -> Option<(u16, u16)> {
    let side = (
        TILE_SIDE.min(native_width) & !1,
        TILE_SIDE.min(native_height) & !1,
    );
    let larger = native_width > TILE_SIDE || native_height > TILE_SIDE;
    (larger && side.0 > 0 && side.1 > 0).then_some(side)
}

/// Adds a tile of `side` on the grid for each of `wants` no tile shows yet, up to `limit` tiles in all.
fn place<'a>(
    wants: impl Iterator<Item = &'a PixelBox>,
    side: (u16, u16),
    native: (u16, u16),
    limit: usize,
    spare: bool,
    tiles: &mut Vec<TilePlacement>,
) {
    for want in wants {
        if tiles.len() >= limit {
            break;
        }
        if tiles.iter().any(|t| want.covered_by(t)) {
            continue;
        }
        if let (Some(x), Some(y)) = (
            grid_origin(want.x0, want.x1, side.0, native.0),
            grid_origin(want.y0, want.y1, side.1, native.1),
        ) && !tiles.iter().any(|t| (t.x, t.y) == (x, y))
        {
            tiles.push(TilePlacement {
                x,
                y,
                width: side.0,
                height: side.1,
                native_width: native.0,
                native_height: native.1,
                spare,
            });
        }
    }
}

/// How far back a spare tile looks for small changes, in microseconds: the time between two runs of a quiet camera.
const STIR_WINDOW_US: i64 = 1_000_000;
/// How long small changes are kept, in microseconds, so a run that waited for the detector still finds its own.
const STIR_KEEP_US: i64 = 3_000_000;
/// Pictures of the window a cell must have changed in to count; noise seldom changes the same cell twice.
const STIR_PICTURES: usize = 2;
/// A cell that changed slightly in more than this share of the time lately does so by habit (a clock drawn on the picture, a
/// string of lights, a branch) and is no reason to look closer. Someone who walks by is in a cell for a second or two.
const HABIT_SHARE: f32 = 0.05;
/// How far back that share looks, as a time constant in seconds.
const HABIT_S: f32 = 120.0;
/// Room left around a small change, in native pixels: a person far off is larger than the part of them that stands out.
const STIR_MARGIN_PX: f64 = 48.0;

/// Where the picture changed a little, by the cells of the motion grid, in the last few seconds
/// ([`sw_motion::MotionDetector::slight`]): too little to count as motion, as with a person far off, who covers a cell or two. A run's spare tiles look there ([`Stirs::look`]).
#[derive(Clone, Debug, Default)]
pub struct Stirs {
    /// Picture times and the cells that differed from the background then, oldest first.
    pictures: VecDeque<(i64, CellMask)>,
    /// The share of the time lately each cell changed slightly, row by row ([`HABIT_SHARE`]).
    habit: Vec<f32>,
    /// The motion detector's reference the pictures were compared with ([`sw_motion::MotionDetector::reference`]).
    reference: u64,
    /// When each place on the grid was last looked at, whatever asked for it.
    looks: Vec<(TilePlacement, i64)>,
}

impl Stirs {
    /// Forgets everything: the camera shows another scene now, or may, after a time without pictures; or what is masked has
    /// changed.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Takes the cells that differ a little or more from the background in the picture at `at_us`, and the motion detector's
    /// `reference` they were found with. Another reference (a gap, a new picture size), another grid or a time going back
    /// starts afresh: what was learned says nothing about the pictures after.
    pub fn saw(&mut self, at_us: i64, mut cells: CellMask, reference: u64) {
        let grid = (cells.cols(), cells.rows());
        if self.pictures.back().is_some_and(|(last, before)| {
            at_us < *last || (before.cols(), before.rows()) != grid || self.reference != reference
        }) {
            self.clear();
        }
        self.reference = reference;
        self.leave_out_habits(at_us, &mut cells);
        self.pictures.push_back((at_us, cells));
        while self
            .pictures
            .front()
            .is_some_and(|&(first, _)| at_us - first > STIR_KEEP_US)
        {
            self.pictures.pop_front();
        }
    }

    /// Learns which cells change from `cells`, the picture's at `at_us`, and takes those that do so by habit out of them.
    fn leave_out_habits(&mut self, at_us: i64, cells: &mut CellMask) {
        let (cols, rows) = (cells.cols(), cells.rows());
        self.habit
            .resize(usize::from(cols) * usize::from(rows), 0.0);
        // Over a gap the motion detector carried on through, nothing says what the cells did meanwhile.
        let dt = self
            .pictures
            .back()
            .map_or(0, |&(last, _)| (at_us - last).min(1_000_000));
        let step = 1.0 - (-(dt as f32) / 1e6 / HABIT_S).exp();
        for row in 0..rows {
            for col in 0..cols {
                let Some(share) = self
                    .habit
                    .get_mut(usize::from(row) * usize::from(cols) + usize::from(col))
                else {
                    continue;
                };
                let now = if cells.get(col, row) { 1.0 } else { 0.0 };
                *share += step * (now - *share);
                if *share > HABIT_SHARE {
                    cells.set(col, row, false);
                }
            }
        }
    }

    /// The boxes, in cells, around cells that touch and that changed in the second up to `at_us`, and the grid's size.
    fn clumps(&self, at_us: i64) -> (Vec<PixelBox>, (u16, u16)) {
        let window: Vec<&CellMask> = self
            .pictures
            .iter()
            .filter(|&&(t, _)| t <= at_us && at_us - t < STIR_WINDOW_US)
            .map(|(_, cells)| cells)
            .collect();
        let Some(last) = window.last() else {
            return (Vec::new(), (0, 0));
        };
        let (cols, rows) = (last.cols(), last.rows());
        let mut left = CellMask::empty(cols, rows);
        for row in 0..rows {
            for col in 0..cols {
                let times = window.iter().filter(|m| m.get(col, row)).count();
                left.set(col, row, times >= STIR_PICTURES);
            }
        }
        let mut out = Vec::new();
        for row in 0..rows {
            for col in 0..cols {
                if !left.get(col, row) {
                    continue;
                }
                let mut clump: Option<PixelBox> = None;
                let mut next = vec![(col, row)];
                left.set(col, row, false);
                while let Some((c, r)) = next.pop() {
                    let cell = PixelBox {
                        x0: f64::from(c),
                        y0: f64::from(r),
                        x1: f64::from(c) + 1.0,
                        y1: f64::from(r) + 1.0,
                    };
                    clump = Some(clump.map_or(cell, |b| b.union(cell)));
                    for near_r in r.saturating_sub(1)..=(r + 1).min(rows - 1) {
                        for near_c in c.saturating_sub(1)..=(c + 1).min(cols - 1) {
                            if left.get(near_c, near_r) {
                                left.set(near_c, near_r, false);
                                next.push((near_c, near_r));
                            }
                        }
                    }
                }
                out.extend(clump);
            }
        }
        (out, (cols, rows))
    }

    /// Fills `tiles` up to `max_tiles` with places where the picture changed a little in the second before `at_us` and that
    /// no tile there shows. When there are more places than tiles, those not looked at for longest go first, whichever
    /// run looked and why, so one place that keeps changing does not keep the tile to itself. Call it for the runs whose
    /// tiles are used only: it remembers where they looked.
    pub fn look(
        &mut self,
        at_us: i64,
        native_width: u16,
        native_height: u16,
        max_tiles: u8,
        tiles: &mut Vec<TilePlacement>,
    ) {
        let limit = usize::from(max_tiles.min(MAX_TILES));
        let Some(side) = tile_side(native_width, native_height).filter(|_| limit > 0) else {
            return;
        };
        let native = (native_width, native_height);
        self.looks
            .retain(|(t, _)| (t.native_width, t.native_height) == native);
        if tiles.len() < limit {
            let (clumps, (cols, rows)) = self.clumps(at_us);
            let (sx, sy) = (
                f64::from(native.0) / f64::from(cols.max(1)),
                f64::from(native.1) / f64::from(rows.max(1)),
            );
            let mut wants = groups(
                clumps.into_iter().map(|b| {
                    PixelBox {
                        x0: b.x0 * sx,
                        y0: b.y0 * sy,
                        x1: b.x1 * sx,
                        y1: b.y1 * sy,
                    }
                    .grown(STIR_MARGIN_PX, native.0, native.1)
                }),
                side,
                native,
            );
            wants.sort_by_key(|want| {
                self.looks
                    .iter()
                    .filter(|(t, _)| want.covered_by(t))
                    .map(|&(_, at)| at)
                    .max()
            });
            place(wants.iter(), side, native, limit, true, tiles);
        }
        for tile in tiles.iter() {
            match self
                .looks
                .iter_mut()
                .find(|(t, _)| (t.x, t.y) == (tile.x, tile.y))
            {
                Some((_, at)) => *at = at_us,
                None => self.looks.push((*tile, at_us)),
            }
        }
    }
}

/// One tile of a detector run: a view of the native picture (no pixels are copied) and where it was cut from.
pub struct TileCrop {
    /// The tile's pixels.
    pub picture: Picture,
    /// Where it lies in the native picture.
    pub placement: TilePlacement,
}

/// Cuts `placements` out of `native`. A placement that does not lie inside the picture is left out.
pub fn cut(native: &Picture, placements: &[TilePlacement]) -> Vec<TileCrop> {
    placements
        .iter()
        .filter_map(|&placement| {
            let picture = native
                .crop(placement.x, placement.y, placement.width, placement.height)
                .ok()?;
            Some(TileCrop { picture, placement })
        })
        .collect()
}

/// One detector run over the full picture and its tiles.
#[derive(Debug)]
pub struct TiledRun {
    /// The raw detections in full-picture coordinates, one per object, or the first call's error.
    pub result: Result<Vec<RawDetection>, VisionError>,
    /// Calls on the full picture that succeeded (0 or 1).
    pub full_calls: u64,
    /// Calls on tiles that succeeded.
    pub tile_calls: u64,
    /// Time in the full-picture call, in microseconds.
    pub full_time_us: u64,
    /// Time in the tile calls, in microseconds.
    pub tile_time_us: u64,
}

/// Runs `detector` on `picture`, then on each tile, and merges the boxes ([`merge_detections`]). Without tiles the full
/// picture's detections are returned exactly as the detector gave them. The first call that fails ends the run.
pub fn detect(
    detector: &mut dyn Detector,
    picture: &Picture,
    tiles: &[TileCrop],
    classes: &ClassMap,
    min_confidence: f32,
) -> TiledRun {
    let mut run = TiledRun {
        result: Ok(Vec::new()),
        full_calls: 0,
        tile_calls: 0,
        full_time_us: 0,
        tile_time_us: 0,
    };
    let started = Instant::now();
    let full = match detector.detect(picture) {
        Ok(raw) => raw,
        Err(e) => {
            run.result = Err(e);
            return run;
        }
    };
    run.full_calls = 1;
    run.full_time_us = elapsed_us(started);
    if tiles.is_empty() {
        run.result = Ok(full);
        return run;
    }
    let mut tiled = Vec::new();
    for (index, tile) in tiles.iter().enumerate() {
        let started = Instant::now();
        let raw = match detector.detect(&tile.picture) {
            Ok(raw) => raw,
            Err(e) => {
                run.result = Err(e);
                return run;
            }
        };
        run.tile_calls = run.tile_calls.saturating_add(1);
        run.tile_time_us = run.tile_time_us.saturating_add(elapsed_us(started));
        tiled.extend(
            raw.into_iter()
                .filter(|det| !tile.placement.spare || spare_finds(classes.map(det.label)))
                .filter_map(|det| map_tile_detection(&tile.placement, index, det)),
        );
    }
    run.result = Ok(merge_detections(full, tiled, classes, min_confidence));
    run
}

fn elapsed_us(since: Instant) -> u64 {
    u64::try_from(since.elapsed().as_micros()).unwrap_or(u64::MAX)
}

/// Whether a tile nobody asked for ([`TilePlacement::spare`]) may report `class`: people, animals and two-wheelers (a rider
/// is found by both). The whole picture sees anything the size of a car, and a car half behind another comes out a little
/// different in each view, which looks like movement.
fn spare_finds(class: Option<ClassCode>) -> bool {
    class.is_some_and(|c| parent(c) != VEHICLE || c == BICYCLE || c == MOTORCYCLE)
}

/// Maps a raw detection from `tile`-local normalised coordinates back into analysis-picture coordinates, marking
/// whether the box lies within [`EDGE_CUT_PX`] native pixels of an inner edge of `tile`.
pub fn map_tile_detection(
    tile: &TilePlacement,
    tile_index: usize,
    det: RawDetection,
) -> Option<TaggedDetection> {
    if tile.native_width == 0 || tile.native_height == 0 || tile.width == 0 || tile.height == 0 {
        return None;
    }
    let tw = f64::from(tile.width);
    let th = f64::from(tile.height);
    let nw = f64::from(tile.native_width);
    let nh = f64::from(tile.native_height);

    let dx0 = f64::from(det.rect.x) * tw;
    let dy0 = f64::from(det.rect.y) * th;
    let dx1 = f64::from(det.rect.right()) * tw;
    let dy1 = f64::from(det.rect.bottom()) * th;

    let tol_x = coord_tol(tile.width);
    let tol_y = coord_tol(tile.height);
    let (left, right) = inner_ends(tile.x, tile.width, tile.native_width);
    let (top, bottom) = inner_ends(tile.y, tile.height, tile.native_height);
    let edge_cut = left && dx0 <= EDGE_CUT_PX + tol_x
        || top && dy0 <= EDGE_CUT_PX + tol_y
        || right && tw - dx1 <= EDGE_CUT_PX + tol_x
        || bottom && th - dy1 <= EDGE_CUT_PX + tol_y;

    let ax0 = ((f64::from(tile.x) + dx0) / nw).clamp(0.0, 1.0);
    let ay0 = ((f64::from(tile.y) + dy0) / nh).clamp(0.0, 1.0);
    let ax1 = ((f64::from(tile.x) + dx1) / nw).clamp(0.0, 1.0);
    let ay1 = ((f64::from(tile.y) + dy1) / nh).clamp(0.0, 1.0);
    let rect = Rect::from_corners(ax0 as f32, ay0 as f32, ax1 as f32, ay1 as f32).ok()?;
    Some(TaggedDetection {
        raw: RawDetection {
            rect,
            confidence: det.confidence,
            label: det.label,
        },
        source: DetectionSource::Tile(tile_index),
        edge_cut,
    })
}

/// Deduplicates detections across different views with one-to-one matching per view pair.
///
/// Two detections from different views are a candidate match when their IoU is at least [`MERGE_IOU`] and their labels
/// map to the same class or two kinds of one (a car and a truck, a cat and a dog), as the tracker's own duplicate rule
/// has it: one thing's label often differs between the scaled picture and a tile.
/// Candidate matches are processed in descending IoU order (breaking ties by higher combined confidence). A match is
/// accepted only when merging the two detections' clusters would not place two detections from the same view in one
/// cluster (which ensures each detection matches at most one detection per other view and detections from the same
/// view never suppress each other). Each resulting cluster keeps its highest-confidence member.
fn deduplicate_across_views(
    items: Vec<TaggedDetection>,
    classes: &ClassMap,
) -> Vec<TaggedDetection> {
    let n = items.len();
    if n <= 1 {
        return items;
    }

    let class: Vec<_> = items.iter().map(|d| classes.map(d.raw.label)).collect();
    let alike = |i: usize, j: usize| matches!((class[i], class[j]), (Some(a), Some(b)) if same_parent(a, b));
    let mut pairs: Vec<(f32, f32, usize, usize)> = Vec::new();
    for i in 0..n {
        for j in (i + 1)..n {
            if items[i].source == items[j].source || !alike(i, j) {
                continue;
            }
            let iou = items[i].raw.rect.iou(items[j].raw.rect);
            if iou >= MERGE_IOU {
                let combined_conf = items[i].raw.confidence + items[j].raw.confidence;
                pairs.push((iou, combined_conf, i, j));
            }
        }
    }
    pairs.sort_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| b.1.total_cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.3.cmp(&b.3))
    });

    let mut parent: Vec<usize> = (0..n).collect();
    let mut cluster_views: Vec<Vec<DetectionSource>> =
        items.iter().map(|d| vec![d.source]).collect();

    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }

    for (_, _, i, j) in pairs {
        let ri = find(&mut parent, i);
        let rj = find(&mut parent, j);
        if ri == rj {
            continue;
        }
        let shares_view = cluster_views[ri]
            .iter()
            .any(|v| cluster_views[rj].contains(v));
        if shares_view {
            continue;
        }
        parent[rj] = ri;
        let moved = std::mem::take(&mut cluster_views[rj]);
        cluster_views[ri].extend(moved);
    }

    let mut best: Vec<Option<usize>> = vec![None; n];
    for i in 0..n {
        let r = find(&mut parent, i);
        let replace = match best[r] {
            None => true,
            Some(prev) => items[i]
                .raw
                .confidence
                .total_cmp(&items[prev].raw.confidence)
                .then_with(|| items[prev].source.cmp(&items[i].source))
                .is_gt(),
        };
        if replace {
            best[r] = Some(i);
        }
    }

    best.into_iter().flatten().map(|idx| items[idx]).collect()
}

/// Merges raw detections from the full picture and any tiles before class mapping and tracking.
///
/// Detections below `min_confidence` (or with non-finite confidence), and labels `classes` ignores, are discarded first, so
/// what `ClassMap::apply` will drop cannot match anything. A detection cut by its tile's inner edge is dropped: it is part of
/// something the tile was not placed for, and its box changes with the tile's place. What is left is deduplicated across
/// views at IoU 0.5 with one-to-one matching per view pair ([`deduplicate_across_views`]).
pub fn merge_detections(
    full: Vec<RawDetection>,
    tiled: Vec<TaggedDetection>,
    classes: &ClassMap,
    min_confidence: f32,
) -> Vec<RawDetection> {
    let whole: Vec<TaggedDetection> = full
        .into_iter()
        .map(|raw| TaggedDetection {
            raw,
            source: DetectionSource::Full,
            edge_cut: false,
        })
        .chain(tiled)
        .filter(|d| {
            !d.edge_cut
                && d.raw.confidence.is_finite()
                && d.raw.confidence >= min_confidence
                && classes.map(d.raw.label).is_some()
        })
        .collect();
    let mut kept = deduplicate_across_views(whole, classes);
    kept.sort_by(|a, b| {
        b.raw
            .confidence
            .total_cmp(&a.raw.confidence)
            .then_with(|| a.source.cmp(&b.source))
    });
    kept.into_iter().map(|d| d.raw).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect::new(x, y, w, h).unwrap()
    }

    fn raw(x: f32, y: f32, w: f32, h: f32, confidence: f32, label: u32) -> RawDetection {
        RawDetection {
            rect: rect(x, y, w, h),
            confidence,
            label,
        }
    }

    /// Person, car, truck, cat and dog as the COCO map has them, a second vehicle code, and one label ignored.
    fn classes() -> ClassMap {
        ClassMap::from_toml(
            "[labels]\n1 = 1\n2 = 3\n3 = 2\n8 = 2\n17 = 302\n18 = 303\n62 = \"ignore\"\n",
        )
        .unwrap()
    }

    /// The native pixels `r` covers on a `w`×`h` picture are all inside `t`.
    fn holds(t: &TilePlacement, r: Rect, (w, h): (u16, u16)) -> bool {
        PixelBox::from_rect(r, w, h).covered_by(t)
    }

    #[test]
    fn a_tile_sits_on_the_grid_near_what_moved_and_stays_there_while_it_moves_a_little() {
        let at = |x: f32| {
            let region = rect(x, 0.49, 0.02, 0.02);
            let tiles = plan_tiles(3840, 2160, 4, &[], &[region]);
            assert_eq!(tiles.len(), 1);
            let t = tiles[0];
            assert!(holds(&t, region, (3840, 2160)), "{t:?}");
            assert_eq!((t.width, t.height, t.x % 2, t.y % 2), (640, 640, 0, 0));
            // Within one grid step of centred.
            let centre = (f64::from(x) + 0.01) * 3840.0;
            assert!((f64::from(t.x) + 320.0 - centre).abs() <= f64::from(GRID_PX));
            (t.x, t.y)
        };
        // 1,600 is a place on the grid (3,200 in 20 steps); 25 native pixels to the side is still nearest to it.
        assert_eq!(at(0.49), (1600, 760));
        assert_eq!(at(0.4965), (1600, 760));
        assert_ne!(at(0.55), (1600, 760));
    }

    #[test]
    fn every_place_up_to_the_grid_room_is_held_by_some_tile_edges_included() {
        for size in [
            (3840, 2160),
            (1920, 1080),
            (2560, 1440),
            (2688, 1520),
            (1280, 720),
            (2304, 1296),
        ] {
            // The largest group the grid always has a place for: a tile less a grid step and the room at both ends.
            let most = 640.0 - 160.0 - 2.0 * SHARE_PX as f32;
            let (w, h) = (most / f32::from(size.0), most / f32::from(size.1));
            for i in 0..=40u8 {
                let f = f32::from(i) / 40.0;
                let region = rect(f * (1.0 - w), (1.0 - f) * (1.0 - h), w, h);
                let tiles = plan_tiles(size.0, size.1, 1, &[], &[region]);
                assert_eq!(tiles.len(), 1, "{size:?} {f}");
                let t = tiles[0];
                assert!(holds(&t, region, size), "{size:?} {f} {t:?}");
                assert!(found(&t, region), "{size:?} {f} {t:?}");
                assert!(t.x + t.width <= size.0 && t.y + t.height <= size.1);
            }
        }
    }

    /// A box in native pixels, `[x0, x1]` × `[y0, y1]`, on a `size` picture.
    fn pixels(x: [f32; 2], y: [f32; 2], size: (u16, u16)) -> Rect {
        let (w, h) = (f32::from(size.0), f32::from(size.1));
        Rect::from_corners(x[0] / w, y[0] / h, x[1] / w, y[1] / h).unwrap()
    }

    /// Whether a detection of exactly `r` in `t` is kept: inside the tile, and not cut by its inner edges.
    fn found(t: &TilePlacement, r: Rect) -> bool {
        let b = PixelBox::from_rect(r, t.native_width, t.native_height);
        let local = |v: f64, at: u16, side: u16| ((v - f64::from(at)) / f64::from(side)) as f32;
        let (x0, x1) = (local(b.x0, t.x, t.width), local(b.x1, t.x, t.width));
        let (y0, y1) = (local(b.y0, t.y, t.height), local(b.y1, t.y, t.height));
        let inside = |v: f32| (-1e-4..=1.0001).contains(&v);
        if ![x0, x1, y0, y1].into_iter().all(inside) {
            return false;
        }
        let det = RawDetection {
            rect: Rect::from_corners(x0.max(0.0), y0.max(0.0), x1.min(1.0), y1.min(1.0)).unwrap(),
            confidence: 0.8,
            label: 1,
        };
        !map_tile_detection(t, 0, det).unwrap().edge_cut
    }

    /// A box in the strip along a tile's inner edge where detections are dropped is not one the tile shows.
    #[test]
    fn a_box_at_a_tile_s_inner_edge_gets_a_tile_that_does_not_cut_it() {
        let size = (3840, 2160);
        // Two pixels inside the right end of the tracked person's tile.
        let person = pixels([560.0, 640.0], [750.0, 800.0], size);
        let edge = pixels([928.0, 958.0], [700.0, 800.0], size);
        let tiles = plan_tiles(size.0, size.1, 2, &[person], &[edge]);
        assert!(tiles.iter().any(|t| found(t, person)), "{tiles:?}");
        assert!(tiles.iter().any(|t| found(t, edge)), "{tiles:?}");
        // Two boxes one tile holds only with one of them at its end.
        let pair = [
            pixels([162.0, 192.0], [500.0, 560.0], size),
            pixels([607.0, 637.0], [500.0, 560.0], size),
        ];
        let tiles = plan_tiles(size.0, size.1, 2, &[], &pair);
        for r in pair {
            assert!(tiles.iter().any(|t| found(t, r)), "{r:?} {tiles:?}");
        }
        // A box that would reach both ends is too large for a tile, and gets none.
        let wide = pixels([640.0, 1278.0], [500.0, 560.0], size);
        assert!(plan_tiles(size.0, size.1, 2, &[], &[wide]).is_empty());
        // At the picture's own edge nothing is cut.
        let corner = pixels([0.0, 30.0], [0.0, 60.0], size);
        let tiles = plan_tiles(size.0, size.1, 1, &[], &[corner]);
        assert!(found(&tiles[0], corner), "{tiles:?}");
    }

    /// What is found is often a little larger than what moved, so things that share a tile have more room at its inner edges
    /// than one that has a tile of its own.
    #[test]
    fn things_that_share_a_tile_have_room_to_be_larger_than_what_moved() {
        let size = (3840, 2160);
        let grown = |r: Rect| {
            let b = PixelBox::from_rect(r, size.0, size.1).grown(8.0, size.0, size.1);
            pixels([b.x0 as f32, b.x1 as f32], [b.y0 as f32, b.y1 as f32], size)
        };
        let all_found = |tiles: &[TilePlacement], boxes: [Rect; 2]| {
            for r in boxes {
                assert!(tiles.iter().any(|t| found(t, grown(r))), "{r:?} {tiles:?}");
            }
        };
        // Both in one tile left the second 5 px from its end.
        let far = [
            pixels([165.0, 195.0], [500.0, 560.0], size),
            pixels([605.0, 635.0], [500.0, 560.0], size),
        ];
        all_found(&plan_tiles(size.0, size.1, 2, &[], &far), far);
        // As wide as things that share a tile may be, wherever they are and however that rounds.
        let most = 640.0 - 160.0 - 2.0 * SHARE_PX as f32;
        for x in [161.0, 777.0, 1003.0, 2222.0, 3001.0] {
            let pair = [
                pixels([x, x + 40.0], [700.0, 760.0], size),
                pixels([x + most - 40.0, x + most], [700.0, 760.0], size),
            ];
            let tiles = plan_tiles(size.0, size.1, 2, &[], &pair);
            assert_eq!(tiles.len(), 1, "{x} {tiles:?}");
            all_found(&tiles, pair);
        }
        // One that fills a tile has the place a smaller thing already has: it is looked at once.
        let small = pixels([460.0, 500.0], [700.0, 760.0], size);
        let wide = pixels([168.0, 794.0], [700.0, 760.0], size);
        let tiles = plan_tiles(size.0, size.1, 4, &[], &[small, small, wide]);
        assert_eq!(tiles.len(), 1, "{tiles:?}");
        assert!(found(&tiles[0], wide), "{tiles:?}");
    }

    /// Across a side no longer than a tile there is one place, so it needs no room for the grid.
    #[test]
    fn boxes_share_a_tile_as_high_as_the_picture_wherever_they_are_in_it() {
        for (size, below) in [
            ((1280, 480), 440.0),
            ((1281, 641), 640.0),
            ((3840, 150), 150.0),
        ] {
            let pair = [
                pixels([100.0, 150.0], [0.0, 40.0], size),
                pixels([200.0, 250.0], [below - 40.0, below], size),
            ];
            // Larger than either, but one box.
            let alone = pixels([900.0, 960.0], [20.0, 90.0], size);
            let tiles = plan_tiles(size.0, size.1, 1, &[], &[alone, pair[0], pair[1]]);
            assert!(
                pair.iter().all(|&r| found(&tiles[0], r)),
                "{size:?} {tiles:?}"
            );
        }
    }

    /// The last pixel of an odd side has no even place for a tile to end at, so the last tile counts as reaching it.
    #[test]
    fn the_last_tile_of_an_odd_picture_reaches_its_edge_and_is_planned_once() {
        let size = (1921, 1081);
        let person = pixels([1860.0, 1921.0], [1000.0, 1081.0], size);
        let motion = pixels([1850.0, 1921.0], [990.0, 1081.0], size);
        let tiles = plan_tiles(size.0, size.1, 4, &[person], &[motion]);
        assert_eq!(tiles.len(), 1, "{tiles:?}");
        assert_eq!((tiles[0].x, tiles[0].y), (1280, 440));
        // Against the tile's right and bottom ends, which are the picture's.
        let mapped = map_tile_detection(&tiles[0], 0, raw(0.90, 0.85, 0.10, 0.15, 0.8, 1)).unwrap();
        assert!(!mapped.edge_cut);
        // The place before it does end inside the picture.
        let before = TilePlacement {
            x: 1120,
            ..tiles[0]
        };
        let cut = map_tile_detection(&before, 0, raw(0.90, 0.30, 0.10, 0.15, 0.8, 1)).unwrap();
        assert!(cut.edge_cut);
    }

    #[test]
    fn things_near_each_other_share_a_tile_and_the_fullest_goes_first() {
        let pair = [rect(0.10, 0.10, 0.02, 0.02), rect(0.14, 0.14, 0.02, 0.02)];
        let alone = rect(0.60, 0.60, 0.08, 0.08);
        let far = rect(0.90, 0.10, 0.02, 0.02);
        let all = [far, alone, pair[1], pair[0]];
        let size = (3840, 2160);
        let tiles = plan_tiles(size.0, size.1, 2, &[], &all);
        assert_eq!(tiles.len(), 2);
        assert!(pair.iter().all(|&r| holds(&tiles[0], r, size)), "{tiles:?}");
        assert!(holds(&tiles[1], alone, size), "{tiles:?}");
        // With room for all, each place once and no tile twice.
        assert_eq!(plan_tiles(size.0, size.1, 4, &[], &all).len(), 3);
        // Never more than the most a run may have.
        let many: Vec<Rect> = (0..8u8)
            .map(|i| rect(f32::from(i) * 0.12, 0.5, 0.01, 0.01))
            .collect();
        assert_eq!(
            plan_tiles(size.0, size.1, 200, &[], &many).len(),
            usize::from(MAX_TILES)
        );
    }

    #[test]
    fn motion_larger_than_a_tile_gets_none_and_hides_nothing_beside_it() {
        // A lit street 0.25 of the picture wide (960 native pixels), and a small thing touching it.
        let street = rect(0.10, 0.40, 0.25, 0.05);
        let small = rect(0.34, 0.38, 0.02, 0.04);
        assert!(plan_tiles(3840, 2160, 4, &[], &[street]).is_empty());
        let tiles = plan_tiles(3840, 2160, 4, &[], &[street, small]);
        assert_eq!(tiles.len(), 1);
        assert!(holds(&tiles[0], small, (3840, 2160)));
    }

    #[test]
    fn a_tracked_place_goes_before_motion_and_is_not_looked_at_twice() {
        let person = rect(0.70, 0.40, 0.01, 0.04);
        let motion = [rect(0.10, 0.10, 0.05, 0.05), rect(0.70, 0.40, 0.012, 0.045)];
        let one = plan_tiles(3840, 2160, 1, &[person], &motion);
        assert_eq!(one.len(), 1);
        assert!(holds(&one[0], person, (3840, 2160)));
        // The motion at the person is inside its tile, so the second tile goes to the other.
        let two = plan_tiles(3840, 2160, 4, &[person], &motion);
        assert_eq!(two.len(), 2);
        assert_eq!(two[0], one[0]);
        assert!(holds(&two[1], motion[0], (3840, 2160)));
        // It needs no motion at all.
        assert_eq!(plan_tiles(3840, 2160, 4, &[person], &[]), one);
    }

    #[test]
    fn a_picture_no_larger_than_a_tile_no_tiles_or_nothing_to_see_gives_none() {
        let r = [rect(0.1, 0.1, 0.1, 0.1)];
        assert!(plan_tiles(640, 360, 4, &r, &r).is_empty());
        assert!(plan_tiles(3840, 2160, 0, &r, &r).is_empty());
        assert!(plan_tiles(3840, 2160, 4, &[], &[]).is_empty());
        // Lower than a tile but wider: the tile is as high as the picture.
        let t = plan_tiles(1280, 480, 4, &[], &r)[0];
        assert_eq!((t.y, t.width, t.height), (0, 640, 480));
    }

    /// Changes in `cells` of the motion grid in each of ten pictures a second, for as long as `seconds`.
    fn stirred(seconds: i64, cells: &[(u16, u16)]) -> Stirs {
        let mut mask = CellMask::empty(80, 45);
        for &(col, row) in cells {
            mask.set(col, row, true);
        }
        let mut stirs = Stirs::default();
        for n in 0..seconds * 10 {
            stirs.saw(n * 100_000, mask.clone(), 1);
        }
        stirs
    }

    /// The tiles a run at `at_us` with no other gets for `stirs` on a 1920x1080 picture, on its own (nothing remembered).
    fn spare_tiles(stirs: &Stirs, at_us: i64, max: u8) -> Vec<TilePlacement> {
        let mut tiles = Vec::new();
        stirs.clone().look(at_us, 1920, 1080, max, &mut tiles);
        assert!(tiles.iter().all(|t| t.spare));
        tiles
    }

    #[test]
    fn a_spare_tile_goes_where_the_picture_changed_a_little() {
        // Someone far off, one cell wide and two high.
        let stirs = stirred(2, &[(53, 19), (53, 20)]);
        let tiles = spare_tiles(&stirs, 1_900_000, 1);
        assert_eq!(tiles.len(), 1);
        let (x, y) = (53.5 * 24.0, 20.0 * 24.0);
        assert!((f64::from(tiles[0].x) + 100.0..f64::from(tiles[0].x) + 540.0).contains(&x));
        assert!((f64::from(tiles[0].y) + 100.0..f64::from(tiles[0].y) + 540.0).contains(&y));
        // The one place has the one tile, however many there may be.
        assert_eq!(spare_tiles(&stirs, 1_900_000, 4), tiles);
        // A picture that has been still for a second has no more places, and nor has a still picture.
        assert!(spare_tiles(&stirs, 2_900_000, 4).is_empty());
        assert!(spare_tiles(&stirred(2, &[]), 1_900_000, 4).is_empty());
        // A run that waited looks where the picture changed then.
        let mut late = stirs.clone();
        for n in 20..45 {
            late.saw(n * 100_000, CellMask::empty(80, 45), 1);
        }
        assert_eq!(spare_tiles(&late, 1_900_000, 1), tiles);
        // Another scene, or another mask: what changed before says nothing.
        late.clear();
        assert!(spare_tiles(&late, 1_900_000, 4).is_empty());
    }

    /// The room left around a change is the same in native pixels whatever the picture's size, so on 4K a change seven cells
    /// (336 pixels) wide fits a tile wherever it is.
    #[test]
    fn a_wide_small_change_fits_a_tile_at_4k() {
        for first in 2..70_u16 {
            let row: Vec<(u16, u16)> = (first..first + 7).map(|col| (col, 20)).collect();
            let mut stirs = stirred(2, &row);
            let mut tiles = Vec::new();
            stirs.look(1_900_000, 3840, 2160, 1, &mut tiles);
            assert_eq!(tiles.len(), 1, "from cell {first}");
            let (left, start) = (f64::from(tiles[0].x), f64::from(first) * 48.0);
            assert!(left + 48.0 <= start && left + 640.0 >= start + 336.0 + 48.0);
        }
    }

    #[test]
    fn one_flicker_is_no_place_to_look() {
        let mut stirs = stirred(1, &[]);
        let mut once = CellMask::empty(80, 45);
        once.set(40, 20, true);
        stirs.saw(1_000_000, once.clone(), 1);
        assert!(spare_tiles(&stirs, 1_000_000, 1).is_empty());
        stirs.saw(1_100_000, once, 1);
        assert_eq!(spare_tiles(&stirs, 1_100_000, 1).len(), 1);
        // Time that goes back starts again.
        stirs.saw(500_000, CellMask::empty(80, 45), 1);
        assert!(spare_tiles(&stirs, 1_100_000, 1).is_empty());
    }

    /// Three places that change for a few seconds and one tile: each run looks at the one not looked at for longest, however
    /// fast the runs come, and a fourth that turns up goes before all of them.
    #[test]
    fn places_far_apart_take_turns_with_one_spare_tile() {
        let mut mask = CellMask::empty(80, 45);
        for col in [5, 40, 75] {
            mask.set(col, 8, true);
        }
        for step in [100_000, 500_000, 1_000_000] {
            let mut stirs = Stirs::default();
            let mut seen = Vec::new();
            for n in 0..55 {
                let at = n * 100_000;
                if n == 42 {
                    mask.set(5, 40, true);
                }
                stirs.saw(at, mask.clone(), 1);
                if n >= 10 && at % step == 0 {
                    let mut tiles = Vec::new();
                    stirs.look(at, 1920, 1080, 1, &mut tiles);
                    seen.push((at, tiles[0].x, tiles[0].y));
                }
            }
            mask.set(5, 40, false);
            let before: Vec<u16> = seen
                .iter()
                .filter(|&&(at, ..)| at < 4_200_000)
                .map(|&(_, x, _)| x)
                .collect();
            for three in before.windows(3) {
                let mut three = three.to_vec();
                three.sort_unstable();
                three.dedup();
                assert_eq!(three.len(), 3, "every {step}: {before:?}");
            }
            let fourth = seen.iter().find(|&&(at, ..)| at > 4_200_000).unwrap();
            assert_eq!((fourth.1, fourth.2), (0, 440), "every {step}");
        }
        let stirs = stirred(5, &[(5, 20), (75, 20)]);
        assert_eq!(spare_tiles(&stirs, 4_000_000, 2).len(), 2);
    }

    /// A string of lights that never stops, and a clock that changes once a second, are no reason to look once they are
    /// known; someone who walks by them, or stands there for a few seconds, is. Known again only after a change of scene.
    #[test]
    fn what_changes_by_habit_asks_for_nothing() {
        let picture = |n: i64, walker: bool| {
            let mut mask = CellMask::empty(80, 45);
            if n % 3 != 0 {
                mask.set(10, 10, true);
            }
            if n % 10 < 2 {
                mask.set(70, 2, true);
            }
            if walker {
                mask.set(50, 30, true);
            }
            mask
        };
        let mut stirs = Stirs::default();
        for n in 0..900 {
            stirs.saw(n * 100_000, picture(n, false), 1);
        }
        assert!(spare_tiles(&stirs, 89_900_000, 4).is_empty());
        // Someone goes by every minute for two seconds, for four minutes: looked at every time.
        for n in 900..3300 {
            let walker = n % 600 < 20;
            stirs.saw(n * 100_000, picture(n, walker), 1);
            if n % 5 != 0 {
                continue;
            }
            let tiles = spare_tiles(&stirs, n * 100_000, 4);
            if walker && n % 600 >= 2 {
                assert_eq!(tiles.len(), 1, "picture {n}");
            } else if n % 600 >= 30 {
                assert!(tiles.is_empty(), "picture {n}");
            }
        }
        // Known no more after a change of scene, a new reference (a gap, another picture size) or on another grid, even one
        // of as many cells.
        let turned = |n: i64| {
            let mut mask = CellMask::empty(45, 80);
            mask.set(10, 10, n % 3 != 0);
            mask
        };
        for start in 0..3 {
            let mut stirs = stirs.clone();
            if start == 0 {
                stirs.clear();
            }
            for n in 3300..3310 {
                match start {
                    2 => stirs.saw(n * 100_000, turned(n), 1),
                    _ => stirs.saw(n * 100_000, picture(n, false), 1 + start),
                }
            }
            assert!(
                !spare_tiles(&stirs, 330_900_000, 4).is_empty(),
                "start {start}"
            );
        }
        for n in 3300..3310 {
            stirs.saw(n * 100_000, picture(n, false), 1);
        }
        assert!(spare_tiles(&stirs, 330_900_000, 4).is_empty());
    }

    /// A place something asked to see has had its look: a spare tile goes to another first.
    #[test]
    fn a_place_just_looked_at_waits() {
        let mut stirs = stirred(3, &[(5, 20), (75, 20)]);
        let first = Rect::new(0.05, 0.42, 0.03, 0.05).unwrap();
        let mut asked = plan_tiles(1920, 1080, 1, &[], &[first]);
        assert_eq!(asked[0].x, 0);
        stirs.look(2_000_000, 1920, 1080, 1, &mut asked);
        assert_eq!(asked.len(), 1);
        let mut tiles = Vec::new();
        stirs.look(2_500_000, 1920, 1080, 1, &mut tiles);
        assert_eq!(tiles[0].x, 1280);
    }

    #[test]
    fn a_spare_tile_only_fills_what_is_left_and_looks_at_nothing_twice() {
        let mut stirs = stirred(2, &[(8, 6), (75, 20)]);
        let asked = plan_tiles(
            1920,
            1080,
            1,
            &[],
            &[Rect::new(0.1, 0.1, 0.05, 0.05).unwrap()],
        );
        assert_eq!(asked.len(), 1);
        let mut tiles = asked.clone();
        stirs.look(1_900_000, 1920, 1080, 1, &mut tiles);
        assert_eq!(tiles, asked);
        // The change at the upper left is on show already, so only the other gets a tile.
        stirs.look(1_900_000, 1920, 1080, 4, &mut tiles);
        assert_eq!((tiles.len(), tiles[1].x), (2, 1280));
        // A picture no larger than a tile, or a camera without tiles, has nothing to look at closer.
        for (w, h, max) in [(640, 360, 4), (1920, 1080, 0), (0, 0, 4)] {
            let mut none = Vec::new();
            stirs.look(1_900_000, w, h, max, &mut none);
            assert!(none.is_empty());
        }
    }

    /// A spare tile adds people, animals and two-wheelers, and no car; one that was asked for adds whatever it finds.
    #[test]
    fn a_spare_tile_finds_no_cars() {
        let map =
            ClassMap::from_toml("[labels]\n1 = 1\n2 = 202\n3 = 201\n8 = 205\n18 = 303\n").unwrap();
        for (spare, expected) in [(false, vec![1, 2, 3, 8, 18]), (true, vec![1, 2, 18])] {
            let picture = sw_vision::Picture::from_nv12(
                0,
                0,
                1280,
                720,
                16.0 / 9.0,
                vec![0; 1280 * 720],
                vec![0; 1280 * 360],
            )
            .unwrap();
            let placement = TilePlacement {
                x: 0,
                y: 0,
                width: 640,
                height: 640,
                native_width: 1280,
                native_height: 720,
                spare,
            };
            let tiles = cut(&picture, &[placement]);
            let found = [1, 2, 3, 8, 18]
                .iter()
                .enumerate()
                .map(|(i, &label)| raw(0.1 + 0.15 * i as f32, 0.4, 0.05, 0.1, 0.8, label))
                .collect();
            let mut detector = OnTiles(found);
            let run = detect(&mut detector, &picture, &tiles, &map, 0.2);
            let mut labels: Vec<u32> = run.result.unwrap().iter().map(|d| d.label).collect();
            labels.sort_unstable();
            assert_eq!(labels, expected);
        }
    }

    /// Finds nothing in a whole picture, and always the same in a tile.
    struct OnTiles(Vec<RawDetection>);

    impl Detector for OnTiles {
        fn model(&self) -> &sw_vision::ModelInfo {
            unreachable!("not asked")
        }
        fn detect(&mut self, picture: &Picture) -> Result<Vec<RawDetection>, VisionError> {
            Ok(if picture.is_cropped() {
                self.0.clone()
            } else {
                Vec::new()
            })
        }
    }

    #[test]
    fn a_duplicate_is_kept_once_a_cut_box_is_dropped_and_other_classes_stay() {
        let tile = |raw, edge_cut| TaggedDetection {
            raw,
            source: DetectionSource::Tile(0),
            edge_cut,
        };
        let full = vec![
            raw(0.10, 0.10, 0.05, 0.08, 0.55, 1),
            raw(0.40, 0.40, 0.20, 0.10, 0.65, 3),
        ];
        let tiled = vec![
            // The first again, surer.
            tile(raw(0.102, 0.102, 0.05, 0.08, 0.85, 1), false),
            // Another class in the same place.
            tile(raw(0.10, 0.10, 0.05, 0.08, 0.70, 2), false),
            // Part of the car, and something else's edge: both cut by the tile.
            tile(raw(0.40, 0.40, 0.06, 0.10, 0.92, 3), true),
            tile(raw(0.80, 0.80, 0.04, 0.04, 0.75, 1), true),
            // Under the camera's minimum.
            tile(raw(0.60, 0.60, 0.04, 0.04, 0.14, 1), false),
        ];
        let merged = merge_detections(full, tiled, &classes(), 0.15);
        let mut got: Vec<(u32, f32)> = merged.iter().map(|d| (d.label, d.confidence)).collect();
        got.sort_by_key(|d| d.0);
        assert_eq!(got, [(1, 0.85), (2, 0.70), (3, 0.65)]);
    }

    /// One thing whose label differs between the views is still one thing: a car that a tile calls a truck, a cat it
    /// calls a dog. The surer label is kept. A label the class map ignores takes no part.
    #[test]
    fn one_thing_with_another_label_of_its_class_in_a_tile_is_kept_once() {
        let tile = |raw| TaggedDetection {
            raw,
            source: DetectionSource::Tile(0),
            edge_cut: false,
        };
        let full = vec![
            raw(0.10, 0.10, 0.20, 0.10, 0.60, 3),
            raw(0.60, 0.60, 0.05, 0.05, 0.70, 17),
            raw(0.40, 0.40, 0.05, 0.05, 0.30, 1),
        ];
        let tiled = vec![
            // Overlap 0.6: under the tracker's own duplicate rule (0.7), so it would have made a second track.
            tile(raw(0.15, 0.10, 0.20, 0.10, 0.80, 8)),
            tile(raw(0.605, 0.60, 0.05, 0.05, 0.50, 18)),
            // A person here is not the chair the tile is surer of.
            tile(raw(0.40, 0.40, 0.05, 0.05, 0.90, 62)),
        ];
        let merged = merge_detections(full, tiled, &classes(), 0.15);
        let got: Vec<(u32, f32)> = merged.iter().map(|d| (d.label, d.confidence)).collect();
        assert_eq!(got, [(8, 0.80), (17, 0.70), (1, 0.30)]);
    }

    #[test]
    fn maps_tile_coordinates_back_exactly_and_detects_inner_edges_only() {
        let interior = TilePlacement {
            x: 640,
            y: 360,
            width: 640,
            height: 640,
            native_width: 3840,
            native_height: 2160,
            spare: false,
        };
        // Box at [160..320, 80..240] inside tile -> [800..960, 440..600] in 3840x2160.
        let det = raw(0.25, 0.125, 0.25, 0.25, 0.8, 1);
        let mapped = map_tile_detection(&interior, 0, det).unwrap();
        assert!(!mapped.edge_cut);
        assert_eq!(mapped.source, DetectionSource::Tile(0));
        assert!((mapped.raw.rect.x - 800.0 / 3840.0).abs() < 1e-6);
        assert!((mapped.raw.rect.y - 440.0 / 2160.0).abs() < 1e-6);
        assert!((mapped.raw.rect.w - 160.0 / 3840.0).abs() < 1e-6);
        assert!((mapped.raw.rect.h - 160.0 / 2160.0).abs() < 1e-6);

        // Within 4 native pixels of interior tile's left edge (dx0 = 3.2 px) -> edge_cut = true.
        let cut = map_tile_detection(&interior, 0, raw(0.005, 0.2, 0.2, 0.2, 0.9, 1)).unwrap();
        assert!(cut.edge_cut);

        // Same local box on a tile touching the picture's outer left edge (x = 0) -> NOT edge_cut!
        let outer = TilePlacement {
            x: 0,
            y: 360,
            ..interior
        };
        let not_cut = map_tile_detection(&outer, 0, raw(0.005, 0.2, 0.2, 0.2, 0.9, 1)).unwrap();
        assert!(!not_cut.edge_cut);
    }

    #[test]
    fn empty_tile_preserves_overlapping_same_view_detections_while_merging_across_views() {
        // Two people sharing top edge and height, 0.25 wide, 0.05 apart
        // (IoU = 0.20 / 0.30 = 0.667 >= 0.5, containment = 0.8).
        let p1 = raw(0.10, 0.20, 0.25, 0.40, 0.90, 1);
        let p2 = raw(0.15, 0.20, 0.25, 0.40, 0.80, 1);

        // With an empty tile, both full-picture detections must survive untouched.
        let kept_empty = merge_detections(vec![p1, p2], vec![], &classes(), 0.15);
        assert_eq!(kept_empty.len(), 2, "{kept_empty:?}");
        assert!(kept_empty.iter().any(|d| (d.rect.x - 0.10).abs() < 1e-6));
        assert!(kept_empty.iter().any(|d| (d.rect.x - 0.15).abs() < 1e-6));

        // When a tile also detects p1 with higher confidence, the cross-view duplicate is kept once (the higher
        // confidence tile box), while p2 in the full picture (IoU 0.667 with tile's box, wait: p2 also has IoU 0.667
        // with tile's p1! So test cross-view dedup with a separated box p3).
        let p3 = raw(0.60, 0.20, 0.10, 0.20, 0.60, 1);
        let tile_p3 = TaggedDetection {
            raw: raw(0.602, 0.202, 0.10, 0.20, 0.95, 1),
            source: DetectionSource::Tile(0),
            edge_cut: false,
        };
        let kept_cross = merge_detections(vec![p1, p2, p3], vec![tile_p3], &classes(), 0.15);
        assert_eq!(kept_cross.len(), 3, "{kept_cross:?}");
        assert!(
            kept_cross
                .iter()
                .any(|d| (d.confidence - 0.90).abs() < 1e-6)
        );
        assert!(
            kept_cross
                .iter()
                .any(|d| (d.confidence - 0.80).abs() < 1e-6)
        );
        assert!(
            kept_cross
                .iter()
                .any(|d| (d.confidence - 0.95).abs() < 1e-6)
        );
        assert!(
            !kept_cross
                .iter()
                .any(|d| (d.confidence - 0.60).abs() < 1e-6)
        );
    }

    #[test]
    fn edge_cut_includes_exact_four_pixel_boundary_on_all_four_inner_edges() {
        let tile = TilePlacement {
            x: 640,
            y: 360,
            width: 640,
            height: 640,
            native_width: 3840,
            native_height: 2160,
            spare: false,
        };
        let cases = [
            ("left 4px", raw(4.0 / 640.0, 0.20, 0.20, 0.20, 0.80, 1)),
            ("top 4px", raw(0.20, 4.0 / 640.0, 0.20, 0.20, 0.80, 1)),
            (
                "right 4px",
                raw(0.20, 0.20, 636.0 / 640.0 - 0.20, 0.20, 0.80, 1),
            ),
            (
                "bottom 4px",
                raw(0.20, 0.20, 0.20, 636.0 / 640.0 - 0.20, 0.80, 1),
            ),
        ];
        for (name, det) in cases {
            let mapped = map_tile_detection(&tile, 0, det).unwrap();
            assert!(
                mapped.edge_cut,
                "{name} must count as edge-cut despite f32 rounding"
            );
        }

        let clear_cases = [
            ("left 5px", raw(5.0 / 640.0, 0.20, 0.20, 0.20, 0.80, 1)),
            ("top 5px", raw(0.20, 5.0 / 640.0, 0.20, 0.20, 0.80, 1)),
            (
                "right 5px",
                raw(0.20, 0.20, 635.0 / 640.0 - 0.20, 0.20, 0.80, 1),
            ),
            (
                "bottom 5px",
                raw(0.20, 0.20, 0.20, 635.0 / 640.0 - 0.20, 0.80, 1),
            ),
        ];
        for (name, det) in clear_cases {
            let mapped = map_tile_detection(&tile, 0, det).unwrap();
            assert!(!mapped.edge_cut, "{name} must not count as edge-cut");
        }
    }

    #[test]
    fn crowded_tile_views_match_one_to_one_without_erasing_second_person() {
        // Two people in tile 0 (x = 450..550 at 0.90 and 470..570 at 0.80 on 1000px width)
        // and one matching 0.95 box in tile 1 identical to the first person.
        let tiled = vec![
            TaggedDetection {
                raw: raw(0.45, 0.20, 0.10, 0.40, 0.90, 1),
                source: DetectionSource::Tile(0),
                edge_cut: false,
            },
            TaggedDetection {
                raw: raw(0.47, 0.20, 0.10, 0.40, 0.80, 1),
                source: DetectionSource::Tile(0),
                edge_cut: false,
            },
            TaggedDetection {
                raw: raw(0.45, 0.20, 0.10, 0.40, 0.95, 1),
                source: DetectionSource::Tile(1),
                edge_cut: false,
            },
        ];
        let merged = merge_detections(vec![], tiled, &classes(), 0.15);
        assert_eq!(merged.len(), 2, "{merged:?}");
        assert!(merged.iter().any(|d| (d.confidence - 0.95).abs() < 1e-6));
        assert!(merged.iter().any(|d| (d.confidence - 0.80).abs() < 1e-6));
    }

    #[test]
    fn crowded_full_and_tile_views_match_one_to_one_without_erasing_second_person() {
        // Same crowded case with two full-picture people and one matching tile box.
        let full = vec![
            raw(0.45, 0.20, 0.10, 0.40, 0.90, 1),
            raw(0.47, 0.20, 0.10, 0.40, 0.80, 1),
        ];
        let tiled = vec![TaggedDetection {
            raw: raw(0.45, 0.20, 0.10, 0.40, 0.95, 1),
            source: DetectionSource::Tile(0),
            edge_cut: false,
        }];
        let merged = merge_detections(full, tiled, &classes(), 0.15);
        assert_eq!(merged.len(), 2, "{merged:?}");
        assert!(merged.iter().any(|d| (d.confidence - 0.95).abs() < 1e-6));
        assert!(merged.iter().any(|d| (d.confidence - 0.80).abs() < 1e-6));
    }
}
