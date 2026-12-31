use crate::rect::fit_span;
use crate::{GeomError, Point, Polygon, Rect};

/// A grid of cells over the picture, row-major.
///
/// Memory usage and the work of [`CellMask::add_rect`] and [`CellMask::add_polygon`] grow with
/// `cols * rows`. Callers that take grid dimensions from configuration or a client must bound
/// them before building a mask.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellMask {
    cols: u16,
    rows: u16,
    bits: Vec<u8>,
}

impl CellMask {
    /// Creates an empty mask with all cells cleared.
    ///
    /// A zero dimension is accepted: the mask has no cells, `count` is `0`, and `to_bytes` is empty.
    pub fn empty(cols: u16, rows: u16) -> CellMask {
        CellMask {
            cols,
            rows,
            bits: vec![0; byte_len(cols, rows)],
        }
    }

    /// Number of columns in the grid.
    pub fn cols(&self) -> u16 {
        self.cols
    }

    /// Number of rows in the grid.
    pub fn rows(&self) -> u16 {
        self.rows
    }

    /// Returns whether the cell at `(col, row)` is set, or `false` outside the grid.
    pub fn get(&self, col: u16, row: u16) -> bool {
        if col >= self.cols || row >= self.rows {
            return false;
        }
        let (byte_idx, mask) = bit_pos(self.cols, col, row);
        self.bits.get(byte_idx).is_some_and(|&b| (b & mask) != 0)
    }

    /// Sets or clears the cell at `(col, row)`; does nothing outside the grid.
    pub fn set(&mut self, col: u16, row: u16, on: bool) {
        if col >= self.cols || row >= self.rows {
            return;
        }
        let (byte_idx, mask) = bit_pos(self.cols, col, row);
        if let Some(byte) = self.bits.get_mut(byte_idx) {
            if on {
                *byte |= mask;
            } else {
                *byte &= !mask;
            }
        }
    }

    /// Number of set cells in the mask.
    pub fn count(&self) -> usize {
        self.bits.iter().map(|b| b.count_ones() as usize).sum()
    }

    /// Clears every cell in the mask.
    pub fn clear(&mut self) {
        self.bits.fill(0);
    }

    /// Sets every cell whose centre is inside the polygon.
    pub fn add_polygon(&mut self, polygon: &Polygon) {
        if self.cols == 0 || self.rows == 0 {
            return;
        }
        let bounds = polygon.bounds();
        let Some((c_start, c_end)) = overlapping_range(bounds.x, bounds.right(), self.cols) else {
            return;
        };
        let Some((r_start, r_end)) = overlapping_range(bounds.y, bounds.bottom(), self.rows) else {
            return;
        };
        let cols_f = f64::from(self.cols);
        let rows_f = f64::from(self.rows);
        for row in r_start..=r_end {
            let cy = ((f64::from(row) + 0.5) / rows_f) as f32;
            for col in c_start..=c_end {
                let cx = ((f64::from(col) + 0.5) / cols_f) as f32;
                if polygon.contains(Point { x: cx, y: cy }) {
                    self.set(col, row, true);
                }
            }
        }
    }

    /// Sets every cell that overlaps the box by a positive area.
    ///
    /// A cell `(c, r)` is set if and only if `rect.x < boundary(c + 1)`, `rect.right() > boundary(c)`,
    /// `rect.y < boundary(r + 1)`, and `rect.bottom() > boundary(r)`, where `boundary(k)` is
    /// `cell_rect(k, 0).x` for `k < cols` and `1.0` for `k == cols` (and similarly for rows).
    /// Does nothing if the mask has a zero dimension or `rect` has non-finite or non-positive edges.
    pub fn add_rect(&mut self, rect: Rect) {
        if self.cols == 0 || self.rows == 0 {
            return;
        }
        let right = rect.right();
        let bottom = rect.bottom();
        if !rect.x.is_finite()
            || !rect.y.is_finite()
            || !rect.w.is_finite()
            || !rect.h.is_finite()
            || !right.is_finite()
            || !bottom.is_finite()
            || rect.w <= 0.0
            || rect.h <= 0.0
            || right <= rect.x
            || bottom <= rect.y
        {
            return;
        }
        let Some((c_start, c_end)) = overlapping_range(rect.x, right, self.cols) else {
            return;
        };
        let Some((r_start, r_end)) = overlapping_range(rect.y, bottom, self.rows) else {
            return;
        };
        for row in r_start..=r_end {
            for col in c_start..=c_end {
                self.set(col, row, true);
            }
        }
    }

