//! The pictures a search model is given: an event's stored stills, decoded, and square cuts of them scaled to the model's
//! size.

use crate::VisionError;

/// The most objects of one event that get a cut of their own.
pub const OBJECT_CUTS: usize = 4;
/// The least a cut shows of the picture, in pixels each way: less would be blown up from almost nothing.
const LEAST_CUT: f64 = 96.0;
/// The largest side of a still that is decoded.
const MAX_SIDE: usize = 8192;

/// A picture in memory, eight bits a colour.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rgb {
    width: usize,
    height: usize,
    /// Red, green, blue, row by row, with nothing between the rows.
    data: Vec<u8>,
}

/// A square region of a picture in pixels, which may reach past its edges.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cut {
    left: i64,
    top: i64,
    right: i64,
    bottom: i64,
}

/// Each object's own cut of a `width`×`height` picture: its box (left, top, width and height as fractions) with half its
/// longer side added on each side, square and at least 96 px across, [`OBJECT_CUTS`] at most. Boxes with nothing in them
/// are left out.
pub fn object_cuts(boxes: &[[f64; 4]], width: usize, height: usize) -> Vec<Cut> {
    let (w, h) = (width as f64, height as f64);
    boxes
        .iter()
        .filter(|[x, y, bw, bh]| {
            [x, y].iter().all(|v| (0.0..=1.0).contains(*v))
                && [bw, bh].iter().all(|v| **v > 0.0 && **v <= 1.0)
        })
        .take(OBJECT_CUTS)
        .map(|&[x, y, bw, bh]| {
            let half = ((bw * w).max(bh * h) * 2.0).max(LEAST_CUT) / 2.0;
            let (cx, cy) = ((x + bw / 2.0) * w, (y + bh / 2.0) * h);
            // Fractions of a picture's own size: far inside an i64.
            let (left, top) = ((cx - half).floor() as i64, (cy - half).floor() as i64);
            let side = (half * 2.0).round() as i64;
            Cut {
                left,
                top,
                right: left + side,
                bottom: top + side,
            }
        })
        .collect()
}

impl Rgb {
    /// A picture of `data`, or `None` when that isn't `width`×`height` pixels.
    pub fn new(width: usize, height: usize, data: Vec<u8>) -> Option<Rgb> {
        let fits = width.checked_mul(height)?.checked_mul(3)? == data.len();
        (fits && width > 0 && height > 0).then_some(Rgb {
            width,
            height,
            data,
        })
    }

    /// Decodes a stored WebP still.
    pub fn from_webp(bytes: &[u8]) -> Result<Rgb, VisionError> {
        let bad = || VisionError::Failed("the still can't be decoded".into());
        let (width, height) = crate::webp::info(bytes).ok_or_else(bad)?;
        if width > MAX_SIDE || height > MAX_SIDE {
            return Err(VisionError::BadGeometry);
        }
        let (width, height, data) = crate::webp::decode_rgb(bytes).ok_or_else(bad)?;
        Rgb::new(width, height, data).ok_or(VisionError::BadGeometry)
    }

    /// Width in pixels.
    pub fn width(&self) -> usize {
        self.width
    }

    /// Height in pixels.
    pub fn height(&self) -> usize {
        self.height
    }

    /// The pixels, red, green and blue, row by row.
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// The whole picture squashed into a square `side` pixels across, as the model was trained with. Nothing is cut off.
    pub fn squashed(&self, side: usize) -> Rgb {
        self.scaled(side)
    }

    /// `cut` of the picture, black where it reaches past the edge, scaled to `side` pixels across.
    pub fn cut(&self, cut: Cut, side: usize) -> Rgb {
        let length = |from: i64, to: i64| usize::try_from(to - from).unwrap_or(0).max(1);
        let (width, height) = (length(cut.left, cut.right), length(cut.top, cut.bottom));
        let mut data = vec![0; width * height * 3];
        for (y, row) in (cut.top..).zip(data.chunks_exact_mut(width * 3)) {
            let Some(from) = usize::try_from(y).ok().filter(|y| *y < self.height) else {
                continue;
            };
            let from = &self.data[from * self.width * 3..(from + 1) * self.width * 3];
            for (x, to) in (cut.left..).zip(row.as_chunks_mut::<3>().0) {
                let pixel = usize::try_from(x)
                    .ok()
                    .and_then(|x| from.get(x * 3..x * 3 + 3));
                if let Some(pixel) = pixel {
                    to.copy_from_slice(pixel);
                }
            }
        }
        Rgb {
            width,
            height,
            data,
        }
        .scaled(side)
    }

