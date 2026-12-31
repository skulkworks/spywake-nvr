use crate::{GeomError, Point, Rect};

/// Distance between two points as a fraction of the picture width: the y difference is
/// scaled by `1 / aspect` (`aspect = width / height`), so equal pixel distances give equal results.
///
/// An `aspect` that is not finite or not above `0.0` is treated as `1.0`.
pub fn aspect_distance(a: Point, b: Point, aspect: f32) -> f32 {
    let scale = if aspect.is_finite() && aspect > 0.0 {
        f64::from(aspect)
    } else {
        1.0
    };
    let dx = f64::from(b.x) - f64::from(a.x);
    let dy = (f64::from(b.y) - f64::from(a.y)) / scale;
    dx.hypot(dy) as f32
}

/// A validated simple polygon inside the unit square.
#[derive(Clone, Debug, PartialEq)]
pub struct Polygon {
    points: Vec<Point>,
}

impl Polygon {
    /// Minimum number of vertices in a valid polygon.
    pub const MIN_POINTS: usize = 3;
    /// Maximum number of vertices in a valid polygon.
    pub const MAX_POINTS: usize = 64;
    /// Minimum area in unit-square fractions for a valid polygon.
    pub const MIN_AREA: f32 = 0.0001;

    /// Validates a polygon inside the unit square.
    ///
    /// First rejects any non-finite coordinate with [`GeomError::NotFinite`]. Then drops every
    /// point equal to the point immediately before it and drops a closing point equal to the
    /// first point (comparing both coordinates as `f32`). Then validates the cleaned vertex list
    /// for count (`3..=64`), range `[0, 1]`, no crossing or touching of non-adjacent edges
    /// ([`GeomError::SelfIntersecting`]), and minimum area (`0.0001`).
    pub fn new(points: Vec<Point>) -> Result<Polygon, GeomError> {
        for p in &points {
            if !p.x.is_finite() || !p.y.is_finite() {
                return Err(GeomError::NotFinite);
            }
        }
        let mut cleaned: Vec<Point> = Vec::with_capacity(points.len());
        for p in points {
            if cleaned.last() != Some(&p) {
                cleaned.push(p);
            }
        }
        if cleaned.len() > 1 && cleaned.last() == cleaned.first() {
            cleaned.pop();
        }
        if cleaned.len() < Self::MIN_POINTS {
            return Err(GeomError::TooFewPoints);
        }
        if cleaned.len() > Self::MAX_POINTS {
            return Err(GeomError::TooManyPoints);
        }
        for p in &cleaned {
            if p.x < 0.0 || p.x > 1.0 || p.y < 0.0 || p.y > 1.0 {
                return Err(GeomError::OutOfRange);
            }
        }
        if has_self_intersection(&cleaned) {
            return Err(GeomError::SelfIntersecting);
        }
        if shoelace_area(&cleaned) < Self::MIN_AREA {
            return Err(GeomError::TooSmall);
        }
        Ok(Polygon { points: cleaned })
    }

    /// The polygon's vertices in order.
    pub fn points(&self) -> &[Point] {
        &self.points
    }

    /// Area of the polygon as a fraction of the unit square.
    pub fn area(&self) -> f32 {
        shoelace_area(&self.points)
    }

    /// Returns whether `p` lies inside the polygon; points on an edge count as inside.
    ///
    /// A point on an edge shared by two polygons counts as inside both. Returns `false` if
    /// either coordinate of `p` is not finite.
    pub fn contains(&self, p: Point) -> bool {
        if !p.x.is_finite() || !p.y.is_finite() {
            return false;
        }
        if p.x < 0.0 || p.x > 1.0 || p.y < 0.0 || p.y > 1.0 {
            return false;
        }

        let px = f64::from(p.x);
        let py = f64::from(p.y);
        let mut inside = false;

        for (a, b) in edges(&self.points) {
            if point_on_segment(px, py, a, b) {
                return true;
            }
            let ay = f64::from(a.y);
            let by = f64::from(b.y);
            if (ay > py) != (by > py) {
                let ax = f64::from(a.x);
                let bx = f64::from(b.x);
                let x_intersect = ax + (py - ay) * (bx - ax) / (by - ay);
                if px < x_intersect {
                    inside = !inside;
                }
            }
        }
        inside
    }

    /// Axis-aligned bounding box of the polygon.
    pub fn bounds(&self) -> Rect {
        let mut min_x = 1.0_f32;
        let mut min_y = 1.0_f32;
        let mut max_x = 0.0_f32;
        let mut max_y = 0.0_f32;
        for p in &self.points {
            min_x = min_x.min(p.x);
            min_y = min_y.min(p.y);
            max_x = max_x.max(p.x);
            max_y = max_y.max(p.y);
        }
        Rect {
            x: min_x + 0.0,
            y: min_y + 0.0,
            w: max_x - min_x,
            h: max_y - min_y,
        }
    }
}