    /// Sets every cell that is set in `other`.
    ///
    /// # Panics
    ///
    /// Panics when `self` and `other` have different dimensions.
    pub fn union_with(&mut self, other: &CellMask) {
        assert!(
            self.cols == other.cols && self.rows == other.rows,
            "cell mask sizes differ: {}x{} vs {}x{}",
            self.cols,
            self.rows,
            other.cols,
            other.rows
        );
        for (dst, &src) in self.bits.iter_mut().zip(other.bits.iter()) {
            *dst |= src;
        }
    }

    /// The bounding box of one cell as fractions, or `None` outside the grid.
    pub fn cell_rect(&self, col: u16, row: u16) -> Option<Rect> {
        if col >= self.cols || row >= self.rows {
            return None;
        }
        let col_u32 = u32::from(col);
        let row_u32 = u32::from(row);
        let (x, w) = fit_span(
            boundary(col_u32, self.cols),
            boundary(col_u32 + 1, self.cols),
        )?;
        let (y, h) = fit_span(
            boundary(row_u32, self.rows),
            boundary(row_u32 + 1, self.rows),
        )?;
        Some(Rect { x, y, w, h })
    }

    /// Bits row-major, first cell in the most significant bit of byte 0, last byte zero-padded.
    pub fn to_bytes(&self) -> Vec<u8> {
        self.bits.clone()
    }

    /// Decodes a row-major bitmask, rejecting wrong lengths or non-zero padding bits.
    pub fn from_bytes(cols: u16, rows: u16, bytes: &[u8]) -> Result<CellMask, GeomError> {
        if bytes.len() != byte_len(cols, rows) {
            return Err(GeomError::BadMaskBytes);
        }
        let total = u64::from(cols) * u64::from(rows);
        let rem = (total % 8) as u32;
        if rem != 0 {
            let pad_mask = (1_u8 << (8 - rem)) - 1;
            if let Some(&last) = bytes.last()
                && (last & pad_mask) != 0
            {
                return Err(GeomError::BadMaskBytes);
            }
        }
        Ok(CellMask {
            cols,
            rows,
            bits: bytes.to_vec(),
        })
    }
}

fn byte_len(cols: u16, rows: u16) -> usize {
    let cells = u64::from(cols) * u64::from(rows);
    cells.div_ceil(8) as usize
}

fn bit_pos(cols: u16, col: u16, row: u16) -> (usize, u8) {
    let idx = u64::from(row) * u64::from(cols) + u64::from(col);
    let byte_idx = (idx / 8) as usize;
    let mask = 0x80_u8 >> (idx % 8);
    (byte_idx, mask)
}

fn boundary(idx: u32, count: u16) -> f32 {
    if idx >= u32::from(count) {
        1.0
    } else {
        (f64::from(idx) / f64::from(count)) as f32
    }
}

