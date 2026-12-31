//! Enlarging a part of a picture with a model ("Enhance"): how large the model
//! is given it, the pieces it is cut into, how they are joined, and the model's package. The model is Real-ESRGAN x4plus; it is
//! run by `apple/enhance.rs`, and nothing here knows how.
//!
//! **How large.** The model is given a large picture made smaller first ([`shrink`]): a camera's 4K has no more real detail
//! than half its size holds, and at its full size the model takes the marks of the compression for detail and keeps them.
//!
//! **What that loses** is small dark lettering, with strokes a pixel or two wide: a number plate that can be read in the
//! recording couldn't be read any more. So the result is brought back to the part's own size and compared with it ([`Lost`]),
//! and where it lost something the model is given the part again at its full size, and that takes its place. Elsewhere the
//! first result stays, which is cleaner. The caller says for how long; where there is no time for that, the picture's own
//! pixels take the place, plainly enlarged.
//!
//! **In pieces.** The model takes one size of picture, and keeps the chip it runs on busy meanwhile. So a part is cut into
//! overlapping pieces, one after another. The model fills in a little differently at each piece's edges, so those are left
//! out ([`EDGE`]), and one piece fades into the next ([`FADE`]).

use crate::VisionError;
use crate::package::{PackageForm, allowed_licence, hash_sources, model_sources, parse_json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{Duration, Instant};

/// The longest side of a part, in pixels of the picture.
pub const LARGEST_PART: usize = 1920;
/// How much larger the model makes a picture.
pub(crate) const FACTOR: usize = 4;
/// The longest side of a result: no screen shows more, and it bounds the answer's size.
const LARGEST_RESULT: usize = 3840;
/// A picture's longest side as the model is given it.
const WORKING_SIDE: f64 = 1920.0;
/// No picture is made smaller than this: at a third of its size a 4K one lost real detail, small lettering first.
const LEAST_SHRINK: f64 = 0.5;
/// How much of each edge of a piece is left out, in the model's own pixels.
const EDGE: usize = 8;
/// Over how many of the model's own pixels one piece fades into the next.
const FADE: usize = 16;
/// How far the brightness of a result is from the part's own, 0 to 1, where it begins to count as something lost, and where all
/// of it is taken from the second pass. Compression marks stay under the first; see the plan for what was compared.
const LOST: (f32, f32) = (0.03, 0.06);
/// Over how many of the picture's own pixels a loss is looked at together, and how softly the second pass is let in (sigmas).
const LOST_OVER: f32 = 2.5;
const LET_IN: f32 = 1.5;
/// Over how much of the picture a loss counts for what is made first (sigma): about a number plate that is 40 pixels wide.
const LETTERING: f32 = 6.0;
/// Where less than this share would be let in, nothing counts as lost.
const LEAST_SEEN: f32 = 0.1;

/// How many times its size the model is given a `width`x`height` picture: at most 1920 of its pixels on the longer side,
/// and at least half of them. So 4K goes in at half, up to 1920 as it is, and 2560 at three quarters.
///
/// Measured for 4K (half) and for a small stream (as it is); what is between follows from that and was not compared.
pub fn shrink(width: usize, height: usize) -> f64 {
    (WORKING_SIDE / width.max(height).max(1) as f64).clamp(LEAST_SHRINK, 1.0)
}

/// A part of a picture, in fractions of its width and height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Part {
    /// The left edge.
    pub x: f64,
    /// The top edge.
    pub y: f64,
    /// The width.
    pub w: f64,
    /// The height.
    pub h: f64,
}

/// The whole pixels a part covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cut {
    /// The left edge.
    pub x: usize,
    /// The top edge.
    pub y: usize,
    /// The width.
    pub width: usize,
    /// The height.
    pub height: usize,
}

impl Part {
    /// Whether this is a part of a picture at all: inside it, and not empty.
    pub fn is_valid(&self) -> bool {
        // Two sums that are 1 on paper may differ from it by a rounding.
        let end = 1.0 + 1e-6;
        [self.x, self.y, self.w, self.h]
            .iter()
            .all(|v| v.is_finite() && *v >= 0.0)
            && self.w > 0.0
            && self.h > 0.0
            && self.x + self.w <= end
            && self.y + self.h <= end
    }

    /// The pixels of a `width`×`height` picture this covers, whole ones at the edges; `None` when it is no part of it.
    pub fn cut(&self, width: usize, height: usize) -> Option<Cut> {
        if !self.is_valid() || width == 0 || height == 0 {
            return None;
        }
        // A millionth of a pixel is a rounding, not another pixel.
        let edges = |from: f64, size: f64, side: usize| {
            let (from, to) = (from * side as f64, (from + size) * side as f64);
            let first = ((from + 1e-6).floor() as usize).min(side - 1);
            let last = ((to - 1e-6).ceil() as usize).clamp(first + 1, side);
            (first, last - first)
        };
        let (x, w) = edges(self.x, self.w, width);
        let (y, h) = edges(self.y, self.h, height);
        Some(Cut {
            x,
            y,
            width: w,
            height: h,
        })
    }
}

impl Cut {
    /// Whether the part is small enough to be enlarged.
    pub fn fits(&self) -> bool {
        self.width.max(self.height) <= LARGEST_PART
    }

    /// The part again, as it was really taken, in fractions of the `width`×`height` picture.
    pub fn part(&self, width: usize, height: usize) -> Part {
        let (width, height) = (width.max(1) as f64, height.max(1) as f64);
        Part {
            x: self.x as f64 / width,
            y: self.y as f64 / height,
            w: self.width as f64 / width,
            h: self.height as f64 / height,
        }
    }

    /// How the model is given this part of a `width`x`height` picture, and what comes out.
    pub fn plan(&self, width: usize, height: usize) -> Plan {
        let by = shrink(width, height);
        let side = |v: usize| ((v as f64 * by).round() as usize).max(1);
        let (w, h) = (side(self.width), side(self.height));
        let long = self.width.max(self.height);
        let times = if long * FACTOR <= LARGEST_RESULT {
            FACTOR
        } else {
            FACTOR / 2
        };
        // No less than the result has, where half of what the model makes is enough for that.
        let scale = if w.max(h) * FACTOR / 2 < long * times {
            FACTOR
        } else {
            FACTOR / 2
        };
        Plan {
            cut: *self,
            width: w,
            height: h,
            scale,
            times,
        }
    }
}

/// A part as the model is given it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    cut: Cut,
    /// The part's size for the model, in what is called the model's own pixels here.
    width: usize,
    height: usize,
    /// How many times larger than that it is made: [`FACTOR`], or half of it where that is enough for the result.
    scale: usize,
    /// How many times larger than the part itself the result is: [`FACTOR`], or half of it where the result would be too large.
    times: usize,
}

impl Plan {
    /// The result's size.
    pub fn result(&self) -> (usize, usize) {
        (self.cut.width * self.times, self.cut.height * self.times)
    }

    /// The same part at its full size, where it is made smaller first.
    fn full(&self) -> Option<Plan> {
        let full = Plan {
            width: self.cut.width,
            height: self.cut.height,
            scale: self.times,
            ..*self
        };
        (full.width > self.width || full.height > self.height).then_some(full)
    }

