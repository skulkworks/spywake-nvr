//! Area-average scaling of 8-bit planes, in integer arithmetic so every machine gives the same bytes.
//!
//! Each output sample is the mean of the source samples it covers, each weighted by how much of it is covered. At
//! 1:1 that is an exact copy, at 2:1 the mean of each pair, and at other ratios a box filter that does not alias the
//! way bilinear sampling does when it shrinks by more than 2. Only shrinking or 1:1 is supported: an output axis is
//! never longer than its source.

/// Fixed-point one for the weights: every output sample's weights add up to exactly this.
const ONE: u32 = 1 << 14;

/// Bits kept below the integer part between the two passes.
const MID_BITS: u32 = 8;

/// For each output sample, the first source sample it covers and the weights of the samples it covers from there.
struct Taps {
    starts: Vec<usize>,
    /// `weights[i]` are output sample `i`'s weights; each list adds up to [`ONE`].
    weights: Vec<Vec<u32>>,
}

impl Taps {
    /// Weights from `src` samples to `dst`; `None` unless `0 < dst <= src`.
    fn new(src: usize, dst: usize) -> Option<Taps> {
        if dst == 0 || dst > src {
            return None;
        }
        let (src64, dst64) = (src as u64, dst as u64);
        let mut starts = Vec::with_capacity(dst);
        let mut weights = Vec::with_capacity(dst);
        for i in 0..dst64 {
            // Output sample `i` covers source positions [i·src, (i+1)·src) in units of 1/dst of a source sample.
            let lo = i.checked_mul(src64)?;
            let hi = lo.checked_add(src64)?;
            let first = lo / dst64;
            let last = (hi - 1) / dst64;
            // Weights are differences of the rounded running coverage, so each is at least 0 and they add up to
            // exactly ONE (the last running value is `src`, which rounds to ONE). Coverage is at most `src`, so the
            // product fits a u64 easily.
            let rounded = |covered: u64| (covered * u64::from(ONE) + src64 / 2) / src64;
            let mut before = 0u64;
            let mut list = Vec::with_capacity(usize::try_from(last - first + 1).ok()?);
            for j in first..=last {
                let covered = hi.min((j + 1) * dst64) - lo;
                let now = rounded(covered);
                list.push(u32::try_from(now.checked_sub(before)?).ok()?);
                before = now;
            }
            starts.push(usize::try_from(first).ok()?);
            weights.push(list);
        }
        Some(Taps { starts, weights })
    }
}

