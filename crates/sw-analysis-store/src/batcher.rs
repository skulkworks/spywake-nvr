use crate::WriteOp;
use std::time::{Duration, Instant};

/// Accumulates write operations and says when to commit (500 ms or 2,000 operations).
pub struct WriteBatcher {
    max_age: Duration,
    max_ops: usize,
    ops: Vec<WriteOp>,
    first_at: Option<Instant>,
}

impl WriteBatcher {
    /// Creates an empty batcher that becomes due after `max_age` or `max_ops` queued operations.
    pub fn new(max_age: Duration, max_ops: usize) -> WriteBatcher {
        WriteBatcher {
            max_age,
            max_ops,
            ops: Vec::new(),
            first_at: None,
        }
    }

    /// Appends `op`, recording `now` as the batch start time when the batch was empty.
    pub fn push(&mut self, op: WriteOp, now: Instant) {
        if self.first_at.is_none() {
            self.first_at = Some(now);
        }
        self.ops.push(op);
    }

    /// Returns `true` when at least one operation is queued and either `len() >= max_ops` or
    /// `now` is at least `max_age` after the first queued operation.
    ///
    /// An empty batcher always returns `false`, even if `max_ops == 0` or `max_age.is_zero()`.
    /// If `now` precedes the first queued timestamp, elapsed age saturates to zero.
    pub fn due(&self, now: Instant) -> bool {
        let Some(first) = self.first_at else {
            return false;
        };
        if self.ops.is_empty() {
            return false;
        }
        self.ops.len() >= self.max_ops || now.saturating_duration_since(first) >= self.max_age
    }

    /// Drains and returns all queued operations, resetting the batch timer.
    pub fn take(&mut self) -> Vec<WriteOp> {
        self.first_at = None;
        std::mem::take(&mut self.ops)
    }

    /// Returns the number of currently queued operations.
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.ops.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RunId;

    fn dummy_op() -> WriteOp {
        WriteOp::CameraSettings {
            camera: "cam".to_owned(),
            run: RunId(1),
            from_us: 0,
            settings: "{}".to_owned(),
        }
    }

    #[test]
    fn empty_batcher_is_never_due() {
        let batcher = WriteBatcher::new(Duration::ZERO, 0);
        assert!(!batcher.due(Instant::now()));
    }

    #[test]
    fn earlier_instant_does_not_panic() {
        let mut batcher = WriteBatcher::new(Duration::from_millis(500), 10);
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(1);
        batcher.push(dummy_op(), t1);
        assert!(!batcher.due(t0));
    }
}