    /// The columns of the result in which one piece has half faded into the next, in either pass.
    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn joins(&self, side: usize) -> Vec<usize> {
        let of = |plan: &Plan| -> Vec<usize> {
            let starts = starts(plan.width, side);
            let middle = |two: &[isize]| {
                (two[0] + side as isize + two[1]) as usize * self.result().0 / plan.width / 2
            };
            starts.windows(2).map(middle).collect()
        };
        let mut joins = of(self);
        joins.extend(self.full().iter().flat_map(of));
        joins
    }
}

/// Where each piece begins along a side of `len`, for a model that takes `side`. The first begins before it and the last ends
/// after it, by [`EDGE`] at least: the picture around the part, or its last pixels again where there is none.
fn starts(len: usize, side: usize) -> Vec<isize> {
    let want = len + 2 * EDGE;
    if want <= side {
        return vec![-(((side - len) / 2) as isize)];
    }
    let step = side - 2 * EDGE - FADE;
    let count = 1 + (want - side).div_ceil(step);
    (0..count)
        .map(|i| (i * step).min(want - side) as isize - EDGE as isize)
        .collect()
}

/// The pixels of a picture.
#[derive(Clone, Copy)]
pub(crate) enum Pixels<'a> {
    /// A decoded picture: brightness, and colour at half the size, with the rows' lengths in bytes.
    Nv12 {
        y: &'a [u8],
        y_stride: usize,
        uv: &'a [u8],
        uv_stride: usize,
        matrix: Matrix,
    },
    /// Red, green, blue and one that means nothing.
    Rgbx(&'a [u8]),
}

/// A picture to take a part of.
#[derive(Clone, Copy)]
pub(crate) struct Source<'a> {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) pixels: Pixels<'a>,
}

impl Source<'_> {
    /// Row `y` from `first` on as red, green and blue, 0 to 255.
    fn row(&self, y: usize, first: usize, out: &mut [[f32; 3]]) {
        match self.pixels {
            Pixels::Rgbx(rgbx) => {
                let row = &rgbx[(y * self.width + first) * 4..][..out.len() * 4];
                for (to, from) in out.iter_mut().zip(row.as_chunks::<4>().0) {
                    *to = [from[0], from[1], from[2]].map(f32::from);
                }
            }
            Pixels::Nv12 {
                y: luma,
                y_stride,
                uv,
                uv_stride,
                matrix,
            } => {
                let last = |side: usize| (side / 2).max(1) - 1;
                // Colour has half the pixels. A pixel takes it from the two nearest each way, as the clients' own drawing does.
                let near = |at: usize, last: usize| {
                    let place = (at as f32 + 0.5) / 2.0 - 0.5;
                    let low = place.max(0.0) as usize;
                    let part = (place - low as f32).max(0.0);
                    (low.min(last), (low + 1).min(last), part)
                };
                let luma = &luma[y * y_stride..];
                let (above, below, down) = near(y, last(self.height));
                let (above, below) = (&uv[above * uv_stride..], &uv[below * uv_stride..]);
                let last_column = last(self.width);
                for (i, to) in out.iter_mut().enumerate() {
                    let x = first + i;
                    let (left, right, across) = near(x, last_column);
                    let colour = |i: usize| {
                        let mix = |line: &[u8]| {
                            let (a, b) = (line[left * 2 + i], line[right * 2 + i]);
                            f32::from(a) + (f32::from(b) - f32::from(a)) * across
                        };
                        let (a, b) = (mix(above), mix(below));
                        a + (b - a) * down
                    };
                    let rgb = matrix.rgb(f32::from(luma[x]), colour(0), colour(1));
                    *to = rgb.map(|v| v * 255.0);
                }
            }
        }
    }
}

/// What one pixel of a smaller picture is made of along one side: the first pixel, and the share of it and of those after it.
struct Share {
    first: usize,
    of: Vec<f32>,
}

/// The shares of the pixels `from..to`, counted from the part's edge, when `len` pixels of a side of `whole` from `at` on
/// become `small`. Lanczos over three pixels of the smaller picture either way, so nothing finer than it can hold is left to
/// disturb it; at the same size every pixel is itself. Outside the picture its last pixel goes on.
fn shares(at: usize, len: usize, whole: usize, small: usize, from: isize, to: isize) -> Vec<Share> {
    let per = len as f64 / small as f64;
    let wide = per.max(1.0);
    let lanczos = |x: f64| {
        let turn = std::f64::consts::PI * x;
        match x.abs() {
            x if x < 1e-9 => 1.0,
            x if x >= 3.0 => 0.0,
            _ => 3.0 * turn.sin() * (turn / 3.0).sin() / (turn * turn),
        }
    };
    let last = whole.max(1) as isize - 1;
    (from..to)
        .map(|i| {
            let centre = at as f64 + (i as f64 + 0.5) * per - 0.5;
            let low = (centre - 3.0 * wide).ceil() as isize;
            let high = (centre + 3.0 * wide).floor() as isize;
            let first = low.clamp(0, last);
            let mut of = vec![0f64; (high.clamp(0, last) - first) as usize + 1];
            for from in low..=high {
                of[(from.clamp(0, last) - first) as usize] +=
                    lanczos((from as f64 - centre) / wide);
            }
            let sum: f64 = of.iter().sum();
            Share {
                first: first as usize,
                of: of.iter().map(|v| (v / sum) as f32).collect(),
            }
        })
        .collect()
}

/// The part at the size the model is given it, with what is around it: `width`x`height` pixels, four bytes each.
struct Small {
    width: usize,
    rgbx: Vec<u8>,
}

impl Small {
    /// Columns and rows `across` and `down`, counted from the part's own corner.
    fn new(
        source: &Source<'_>,
        plan: &Plan,
        across: (isize, isize),
        down: (isize, isize),
    ) -> Small {
        let cut = &plan.cut;
        let columns = shares(
            cut.x,
            cut.width,
            source.width,
            plan.width,
            across.0,
            across.1,
        );
        let rows = shares(
            cut.y,
            cut.height,
            source.height,
            plan.height,
            down.0,
            down.1,
        );
        let ends = |shares: &[Share]| {
            let first = shares.iter().map(|s| s.first).min().unwrap_or(0);
            let end = shares.iter().map(|s| s.first + s.of.len()).max();
            (first, end.unwrap_or(first + 1))
        };
        let ((left, right), (top, bottom)) = (ends(&columns), ends(&rows));
        let width = columns.len();
        // Each row of the picture made narrower, then those of a column put together.
        let mut line = vec![[0f32; 3]; right - left];
        let mut narrow = vec![[0f32; 3]; width * (bottom - top)];
        for (y, out) in (top..bottom).zip(narrow.chunks_exact_mut(width)) {
            source.row(y, left, &mut line);
            for (to, share) in out.iter_mut().zip(&columns) {
                *to = sum(line[share.first - left..].iter().zip(&share.of));
            }
        }
        let mut rgbx = vec![255u8; width * rows.len() * 4];
        for (row, out) in rows.iter().zip(rgbx.chunks_exact_mut(width * 4)) {
            for (x, to) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let column = narrow[(row.first - top) * width + x..]
                    .iter()
                    .step_by(width);
                let value = sum(column.zip(&row.of));
                // `as` keeps what is outside 0 to 255 at the ends.
                let [r, g, b] = value.map(|v| v.round() as u8);
                *to = [r, g, b, 255];
            }
        }
        Small { width, rgbx }
    }

    /// The `side`x`side` piece from (`x`, `y`) on.
    fn piece(&self, x: usize, y: usize, side: usize, out: &mut [u8]) {
        for (row, out) in out.chunks_exact_mut(side * 4).enumerate() {
            let from = ((y + row) * self.width + x) * 4;
            out.copy_from_slice(&self.rgbx[from..from + side * 4]);
        }
    }
}

