use std::panic::{AssertUnwindSafe, catch_unwind};

use sw_geom::{
    ANIMAL, CellMask, ClassCode, GeomError, PERSON, Point, Polygon, Rect, UNKNOWN, Us, VEHICLE,
    aspect_distance, dequantise, parent, quantise, same_parent,
};

fn assert_finite_rect(r: Rect) {
    assert!(r.x.is_finite(), "x not finite: {r:?}");
    assert!(r.y.is_finite(), "y not finite: {r:?}");
    assert!(r.w.is_finite(), "w not finite: {r:?}");
    assert!(r.h.is_finite(), "h not finite: {r:?}");
}

fn exercise_rect(r: Rect, other: Rect, param: f32, mask: &mut CellMask) {
    let _ = r.right();
    let _ = r.bottom();
    let _ = r.area();
    let _ = r.centre();
    let _ = r.bottom_centre();
    let _ = r.intersection_area(other);
    let _ = other.intersection_area(r);

    let iou = r.iou(other);
    assert!((0.0..=1.0).contains(&iou));
    let iou_rev = other.iou(r);
    assert!((0.0..=1.0).contains(&iou_rev));

    let cf = r.contained_fraction(other);
    assert!((0.0..=1.0).contains(&cf));
    let cf_rev = other.contained_fraction(r);
    assert!((0.0..=1.0).contains(&cf_rev));

    assert_finite_rect(r.grown(param));
    let _ = r.border_edges(param);

    let [qx, qy, qw, qh] = r.quantised();
    assert!(qw >= 1 && qh >= 1);
    assert!(u32::from(qx) + u32::from(qw) <= 65535);
    assert!(u32::from(qy) + u32::from(qh) <= 65535);

    mask.clear();
    mask.add_rect(r);
}

