use crate::GeomError;

/// A point as fractions of the displayed picture, with the origin at the top left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    /// Horizontal fraction of the picture width.
    pub x: f32,
    /// Vertical fraction of the picture height.
    pub y: f32,
}

/// A box as fractions of the displayed picture: top-left corner, width, height.
///
/// Boxes made by [`Rect::new`], [`Rect::from_corners`], and [`Rect::grown`] (from a valid box)
/// lie within `0.0..=1.0` on both axes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    /// Left edge as a fraction of the picture width (in `0.0..=1.0` for constructed boxes).
    pub x: f32,
    /// Top edge as a fraction of the picture height (in `0.0..=1.0` for constructed boxes).
    pub y: f32,
    /// Width as a fraction of the picture width (in `0.0..=1.0` with `x + w <= 1.0` for constructed boxes).
    pub w: f32,
    /// Height as a fraction of the picture height (in `0.0..=1.0` with `y + h <= 1.0` for constructed boxes).
    pub h: f32,
}

/// Clips `[lo, hi]` to `[0.0, 1.0]` and chooses `w` so `x == clamped lo`, `x + w <= clamped hi`,
/// `x + w` falls short of `clamped hi` by at most one `f32` step, and `x + w > x`.
pub(crate) fn fit_span(lo: f32, hi: f32) -> Option<(f32, f32)> {
    let l = lo.clamp(0.0, 1.0) + 0.0;
    let r = hi.clamp(0.0, 1.0) + 0.0;
    if r <= l {
        return None;
    }
    let mut w = r - l;
    while l + w > r && w > 0.0 {
        w = w.next_down();
    }
    if l + w > l { Some((l, w)) } else { None }
}

fn clip_span(start: f32, size: f32) -> Option<(f32, f32)> {
    if size <= 0.0 || start >= 1.0 {
        return None;
    }
    if start >= 0.0 {
        let end = start + size;
        if end <= 1.0 {
            if end > start {
                Some((start + 0.0, size))
            } else {
                None
            }
        } else {
            fit_span(start, 1.0)
        }
    } else {
        // start < 0.0 and size > 0.0 have opposite signs, so start + size cannot overflow.
        let end = (start + size).clamp(0.0, 1.0);
        fit_span(0.0, end)
    }
}

impl Rect {
    /// Builds a box from its top-left corner and size, clipped to the unit square.
    ///
    /// Returns [`GeomError::NotFinite`] if any argument is not finite, and [`GeomError::Empty`]
    /// if the width or height is not above 0 after clipping (`right() <= x` or `bottom() <= y`).
    /// Very small positive sizes far below one 16-bit wire step are accepted; such a box can
    /// have `area()` equal to `0.0` and `iou` equal to `0.0` with itself.
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Result<Rect, GeomError> {
        if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() {
            return Err(GeomError::NotFinite);
        }
        let (cx, cw) = clip_span(x, w).ok_or(GeomError::Empty)?;
        let (cy, ch) = clip_span(y, h).ok_or(GeomError::Empty)?;
        Ok(Rect {
            x: cx,
            y: cy,
            w: cw,
            h: ch,
        })
    }

    /// Builds a box from its four edges, clipped to the unit square.
    ///
    /// Returns [`GeomError::NotFinite`] if any argument is not finite, and [`GeomError::Empty`]
    /// if the width or height is not above 0 after clipping (including reversed corners).
    pub fn from_corners(left: f32, top: f32, right: f32, bottom: f32) -> Result<Rect, GeomError> {
        if !left.is_finite() || !top.is_finite() || !right.is_finite() || !bottom.is_finite() {
            return Err(GeomError::NotFinite);
        }
        let (x, w) = fit_span(left, right).ok_or(GeomError::Empty)?;
        let (y, h) = fit_span(top, bottom).ok_or(GeomError::Empty)?;
        Ok(Rect { x, y, w, h })
    }

    /// Right edge (`x + w`).
    pub fn right(self) -> f32 {
        self.x + self.w
    }

    /// Bottom edge (`y + h`).
    pub fn bottom(self) -> f32 {
        self.y + self.h
    }

    /// Area of the box (`w * h`), or `0.0` if `w` or `h` is not positive or is `NaN`.
    pub fn area(self) -> f32 {
        if self.w > 0.0 && self.h > 0.0 {
            self.w * self.h
        } else {
            0.0
        }
    }

    /// Centre point of the box.
    pub fn centre(self) -> Point {
        Point {
            x: self.x + self.w * 0.5,
            y: self.y + self.h * 0.5,
        }
    }

    /// Midpoint of the bottom edge of the box.
    pub fn bottom_centre(self) -> Point {
        Point {
            x: self.x + self.w * 0.5,
            y: self.bottom(),
        }
    }