fn sum<'a>(of: impl Iterator<Item = (&'a [f32; 3], &'a f32)>) -> [f32; 3] {
    of.fold([0.0; 3], |sum, (pixel, share)| {
        [0, 1, 2].map(|i| sum[i] + pixel[i] * share)
    })
}

/// How much of the piece that begins at `starts[i]` counts at each of the result's pixels along a side, 0 to 256, over what the
/// piece before it left there: nothing up to the middle of their overlap, and all of it after. `len` is the side's length.
/// Gives the first pixel that counts, in the result, and the shares from there to the piece's or the side's end.
fn fade(starts: &[isize], i: usize, side: usize, len: usize, scale: usize) -> (usize, Vec<u16>) {
    let scale = scale as isize;
    let end = ((starts[i] + side as isize) * scale).min(len as isize * scale);
    let Some(before) = i.checked_sub(1) else {
        return (0, vec![256; end.max(0) as usize]);
    };
    // Twice the middle, which may lie between two pixels.
    let middle = starts[before] + side as isize + starts[i];
    let first = (middle - FADE as isize) * scale / 2;
    let whole = FADE as isize * scale;
    let shares = (first..end)
        .map(|at| (((at - first) * 2 + 1) * 128 / whole).min(256) as u16)
        .collect();
    (first.max(0) as usize, shares)
}

/// Puts `new` over `old`, `share` of 256 of it.
fn over(old: &mut [u8], new: &[u8], share: u16) {
    if share == 256 {
        return old.copy_from_slice(new);
    }
    for (old, new) in old.iter_mut().zip(new) {
        let mixed = u16::from(*old) * (256 - share) + u16::from(*new) * share;
        *old = ((u32::from(mixed) + 128) >> 8) as u8;
    }
}

/// The model: takes one size of picture, a square, and gives it back [`FACTOR`] times as large. Both have four bytes a pixel: red,
/// green, blue and one that means nothing.
pub(crate) trait Enlarger {
    /// Enlarges `picture` into `out`.
    fn enlarge(&mut self, picture: &[u8], out: &mut [u8]) -> Result<(), VisionError>;
}

/// The enlarged part, 4 bytes a pixel: red, green, blue and one that means nothing.
pub struct Enlarged {
    // `jpeg` hands CoreGraphics the pixels by their address: nothing outside this crate may change one of these alone.
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) rgbx: Vec<u8>,
}

impl Enlarged {
    /// The width and the height.
    pub fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    /// The same at most `wide` pixels wide, in its own proportions. Never made larger.
    pub fn at_most(self, wide: usize) -> Enlarged {
        if wide == 0 || wide >= self.width {
            return self;
        }
        let high = (self.height as f64 * wide as f64 / self.width as f64).round() as usize;
        self.sized(wide, high.max(1))
    }

    /// The same, `wide`x`high` pixels large.
    fn sized(&self, wide: usize, high: usize) -> Enlarged {
        let whole = Cut {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        };
        let plan = Plan {
            cut: whole,
            width: wide,
            height: high,
            scale: 1,
            times: 1,
        };
        let source = Source {
            width: self.width,
            height: self.height,
            pixels: Pixels::Rgbx(&self.rgbx),
        };
        let (across, down) = ((0, plan.width as isize), (0, plan.height as isize));
        let small = Small::new(&source, &plan, across, down);
        Enlarged {
            width: plan.width,
            height: plan.height,
            rgbx: small.rgbx,
        }
    }
}

impl std::fmt::Debug for Enlarged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Enlarged({}x{})", self.width, self.height)
    }
}

/// A part ready for a model that takes a certain size, for the first pass, and for the second where there may be one.
pub(crate) struct Ready {
    first: Pass,
    full: Option<Pass>,
}

impl Ready {
    /// `plan`'s part of `source`, for a model that takes `side`x`side` pixels. The picture isn't needed after this.
    pub(crate) fn new(source: &Source<'_>, plan: &Plan, side: usize) -> Result<Ready, VisionError> {
        if side <= 2 * EDGE + FADE {
            return Err(VisionError::BadPackage(format!("input side {side}")));
        }
        Ok(Ready {
            first: Pass::new(source, plan, side),
            full: plan.full().map(|full| Pass::new(source, &full, side)),
        })
    }
}

/// A part made as large as the model is given it, with where each piece begins.
struct Pass {
    plan: Plan,
    side: usize,
    columns: Vec<isize>,
    rows: Vec<isize>,
    small: Small,
}

impl Pass {
    fn new(source: &Source<'_>, plan: &Plan, side: usize) -> Pass {
        let (columns, rows) = (starts(plan.width, side), starts(plan.height, side));
        let ends = |starts: &[isize]| {
            let last = starts.last().copied().unwrap_or(0);
            (starts[0], last + side as isize)
        };
        let small = Small::new(source, plan, ends(&columns), ends(&rows));
        Pass {
            plan: *plan,
            side,
            columns,
            rows,
            small,
        }
    }

    /// The part as large as the result, without the model.
    fn plain(&self) -> Small {
        let (width, height) = self.plan.result();
        let source = Source {
            width: self.small.width,
            height: self.small.rgbx.len() / 4 / self.small.width,
            pixels: Pixels::Rgbx(&self.small.rgbx),
        };
        let plan = Plan {
            cut: Cut {
                x: -self.columns[0] as usize,
                y: -self.rows[0] as usize,
                ..self.plan.cut
            },
            width,
            height,
            ..self.plan
        };
        Small::new(&source, &plan, (0, width as isize), (0, height as isize))
    }

    /// The piece at column `c` and row `r` of them.
    fn piece(&self, c: usize, r: usize, out: &mut [u8]) {
        // None begins before the first.
        let from = |starts: &[isize], i: usize| (starts[i] - starts[0]) as usize;
        let (x, y) = (from(&self.columns, c), from(&self.rows, r));
        self.small.piece(x, y, self.side, out);
    }
}

