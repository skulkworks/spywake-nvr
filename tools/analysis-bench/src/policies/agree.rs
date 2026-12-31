//! Agreement between two sets of detections, by the rules of `tools/models/compare.py`: per picture and label, the
//! detections of 0.13 or more are paired so that the total difference is least (each difference counted in units of its
//! tolerance), and every pair with a detection of 0.15 or more on either side must be within the tolerances. A detection
//! of 0.15 or more left without a partner fails.

use super::Found;
use crate::stats::nearest_rank;
use serde_json::{Value, json};
use std::collections::BTreeSet;

const THRESHOLD: f64 = 0.15;
const BOX_TOLERANCE: f64 = 0.01;
const SCORE_TOLERANCE: f64 = 0.02;
/// A pair this far apart is not rounding: another object, or one seen quite differently.
const FAR_BOX: f64 = 0.05;
const FAR_SCORE: f64 = 0.1;

/// What a comparison found over all pictures.
#[derive(Debug, Default)]
pub struct Agreement {
    compared: usize,
    outside: usize,
    unpaired: usize,
    far: usize,
    boxes: Vec<f64>,
    scores: Vec<f64>,
}

impl Agreement {
    /// Compares one picture's detections; `labels` keeps to those labels when given.
    pub fn add(&mut self, a: &[Found], b: &[Found], labels: Option<&BTreeSet<u32>>) {
        let strong = |f: &&Found| {
            f.score >= THRESHOLD && labels.is_none_or(|wanted| wanted.contains(&f.label))
        };
        let present: BTreeSet<u32> = a
            .iter()
            .filter(strong)
            .chain(b.iter().filter(strong))
            .map(|f| f.label)
            .collect();
        for label in present {
            let pick = |side: &[Found]| -> Vec<Found> {
                side.iter()
                    .filter(|f| f.label == label && f.score >= THRESHOLD - SCORE_TOLERANCE)
                    .copied()
                    .collect()
            };
            self.label(&pick(a), &pick(b));
        }
    }

    fn label(&mut self, a: &[Found], b: &[Found]) {
        let apart = |x: &Found, y: &Found| {
            let edges = x.corners.iter().zip(&y.corners);
            let edge = edges.map(|(p, q)| (p - q).abs()).fold(0.0, f64::max);
            (edge, (x.score - y.score).abs())
        };
        let cost: Vec<Vec<f64>> = a
            .iter()
            .map(|x| {
                b.iter()
                    .map(|y| {
                        let (edge, score) = apart(x, y);
                        edge / BOX_TOLERANCE + score / SCORE_TOLERANCE
                    })
                    .collect()
            })
            .collect();
        let pairs = assignment(&cost, b.len());
        for &(r, c) in &pairs {
            if a[r].score < THRESHOLD && b[c].score < THRESHOLD {
                continue;
            }
            let (edge, score) = apart(&a[r], &b[c]);
            self.compared += 1;
            self.outside += usize::from(edge > BOX_TOLERANCE || score > SCORE_TOLERANCE);
            self.far += usize::from(edge > FAR_BOX || score > FAR_SCORE);
            self.boxes.push(edge);
            self.scores.push(score);
        }
        let alone = |side: &[Found], paired: BTreeSet<usize>| {
            side.iter()
                .enumerate()
                .filter(|(i, f)| f.score >= THRESHOLD && !paired.contains(i))
                .count()
        };
        let lonely = alone(a, pairs.iter().map(|p| p.0).collect())
            + alone(b, pairs.iter().map(|p| p.1).collect());
        self.compared += lonely;
        self.outside += lonely;
        self.far += lonely;
        self.unpaired += lonely;
    }

    /// The figures, for the results.
    pub fn summary(mut self) -> Value {
        self.boxes.sort_by(f64::total_cmp);
        self.scores.sort_by(f64::total_cmp);
        let spread = |v: &[f64]| json!({"p50": nearest_rank(v, 0.5), "p90": nearest_rank(v, 0.9), "p99": nearest_rank(v, 0.99), "largest": v.last()});
        json!({
            "compared": self.compared,
            "within_tolerance": self.compared - self.outside,
            "within_tolerance_pct": 100.0 * (self.compared - self.outside) as f64 / self.compared.max(1) as f64,
            "outside_tolerance": self.outside,
            "unpaired": self.unpaired,
            "far_off": self.far,
            "box_difference": spread(&self.boxes),
            "confidence_difference": spread(&self.scores),
            "tolerances": {"box": BOX_TOLERANCE, "confidence": SCORE_TOLERANCE, "threshold": THRESHOLD,
                "far_box": FAR_BOX, "far_confidence": FAR_SCORE},
        })
    }
}