    /// Scaled to a square `side` pixels across, each output pixel the mean of the pixels round it, weighted by a triangle
    /// as wide as the shrinking makes it: what the pictures the model learned from went through.
    fn scaled(&self, side: usize) -> Rgb {
        let side = side.max(1);
        let across = weights(self.width, side);
        let down = weights(self.height, side);
        let mut mid = vec![0u8; side * self.height * 3];
        for (row, out) in self
            .data
            .chunks_exact(self.width * 3)
            .zip(mid.chunks_exact_mut(side * 3))
        {
            for ((first, weights), to) in across.iter().zip(out.as_chunks_mut::<3>().0) {
                let mut sum = [0.5f32; 3];
                for (pixel, w) in row[first * 3..].as_chunks::<3>().0.iter().zip(weights) {
                    for (s, v) in sum.iter_mut().zip(pixel) {
                        *s += f32::from(*v) * w;
                    }
                }
                to.copy_from_slice(&sum.map(|s| s as u8));
            }
        }
        let mut data = vec![0u8; side * side * 3];
        let mut sums = vec![0f32; side * 3];
        for ((first, weights), out) in down.iter().zip(data.chunks_exact_mut(side * 3)) {
            sums.fill(0.5);
            for (row, w) in mid[first * side * 3..].chunks_exact(side * 3).zip(weights) {
                for (s, v) in sums.iter_mut().zip(row) {
                    *s += f32::from(*v) * w;
                }
            }
            for (to, s) in out.iter_mut().zip(&sums) {
                *to = *s as u8;
            }
        }
        Rgb {
            width: side,
            height: side,
            data,
        }
    }
}

/// For each of `to` output pixels, the first of the `from` source pixels it is made of and the weight of each from there,
/// which add up to 1.
fn weights(from: usize, to: usize) -> Vec<(usize, Vec<f32>)> {
    let scale = from as f64 / to as f64;
    let reach = scale.max(1.0);
    (0..to)
        .map(|k| {
            let centre = (k as f64 + 0.5) * scale;
            // Not below 0, and the end not past the last pixel.
            let first = (centre - reach + 0.5).max(0.0) as usize;
            let end = ((centre + reach + 0.5) as usize).min(from).max(first + 1);
            let raw: Vec<f64> = (first..end)
                .map(|x| (1.0 - ((x as f64 + 0.5 - centre) / reach).abs()).max(0.0))
                .collect();
            let sum: f64 = raw.iter().sum();
            (first, raw.iter().map(|w| (w / sum) as f32).collect())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_objects_cut_is_square_padded_and_never_tiny() {
        let one = |b| object_cuts(&[b], 640, 360)[0];
        // 128 × 36 px at the middle: twice the longer side.
        let cut = one([0.4, 0.45, 0.2, 0.1]);
        assert_eq!((cut.left, cut.right), (192, 448));
        assert_eq!((cut.top, cut.bottom), (52, 308));
        // A dot gets 96 px, and may reach past the edge.
        let cut = one([0.0, 0.0, 0.01, 0.01]);
        assert_eq!(
            (cut.right - cut.left, cut.left, cut.top),
            (96, -45, -47),
            "{cut:?}"
        );
        assert!(object_cuts(&[[0.1, 0.1, 0.0, 0.2], [f64::NAN; 4]], 640, 360).is_empty());
        assert_eq!(object_cuts(&[[0.1; 4]; 9], 640, 360).len(), OBJECT_CUTS);
    }

    #[test]
    fn a_cut_past_the_edge_is_black_there_and_scaling_keeps_flat_colours() {
        let red = Rgb::new(40, 20, [200, 10, 0].repeat(800)).unwrap();
        for side in [7, 20, 64] {
            assert_eq!(
                red.squashed(side).data(),
                [200, 10, 0].repeat(side * side),
                "{side}"
            );
        }
        let cut = Cut {
            left: -20,
            top: 0,
            right: 20,
            bottom: 40,
        };
        let out = red.cut(cut, 40);
        let at = |x: usize, y: usize| &out.data()[(y * 40 + x) * 3..][..3];
        assert_eq!(at(5, 5), [0, 0, 0]);
        assert_eq!(at(30, 5), [200, 10, 0]);
        assert_eq!(at(30, 30), [0, 0, 0]);
    }
}