/// Enlarges a part, piece by piece. `next` is called before each piece of the first pass: it may wait there for others who need
/// the chip, and says whether to go on; without all of them there is no result. `more` is the same for the second pass. It is told how
/// long what is being made again still takes, at the model's pace so far, and where it says no, that is taken from the picture
/// itself.
pub(crate) fn enlarge(
    ready: &Ready,
    model: &mut dyn Enlarger,
    next: &dyn Fn() -> bool,
    more: &dyn Fn(Duration) -> bool,
) -> Result<Enlarged, VisionError> {
    let model = &mut Timed {
        model,
        took: Duration::ZERO,
        pieces: 0,
    };
    let made = all_pieces(&ready.first, model, next)?;
    let (width, height) = ready.first.plan.result();
    let Some(full) = &ready.full else {
        return Ok(made);
    };
    let lost = Lost::new(full, &made);
    let result = if made.size() == (width, height) {
        made
    } else {
        made.sized(width, height)
    };
    lost.put_back(full, result, model, more)
}

/// The first pass alone, not yet as large as the result.
#[cfg(all(test, target_os = "macos"))]
pub(crate) fn first_pass(ready: &Ready, model: &mut dyn Enlarger) -> Result<Enlarged, VisionError> {
    all_pieces(&ready.first, model, &|| true)
}

/// A model, and how long it took.
struct Timed<'a> {
    model: &'a mut dyn Enlarger,
    took: Duration,
    pieces: u32,
}

impl Timed<'_> {
    /// How long so many pieces take.
    fn needs(&self, pieces: usize) -> Duration {
        self.took / self.pieces.max(1) * pieces as u32
    }
}

impl Enlarger for Timed<'_> {
    fn enlarge(&mut self, picture: &[u8], out: &mut [u8]) -> Result<(), VisionError> {
        let started = Instant::now();
        let done = self.model.enlarge(picture, out);
        self.took += started.elapsed();
        self.pieces += 1;
        done
    }
}

/// Every piece of a pass, put together.
fn all_pieces(
    pass: &Pass,
    model: &mut dyn Enlarger,
    next: &dyn Fn() -> bool,
) -> Result<Enlarged, VisionError> {
    let Pass {
        plan,
        side,
        columns,
        rows,
        ..
    } = pass;
    let (side, scale) = (*side, plan.scale);
    let (width, height) = (plan.width * scale, plan.height * scale);
    let mut out = vec![0u8; width * height * 4];
    let mut piece = vec![0u8; side * side * 4];
    let mut made = vec![0u8; side * side * 4 * FACTOR * FACTOR];
    // One row of pieces, put together from left to right, and then over the row above it.
    let mut strip = vec![0u8; width * side * scale * 4];
    for (r, &y) in rows.iter().enumerate() {
        for (c, &x) in columns.iter().enumerate() {
            if !next() {
                return Err(VisionError::Failed("ran past its time limit".to_string()));
            }
            pass.piece(c, r, &mut piece);
            model.enlarge(&piece, &mut made)?;
            let (first, shares) = fade(columns, c, side, plan.width, scale);
            let left = (first as isize - x * scale as isize) as usize;
            for (row, to) in strip.chunks_exact_mut(width * 4).enumerate() {
                let to = to[first * 4..].as_chunks_mut::<4>().0;
                for (i, (to, share)) in to.iter_mut().zip(&shares).enumerate() {
                    over(
                        to,
                        &pixel(&made, side * FACTOR, left + i, row, scale),
                        *share,
                    );
                }
            }
        }
        let (first, shares) = fade(rows, r, side, plan.height, scale);
        let top = (first as isize - y * scale as isize) as usize;
        for (i, share) in shares.iter().enumerate() {
            let from = &strip[(top + i) * width * 4..][..width * 4];
            over(
                &mut out[(first + i) * width * 4..][..width * 4],
                from,
                *share,
            );
        }
    }
    Ok(Enlarged {
        width,
        height,
        rgbx: out,
    })
}

/// What the first pass lost of a part, for each of the part's own pixels.
struct Lost {
    width: usize,
    /// How far the brightness is off around it, 0 to 1.
    by: Vec<f32>,
    /// How much of the second pass is let in there, 0 to 1.
    let_in: Vec<f32>,
}

impl Lost {
    /// Compares what the first pass made with the part at its full size.
    fn new(full: &Pass, made: &Enlarged) -> Lost {
        let Cut { width, height, .. } = full.plan.cut;
        let back = made.sized(width, height);
        // The part lies inside the pixels that were cut out for the second pass.
        let (left, top) = (-full.columns[0] as usize, -full.rows[0] as usize);
        let bright = |p: &[u8; 4]| {
            0.299 * f32::from(p[0]) + 0.587 * f32::from(p[1]) + 0.114 * f32::from(p[2])
        };
        let own = full.small.rgbx.chunks_exact(full.small.width * 4);
        let off = own
            .skip(top)
            .zip(back.rgbx.chunks_exact(width * 4))
            .flat_map(|(own, back)| {
                let own = own[left * 4..].as_chunks::<4>().0;
                own.iter()
                    .zip(back.as_chunks::<4>().0)
                    .map(|(a, b)| ((bright(a) - bright(b)) / 255.0).powi(2))
            })
            .collect();
        let mut by = blurred(off, width, LOST_OVER);
        by.iter_mut().for_each(|v| *v = v.max(0.0).sqrt());
        let (from, to) = LOST;
        let let_in = by
            .iter()
            .map(|v| ((v - from) / (to - from)).clamp(0.0, 1.0))
            .collect();
        Lost {
            width,
            by,
            let_in: blurred(let_in, width, LET_IN),
        }
    }

    /// The patches of the part in which something was lost, the first one to make again first, and for each pixel which one it is
    /// in, counted from 1.
    fn patches(&self, across: &[Shares], down: &[Shares]) -> (Vec<Patch>, Vec<u32>) {
        // The pieces that count at each place along a side.
        let pieces = |shares: &[Shares], len: usize| -> Vec<Vec<usize>> {
            let counts = |at: usize, (first, shares): &Shares| {
                let share = at.checked_sub(*first).and_then(|i| shares.get(i));
                share.is_some_and(|share| *share > 0.0)
            };
            (0..len)
                .map(|at| {
                    (0..shares.len())
                        .filter(|&i| counts(at, &shares[i]))
                        .collect()
                })
                .collect()
        };
        let (width, height) = (self.width, self.by.len() / self.width);
        let (columns, rows) = (pieces(across, width), pieces(down, height));
        let around = blurred(self.by.clone(), width, LETTERING);
        let mut of = vec![0u32; self.by.len()];
        let mut found: Vec<Patch> = Vec::new();
        let mut next = Vec::new();
        for start in 0..of.len() {
            if of[start] != 0 || self.let_in[start] < LEAST_SEEN {
                continue;
            }
            let id = found.len() as u32 + 1;
            let mut patch = Patch {
                id,
                most: 0.0,
                pieces: BTreeSet::new(),
            };
            of[start] = id;
            next.push(start);
            let mut last = (&Vec::new(), &Vec::new());
            while let Some(at) = next.pop() {
                let (x, y) = (at % width, at / width);
                patch.most = patch.most.max(around[at]);
                let here = (&columns[x], &rows[y]);
                if here != last {
                    let all = here.1.iter().flat_map(|r| here.0.iter().map(|c| (*c, *r)));
                    patch.pieces.extend(all);
                    last = here;
                }
                let beside = [
                    (x > 0).then(|| at - 1),
                    (x + 1 < width).then_some(at + 1),
                    (y > 0).then(|| at - width),
                    (y + 1 < height).then_some(at + width),
                ];
                for at in beside.into_iter().flatten() {
                    if of[at] == 0 && self.let_in[at] >= LEAST_SEEN {
                        of[at] = id;
                        next.push(at);
                    }
                }
            }
            found.push(patch);
        }
        // What lost most for the work it takes: a number plate before a wood, which would take all the time there is.
        let worth = |patch: &Patch| patch.most / patch.pieces.len() as f32;
        found.sort_by(|a, b| worth(b).total_cmp(&worth(a)));
        (found, of)
    }