fn edges(points: &[Point]) -> impl Iterator<Item = (Point, Point)> + '_ {
    let n = points.len();
    points.iter().enumerate().filter_map(move |(i, &a)| {
        let next = if i + 1 < n { i + 1 } else { 0 };
        points.get(next).map(|&b| (a, b))
    })
}

fn shoelace_area(points: &[Point]) -> f32 {
    let mut sum = 0.0_f64;
    for (a, b) in edges(points) {
        sum += f64::from(a.x) * f64::from(b.y) - f64::from(b.x) * f64::from(a.y);
    }
    (sum.abs() * 0.5) as f32
}

fn orient(a: Point, b: Point, c: Point) -> f64 {
    let ax = f64::from(a.x);
    let ay = f64::from(a.y);
    let bx = f64::from(b.x);
    let by = f64::from(b.y);
    let cx = f64::from(c.x);
    let cy = f64::from(c.y);
    (bx - ax) * (cy - ay) - (by - ay) * (cx - ax)
}

fn on_segment_bbox(a: Point, b: Point, p: Point) -> bool {
    p.x >= a.x.min(b.x) && p.x <= a.x.max(b.x) && p.y >= a.y.min(b.y) && p.y <= a.y.max(b.y)
}

fn segments_intersect(a: Point, b: Point, c: Point, d: Point) -> bool {
    let d1 = orient(a, b, c);
    let d2 = orient(a, b, d);
    let d3 = orient(c, d, a);
    let d4 = orient(c, d, b);

    if ((d1 > 0.0 && d2 < 0.0) || (d1 < 0.0 && d2 > 0.0))
        && ((d3 > 0.0 && d4 < 0.0) || (d3 < 0.0 && d4 > 0.0))
    {
        return true;
    }

    (d1 == 0.0 && on_segment_bbox(a, b, c))
        || (d2 == 0.0 && on_segment_bbox(a, b, d))
        || (d3 == 0.0 && on_segment_bbox(c, d, a))
        || (d4 == 0.0 && on_segment_bbox(c, d, b))
}

fn has_self_intersection(points: &[Point]) -> bool {
    first_crossing(points).is_some()
}

/// The first pair of non-adjacent edges of the closed outline `points` that cross or touch, as the indices of their
/// first points (`i < j`; edge `i` runs from point `i` to point `i + 1`, the last edge back to point 0), in the order
/// [`Polygon::new`] checks them, or `None` when no two do. Run it on the vertex list [`Polygon::new`] checks: after
/// it drops repeated and closing points.
pub fn first_crossing(points: &[Point]) -> Option<(usize, usize)> {
    let n = points.len();
    for (i, (a, b)) in edges(points).enumerate() {
        let start_j = i.saturating_add(2);
        let end_j = if i == 0 { n.saturating_sub(1) } else { n };
        for j in start_j..end_j {
            let next_j = if j + 1 < n { j + 1 } else { 0 };
            if let (Some(&c), Some(&d)) = (points.get(j), points.get(next_j))
                && segments_intersect(a, b, c, d)
            {
                return Some((i, j));
            }
        }
    }
    None
}

