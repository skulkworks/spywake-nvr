use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
pub const FLOOR: u64 = 32 * 1024 * 1024;
const BUCKET: u64 = 5;
const WINDOW: u64 = 300;
const HORIZON: u64 = 180;

#[derive(Default)]
pub struct Rate {
    buckets: VecDeque<(u64, u64)>,
}
impl Rate {
    pub fn average(&self, seconds: u64) -> f64 {
        let Some((first, _)) = self.buckets.front() else {
            return 0.;
        };
        let span = (seconds.saturating_sub(first * BUCKET) + 1).min(WINDOW);
        self.buckets.iter().map(|(_, n)| *n).sum::<u64>() as f64 / span as f64
    }
    /// Aggregate every stream into 5-second buckets. Keep 5 minutes of history.
    pub fn add(&mut self, seconds: u64, bytes: u64) -> (u64, u64) {
        let id = seconds / BUCKET;
        while self
            .buckets
            .front()
            .is_some_and(|(old, _)| id - old >= WINDOW / BUCKET)
        {
            self.buckets.pop_front();
        }
        if let Some((last, total)) = self.buckets.back_mut()
            && *last == id
        {
            *total = total.saturating_add(bytes)
        } else {
            self.buckets.push_back((id, bytes))
        }
        let peak = self
            .buckets
            .iter()
            .map(|(_, v)| v.div_ceil(BUCKET))
            .max()
            .unwrap_or(0);
        (peak, FLOOR.max(peak.saturating_mul(HORIZON)))
    }
}

/// If other applications leave less than the desired reserve, keep enough of
/// the remaining budget for current keyframes instead of erasing every sealed file.
pub fn attainable_target(desired: u64, free: u64, owned: u64, peak: u64, write: u64) -> u64 {
    let budget = free.saturating_add(owned);
    let current = peak
        .saturating_mul(8)
        .max(write.saturating_mul(2))
        .max(1024 * 1024);
    desired.min(budget.saturating_sub(current.min(budget / 2)))
}

/// When an unlink fails to release blocks, leave time for APFS to report them.
/// A pinned file must not trigger deletion of an entire archive in one sweep.
#[derive(Default)]
pub struct ReclaimDelay {
    baseline: u64,
    released: u64,
    until: Option<Instant>,
    seconds: u64,
}
impl ReclaimDelay {
    pub fn waiting(&mut self, free: u64, now: Instant) -> bool {
        if free > self.baseline && self.until.is_some() {
            *self = Self::default()
        }
        self.until.is_some_and(|deadline| now < deadline)
    }
    pub fn observe(&mut self, before: u64, after: u64, released: u64, now: Instant) -> bool {
        if after > before {
            *self = Self::default();
            return false;
        }
        self.released = self.released.saturating_add(released);
        if self.released < 8 * 1024 * 1024 {
            return false;
        }
        self.released = 0;
        self.seconds = (self.seconds * 2).clamp(2, 60);
        self.until = Some(now + Duration::from_secs(self.seconds));
        self.baseline = before;
        true
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn small_evictions_accumulate_before_backoff() {
        let mut r = ReclaimDelay::default();
        let t = Instant::now();
        for _ in 0..7 {
            assert!(!r.observe(100, 99, 1024 * 1024, t));
        }
        assert!(r.observe(100, 99, 1024 * 1024, t));
    }
    #[test]
    fn shared_full_volume_keeps_a_working_set() {
        assert_eq!(
            attainable_target(180_000_000, 1_000_000, 5_000_000, 1_000_000, 100_000),
            3_000_000
        );
        assert_eq!(
            attainable_target(180_000_000, 500_000_000, 50_000_000, 1_000_000, 100_000),
            180_000_000
        );
    }
    #[test]
    fn rate_combines_streams_and_expires_bursts() {
        let mut r = Rate::default();
        assert_eq!(r.add(0, 1).1, FLOOR);
        r.add(5, 5_000_000);
        assert_eq!(r.add(8, 10_000_000), (3_000_000, 540_000_000));
        assert_eq!(r.add(304, 0).1, 540_000_000);
        assert_eq!(r.add(305, 0).1, FLOOR);
    }
    #[test]
    fn observed_free_space_controls_reclaim() {
        let now = Instant::now();
        let mut d = ReclaimDelay::default();
        assert!(d.observe(100, 100, 8 * 1024 * 1024, now));
        assert!(d.waiting(99, now));
        assert!(!d.waiting(110, now));
        assert!(!d.observe(110, 120, 8 * 1024 * 1024, now));
    }
}