    /// Has the model make what was lost again, for as long as `more` says so, and lets it into `result`.
    ///
    /// Only whole patches: they end where nothing was lost, and so where one can't see it. A piece made again in the middle of
    /// a street stands out as a square, with grain where the ones beside it are smooth, however softly it fades. Where a patch
    /// isn't made, the picture's own pixels are let in, plainly enlarged: lettering is then as it was, not worse.
    fn put_back(
        &self,
        full: &Pass,
        mut result: Enlarged,
        model: &mut Timed<'_>,
        more: &dyn Fn(Duration) -> bool,
    ) -> Result<Enlarged, VisionError> {
        let (side, scale) = (full.side, full.plan.scale);
        let (width, height) = (self.width, self.by.len() / self.width);
        let shares = |scale: usize| {
            (
                counts(&full.columns, side, width, scale),
                counts(&full.rows, side, height, scale),
            )
        };
        let (across, down) = shares(1);
        let (patches, of) = self.patches(&across, &down);
        if patches.is_empty() {
            return Ok(result);
        }
        let (across, down) = shares(scale);
        // The pieces that were made, put together; what isn't there is black, and not used.
        let mut again = vec![0u8; result.rgbx.len()];
        let mut done = BTreeSet::new();
        let mut piece = vec![0u8; side * side * 4];
        let mut made = vec![0u8; side * side * 4 * FACTOR * FACTOR];
        'patches: for patch in &patches {
            let left: Vec<_> = patch.pieces.difference(&done).copied().collect();
            for (i, &(c, r)) in left.iter().enumerate() {
                if !more(model.needs(left.len() - i)) {
                    continue 'patches;
                }
                full.piece(c, r, &mut piece);
                model.enlarge(&piece, &mut made)?;
                done.insert((c, r));
                let ((left, across), (top, down)) = (&across[c], &down[r]);
                // Where the piece itself begins, in the result.
                let begins = |starts: &[isize], i: usize| starts[i] * scale as isize;
                let from_x = (*left as isize - begins(&full.columns, c)) as usize;
                let from_y = (*top as isize - begins(&full.rows, r)) as usize;
                for (j, row) in down.iter().enumerate() {
                    let to = &mut again[((top + j) * result.width + left) * 4..];
                    let to = to.as_chunks_mut::<4>().0.iter_mut();
                    for (i, (to, column)) in to.zip(across).enumerate() {
                        let new = pixel(&made, side * FACTOR, from_x + i, from_y + j, scale);
                        for k in 0..3 {
                            let more = f32::from(new[k]) * row * column;
                            to[k] = (f32::from(to[k]) + more).round() as u8;
                        }
                    }
                }
            }
        }
        let mut whole = vec![false; patches.len() + 1];
        for patch in &patches {
            whole[patch.id as usize] = patch.pieces.is_subset(&done);
        }
        let plain = full.plain().rgbx;
        // Between which two of the part's pixels one of the result's lies, and how far from the first to the second.
        let near = |at: usize, side: usize| {
            let place = ((at as f32 + 0.5) / scale as f32 - 0.5).max(0.0);
            let low = place as usize;
            (low, (low + 1).min(side - 1), place - low as f32)
        };
        let columns: Vec<_> = (0..result.width).map(|x| near(x, width)).collect();
        let line = result.width * 4;
        for (y, to) in result.rgbx.chunks_exact_mut(line).enumerate() {
            let (above, below, part) = near(y, height);
            let (above, below) = (above * width, below * width);
            for (x, to) in to.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let (a, b, between) = columns[x];
                let mix = |line: usize| {
                    let (a, b) = (self.let_in[line + a], self.let_in[line + b]);
                    a + (b - a) * between
                };
                let (a, b) = (mix(above), mix(below));
                let share = a + (b - a) * part;
                if share < 1.0 / 512.0 {
                    continue;
                }
                let patch = of[y / scale * width + x / scale];
                let from = if whole[patch as usize] {
                    &again
                } else {
                    &plain
                };
                for (to, new) in to.iter_mut().zip(&from[y * line + x * 4..][..3]) {
                    let was = f32::from(*to);
                    *to = (was + (f32::from(*new) - was) * share).round() as u8;
                }
            }
        }
        Ok(result)
    }
}

/// Pixels side by side in which something was lost.
struct Patch {
    id: u32,
    /// The greatest loss in it, over an area as large as a number plate.
    most: f32,
    /// The pieces it lies in, as column and row.
    pieces: BTreeSet<(usize, usize)>,
}

/// The first pixel that counts along a side, and the shares from there on, 0 to 1.
type Shares = (usize, Vec<f32>);

/// How much each piece counts along a side in the end, 0 to 1, with those after it over it. Together they are 1 everywhere. See [`fade`].
fn counts(starts: &[isize], side: usize, len: usize, scale: usize) -> Vec<Shares> {
    let fades: Vec<_> = (0..starts.len())
        .map(|i| fade(starts, i, side, len, scale))
        .collect();
    let share = |(first, shares): &(usize, Vec<u16>), at: usize| {
        let share = at.checked_sub(*first).and_then(|i| shares.get(i));
        share.map_or(0.0, |share| f32::from(*share) / 256.0)
    };
    fades
        .iter()
        .enumerate()
        .map(|(i, (first, shares))| {
            let left = |at: usize| {
                let after = fades[i + 1..].iter().map(|fade| 1.0 - share(fade, at));
                after.product::<f32>()
            };
            let shares = shares
                .iter()
                .enumerate()
                .map(|(j, share)| f32::from(*share) / 256.0 * left(first + j));
            (*first, shares.collect())
        })
        .collect()
}

