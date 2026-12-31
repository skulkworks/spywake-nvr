//! The detector's input made on the processor: an NV12 picture letterboxed into the square of 0 to 255 RGB planes the
//! ONNX models take.
//!
//! It gives what the Mac's GPU kernel gives (`apple/letterbox.metal`): four bilinear samples a quarter of an output pixel
//! either side of the centre along each axis the picture is shrunk on, averaged, on luma and chroma alike; BT.601 video
//! range to RGB; rounded to whole levels, as the Mac's 8-bit input is; and black bars. Those four samples are every pairing
//! of two positions across with two down, so the filter is one across and then one down.
//!
//! Nothing here is about Linux: a test in the Mac's detector compiles this file too and holds it against the kernel.

use crate::Picture;
use crate::outputs::Letterbox;

/// The source pixels one output pixel takes along one axis, and how much of each.
#[derive(Clone, Copy)]
struct Taps {
    from: [usize; 4],
    share: [f32; 4],
}

/// One axis of one plane: the taps of each output pixel inside the active area.
struct Axis(Vec<Taps>);

impl Axis {
    /// For outputs whose centres lie at `centres` (fractions of the picture), spread by `step`, in a plane of `len` pixels.
    fn new(centres: &[f32], step: f32, len: usize) -> Axis {
        let last = len.saturating_sub(1);
        let sample = |at: f32| {
            // A texture's sampler: pixel centres at half steps, the edge pixels continued outwards, shares in 256ths.
            let at = at * len as f32 - 0.5;
            let low = at.floor();
            let part = ((at - low) * 256.0).round() / 256.0;
            let pixel = |i: f32| (i.max(0.0) as usize).min(last);
            (pixel(low), pixel(low + 1.0), part)
        };
        Axis(
            centres
                .iter()
                .map(|&at| {
                    let (a, b, part) = sample(at + step);
                    let (c, d, other) = sample(at - step);
                    Taps {
                        from: [a, b, c, d],
                        share: [
                            (1.0 - part) * 0.5,
                            part * 0.5,
                            (1.0 - other) * 0.5,
                            other * 0.5,
                        ],
                    }
                })
                .collect(),
        )
    }
}

/// Resizes one plane of `C` interleaved channels, `width` pixels a row, to `across`×`down`.
fn resize<const C: usize>(plane: &[u8], width: usize, across: &Axis, down: &Axis) -> Vec<f32> {
    let row_len = across.0.len() * C;
    let rows = plane.len() / (width * C).max(1);
    // Each source row that is used, resized across once.
    let mut wide = vec![0f32; rows * row_len];
    let mut done = vec![false; rows];
    let mut out = vec![0f32; down.0.len() * row_len];
    for (taps, line) in down.0.iter().zip(out.chunks_exact_mut(row_len.max(1))) {
        for row in taps.from {
            if std::mem::replace(&mut done[row], true) {
                continue;
            }
            let source = &plane[row * width * C..][..width * C];
            let target = &mut wide[row * row_len..][..row_len];
            for (pixel, taps) in target.as_chunks_mut::<C>().0.iter_mut().zip(&across.0) {
                for (c, value) in pixel.iter_mut().enumerate() {
                    *value = (0..4)
                        .map(|k| f32::from(source[taps.from[k] * C + c]) * taps.share[k])
                        .sum();
                }
            }
        }
        let [a, b, c, d] = taps.from.map(|row| &wide[row * row_len..][..row_len]);
        let [p, q, r, s] = taps.share;
        for (((value, (a, b)), c), d) in line.iter_mut().zip(a.iter().zip(b)).zip(c).zip(d) {
            *value = a * p + b * q + c * r + d * s;
        }
    }
    out
}

/// The outputs whose centres lie inside an active area from `origin` over `size`, in a row of `side`: the first of them,
/// and where each centre lies in the picture.
fn inside(side: usize, origin: f32, size: f32) -> (usize, Vec<f32>) {
    let at = |i: usize| (i as f32 + 0.5 - origin) / size;
    let within = |at: &f32| (0.0..=1.0).contains(at);
    let first = (0..side).find(|&i| within(&at(i))).unwrap_or(side);
    (first, (first..side).map(at).take_while(within).collect())
}

