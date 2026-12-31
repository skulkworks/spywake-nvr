//! Letterbox geometry and per-family output decoding for square-input detectors.
//!
//! Portable: nothing here names an Apple framework, so a later Linux backend can use the same decoding. The Core ML
//! detector in the Apple module is the only user today.

use crate::RawDetection;
use sw_geom::Rect;

/// Lowest confidence a decoded detection keeps. The class map's `apply` does the real thresholding later; this is
/// below the 0.13 down to which the comparison with the prototype pairs detections, so nothing that comparison reads is
/// cut off.
pub(crate) const FLOOR: f32 = 0.1;

/// Most detections one picture returns, the highest-confidence first: the query count of every packaged model, so it
/// binds only if a model misbehaves and scores many classes of many queries above the floor.
pub(crate) const MAX_DETECTIONS: usize = 300;

/// COCO category ids in the order of the 80 COCO classes. RF-DETR numbers its score columns by these ids (the other
/// columns of its 91 are unused and dropped, as the prototype's `boxes.rs` dropped them).
const COCO_CATEGORIES: [usize; 80] = [
    1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 27, 28,
    31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55,
    56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 67, 70, 72, 73, 74, 75, 76, 77, 78, 79, 80, 81, 82, 84,
    85, 86, 87, 88, 89, 90,
];

/// A model family, which selects the output decoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Family {
    /// RF-DETR: score columns are COCO category ids; the label is the column, kept only for the 80 used ids.
    RfDetr,
    /// D-FINE: score columns are the 80 COCO classes in order; the label is the column index, 0 to 79, unchanged.
    DFine,
}

impl Family {
    /// The family named in a package manifest, or `None` for one this crate cannot decode.
    pub(crate) fn parse(name: &str) -> Option<Family> {
        match name {
            "rf-detr" => Some(Family::RfDetr),
            "d-fine" => Some(Family::DFine),
            _ => None,
        }
    }
}

/// Where a picture lies in the square model input: fitted by its display aspect, centred, black bars around it.
///
/// The active area is exact, not rounded to whole pixels, so [`unletterbox`](Self::unletterbox) is the prototype's
/// formula and inverts the GPU pass exactly. For the analysis sizes (16:9 and 4:3 at every packaged input side) the
/// edges fall on whole pixels anyway: 512×288, 576×324, 704×396 and 640×360 for 16:9.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Letterbox {
    /// Square input side in pixels.
    pub side: u32,
    /// Share of the input the picture covers across (1 for a wide picture).
    pub extent_x: f32,
    /// Share of the input the picture covers down (1 for a tall picture).
    pub extent_y: f32,
}

impl Letterbox {
    /// Geometry for a picture of display aspect `aspect` (width / height) in a `side`×`side` input; `None` if the
    /// aspect is not finite and positive, or the picture would be less than one input pixel across or down.
    pub(crate) fn new(side: u32, aspect: f32) -> Option<Letterbox> {
        if side == 0 || !aspect.is_finite() || aspect <= 0.0 {
            return None;
        }
        let extent_x = aspect.min(1.0);
        let extent_y = (1.0 / aspect).min(1.0);
        let side_f = side as f32;
        if extent_x * side_f < 1.0 || extent_y * side_f < 1.0 {
            return None;
        }
        Some(Letterbox {
            side,
            extent_x,
            extent_y,
        })
    }

    /// Top-left corner of the active area, in input pixels.
    pub(crate) fn origin(&self) -> (f32, f32) {
        let side = self.side as f32;
        (
            (1.0 - self.extent_x) / 2.0 * side,
            (1.0 - self.extent_y) / 2.0 * side,
        )
    }

    /// Size of the active area, in input pixels.
    pub(crate) fn size(&self) -> (f32, f32) {
        let side = self.side as f32;
        (self.extent_x * side, self.extent_y * side)
    }

    /// Maps corners `[left, top, right, bottom]` in fractions of the square input to fractions of the picture,
    /// clamped to `0..=1` (the prototype's `unletterbox`).
    pub(crate) fn unletterbox(&self, corners: [f32; 4]) -> [f32; 4] {
        let extents = [self.extent_x, self.extent_y, self.extent_x, self.extent_y];
        let mut out = corners;
        for (v, extent) in out.iter_mut().zip(extents) {
            *v = ((*v - (1.0 - extent) / 2.0) / extent).clamp(0.0, 1.0);
        }
        out
    }
}