/// `values`, rows of `width`, each blurred with its neighbours (a bell curve, `sigma` pixels). Outside the last ones go on.
fn blurred(values: Vec<f32>, width: usize, sigma: f32) -> Vec<f32> {
    let reach = (3.0 * sigma) as usize;
    let bell: Vec<f32> = (0..=2 * reach)
        .map(|i| (-(i as f32 - reach as f32).powi(2) / (2.0 * sigma * sigma)).exp())
        .collect();
    let all: f32 = bell.iter().sum();
    let bell: Vec<f32> = bell.iter().map(|v| v / all).collect();
    let height = values.len() / width;
    let mut across = vec![0f32; values.len()];
    let mut line = vec![0f32; width + 2 * reach];
    for (from, to) in values
        .chunks_exact(width)
        .zip(across.chunks_exact_mut(width))
    {
        line[..reach].fill(from[0]);
        line[reach..reach + width].copy_from_slice(from);
        line[reach + width..].fill(from[width - 1]);
        for (to, near) in to.iter_mut().zip(line.windows(bell.len())) {
            *to = near.iter().zip(&bell).map(|(v, share)| v * share).sum();
        }
    }
    let mut out = vec![0f32; values.len()];
    for (y, to) in out.chunks_exact_mut(width).enumerate() {
        for (i, share) in bell.iter().enumerate() {
            let from = (y + i).saturating_sub(reach).min(height - 1);
            let from = &across[from * width..][..width];
            for (to, from) in to.iter_mut().zip(from) {
                *to += from * share;
            }
        }
    }
    out
}

/// Pixel (`x`, `y`) of what the model made, at the result's `scale`: with half of [`FACTOR`] it is the mean of four.
fn pixel(made: &[u8], stride: usize, x: usize, y: usize, scale: usize) -> [u8; 4] {
    let step = FACTOR / scale;
    let at = |x: usize, y: usize| &made[(y * stride + x) * 4..][..4];
    if step == 1 {
        let p = at(x, y);
        return [p[0], p[1], p[2], 255];
    }
    let (x, y) = (x * step, y * step);
    let four = [at(x, y), at(x + 1, y), at(x, y + 1), at(x + 1, y + 1)];
    let mean = |i: usize| (four.iter().map(|p| u16::from(p[i])).sum::<u16>() + 2) / 4;
    [mean(0) as u8, mean(1) as u8, mean(2) as u8, 255]
}

/// How a picture's Y'CbCr becomes R'G'B': red from Cr, blue from Cb, green from Cb and from Cr.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Matrix(pub(crate) [f32; 4]);

impl Matrix {
    pub(crate) const BT601: Matrix = Matrix([1.402, 1.772, 0.344_136, 0.714_136]);
    pub(crate) const BT709: Matrix = Matrix([1.5748, 1.8556, 0.187_324, 0.468_124]);
    pub(crate) const BT2020: Matrix = Matrix([1.4746, 1.8814, 0.164_553, 0.571_353]);

    /// One pixel, 0 to 1, from video-range values of 0 to 255: what the clients' own drawing does.
    pub(crate) fn rgb(&self, y: f32, cb: f32, cr: f32) -> [f32; 3] {
        let y = (y - 16.0) / 219.0;
        let (cb, cr) = ((cb - 128.0) / 224.0, (cr - 128.0) / 224.0);
        [
            (y + self.0[0] * cr).clamp(0.0, 1.0),
            (y - self.0[2] * cb - self.0[3] * cr).clamp(0.0, 1.0),
            (y + self.0[1] * cb).clamp(0.0, 1.0),
        ]
    }
}

/// The `kind` of the package of Enhance's model.
pub const ENHANCE: &str = "enhance";

/// The `manifest.json` of the package of Enhance's model. Unknown fields are refused.
#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnhanceManifest {
    /// Always [`ENHANCE`].
    pub kind: String,
    /// Model name (`"real-esrgan-x4plus"`).
    pub name: String,
    /// Package version (for example `"2026.12.1"`).
    pub version: String,
    /// Model family; `"real-esrgan"` is the only one there is.
    pub family: String,
    /// The side of the square picture the model takes, in pixels. It gives one 4 times as large.
    pub input: u32,
    /// Compute policies the package was checked on.
    pub compute: Vec<String>,
    /// SPDX licence identifier.
    pub licence: String,
    /// Source documentation URL for the model weights.
    pub source: String,
    /// Download URL of the pinned checkpoint.
    pub checkpoint_url: String,
    /// Expected SHA-256 hex digest of the checkpoint file.
    pub checkpoint_sha256: String,
    /// Converter tool versions recorded at package build time.
    pub converter: BTreeMap<String, String>,
    /// Date when the package was built.
    pub built: String,
    /// Lowercase hex SHA-256 of the model's files.
    pub package_sha256: String,
}

/// The licence text that goes with every copy of the package. One made before it had it, or copied without, works all the same:
/// it is not among the files that are hashed.
pub const NOTICE: &str = "NOTICE";

/// Reads and checks the package of Enhance's model in `dir`: its manifest, licence and the hash of its files, as
/// [`crate::load_package`] does a detector's.
pub fn load_enhance_package(dir: &Path) -> Result<EnhanceManifest, VisionError> {
    let manifest = enhance_manifest(dir)?;
    let files = model_sources(dir, PackageForm::of(dir))?;
    if hash_sources(files)? != manifest.package_sha256 {
        return Err(VisionError::HashMismatch);
    }
    Ok(manifest)
}