/// Letterboxes `picture` into `input`, three planes of `letterbox.side`² values, red first.
pub(crate) fn letterbox(
    picture: &Picture,
    letterbox: &Letterbox,
    input: &mut Vec<f32>,
) -> Result<(), String> {
    let side = usize::try_from(letterbox.side).map_err(|_| "input side too large")?;
    let (width, height) = (usize::from(picture.width()), usize::from(picture.height()));
    let (luma, chroma) = picture.to_nv12();
    if luma.len() != width * height || chroma.len() != width * (height / 2) || width < 2 {
        return Err("the picture's planes do not fit its size".to_string());
    }
    let (origin, size) = (letterbox.origin(), letterbox.size());
    let (left, across) = inside(side, origin.0, size.0);
    let (top, down) = inside(side, origin.1, size.1);
    // Half a pixel of slack, as in the Mac's kernel: an axis kept at its size is copied, not blurred.
    let step = |size: f32, source: usize| {
        if size < source as f32 - 0.5 {
            0.25 / size
        } else {
            0.0
        }
    };
    let (step_x, step_y) = (step(size.0, width), step(size.1, height));
    let y = resize::<1>(
        &luma,
        width,
        &Axis::new(&across, step_x, width),
        &Axis::new(&down, step_y, height),
    );
    let uv = resize::<2>(
        &chroma,
        width / 2,
        &Axis::new(&across, step_x, width / 2),
        &Axis::new(&down, step_y, height / 2),
    );

    let pixels = side * side;
    input.clear();
    input.resize(3 * pixels, 0.0);
    let columns = across.len().max(1);
    let (red, rest) = input.split_at_mut(pixels);
    let (green, blue) = rest.split_at_mut(pixels);
    let lines = y.chunks_exact(columns).zip(uv.chunks_exact(2 * columns));
    for (row, (y, uv)) in lines.enumerate() {
        let start = (top + row) * side + left;
        let targets = red[start..][..columns]
            .iter_mut()
            .zip(&mut green[start..][..columns])
            .zip(&mut blue[start..][..columns]);
        for (((r, g), b), (y, uv)) in targets.zip(y.iter().zip(uv.as_chunks::<2>().0)) {
            // Video range: luma 16 to 235, chroma 16 to 240 around 128. BT.601.
            let y = (y - 16.0) * (255.0 / 219.0);
            let cb = (uv[0] - 128.0) * (255.0 / 224.0);
            let cr = (uv[1] - 128.0) * (255.0 / 224.0);
            let level = |v: f32| (v.clamp(0.0, 255.0) + 0.5).floor();
            *r = level(y + 1.402 * cr);
            *g = level(y - 0.344136 * cb - 0.714136 * cr);
            *b = level(y + 1.772 * cb);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A wide picture of one colour: that colour in the middle, black bars above and below, the edge on a whole pixel.
    #[test]
    fn a_wide_picture_sits_between_black_bars() {
        let (w, h) = (640u16, 360u16);
        let pixels = usize::from(w) * usize::from(h);
        let red = [90u8, 240].repeat(pixels / 4);
        let picture = Picture::from_nv12(0, 0, w, h, 16.0 / 9.0, vec![81; pixels], red).unwrap();
        let geometry = Letterbox::new(512, picture.aspect()).unwrap();
        let mut input = vec![];
        letterbox(&picture, &geometry, &mut input).unwrap();
        assert_eq!(input.len(), 3 * 512 * 512);
        let at = |x: usize, y: usize| [0, 1, 2].map(|c| input[c * 512 * 512 + y * 512 + x]);
        for x in [0, 255, 511] {
            assert_eq!(at(x, 111), [0.0; 3]);
            assert_eq!(at(x, 112), [254.0, 0.0, 0.0]);
            assert_eq!(at(x, 399), [254.0, 0.0, 0.0]);
            assert_eq!(at(x, 400), [0.0; 3]);
        }
    }
}