/// Decodes one picture's outputs: `boxes` holds a centre box `[cx, cy, w, h]` per query in fractions of the square
/// input, `scores` a score per query and class (`classes` columns), both in query order.
///
/// Every (query, class) pair scoring at least [`FLOOR`] is a detection, as in the prototype's `boxes.rs`: its box
/// turned to corners, mapped to picture fractions by `letterbox`, and dropped if empty or if any box value or corner is
/// not finite. At most [`MAX_DETECTIONS`] are returned, highest confidence first (ties keep query order). Returns an
/// error if the arrays disagree in size.
pub(crate) fn decode(
    family: Family,
    boxes: &[f32],
    scores: &[f32],
    classes: usize,
    letterbox: &Letterbox,
) -> Result<Vec<RawDetection>, &'static str> {
    let (queries, rest) = boxes.as_chunks::<4>();
    if classes == 0 || !rest.is_empty() || queries.len().checked_mul(classes) != Some(scores.len())
    {
        return Err("detector outputs disagree in size");
    }
    let mut found = Vec::new();
    for (b, row) in queries.iter().zip(scores.chunks_exact(classes)) {
        let [cx, cy, w, h] = *b;
        let corners = [cx - w / 2.0, cy - h / 2.0, cx + w / 2.0, cy + h / 2.0];
        // Checked before unletterboxing, whose clamp would turn an infinite edge into the picture's edge. The corners
        // are checked too: finite but huge values can overflow to infinity.
        if !b.iter().chain(&corners).all(|v| v.is_finite()) {
            continue;
        }
        let corners = letterbox.unletterbox(corners);
        let Ok(rect) = Rect::from_corners(corners[0], corners[1], corners[2], corners[3]) else {
            continue;
        };
        for (column, &confidence) in row.iter().enumerate() {
            if !confidence.is_finite() || confidence < FLOOR {
                continue;
            }
            if family == Family::RfDetr && !COCO_CATEGORIES.contains(&column) {
                continue;
            }
            let Ok(label) = u32::try_from(column) else {
                continue;
            };
            found.push(RawDetection {
                rect,
                confidence,
                label,
            });
        }
    }
    found.sort_by(|a, b| b.confidence.total_cmp(&a.confidence));
    found.truncate(MAX_DETECTIONS);
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn letterbox_geometry_for_wide_tall_and_square_pictures() {
        let wide = Letterbox::new(512, 16.0 / 9.0).unwrap();
        assert_eq!(wide.origin(), (0.0, 112.0));
        assert_eq!(wide.size(), (512.0, 288.0));
        let tall = Letterbox::new(640, 9.0 / 16.0).unwrap();
        assert_eq!(tall.origin(), (140.0, 0.0));
        assert_eq!(tall.size(), (360.0, 640.0));
        let square = Letterbox::new(704, 1.0).unwrap();
        assert_eq!(square.origin(), (0.0, 0.0));
        assert_eq!(square.size(), (704.0, 704.0));
        let four_three = Letterbox::new(576, 4.0 / 3.0).unwrap();
        assert_eq!(four_three.origin(), (0.0, 72.0));
        assert_eq!(four_three.size(), (576.0, 432.0));
    }

    #[test]
    fn letterbox_refuses_bad_aspects_and_slivers() {
        for aspect in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            assert_eq!(Letterbox::new(512, aspect), None, "{aspect}");
        }
        assert_eq!(Letterbox::new(0, 1.0), None);
        // Less than one input pixel down, then across.
        assert_eq!(Letterbox::new(512, 600.0), None);
        assert_eq!(Letterbox::new(512, 1.0 / 600.0), None);
        assert!(Letterbox::new(512, 512.0).is_some());
    }

    #[test]
    fn unletterbox_inverts_the_active_area() {
        // The corners of the active area map to the picture's corners, for each orientation.
        for (side, aspect) in [
            (512, 16.0 / 9.0),
            (640, 9.0 / 16.0),
            (704, 1.0),
            (576, 4.0 / 3.0),
        ] {
            let lb = Letterbox::new(side, aspect).unwrap();
            let (ox, oy) = lb.origin();
            let (w, h) = lb.size();
            let s = side as f32;
            let mapped = lb.unletterbox([ox / s, oy / s, (ox + w) / s, (oy + h) / s]);
            for (got, want) in mapped.iter().zip([0.0, 0.0, 1.0, 1.0]) {
                assert!(close(*got, want), "{side} {aspect}: {mapped:?}");
            }
            // The centre stays the centre; a point in a bar clamps to the edge.
            let centre = lb.unletterbox([0.5, 0.5, 0.0, 1.0]);
            assert!(close(centre[0], 0.5) && close(centre[1], 0.5));
            assert_eq!((centre[2], centre[3]), (0.0, 1.0));
        }
        // The prototype's own test case: a quarter-to-three-quarters box of a 16:9 picture.
        let lb = Letterbox::new(512, 640.0 / 360.0).unwrap();
        let got = lb.unletterbox([0.25, 0.359375, 0.75, 0.640625]);
        assert_eq!(got, [0.25, 0.25, 0.75, 0.75]);
    }

    #[test]
    fn rf_detr_labels_are_coco_ids_and_unused_columns_are_dropped() {
        let lb = Letterbox::new(512, 1.0).unwrap();
        // One query, 91 columns: column 0 (unused), 1 (person), 12 (unused), 90 (toothbrush).
        let mut scores = vec![0.0; 91];
        scores[0] = 0.9;
        scores[1] = 0.8;
        scores[12] = 0.95;
        scores[90] = 0.5;
        let found = decode(Family::RfDetr, &[0.5, 0.5, 0.2, 0.4], &scores, 91, &lb).unwrap();
        let labels: Vec<u32> = found.iter().map(|d| d.label).collect();
        assert_eq!(labels, [1, 90]);
        let r = found[0].rect;
        assert!(close(r.x, 0.4) && close(r.y, 0.3) && close(r.w, 0.2) && close(r.h, 0.4));
    }

    #[test]
    fn d_fine_labels_pass_through_unchanged_at_both_ends() {
        let lb = Letterbox::new(640, 16.0 / 9.0).unwrap();
        let mut scores = vec![0.0; 80];
        scores[0] = 0.7;
        scores[79] = 0.6;
        scores[40] = 0.05; // below the floor
        let found = decode(Family::DFine, &[0.5, 0.5, 0.5, 0.28125], &scores, 80, &lb).unwrap();
        let labels: Vec<(u32, f32)> = found.iter().map(|d| (d.label, d.confidence)).collect();
        assert_eq!(labels, [(0, 0.7), (79, 0.6)]);
        // 0.28125 of the input is half the 0.5625 the picture covers down.
        let r = found[0].rect;
        assert!(
            close(r.x, 0.25) && close(r.y, 0.25) && close(r.w, 0.5) && close(r.h, 0.5),
            "{r:?}"
        );
    }

    #[test]
    fn decoding_sorts_floors_clamps_and_drops_bad_values() {
        let lb = Letterbox::new(512, 16.0 / 9.0).unwrap();
        let boxes = [
            0.5,
            0.5,
            0.2,
            0.2, // ordinary
            0.0,
            0.5,
            0.4,
            0.2, // sticks out to the left: clamped
            0.5,
            0.1,
            0.2,
            0.1, // entirely in the top bar: empty after mapping
            f32::NAN,
            0.5,
            0.1,
            0.1, // not finite
        ];
        let scores = [
            0.3, 0.1, //
            0.9, 0.099, //
            0.95, 0.95, //
            0.99, 0.99,
        ];
        let found = decode(Family::DFine, &boxes, &scores, 2, &lb).unwrap();
        let got: Vec<(u32, f32)> = found.iter().map(|d| (d.label, d.confidence)).collect();
        assert_eq!(got, [(0, 0.9), (0, 0.3), (1, 0.1)]);
        assert_eq!(found[0].rect.x, 0.0);
        assert!(close(found[0].rect.w, 0.2));
        // Non-finite and infinite scores are dropped.
        let found = decode(
            Family::DFine,
            &boxes[..4],
            &[f32::NAN, f32::INFINITY],
            2,
            &lb,
        )
        .unwrap();
        assert!(found.is_empty());
    }

    #[test]
    fn boxes_with_infinite_or_overflowing_values_are_dropped() {
        let lb = Letterbox::new(512, 1.0).unwrap();
        for b in [
            [0.5, 0.5, f32::INFINITY, 0.2],
            [0.5, 0.5, 0.2, f32::NEG_INFINITY],
            [f32::INFINITY, 0.5, 0.2, 0.2],
            [f32::MAX, 0.5, f32::MAX, 0.2],
        ] {
            assert_eq!(
                decode(Family::DFine, &b, &[0.9], 1, &lb),
                Ok(Vec::new()),
                "{b:?}"
            );
        }
        // The same score on a finite box is kept.
        assert_eq!(
            decode(Family::DFine, &[0.5, 0.5, 0.2, 0.2], &[0.9], 1, &lb)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn decoding_caps_the_count_and_checks_sizes() {
        let lb = Letterbox::new(512, 1.0).unwrap();
        let queries = 400;
        let boxes: Vec<f32> = (0..queries).flat_map(|_| [0.5, 0.5, 0.1, 0.1]).collect();
        let scores: Vec<f32> = (0..queries).map(|q| 0.2 + q as f32 / 1000.0).collect();
        let found = decode(Family::DFine, &boxes, &scores, 1, &lb).unwrap();
        assert_eq!(found.len(), MAX_DETECTIONS);
        assert!(close(found[0].confidence, 0.2 + 399.0 / 1000.0));
        assert!(found.windows(2).all(|w| w[0].confidence >= w[1].confidence));

        assert!(decode(Family::DFine, &[0.5; 4], &[0.5; 3], 2, &lb).is_err());
        assert!(decode(Family::DFine, &[0.5; 5], &[0.5; 2], 2, &lb).is_err());
        assert!(decode(Family::DFine, &[0.5; 4], &[], 0, &lb).is_err());
        assert_eq!(decode(Family::DFine, &[], &[], 3, &lb), Ok(Vec::new()));
    }

    #[test]
    fn families_parse() {
        assert_eq!(Family::parse("rf-detr"), Some(Family::RfDetr));
        assert_eq!(Family::parse("d-fine"), Some(Family::DFine));
        assert_eq!(Family::parse("yolo"), None);
    }
}
