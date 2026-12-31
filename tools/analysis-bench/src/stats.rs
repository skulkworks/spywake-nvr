//! Percentiles of timed samples.

use serde::{Deserialize, Serialize};

/// Count, median, 95th percentile and maximum of a set of durations in milliseconds.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    /// Number of samples.
    pub count: usize,
    /// Median (nearest rank), or `None` with no samples.
    pub p50: Option<f64>,
    /// 95th percentile (nearest rank), or `None` with no samples.
    pub p95: Option<f64>,
    /// Largest sample, or `None` with no samples.
    pub max: Option<f64>,
}

impl Summary {
    /// Summarises `samples` (any order; non-finite values are left out).
    pub fn of(samples: &[f64]) -> Summary {
        let mut sorted: Vec<f64> = samples.iter().copied().filter(|v| v.is_finite()).collect();
        sorted.sort_by(f64::total_cmp);
        Summary {
            count: sorted.len(),
            p50: nearest_rank(&sorted, 0.50),
            p95: nearest_rank(&sorted, 0.95),
            max: sorted.last().copied(),
        }
    }
}

/// The nearest-rank percentile `q` (0 to 1) of an ascending slice: the smallest value with at least `q` of the
/// samples at or below it.
pub fn nearest_rank(sorted: &[f64], q: f64) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    // ceil(q × n) is between 1 and n for q in (0, 1]; q = 0 gives the smallest value.
    let rank = (q.clamp(0.0, 1.0) * sorted.len() as f64).ceil() as usize;
    sorted.get(rank.clamp(1, sorted.len()) - 1).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_rank_on_one_to_twenty() {
        let v: Vec<f64> = (1..=20).map(f64::from).collect();
        assert_eq!(nearest_rank(&v, 0.5), Some(10.0));
        assert_eq!(nearest_rank(&v, 0.95), Some(19.0));
        assert_eq!(nearest_rank(&v, 1.0), Some(20.0));
        assert_eq!(nearest_rank(&v, 0.0), Some(1.0));
        assert_eq!(nearest_rank(&[], 0.5), None);
    }

    #[test]
    fn summary_sorts_and_drops_non_finite() {
        let s = Summary::of(&[5.0, f64::NAN, 1.0, 3.0, f64::INFINITY, 2.0, 4.0]);
        assert_eq!(s.count, 5);
        assert_eq!(s.p50, Some(3.0));
        assert_eq!(s.p95, Some(5.0));
        assert_eq!(s.max, Some(5.0));
        assert_eq!(Summary::of(&[]), Summary::default());
    }

    #[test]
    fn single_sample_is_every_percentile() {
        let s = Summary::of(&[7.5]);
        assert_eq!((s.p50, s.p95, s.max), (Some(7.5), Some(7.5), Some(7.5)));
    }
}