#[test]
fn no_panics_on_odd_input() {
    let _ts: Us = i64::MIN;
    let _classes: [ClassCode; 4] = [UNKNOWN, PERSON, VEHICLE, ANIMAL];
    let _err_display = GeomError::BadMaskBytes.to_string();

    let odd_f32s = [
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::MIN,
        f32::MAX,
        -1e30,
        1e30,
        -1.0,
        -0.0,
        0.0,
        f32::MIN_POSITIVE,
        f32::EPSILON,
        0.5,
        1.0,
        2.0,
    ];
    let odd_u16s = [0_u16, 1, 99, 100, 301, 10000, u16::MAX];

    let valid_rect = Rect::new(0.2, 0.2, 0.4, 0.4).unwrap();
    let valid_poly = Polygon::new(vec![
        Point { x: 0.1, y: 0.1 },
        Point { x: 0.9, y: 0.1 },
        Point { x: 0.5, y: 0.9 },
    ])
    .unwrap();
    let mut small_mask = CellMask::empty(4, 3);

    // Every 4-tuple of odd f32 values through Rect::new, Rect::from_corners, raw Rect,
    // every Rect method, and CellMask::add_rect.
    for &a in &odd_f32s {
        for &b in &odd_f32s {
            for &c in &odd_f32s {
                for &d in &odd_f32s {
                    if let Ok(r) = Rect::new(a, b, c, d) {
                        assert!(r.x >= 0.0 && r.y >= 0.0 && r.w > 0.0 && r.h > 0.0);
                        assert!(r.right() > r.x && r.bottom() > r.y);
                        assert!(r.right() <= 1.0 && r.bottom() <= 1.0);
                        exercise_rect(r, valid_rect, a, &mut small_mask);
                    }
                    if let Ok(r) = Rect::from_corners(a, b, c, d) {
                        assert!(r.x >= 0.0 && r.y >= 0.0 && r.w > 0.0 && r.h > 0.0);
                        assert!(r.right() > r.x && r.bottom() > r.y);
                        assert!(r.right() <= 1.0 && r.bottom() <= 1.0);
                        exercise_rect(r, valid_rect, b, &mut small_mask);
                    }

                    let raw = Rect {
                        x: a,
                        y: b,
                        w: c,
                        h: d,
                    };
                    exercise_rect(raw, valid_rect, c, &mut small_mask);
                }
            }

            let pa = Point { x: a, y: b };
            let pb = Point { x: b, y: a };
            let _ = aspect_distance(pa, pb, a);
            let _ = aspect_distance(pa, pb, b);
            let _ = valid_poly.contains(pa);

            // 3-, 4-, and 5-point sets through Polygon::new.
            let p0 = Point { x: 0.1, y: 0.1 };
            let p1 = Point { x: 0.9, y: 0.1 };
            let p2 = Point { x: 0.9, y: 0.9 };
            let p3 = Point { x: 0.1, y: 0.9 };
            let _ = Polygon::new(vec![pa, pb, Point { x: a, y: a }]);
            let _ = Polygon::new(vec![p0, pa, pb, p2]);
            let _ = Polygon::new(vec![p0, p1, pa, p2, pb]);
            let _ = Polygon::new(vec![p0, p1, p2, p3, pa]);
        }

        let grown_valid = valid_rect.grown(a);
        assert_finite_rect(grown_valid);
        assert!(
            grown_valid.x >= 0.0
                && grown_valid.y >= 0.0
                && grown_valid.w > 0.0
                && grown_valid.h > 0.0
                && grown_valid.right() <= 1.0
                && grown_valid.bottom() <= 1.0
        );
        let _ = valid_rect.border_edges(a);
        let _ = quantise(a);
    }

    let _ = Polygon::new(Vec::new());
    let _ = valid_poly.points();
    let _ = valid_poly.area();
    let _ = valid_poly.bounds();

    // CellMask with 0, normal, 1024x1024 (128 KiB), and 65535x1 / 1x65535 (8 KiB); all <= 1 MiB.
    for &(cols, rows) in &[
        (0_u16, 0_u16),
        (0, u16::MAX),
        (u16::MAX, 0),
        (1, u16::MAX),
        (u16::MAX, 1),
        (4, 3),
        (1024, 1024),
    ] {
        let mut mask = CellMask::empty(cols, rows);
        assert_eq!(mask.cols(), cols);
        assert_eq!(mask.rows(), rows);
        assert!(mask.to_bytes().len() <= 1024 * 1024);
        for &c in &odd_u16s {
            for &r in &odd_u16s {
                let _ = mask.get(c, r);
                mask.set(c, r, true);
                mask.set(c, r, false);
                if let Some(cr) = mask.cell_rect(c, r) {
                    assert!(cr.x >= 0.0 && cr.y >= 0.0 && cr.w > 0.0 && cr.h > 0.0);
                    assert!(cr.right() <= 1.0 && cr.bottom() <= 1.0);
                }
            }
        }
        let _ = mask.count();
        if u32::from(cols) * u32::from(rows) <= 65535 {
            mask.add_polygon(&valid_poly);
        } else {
            let tiny_poly = Polygon::new(vec![
                Point { x: 0.0, y: 0.0 },
                Point { x: 0.02, y: 0.0 },
                Point { x: 0.0, y: 0.02 },
            ])
            .unwrap();
            mask.add_polygon(&tiny_poly);
        }
        for &v in &odd_f32s {
            mask.add_rect(Rect {
                x: v,
                y: v,
                w: v,
                h: v,
            });
        }
        let other = CellMask::empty(cols, rows);
        mask.union_with(&other);
        let bytes = mask.to_bytes();
        assert_eq!(CellMask::from_bytes(cols, rows, &bytes), Ok(mask.clone()));
        mask.clear();
        assert_eq!(mask.count(), 0);
    }

    for &c in &odd_u16s {
        for &r in &odd_u16s {
            let _ = CellMask::from_bytes(c, r, &[]);
            let _ = CellMask::from_bytes(c, r, &[0]);
            let _ = CellMask::from_bytes(c, r, &[0xff]);
        }
    }

    // union_with MUST panic when dimensions differ.
    let mismatch = catch_unwind(AssertUnwindSafe(|| {
        let mut a = CellMask::empty(4, 3);
        let b = CellMask::empty(3, 4);
        a.union_with(&b);
    }));
    assert!(
        mismatch.is_err(),
        "union_with must panic on mismatched sizes"
    );

    let mismatch_zero = catch_unwind(AssertUnwindSafe(|| {
        let mut a = CellMask::empty(0, 5);
        let b = CellMask::empty(0, 6);
        a.union_with(&b);
    }));
    assert!(
        mismatch_zero.is_err(),
        "union_with must panic on mismatched zero-dimension sizes"
    );

    // dequantise, parent, same_parent across odd u16 inputs.
    for &u in &odd_u16s {
        let d = dequantise(u);
        assert!((0.0..=1.0).contains(&d));
        let _ = parent(u);
        for &v in &odd_u16s {
            let _ = same_parent(u, v);
        }
    }
}