fn point_on_segment(px: f64, py: f64, a: Point, b: Point) -> bool {
    let ax = f64::from(a.x);
    let ay = f64::from(a.y);
    let bx = f64::from(b.x);
    let by = f64::from(b.y);
    let eps = 2.5e-7_f64;

    if px < ax.min(bx) - eps
        || px > ax.max(bx) + eps
        || py < ay.min(by) - eps
        || py > ay.max(by) + eps
    {
        return false;
    }

    let dx = bx - ax;
    let dy = by - ay;
    let len_sq = dx * dx + dy * dy;
    if len_sq == 0.0 {
        return (px - ax).hypot(py - ay) <= eps;
    }

    let t = (((px - ax) * dx + (py - ay) * dy) / len_sq).clamp(0.0, 1.0);
    let cx = ax + t * dx;
    let cy = ay + t * dy;
    (px - cx).hypot(py - cy) <= eps
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(x: f32, y: f32) -> Point {
        Point { x, y }
    }

    fn assert_close(actual: f32, expected: f32, tol: f32) {
        assert!(
            (actual - expected).abs() <= tol,
            "expected {expected} ± {tol}, got {actual}"
        );
    }

    #[test]
    fn aspect_distance_scales_x() {
        let aspect = 16.0 / 9.0;
        let dx = aspect_distance(pt(0.5, 0.5), pt(0.52, 0.5), aspect);
        let dy = aspect_distance(pt(0.5, 0.5), pt(0.5, 0.52), aspect);
        assert_close(dx, 0.02, 1e-6);
        assert_close(dy, 0.01125, 1e-6);
    }

    #[test]
    fn aspect_distance_bad_aspect() {
        let a = pt(0.5, 0.5);
        let bx = pt(0.52, 0.5);
        let by = pt(0.5, 0.52);
        let expected_x = aspect_distance(a, bx, 1.0);
        let expected_y = aspect_distance(a, by, 1.0);

        for bad in [0.0_f32, -1.0, f32::NAN] {
            assert_eq!(aspect_distance(a, bx, bad), expected_x);
            assert_eq!(aspect_distance(a, by, bad), expected_y);
        }
    }

    #[test]
    fn polygon_validation() {
        let tri = Polygon::new(vec![pt(0.0, 0.0), pt(1.0, 0.0), pt(0.0, 1.0)]).unwrap();
        assert_close(tri.area(), 0.5, 1e-6);

        let bowtie = Polygon::new(vec![pt(0.0, 0.0), pt(1.0, 1.0), pt(1.0, 0.0), pt(0.0, 1.0)]);
        assert_eq!(bowtie, Err(GeomError::SelfIntersecting));

        assert_eq!(
            Polygon::new(vec![pt(0.0, 0.0), pt(1.0, 0.0)]),
            Err(GeomError::TooFewPoints)
        );

        let circle_65: Vec<Point> = (0..65)
            .map(|i| {
                let angle = (i as f32) * std::f32::consts::TAU / 65.0;
                pt(0.5 + 0.4 * angle.cos(), 0.5 + 0.4 * angle.sin())
            })
            .collect();
        assert_eq!(Polygon::new(circle_65), Err(GeomError::TooManyPoints));

        assert_eq!(
            Polygon::new(vec![pt(0.0, 0.0), pt(1.2, 0.0), pt(0.0, 1.0)]),
            Err(GeomError::OutOfRange)
        );

        assert_eq!(
            Polygon::new(vec![pt(0.0, 0.0), pt(0.01, 0.0), pt(0.0, 0.01)]),
            Err(GeomError::TooSmall)
        );
    }

    #[test]
    fn polygon_contains_edges_inside() {
        let square =
            Polygon::new(vec![pt(0.2, 0.2), pt(0.6, 0.2), pt(0.6, 0.6), pt(0.2, 0.6)]).unwrap();

        assert!(square.contains(pt(0.4, 0.4)));
        assert!(!square.contains(pt(0.7, 0.4)));
        assert!(square.contains(pt(0.2, 0.4)));
    }

    #[test]
    fn polygon_bounds_concave_and_edges() {
        let l_poly = Polygon::new(vec![
            pt(0.1, 0.1),
            pt(0.5, 0.1),
            pt(0.5, 0.3),
            pt(0.3, 0.3),
            pt(0.3, 0.7),
            pt(0.1, 0.7),
        ])
        .unwrap();

        assert_eq!(l_poly.points().len(), 6);
        let b = l_poly.bounds();
        assert_close(b.x, 0.1, 1e-6);
        assert_close(b.y, 0.1, 1e-6);
        assert_close(b.w, 0.4, 1e-6);
        assert_close(b.h, 0.6, 1e-6);
        assert_close(l_poly.area(), 0.16, 1e-6);

        assert!(l_poly.contains(pt(0.2, 0.2)));
        assert!(l_poly.contains(pt(0.2, 0.5)));
        assert!(!l_poly.contains(pt(0.4, 0.5)));
        assert!(l_poly.contains(pt(0.3, 0.3)));
        assert!(!l_poly.contains(pt(f32::NAN, 0.2)));
    }

    #[test]
    fn polygon_closed_rings_and_repeated_points() {
        // Triangle with first point repeated at the end -> Ok with 3 points.
        let closed_tri =
            Polygon::new(vec![pt(0.1, 0.1), pt(0.9, 0.1), pt(0.5, 0.9), pt(0.1, 0.1)]).unwrap();
        assert_eq!(closed_tri.points().len(), 3);
        assert_eq!(
            closed_tri.points(),
            &[pt(0.1, 0.1), pt(0.9, 0.1), pt(0.5, 0.9)]
        );

        // Square with two consecutive equal points in the middle -> Ok with 4 points.
        let dup_square = Polygon::new(vec![
            pt(0.2, 0.2),
            pt(0.6, 0.2),
            pt(0.6, 0.2),
            pt(0.6, 0.6),
            pt(0.2, 0.6),
        ])
        .unwrap();
        assert_eq!(dup_square.points().len(), 4);
        assert_eq!(
            dup_square.points(),
            &[pt(0.2, 0.2), pt(0.6, 0.2), pt(0.6, 0.6), pt(0.2, 0.6)]
        );

        // Five copies of one point -> TooFewPoints.
        assert_eq!(
            Polygon::new(vec![pt(0.5, 0.5); 5]),
            Err(GeomError::TooFewPoints)
        );

        // A, B, A, B -> SelfIntersecting.
        let a = pt(0.1, 0.1);
        let b = pt(0.9, 0.9);
        assert_eq!(
            Polygon::new(vec![a, b, a, b]),
            Err(GeomError::SelfIntersecting)
        );

        // 65 points of which one is a consecutive repeat -> Ok with 64.
        let mut circle_64_plus_dup: Vec<Point> = (0..64)
            .map(|i| {
                let angle = (i as f32) * std::f32::consts::TAU / 64.0;
                pt(0.5 + 0.4 * angle.cos(), 0.5 + 0.4 * angle.sin())
            })
            .collect();
        let dup = circle_64_plus_dup[10];
        circle_64_plus_dup.insert(11, dup);
        assert_eq!(circle_64_plus_dup.len(), 65);
        let cleaned_64 = Polygon::new(circle_64_plus_dup).unwrap();
        assert_eq!(cleaned_64.points().len(), 64);

        // 65 distinct points -> TooManyPoints.
        let circle_65: Vec<Point> = (0..65)
            .map(|i| {
                let angle = (i as f32) * std::f32::consts::TAU / 65.0;
                pt(0.5 + 0.4 * angle.cos(), 0.5 + 0.4 * angle.sin())
            })
            .collect();
        assert_eq!(Polygon::new(circle_65), Err(GeomError::TooManyPoints));

        // Figure of eight passing through the same point twice, not consecutively -> SelfIntersecting.
        let figure_eight = Polygon::new(vec![
            pt(0.5, 0.5),
            pt(0.2, 0.2),
            pt(0.2, 0.8),
            pt(0.5, 0.5),
            pt(0.8, 0.8),
            pt(0.8, 0.2),
        ]);
        assert_eq!(figure_eight, Err(GeomError::SelfIntersecting));

        // Non-finite input is NotFinite in any position, even in short or duplicated lists.
        assert_eq!(
            Polygon::new(vec![pt(f32::NAN, 0.0), pt(0.5, 0.5)]),
            Err(GeomError::NotFinite)
        );
        assert_eq!(
            Polygon::new(vec![pt(0.1, 0.1), pt(0.1, 0.1), pt(f32::INFINITY, 0.2)]),
            Err(GeomError::NotFinite)
        );
        assert_eq!(
            Polygon::new(vec![
                pt(0.1, 0.1),
                pt(0.9, 0.1),
                pt(0.5, 0.9),
                pt(0.1, f32::NEG_INFINITY),
            ]),
            Err(GeomError::NotFinite)
        );
    }

    #[test]
    fn first_crossing_names_the_edges_new_refuses() {
        // A bowtie: edge 0 (0 -> 1) crosses edge 2 (2 -> 3).
        let bowtie = [pt(0.0, 0.0), pt(1.0, 1.0), pt(1.0, 0.0), pt(0.0, 1.0)];
        assert_eq!(first_crossing(&bowtie), Some((0, 2)));
        // The closing edge (3 -> 0) of this outline crosses edge 1 (1 -> 2).
        let closing = [pt(0.1, 0.1), pt(0.5, 0.1), pt(0.5, 0.9), pt(0.9, 0.5)];
        assert_eq!(first_crossing(&closing), Some((1, 3)));
        // Touching counts, as in Polygon::new: the figure of eight meets itself at a vertex.
        let figure_eight = [
            pt(0.5, 0.5),
            pt(0.2, 0.2),
            pt(0.2, 0.8),
            pt(0.5, 0.5),
            pt(0.8, 0.8),
            pt(0.8, 0.2),
        ];
        assert!(first_crossing(&figure_eight).is_some());
        // A simple outline has none, and Polygon::new accepts it.
        let square = [pt(0.2, 0.2), pt(0.6, 0.2), pt(0.6, 0.6), pt(0.2, 0.6)];
        assert_eq!(first_crossing(&square), None);
        assert!(Polygon::new(square.to_vec()).is_ok());
        for refused in [bowtie.to_vec(), closing.to_vec(), figure_eight.to_vec()] {
            assert_eq!(Polygon::new(refused), Err(GeomError::SelfIntersecting));
        }
        // Too short to cross.
        assert_eq!(first_crossing(&[pt(0.0, 0.0), pt(1.0, 1.0)]), None);
    }
}