/// The pairs (row, column) of least total cost, as many as the shorter side has (the Hungarian method).
fn assignment(cost: &[Vec<f64>], columns: usize) -> Vec<(usize, usize)> {
    let rows = cost.len();
    if rows == 0 || columns == 0 {
        return Vec::new();
    }
    if rows > columns {
        let turned: Vec<Vec<f64>> = (0..columns)
            .map(|c| cost.iter().map(|row| row[c]).collect())
            .collect();
        return assignment(&turned, rows)
            .into_iter()
            .map(|(r, c)| (c, r))
            .collect();
    }
    // Rows and columns count from 1; column 0 holds the row being placed.
    let (mut u, mut v) = (vec![0.0; rows + 1], vec![0.0; columns + 1]);
    let (mut owner, mut way) = (vec![0usize; columns + 1], vec![0usize; columns + 1]);
    for row in 1..=rows {
        owner[0] = row;
        let mut at = 0;
        let mut slack = vec![f64::INFINITY; columns + 1];
        let mut used = vec![false; columns + 1];
        while owner[at] != 0 {
            used[at] = true;
            let r = owner[at];
            let (mut delta, mut next) = (f64::INFINITY, 0);
            for c in 1..=columns {
                if used[c] {
                    continue;
                }
                let reduced = cost[r - 1][c - 1] - u[r] - v[c];
                if reduced < slack[c] {
                    slack[c] = reduced;
                    way[c] = at;
                }
                if slack[c] < delta {
                    delta = slack[c];
                    next = c;
                }
            }
            for c in 0..=columns {
                if used[c] {
                    u[owner[c]] += delta;
                    v[c] -= delta;
                } else {
                    slack[c] -= delta;
                }
            }
            at = next;
        }
        while at != 0 {
            owner[at] = owner[way[at]];
            at = way[at];
        }
    }
    (1..=columns)
        .filter(|&c| owner[c] != 0)
        .map(|c| (owner[c] - 1, c - 1))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(left: f64, score: f64, label: u32) -> Found {
        Found {
            corners: [left, 0.1, left + 0.2, 0.5],
            score,
            label,
        }
    }

    #[test]
    fn assignment_takes_the_least_total_not_the_nearest_first() {
        // Row 0's nearest column is 0, but giving it to row 1 costs less in all.
        let cost = vec![vec![1.0, 2.0], vec![1.5, 9.0]];
        let mut got = assignment(&cost, 2);
        got.sort_unstable();
        assert_eq!(got, [(0, 1), (1, 0)]);
        let tall = vec![vec![5.0], vec![1.0], vec![3.0]];
        assert_eq!(assignment(&tall, 1), [(1, 0)]);
        assert!(assignment(&[], 3).is_empty());
        assert!(assignment(&[vec![], vec![]], 0).is_empty());
    }

    #[test]
    fn pairs_within_and_outside_the_tolerances_and_lonely_ones_are_counted() {
        let mut all = Agreement::default();
        let a = [found(0.1, 0.9, 1), found(0.6, 0.5, 1), found(0.3, 0.4, 3)];
        // The first two moved a little (the second beyond the tolerance), the third is missing; one is too weak to count.
        let b = [
            found(0.62, 0.5, 1),
            found(0.105, 0.89, 1),
            found(0.3, 0.12, 3),
        ];
        all.add(&a, &b, None);
        assert_eq!(
            (all.compared, all.outside, all.unpaired, all.far),
            (3, 2, 1, 1)
        );
        let mut people = Agreement::default();
        people.add(&a, &b, Some(&BTreeSet::from([1])));
        assert_eq!(
            (people.compared, people.outside, people.unpaired),
            (2, 1, 0)
        );
        let s = people.summary();
        assert_eq!(s["within_tolerance"], 1);
        assert!((s["box_difference"]["largest"].as_f64().unwrap() - 0.02).abs() < 1e-9);
    }

    #[test]
    fn a_box_crossing_the_threshold_on_one_side_still_finds_its_partner() {
        let mut all = Agreement::default();
        all.add(&[found(0.1, 0.155, 1)], &[found(0.1, 0.145, 1)], None);
        assert_eq!((all.compared, all.outside, all.unpaired), (1, 0, 0));
    }
}