/// The package's manifest, checked by itself: its files are not read.
pub fn enhance_manifest(dir: &Path) -> Result<EnhanceManifest, VisionError> {
    let bytes = std::fs::read(dir.join("manifest.json"))
        .map_err(|err| VisionError::BadPackage(format!("reading manifest.json: {err}")))?;
    let manifest: EnhanceManifest = parse_json(&bytes)?;
    allowed_licence(&manifest.licence)?;
    if manifest.kind != ENHANCE {
        return Err(VisionError::BadPackage("it is not Enhance's model".into()));
    }
    if manifest.family != "real-esrgan" {
        return Err(VisionError::Unsupported(format!(
            "model family {:?}",
            manifest.family
        )));
    }
    if !(64..=1024).contains(&manifest.input) {
        return Err(VisionError::BadPackage("input size".into()));
    }
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> serde_json::Value {
        serde_json::from_str(include_str!("../../../shared-fixtures/enhance.json")).unwrap()
    }

    fn numbers(value: &serde_json::Value) -> Vec<f64> {
        value
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap())
            .collect()
    }

    #[test]
    fn the_part_is_cut_as_the_apps_cut_it() {
        let shared = fixture();
        assert_eq!(shared["largestPart"], LARGEST_PART);
        for case in shared["cuts"].as_array().unwrap() {
            let picture = numbers(&case["picture"]);
            let part = numbers(&case["part"]);
            let part = Part {
                x: part[0],
                y: part[1],
                w: part[2],
                h: part[3],
            };
            let cut = part.cut(picture[0] as usize, picture[1] as usize).unwrap();
            let got = [cut.x, cut.y, cut.width, cut.height].map(|v| v as f64);
            assert_eq!(got.to_vec(), numbers(&case["cut"]), "{case}");
            assert!(cut.fits());
            let result = cut.plan(picture[0] as usize, picture[1] as usize).result();
            let result = [result.0 as f64, result.1 as f64];
            assert_eq!(result.to_vec(), numbers(&case["result"]), "{case}");
        }
    }

    #[test]
    fn what_is_no_part_of_the_picture_is_refused() {
        let part = |x, y, w, h| Part { x, y, w, h };
        for bad in [
            part(0.5, 0.0, 0.6, 1.0),
            part(-0.1, 0.0, 0.5, 0.5),
            part(0.0, 0.0, 0.0, 0.5),
            part(f64::NAN, 0.0, 0.5, 0.5),
            part(0.0, 0.0, f64::INFINITY, 0.5),
        ] {
            assert_eq!(bad.cut(3840, 2160), None, "{bad:?}");
        }
        assert!(!part(0.0, 0.0, 1.0, 1.0).cut(3840, 2160).unwrap().fits());
        // The last pixel of a picture is a part of it.
        assert_eq!(
            part(0.999_999_9, 0.0, 0.000_000_1, 1.0)
                .cut(640, 360)
                .unwrap()
                .width,
            1
        );
    }

    /// A picture of slow waves with a colour of its own in every corner.
    fn waves(width: usize, height: usize) -> Vec<u8> {
        (0..width * height)
            .flat_map(|at| {
                let (x, y) = ((at % width) as f32, (at / width) as f32);
                let wave = |a: f32, b: f32| (128.0 + 90.0 * (x / a).sin() * (y / b).cos()) as u8;
                [
                    wave(37.0, 29.0),
                    wave(53.0, 71.0),
                    (x / width as f32 * 255.0) as u8,
                    7,
                ]
            })
            .collect()
    }

    /// In the model's place: every pixel 16 times.
    struct Plain(usize);

    impl Enlarger for Plain {
        fn enlarge(&mut self, picture: &[u8], out: &mut [u8]) -> Result<(), VisionError> {
            let side = self.0 * FACTOR;
            for (at, to) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let (x, y) = (at % side / FACTOR, at / side / FACTOR);
                to.copy_from_slice(&picture[(y * self.0 + x) * 4..][..4]);
            }
            Ok(())
        }
    }

    /// For a client that shows it smaller: as wide as asked, the same picture, and never larger than it was.
    #[test]
    fn a_result_is_made_as_wide_as_it_is_shown() {
        let of = || Enlarged {
            width: 1600,
            height: 900,
            rgbx: waves(1600, 900),
        };
        let less = of().at_most(1280);
        assert_eq!(less.size(), (1280, 720));
        assert_eq!(of().at_most(1600).size(), (1600, 900));
        assert_eq!(of().at_most(4000).size(), (1600, 900));
        let all = of();
        for (x, y) in [(0, 0), (640, 360), (1279, 719), (17, 600)] {
            let was = ((x * 2 + 1) * 5 / 8, (y * 2 + 1) * 5 / 8);
            for i in 0..3 {
                let now = less.rgbx[(y * 1280 + x) * 4 + i];
                let then = all.rgbx[(was.1 * 1600 + was.0) * 4 + i];
                assert!(now.abs_diff(then) <= 6, "{x},{y}: {now} for {then}");
            }
        }
    }

    /// Every pixel of the result comes from its own place in the picture, whichever piece it was in, at the picture's edges
    /// too, and pieces that agree are joined without a trace.
    #[test]
    fn the_pieces_are_put_together_where_they_belong() {
        for (width, height, cut) in [
            (3840, 2160, (960, 540, 1920, 1080)),
            (3840, 2160, (3599, 2024, 241, 136)),
            (3840, 2160, (0, 0, 1, 1)),
            (2560, 1440, (100, 7, 949, 239)),
            (704, 480, (0, 0, 704, 480)),
            (1920, 1080, (0, 0, 1900, 1080)),
        ] {
            let picture = waves(width, height);
            let source = Source {
                width,
                height,
                pixels: Pixels::Rgbx(&picture),
            };
            let cut = Cut {
                x: cut.0,
                y: cut.1,
                width: cut.2,
                height: cut.3,
            };
            let plan = cut.plan(width, height);
            let made = enlarge(
                &Ready::new(&source, &plan, 208).unwrap(),
                &mut Plain(208),
                &|| true,
                &|_| true,
            )
            .unwrap();
            assert_eq!(made.size(), plan.result());
            let (w, h) = made.size();
            let mut worst = 0;
            for y in (0..h).step_by(7) {
                for x in (0..w).step_by(5) {
                    let place = |at: usize, of: usize, from: usize, len: usize, side: usize| {
                        let at = from as f64 + (at as f64 + 0.5) / of as f64 * len as f64;
                        (at as usize).min(side - 1)
                    };
                    let from = place(y, h, cut.y, cut.height, height) * width
                        + place(x, w, cut.x, cut.width, width);
                    for i in 0..3 {
                        let (got, want) = (made.rgbx[(y * w + x) * 4 + i], picture[from * 4 + i]);
                        worst = worst.max(got.abs_diff(want));
                    }
                }
            }
            // A pixel of the result stands for up to two of the picture's.
            assert!(worst <= 9, "{width}x{height} {cut:?}: {worst}");
        }
    }

    /// A part of a 4K picture, grey with stripes a pixel wide where `stripes` says how strong: halving takes them away.
    fn striped(width: usize, height: usize, stripes: impl Fn(usize, usize) -> i32) -> Ready {
        let picture: Vec<u8> = (0..width * height)
            .flat_map(|at| {
                let (x, y) = (at % width, at / width);
                let sign = if x % 2 == 0 { 1 } else { -1 };
                [(128 + sign * stripes(x, y)) as u8; 4]
            })
            .collect();
        let source = Source {
            width,
            height,
            pixels: Pixels::Rgbx(&picture),
        };
        let all = Cut {
            x: 0,
            y: 0,
            width,
            height,
        };
        Ready::new(&source, &all.plan(3840, 2160), 208).unwrap()
    }

    /// The plain one, but what it gives after its first so many pieces is `.1`, all of it.
    struct Then(usize, u8);

    impl Enlarger for Then {
        fn enlarge(&mut self, picture: &[u8], out: &mut [u8]) -> Result<(), VisionError> {
            if self.0 == 0 {
                out.fill(self.1);
                return Ok(());
            }
            self.0 -= 1;
            Plain(208).enlarge(picture, out)
        }
    }

    /// `ready` with `most` pieces made again, all of them white, and how many there were.
    fn made_again(ready: &Ready, most: usize) -> (Enlarged, usize) {
        let first = ready.first.columns.len() * ready.first.rows.len();
        let asked = std::cell::Cell::new(0);
        let more = |_| asked.replace(asked.get() + 1) < most;
        let made = enlarge(ready, &mut Then(first, 255), &|| true, &more).unwrap();
        (made, asked.get().min(most))
    }

    /// 30 December 2026: a number plate that could be read couldn't be any more. What the first pass lost is made again, what
    /// lost most first, and where there is no time for that the picture's own pixels are there.
    #[test]
    fn what_was_lost_most_is_made_again_first() {
        let near =
            |x: usize, y: usize, at: (usize, usize)| x.abs_diff(at.0) < 20 && y.abs_diff(at.1) < 10;
        let (weak, strong) = ((100, 90), (760, 420));
        let ready = striped(900, 500, |x, y| {
            match (near(x, y, weak), near(x, y, strong)) {
                (true, _) => 25,
                (_, true) => 60,
                _ => 0,
            }
        });
        // Two pixels of a light and a dark stripe in the result, which is 4 times as large.
        let with = |most: usize| {
            let (made, again) = made_again(&ready, most);
            assert_eq!(made.size(), (3600, 2000));
            let at = |(x, y): (usize, usize)| {
                [x, x + 1].map(|x| made.rgbx[(y * 4 * 3600 + x * 4 + 2) * 4])
            };
            assert_eq!(at((400, 250)), [128, 128]);
            (at(weak), at(strong), again)
        };
        // The picture's own stripes, which halving took away.
        let own = |[a, b]: [u8; 2], strength: u8| a > 128 + strength / 2 && b < 128 - strength / 2;
        let (a, b, again) = with(0);
        assert!(own(a, 25) && own(b, 60) && again == 0, "{a:?} {b:?}");
        let (a, b, _) = with(1);
        assert!(own(a, 25) && b == [255; 2], "{a:?} {b:?}");
        let (a, b, again) = with(usize::MAX);
        assert!(a[1] > 200 && b == [255; 2], "{a:?} {b:?}");
        // Of 18.
        assert!(again <= 4, "{again} pieces");
    }

    /// Where there is time for a part of a street only, none of its pieces is made again, as they would stand out as squares: the
    /// whole of it is the picture's own. With time for all of it, all of it is.
    #[test]
    fn a_patch_is_made_again_whole_or_not_at_all() {
        let (from, to) = ((100, 80), (700, 420));
        let ready = striped(900, 500, |x, y| {
            let inside = (from.0..to.0).contains(&x) && (from.1..to.1).contains(&y);
            60 * i32::from(inside)
        });
        let (none, some) = (made_again(&ready, 0).0, made_again(&ready, 5));
        assert_eq!(some.1, 5);
        assert!(none.rgbx == some.0.rgbx);
        let (all, again) = made_again(&ready, usize::MAX);
        assert!(again > 5 && again <= 18, "{again}");
        let white = |x: usize, y: usize| all.rgbx[(y * 3600 + x) * 4] > 250;
        for y in (from.1 + 10..to.1 - 10).step_by(7) {
            assert!((from.0 + 10..to.0 - 10).all(|x| white(x * 4, y * 4)), "{y}");
        }
        assert!(!white(40, 40) && !white(3500, 1900));
    }

    /// Two pieces that differ fade into each other: no pixel is far from the one beside it.
    #[test]
    fn one_piece_fades_into_the_next() {
        struct Moods(u8);
        impl Enlarger for Moods {
            fn enlarge(&mut self, _: &[u8], out: &mut [u8]) -> Result<(), VisionError> {
                self.0 += 1;
                out.fill(100 + self.0.wrapping_mul(37) % 64);
                Ok(())
            }
        }
        let picture = vec![0; 704 * 480 * 4];
        let source = Source {
            width: 704,
            height: 480,
            pixels: Pixels::Rgbx(&picture),
        };
        let cut = Cut {
            x: 0,
            y: 0,
            width: 704,
            height: 480,
        };
        let ready = Ready::new(&source, &cut.plan(704, 480), 208).unwrap();
        let made = enlarge(&ready, &mut Moods(0), &|| true, &|_| true).unwrap();
        let (w, h) = made.size();
        let at = |x: usize, y: usize| made.rgbx[(y * w + x) * 4];
        let mut steps = [0, 0];
        for y in (0..h - 1).step_by(3) {
            for x in 0..w - 1 {
                steps[0] = steps[0].max(at(x, y).abs_diff(at(x + 1, y)));
                steps[1] = steps[1].max(at(x, y).abs_diff(at(x, y + 1)));
            }
        }
        assert!(steps.iter().all(|&s| (1..=2).contains(&s)), "{steps:?}");
    }

    /// The rule for how large a picture the model is given, at the sizes cameras have.
    #[test]
    fn a_large_picture_is_made_smaller_first() {
        for (width, height, by) in [
            (3840, 2160, 0.5),
            (2160, 3840, 0.5),
            (5120, 1440, 0.5),
            (2560, 1440, 0.75),
            (1920, 1080, 1.0),
            (1280, 720, 1.0),
            (704, 480, 1.0),
        ] {
            assert_eq!(shrink(width, height), by, "{width}x{height}");
        }
    }

    #[test]
    fn no_piece_is_started_once_it_is_to_stop() {
        let picture = vec![0; 704 * 480 * 4];
        let source = Source {
            width: 704,
            height: 480,
            pixels: Pixels::Rgbx(&picture),
        };
        let cut = Cut {
            x: 0,
            y: 0,
            width: 704,
            height: 480,
        };
        let asked = std::cell::Cell::new(0);
        let ready = Ready::new(&source, &cut.plan(704, 480), 208).unwrap();
        let next = || {
            asked.set(asked.get() + 1);
            asked.get() < 3
        };
        let stopped = enlarge(&ready, &mut Plain(208), &next, &|_| true);
        assert!(matches!(stopped, Err(VisionError::Failed(_))));
        assert_eq!(asked.get(), 3);
    }

    #[test]
    fn the_package_is_checked_by_its_hash_and_kind() {
        let dir = tempfile::TempDir::new().unwrap();
        let model = dir.path().join("model.mlmodelc");
        std::fs::create_dir(&model).unwrap();
        std::fs::write(model.join("model.mil"), "m").unwrap();
        let hash = crate::package_sha256(&[("model.mlmodelc/model.mil".into(), b"m".to_vec())]);
        let write = |kind: &str| {
            let manifest = serde_json::json!({
                "kind": kind, "name": "m", "version": "1", "family": "real-esrgan", "input": 208, "compute": ["ane"],
                "licence": "BSD-3-Clause", "source": "", "checkpoint_url": "", "checkpoint_sha256": "",
                "converter": {}, "built": "", "package_sha256": hash,
            });
            std::fs::write(dir.path().join("manifest.json"), manifest.to_string()).unwrap();
        };
        write(ENHANCE);
        assert_eq!(load_enhance_package(dir.path()).unwrap().input, 208);
        assert_eq!(crate::identify_package(dir.path()).unwrap().kind, ENHANCE);
        assert!(crate::load_package(dir.path()).is_err());
        std::fs::write(model.join("model.mil"), "other").unwrap();
        assert_eq!(
            load_enhance_package(dir.path()),
            Err(VisionError::HashMismatch)
        );
        write("search");
        assert!(load_enhance_package(dir.path()).is_err());
    }

    #[test]
    fn the_colours_are_the_stream_s_own() {
        for matrix in [Matrix::BT601, Matrix::BT709, Matrix::BT2020] {
            assert_eq!(matrix.rgb(16.0, 128.0, 128.0), [0.0; 3]);
            assert_eq!(matrix.rgb(235.0, 128.0, 128.0), [1.0; 3]);
        }
        // BT.709's red.
        let red = Matrix::BT709.rgb(63.0, 102.0, 240.0);
        assert!(red[0] > 0.99 && red[1] < 0.01 && red[2] < 0.01, "{red:?}");
    }
}