    /// Overlapping area with `other`, or `0.0` when disjoint or either box has non-finite or non-positive size.
    pub fn intersection_area(self, other: Rect) -> f32 {
        let inter = self.intersection_area_f64(other);
        if inter > 0.0 { inter as f32 } else { 0.0 }
    }

    /// Intersection over union; `0.0` when either area is `0.0` or either box is invalid.
    pub fn iou(self, other: Rect) -> f32 {
        if !self.has_valid_edges() || !other.has_valid_edges() {
            return 0.0;
        }
        if self.area() <= 0.0 || other.area() <= 0.0 {
            return 0.0;
        }
        let a = self.edge_area_f64();
        let b = other.edge_area_f64();
        if a <= 0.0 || b <= 0.0 || !a.is_finite() || !b.is_finite() {
            return 0.0;
        }
        let inter = self.intersection_area_f64(other);
        if inter <= 0.0 {
            return 0.0;
        }
        let union = a + b - inter;
        if union <= 0.0 || !union.is_finite() {
            return 0.0;
        }
        ((inter / union) as f32).clamp(0.0, 1.0)
    }

    /// Fraction of `self`'s area inside `other`; `0.0` when `self` has no area or either box is invalid.
    pub fn contained_fraction(self, other: Rect) -> f32 {
        if !self.has_valid_edges() || !other.has_valid_edges() {
            return 0.0;
        }
        if self.area() <= 0.0 {
            return 0.0;
        }
        let a = self.edge_area_f64();
        if a <= 0.0 || !a.is_finite() {
            return 0.0;
        }
        let inter = self.intersection_area_f64(other);
        if inter <= 0.0 {
            return 0.0;
        }
        ((inter / a) as f32).clamp(0.0, 1.0)
    }

    /// Grown by `by` on every side, clipped to the unit square.
    ///
    /// A `by` that is not finite or is below `0.0` is treated as `0.0`.
    /// For boxes made by [`Rect::new`], [`Rect::from_corners`], or [`Rect::grown`] (from a valid
    /// box), the result lies inside `0.0..=1.0` with positive width and height. For any other
    /// `Rect` whose public fields were set by hand outside `0.0..=1.0` or to non-finite values,
    /// the returned box has four finite fields and nothing more is promised.
    pub fn grown(self, by: f32) -> Rect {
        let sr = self.right();
        let sb = self.bottom();
        if !self.is_finite() || !sr.is_finite() || !sb.is_finite() {
            return Rect {
                x: 0.0,
                y: 0.0,
                w: 0.0,
                h: 0.0,
            };
        }
        let pad = if by.is_finite() && by > 0.0 { by } else { 0.0 };
        let raw_left = (self.x - pad).clamp(0.0, 1.0) + 0.0;
        let raw_top = (self.y - pad).clamp(0.0, 1.0) + 0.0;
        let raw_right = (sr + pad).clamp(0.0, 1.0) + 0.0;
        let raw_bottom = (sb + pad).clamp(0.0, 1.0) + 0.0;
        let (x, w) = fit_span(raw_left, raw_right).unwrap_or((raw_left, 0.0));
        let (y, h) = fit_span(raw_top, raw_bottom).unwrap_or((raw_top, 0.0));
        Rect { x, y, w, h }
    }

    /// Which edges lie within `within` of the picture border: `[left, top, right, bottom]`.
    ///
    /// Returns `[false; 4]` if `within` is `NaN` or negative, or if any field of `self` is not finite.
    pub fn border_edges(self, within: f32) -> [bool; 4] {
        let right = self.right();
        let bottom = self.bottom();
        if within.is_nan()
            || within < 0.0
            || !self.is_finite()
            || !right.is_finite()
            || !bottom.is_finite()
        {
            return [false; 4];
        }
        let w = f64::from(within);
        [
            f64::from(self.x) <= w,
            f64::from(self.y) <= w,
            (1.0 - f64::from(right)) <= w,
            (1.0 - f64::from(bottom)) <= w,
        ]
    }

    fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.w.is_finite() && self.h.is_finite()
    }

    fn has_valid_edges(self) -> bool {
        let sr = self.right();
        let sb = self.bottom();
        self.is_finite()
            && self.w > 0.0
            && self.h > 0.0
            && sr.is_finite()
            && sb.is_finite()
            && sr > self.x
            && sb > self.y
    }

    fn edge_area_f64(self) -> f64 {
        let w = f64::from(self.right()) - f64::from(self.x);
        let h = f64::from(self.bottom()) - f64::from(self.y);
        if w > 0.0 && h > 0.0 { w * h } else { 0.0 }
    }

    fn intersection_area_f64(self, other: Rect) -> f64 {
        if !self.has_valid_edges() || !other.has_valid_edges() {
            return 0.0;
        }
        let left = self.x.max(other.x);
        let top = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        if right <= left || bottom <= top {
            return 0.0;
        }
        let w = f64::from(right) - f64::from(left);
        let h = f64::from(bottom) - f64::from(top);
        if w > 0.0 && h > 0.0 { w * h } else { 0.0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_close(actual: f32, expected: f32, tol: f32) {
        assert!(
            (actual - expected).abs() <= tol,
            "expected {expected} ± {tol}, got {actual}"
        );
    }

    fn assert_rect_close(actual: Rect, expected: Rect, tol: f32) {
        assert_close(actual.x, expected.x, tol);
        assert_close(actual.y, expected.y, tol);
        assert_close(actual.w, expected.w, tol);
        assert_close(actual.h, expected.h, tol);
    }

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

        fn next_range(&mut self, lo: f32, hi: f32) -> f32 {
            lo + self.next_unit() * (hi - lo)
        }
    }

    #[test]
    fn iou_identical_disjoint_and_half() {
        let a = Rect::new(0.0, 0.0, 0.2, 0.2).unwrap();
        let disjoint = Rect::new(0.5, 0.5, 0.1, 0.1).unwrap();
        let half = Rect::new(0.1, 0.0, 0.2, 0.2).unwrap();

        assert_close(a.iou(a), 1.0, 1e-6);
        assert_eq!(a.iou(disjoint), 0.0);
        assert_close(a.iou(half), 0.3333, 1e-4);
    }

    #[test]
    fn contained_fraction_is_one_sided() {
        let small = Rect::new(0.1, 0.1, 0.1, 0.1).unwrap();
        let big = Rect::new(0.0, 0.0, 0.5, 0.5).unwrap();

        assert_close(small.contained_fraction(big), 1.0, 1e-6);
        assert_close(big.contained_fraction(small), 0.04, 1e-6);
    }

    #[test]
    fn rect_new_clips_and_rejects() {
        let clipped = Rect::new(-0.1, 0.5, 0.3, 0.2).unwrap();
        assert_rect_close(
            clipped,
            Rect {
                x: 0.0,
                y: 0.5,
                w: 0.2,
                h: 0.2,
            },
            1e-6,
        );
        assert_eq!(Rect::new(1.2, 0.0, 0.1, 0.1), Err(GeomError::Empty));
        assert_eq!(
            Rect::new(f32::NAN, 0.0, 0.1, 0.1),
            Err(GeomError::NotFinite)
        );
    }

    #[test]
    fn grown_clips_to_picture() {
        let mid = Rect::new(0.5, 0.5, 0.1, 0.1).unwrap().grown(0.01);
        assert_rect_close(
            mid,
            Rect {
                x: 0.49,
                y: 0.49,
                w: 0.12,
                h: 0.12,
            },
            1e-6,
        );

        let corner = Rect::new(0.0, 0.0, 0.1, 0.1).unwrap().grown(0.01);
        assert_rect_close(
            corner,
            Rect {
                x: 0.0,
                y: 0.0,
                w: 0.11,
                h: 0.11,
            },
            1e-6,
        );
    }

    #[test]
    fn border_edges_within() {
        let near_left = Rect::new(0.002, 0.3, 0.1, 0.1).unwrap();
        assert_eq!(near_left.border_edges(0.005), [true, false, false, false]);

        let near_right = Rect::new(0.3, 0.3, 0.697, 0.2).unwrap();
        assert_eq!(near_right.border_edges(0.005), [false, false, true, false]);
    }

    #[test]
    fn rect_from_corners_and_accessors() {
        let r = Rect::from_corners(-0.2, 0.25, 0.75, 1.2).unwrap();
        assert_rect_close(
            r,
            Rect {
                x: 0.0,
                y: 0.25,
                w: 0.75,
                h: 0.75,
            },
            1e-6,
        );
        assert_close(r.right(), 0.75, 1e-6);
        assert_close(r.bottom(), 1.0, 1e-6);
        assert_close(r.area(), 0.5625, 1e-6);
        let c = r.centre();
        assert_close(c.x, 0.375, 1e-6);
        assert_close(c.y, 0.625, 1e-6);
        let bc = r.bottom_centre();
        assert_close(bc.x, 0.375, 1e-6);
        assert_close(bc.y, 1.0, 1e-6);

        assert_eq!(
            Rect::from_corners(0.5, 0.1, 0.2, 0.9),
            Err(GeomError::Empty)
        );
        assert_eq!(
            Rect::from_corners(0.0, 0.0, f32::INFINITY, 1.0),
            Err(GeomError::NotFinite)
        );
        assert_eq!(r.grown(-0.1), r);
        assert_eq!(r.grown(f32::NAN), r);
    }

    #[test]
    fn touching_boxes_do_not_overlap() {
        let mut rng = Rng(0x700C_4106_0000_0001);
        let mut checked_h = 0usize;
        while checked_h < 10_000 {
            let mut vals = [rng.next_unit(), rng.next_unit(), rng.next_unit()];
            vals.sort_by(f32::total_cmp);
            let [l, m, r] = vals;
            if !(l < m && m < r) {
                continue;
            }
            let a = Rect::from_corners(l, 0.0, m, 1.0).unwrap();
            let b = Rect::from_corners(m, 0.0, r, 1.0).unwrap();
            assert_eq!(a.intersection_area(b), 0.0);
            assert_eq!(b.intersection_area(a), 0.0);
            assert_eq!(a.iou(b), 0.0);
            assert_eq!(b.iou(a), 0.0);

            let av = Rect::from_corners(0.0, l, 1.0, m).unwrap();
            let bv = Rect::from_corners(0.0, m, 1.0, r).unwrap();
            assert_eq!(av.intersection_area(bv), 0.0);
            assert_eq!(bv.intersection_area(av), 0.0);
            assert_eq!(av.iou(bv), 0.0);
            assert_eq!(bv.iou(av), 0.0);
            checked_h += 1;
        }

        let mut checked_new = 0usize;
        while checked_new < 10_000 {
            let x = rng.next_unit();
            let w = rng.next_unit();
            let w2 = rng.next_unit();
            let Ok(a) = Rect::new(x, 0.0, w, 1.0) else {
                continue;
            };
            let Ok(b) = Rect::new(a.right(), 0.0, w2, 1.0) else {
                continue;
            };
            assert_eq!(a.intersection_area(b), 0.0);
            assert_eq!(b.intersection_area(a), 0.0);
            assert_eq!(a.iou(b), 0.0);
            assert_eq!(b.iou(a), 0.0);

            let av = Rect::new(0.0, x, 1.0, w).unwrap();
            if let Ok(bv) = Rect::new(0.0, av.bottom(), 1.0, w2) {
                assert_eq!(av.intersection_area(bv), 0.0);
                assert_eq!(bv.intersection_area(av), 0.0);
                assert_eq!(av.iou(bv), 0.0);
                assert_eq!(bv.iou(av), 0.0);
            }
            checked_new += 1;
        }
    }

    #[test]
    fn constructor_edges_never_push_outward() {
        let mut rng = Rng(0xC005_780C_7000_0002);
        for _ in 0..100_000 {
            let l = rng.next_range(-0.2, 1.2);
            let t = rng.next_range(-0.2, 1.2);
            let r = rng.next_range(-0.2, 1.2);
            let b = rng.next_range(-0.2, 1.2);

            let cl = l.clamp(0.0, 1.0) + 0.0;
            let ct = t.clamp(0.0, 1.0) + 0.0;
            let cr = r.clamp(0.0, 1.0) + 0.0;
            let cb = b.clamp(0.0, 1.0) + 0.0;

            match Rect::from_corners(l, t, r, b) {
                Ok(rect) => {
                    assert_eq!(rect.x, cl);
                    assert_eq!(rect.y, ct);
                    assert!(rect.right() <= cr);
                    assert!(rect.bottom() <= cb);
                    assert!(rect.right() >= cr.next_down());
                    assert!(rect.bottom() >= cb.next_down());
                    assert!(rect.right() > rect.x);
                    assert!(rect.bottom() > rect.y);
                }
                Err(GeomError::Empty) => {
                    assert!(cr <= cl || cb <= ct);
                }
                Err(other) => panic!("unexpected error: {other:?}"),
            }

            if let Ok(rect) = Rect::new(l, t, r - l, b - t) {
                assert!(rect.right() <= 1.0);
                assert!(rect.bottom() <= 1.0);
                assert!(rect.right() > rect.x);
                assert!(rect.bottom() > rect.y);
            }
        }

        // Brief's examples still have exact self-IoU 1.0.
        for rect in [
            Rect::new(0.0, 0.0, 0.2, 0.2).unwrap(),
            Rect::new(0.1, 0.1, 0.1, 0.1).unwrap(),
            Rect::new(0.0, 0.0, 0.5, 0.5).unwrap(),
            Rect::new(0.3, 0.3, 0.697, 0.2).unwrap(),
        ] {
            assert_eq!(rect.iou(rect), 1.0);
        }
    }
}