/// Scales a packed `src_w`×`src_h` plane to `dst_w`×`dst_h`; `None` if a size is zero, either axis grows, or `src`
/// is not exactly `src_w × src_h` bytes. Equal sizes return a copy of `src`.
pub(crate) fn scale_plane(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
) -> Option<Vec<u8>> {
    if src.len() != src_w.checked_mul(src_h)? {
        return None;
    }
    if dst_w == 0 || dst_h == 0 || dst_w > src_w || dst_h > src_h {
        return None;
    }
    // Before any tap table: a 1:1 snapshot needs nothing built.
    if (src_w, src_h) == (dst_w, dst_h) {
        return Some(src.to_vec());
    }
    let across = Taps::new(src_w, dst_w)?;
    let down = Taps::new(src_h, dst_h)?;

    // Across: each source row to `dst_w` samples with MID_BITS fraction bits. A sum is at most ONE × 255, so
    // `(sum + 2^5) >> 6` is at most 255 << 8, which fits a u16.
    let mut mid: Vec<u16> = Vec::with_capacity(dst_w.checked_mul(src_h)?);
    for row in src.chunks_exact(src_w) {
        for (&start, weights) in across.starts.iter().zip(&across.weights) {
            let taps = row.get(start..start.checked_add(weights.len())?)?;
            let sum: u32 = taps
                .iter()
                .zip(weights)
                .map(|(&p, &w)| u32::from(p) * w)
                .sum();
            let shift = 14 - MID_BITS;
            mid.push(u16::try_from((sum + (1 << (shift - 1))) >> shift).ok()?);
        }
    }

    // Down: each output row from `mid`. A sum is at most ONE × (255 << 8) = 1,069,547,520, under u32::MAX even with the
    // rounding half added, and at most 255 once shifted.
    let mut out = vec![0u8; dst_w.checked_mul(dst_h)?];
    let mut sums = vec![0u32; dst_w];
    let shift = 14 + MID_BITS;
    for ((&start, weights), out_row) in down
        .starts
        .iter()
        .zip(&down.weights)
        .zip(out.chunks_exact_mut(dst_w))
    {
        let rows = mid.get(
            start.checked_mul(dst_w)?..start.checked_add(weights.len())?.checked_mul(dst_w)?,
        )?;
        // Row by row, not column by column: the compiler does several samples of a row at a time.
        sums.fill(1 << (shift - 1));
        for (row, &weight) in rows.chunks_exact(dst_w).zip(weights) {
            for (sum, &m) in sums.iter_mut().zip(row) {
                *sum += u32::from(m) * weight;
            }
        }
        for (o, &sum) in out_row.iter_mut().zip(&sums) {
            *o = (sum >> shift) as u8;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_sizes_copy_exactly() {
        let src: Vec<u8> = (0..64u8).map(|v| v.wrapping_mul(37)).collect();
        assert_eq!(scale_plane(&src, 8, 8, 8, 8).unwrap(), src);
        // One axis 1:1 keeps that axis's samples untouched: a 2:1 shrink across only averages pairs within a row.
        let half = scale_plane(&src, 8, 8, 4, 8).unwrap();
        for (row_out, row_in) in half.as_chunks::<4>().0.iter().zip(src.as_chunks::<8>().0) {
            for (o, pair) in row_out.iter().zip(row_in.as_chunks::<2>().0) {
                let mean = (u16::from(pair[0]) + u16::from(pair[1])).div_ceil(2);
                assert_eq!(u16::from(*o), mean);
            }
        }
    }

    #[test]
    fn two_to_one_is_the_mean_of_each_two_by_two_block() {
        let src: Vec<u8> = (0..16 * 8).map(|i| ((i * 29) % 251) as u8).collect();
        let out = scale_plane(&src, 16, 8, 8, 4).unwrap();
        for y in 0..4 {
            for x in 0..8 {
                let at = |dx: usize, dy: usize| u32::from(src[(2 * y + dy) * 16 + 2 * x + dx]);
                let sum = at(0, 0) + at(1, 0) + at(0, 1) + at(1, 1);
                let got = u32::from(out[y * 8 + x]);
                // Two rounding steps: within one level of the exact mean.
                assert!(
                    got.abs_diff((sum + 2) / 4) <= 1,
                    "({x}, {y}): {got} vs {sum}/4"
                );
            }
        }
    }

    #[test]
    fn odd_ratios_keep_flat_planes_flat_and_weights_sum_to_one() {
        for (src, dst) in [(704, 640), (640, 213), (1920, 640), (7, 3), (5, 5), (3, 1)] {
            let taps = Taps::new(src, dst).unwrap();
            assert_eq!(taps.weights.len(), dst);
            assert!(taps.weights.iter().all(|w| w.iter().sum::<u32>() == ONE));
        }
        let flat = vec![123u8; 704 * 480];
        let out = scale_plane(&flat, 704, 480, 640, 360).unwrap();
        assert!(out.iter().all(|&v| v == 123));
    }

    #[test]
    fn growth_zero_sizes_and_wrong_lengths_are_refused() {
        let src = vec![0u8; 16];
        assert!(scale_plane(&src, 4, 4, 5, 4).is_none());
        assert!(scale_plane(&src, 4, 4, 4, 5).is_none());
        assert!(scale_plane(&src, 4, 4, 0, 2).is_none());
        assert!(scale_plane(&src, 4, 3, 2, 2).is_none());
    }

    /// Every output sample is its own weighted sum, whatever order the rows are added in.
    #[test]
    fn a_shrunk_plane_is_the_weighted_sum_sample_by_sample() {
        let (w, h) = (214, 120);
        let src: Vec<u8> = (0..w * h).map(|i| ((i * i / 7 + i) % 256) as u8).collect();
        for (dw, dh) in [(107, 60), (160, 90), (33, 120), (214, 7)] {
            let (across, down) = (Taps::new(w, dw).unwrap(), Taps::new(h, dh).unwrap());
            let mid = |x: usize, y: usize| {
                let taps = &src[y * w + across.starts[x]..];
                let sum: u32 = across.weights[x]
                    .iter()
                    .zip(taps)
                    .map(|(k, &p)| k * u32::from(p))
                    .sum();
                (sum + 32) >> 6
            };
            let out = scale_plane(&src, w, h, dw, dh).unwrap();
            for (i, &got) in out.iter().enumerate() {
                let (x, y) = (i % dw, i / dw);
                let rows = down.starts[y]..;
                let sum: u32 = down.weights[y]
                    .iter()
                    .zip(rows)
                    .map(|(k, row)| k * mid(x, row))
                    .sum();
                assert_eq!(
                    u32::from(got),
                    (sum + (1 << 21)) >> 22,
                    "{dw}x{dh} ({x}, {y})"
                );
            }
        }
    }
}