/// Finds the exact inclusive range of indices `c in 0..count` satisfying
/// `lo < boundary(c + 1, count)` and `hi > boundary(c, count)`.
fn overlapping_range(lo: f32, hi: f32, count: u16) -> Option<(u16, u16)> {
    if count == 0 || hi <= lo || lo >= 1.0 || hi <= 0.0 {
        return None;
    }
    let last = u32::from(count) - 1;

    // Smallest c in 0..count with lo < boundary(c + 1, count).
    let mut low = 0_u32;
    let mut high = last;
    while low < high {
        let mid = low + (high - low) / 2;
        if lo < boundary(mid + 1, count) {
            high = mid;
        } else {
            low = mid + 1;
        }
    }
    let start = low;

    // Largest c in 0..count with hi > boundary(c, count).
    let mut low = 0_u32;
    let mut high = last;
    while low < high {
        let mid = low + (high - low).div_ceil(2);
        if hi > boundary(mid, count) {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    let end = low;

    if start <= end {
        Some((start as u16, end as u16))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRIDS: [(u16, u16); 6] = [(20, 12), (12, 20), (16, 9), (64, 36), (100, 100), (7, 3)];

    struct Rng(u64);

    impl Rng {
        fn next_u32(&mut self) -> u32 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 32) as u32
        }

        fn next_unit(&mut self) -> f32 {
            let bits = self.next_u32() >> 8;
            (bits as f32) / ((1u32 << 24) as f32)
        }

        fn next_usize(&mut self, bound: usize) -> usize {
            (self.next_u32() as usize) % bound
        }
    }

    #[test]
    fn cell_mask_from_polygon_centres() {
        let left_half = Polygon::new(vec![
            Point { x: 0.0, y: 0.0 },
            Point { x: 0.5, y: 0.0 },
            Point { x: 0.5, y: 1.0 },
            Point { x: 0.0, y: 1.0 },
        ])
        .unwrap();
        let mut mask = CellMask::empty(20, 12);
        mask.add_polygon(&left_half);
        assert_eq!(mask.count(), 120);
        for row in 0..12 {
            for col in 0..20 {
                assert_eq!(mask.get(col, row), col < 10, "cell ({col}, {row})");
            }
        }
    }

    #[test]
    fn cell_mask_from_rect_overlap() {
        let mut mask = CellMask::empty(20, 12);
        let rect = Rect::new(0.04, 0.0, 0.02, 0.05).unwrap();
        mask.add_rect(rect);
        assert_eq!(mask.count(), 2);
        assert!(mask.get(0, 0));
        assert!(mask.get(1, 0));
    }

    #[test]
    fn cell_mask_bytes() {
        let mut mask = CellMask::empty(20, 12);
        mask.set(0, 0, true);
        mask.set(19, 11, true);

        let bytes = mask.to_bytes();
        assert_eq!(bytes.len(), 30);
        assert_eq!(bytes[0], 0x80);
        assert_eq!(bytes[29], 0x01);
        for &b in &bytes[1..29] {
            assert_eq!(b, 0);
        }

        let round_trip = CellMask::from_bytes(20, 12, &bytes).unwrap();
        assert_eq!(round_trip, mask);
        assert_eq!(
            CellMask::from_bytes(20, 12, &[0; 29]),
            Err(GeomError::BadMaskBytes)
        );

        // Non-corner cells catch swapped rows and columns.
        for &(col, row, byte_idx, expected_byte) in &[
            (1_u16, 0_u16, 0_usize, 0x40_u8),
            (0, 1, 2, 0x08),
            (7, 5, 13, 0x10),
        ] {
            let mut single = CellMask::empty(20, 12);
            single.set(col, row, true);
            let encoded = single.to_bytes();
            let mut expected = [0_u8; 30];
            expected[byte_idx] = expected_byte;
            assert_eq!(encoded.as_slice(), &expected[..]);

            let decoded = CellMask::from_bytes(20, 12, &expected).unwrap();
            assert_eq!(decoded.count(), 1);
            for r in 0..12 {
                for c in 0..20 {
                    assert_eq!(decoded.get(c, r), c == col && r == row);
                }
            }
        }
    }

    #[test]
    fn cell_mask_outside_the_grid() {
        let mut mask = CellMask::empty(20, 12);
        assert!(!mask.get(20, 0));
        assert!(!mask.get(0, 12));
        mask.set(20, 0, true);
        mask.set(0, 12, true);
        assert_eq!(mask.count(), 0);
        assert_eq!(mask.cell_rect(20, 0), None);
        assert_eq!(mask.cell_rect(0, 12), None);

        let empty = CellMask::empty(0, 5);
        assert_eq!(empty.count(), 0);
        assert!(empty.to_bytes().is_empty());
    }

    #[test]
    fn cell_mask_padding_bits() {
        assert_eq!(
            CellMask::from_bytes(20, 12, &[0; 31]),
            Err(GeomError::BadMaskBytes)
        );
        assert_eq!(
            CellMask::from_bytes(3, 1, &[0b1010_0001]),
            Err(GeomError::BadMaskBytes)
        );
    }

    #[test]
    fn cell_mask_union_clear_and_cell_rect() {
        let mut a = CellMask::empty(4, 2);
        let mut b = CellMask::empty(4, 2);
        a.set(0, 0, true);
        a.set(1, 0, true);
        a.set(1, 0, false);
        b.set(3, 1, true);
        a.union_with(&b);
        assert_eq!(a.cols(), 4);
        assert_eq!(a.rows(), 2);
        assert_eq!(a.count(), 2);
        assert!(a.get(0, 0));
        assert!(a.get(3, 1));

        let r = a.cell_rect(3, 1).unwrap();
        assert_eq!(r.x, 0.75);
        assert_eq!(r.y, 0.5);
        assert_eq!(r.w, 0.25);
        assert_eq!(r.h, 0.5);

        a.clear();
        assert_eq!(a.count(), 0);
        assert_eq!(a, CellMask::empty(4, 2));
    }

    #[test]
    fn cell_edge_boxes() {
        for &(cols, rows) in &GRIDS {
            let mut mask = CellMask::empty(cols, rows);
            let col_rects: Vec<Rect> = (0..cols).map(|c| mask.cell_rect(c, 0).unwrap()).collect();
            let row_rects: Vec<Rect> = (0..rows).map(|r| mask.cell_rect(0, r).unwrap()).collect();

            for a in 0..cols {
                let left = col_rects[usize::from(a)].x;
                for b in a..cols {
                    let next_x = if b + 1 < cols {
                        col_rects[usize::from(b + 1)].x
                    } else {
                        1.0
                    };
                    let right_choices = [col_rects[usize::from(b)].right(), next_x];
                    let expected_count = usize::from(b - a + 1) * usize::from(rows);

                    for end_x in right_choices {
                        mask.clear();
                        let rect = Rect::from_corners(left, 0.0, end_x, 1.0).unwrap();
                        mask.add_rect(rect);
                        assert_eq!(
                            mask.count(),
                            expected_count,
                            "grid {cols}x{rows} cols {a}..={b} end={end_x}"
                        );
                        for r in 0..rows {
                            assert!(mask.get(a, r));
                            assert!(mask.get(b, r));
                            if a > 0 {
                                assert!(!mask.get(a - 1, r));
                            }
                            if b + 1 < cols {
                                assert!(!mask.get(b + 1, r));
                            }
                        }
                    }
                }
            }

            for a in 0..rows {
                let top = row_rects[usize::from(a)].y;
                for b in a..rows {
                    let next_y = if b + 1 < rows {
                        row_rects[usize::from(b + 1)].y
                    } else {
                        1.0
                    };
                    let bottom_choices = [row_rects[usize::from(b)].bottom(), next_y];
                    let expected_count = usize::from(b - a + 1) * usize::from(cols);

                    for end_y in bottom_choices {
                        mask.clear();
                        let rect = Rect::from_corners(0.0, top, 1.0, end_y).unwrap();
                        mask.add_rect(rect);
                        assert_eq!(
                            mask.count(),
                            expected_count,
                            "grid {cols}x{rows} rows {a}..={b} end={end_y}"
                        );
                        for c in 0..cols {
                            assert!(mask.get(c, a));
                            assert!(mask.get(c, b));
                            if a > 0 {
                                assert!(!mask.get(c, a - 1));
                            }
                            if b + 1 < rows {
                                assert!(!mask.get(c, b + 1));
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn add_rect_matches_plain_restatement() {
        let mut rng = Rng(0xA00D_7E57_0000_0003);
        for &(cols, rows) in &GRIDS {
            let probe = CellMask::empty(cols, rows);
            let mut col_bounds: Vec<f32> = (0..cols)
                .map(|c| probe.cell_rect(c, 0).unwrap().x)
                .collect();
            col_bounds.push(1.0);
            let mut row_bounds: Vec<f32> = (0..rows)
                .map(|r| probe.cell_rect(0, r).unwrap().y)
                .collect();
            row_bounds.push(1.0);

            let mut tested = 0usize;
            while tested < 10_000 {
                let snapped = tested >= 5_000;
                let mut l = rng.next_unit();
                let mut r = rng.next_unit();
                let mut t = rng.next_unit();
                let mut b = rng.next_unit();
                if snapped {
                    let mask_bits = (rng.next_u32() % 15) + 1;
                    if (mask_bits & 1) != 0 {
                        l = col_bounds[rng.next_usize(col_bounds.len())];
                    }
                    if (mask_bits & 2) != 0 {
                        r = col_bounds[rng.next_usize(col_bounds.len())];
                    }
                    if (mask_bits & 4) != 0 {
                        t = row_bounds[rng.next_usize(row_bounds.len())];
                    }
                    if (mask_bits & 8) != 0 {
                        b = row_bounds[rng.next_usize(row_bounds.len())];
                    }
                }
                if l > r {
                    std::mem::swap(&mut l, &mut r);
                }
                if t > b {
                    std::mem::swap(&mut t, &mut b);
                }
                let Ok(rect) = Rect::from_corners(l, t, r, b) else {
                    continue;
                };

                let mut actual = CellMask::empty(cols, rows);
                actual.add_rect(rect);

                let mut expected = CellMask::empty(cols, rows);
                for row in 0..rows {
                    let y0 = row_bounds[usize::from(row)];
                    let y1 = row_bounds[usize::from(row + 1)];
                    if !(rect.y < y1 && rect.bottom() > y0) {
                        continue;
                    }
                    for col in 0..cols {
                        let x0 = col_bounds[usize::from(col)];
                        let x1 = col_bounds[usize::from(col + 1)];
                        if rect.x < x1 && rect.right() > x0 {
                            expected.set(col, row, true);
                        }
                    }
                }

                assert_eq!(actual, expected, "grid {cols}x{rows} rect={rect:?}");
                assert!(actual.count() >= 1, "grid {cols}x{rows} rect={rect:?}");
                tested += 1;
            }
        }
    }
}
