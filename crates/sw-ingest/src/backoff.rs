//! How long to wait before reconnecting a stream.
//!
//! A stream that was recording gets a few quick tries first, because the usual causes pass in seconds: a camera
//! restarting its RTSP service, or a relay replacing its source (go2rtc answers 404 while its source is being torn
//! down, the same answer it gives for a path it does not have). The number of tries is fixed and only pictures earn
//! them again, so a wrong path, a camera with no session to spare and a stream that keeps dying soon fall back to the
//! slow rate.
use std::time::Duration;

/// Waits before the quick tries.
const QUICK: &[Duration] = &[
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];
/// A session must have sent pictures for this long to earn the quick tries.
const EARNED_AFTER: Duration = Duration::from_secs(30);
/// The first slow wait after a lost connection, and the first after a refused session.
const LOST: Duration = Duration::from_secs(5);
const REFUSED: Duration = Duration::from_secs(30);
/// Slow waits double up to this.
const LONGEST: Duration = Duration::from_secs(120);
/// An attempt that lasted this long starts the slow waits again from the shortest.
const ESTABLISHED: Duration = Duration::from_secs(180);

/// The wait before the next attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wait {
    /// One of the few quick tries after a stream that was recording ended.
    Quick(Duration),
    /// The normal rate.
    Slow(Duration),
}

/// One stream's reconnect schedule. Refused logins are not timed here: the camera's shared
/// [`CameraAuth`](crate::CameraAuth) budget does that.
pub(crate) struct Backoff {
    quick: &'static [Duration],
    earned_after: Duration,
    refused: Duration,
    left: &'static [Duration],
    slow: Duration,
}
impl Default for Backoff {
    fn default() -> Self {
        Self {
            quick: QUICK,
            earned_after: EARNED_AFTER,
            refused: REFUSED,
            left: &[],
            slow: LOST,
        }
    }
}
impl Backoff {
    /// The product's schedule, with the quick tries earned after `earned_after` instead of [`EARNED_AFTER`].
    #[cfg(test)]
    pub(crate) fn with_earned_after(earned_after: Duration) -> Self {
        Self {
            earned_after,
            ..Self::default()
        }
    }
    /// The same schedule with other quick tries.
    #[cfg(test)]
    pub(crate) fn with_quick(self, quick: &'static [Duration]) -> Self {
        Self { quick, ..self }
    }
    /// The same schedule with other first slow waits: after a lost connection, and after a refused session.
    #[cfg(test)]
    pub(crate) fn with_slow(self, lost: Duration, refused: Duration) -> Self {
        Self {
            slow: lost,
            refused,
            ..self
        }
    }
    /// The session that just ended had sent pictures for `time`.
    pub(crate) fn streamed(&mut self, time: Duration) {
        if time >= self.earned_after {
            self.left = self.quick;
        }
    }
    /// The camera refused the login: no quick tries until the stream has recorded again.
    pub(crate) fn login_refused(&mut self) {
        self.left = &[];
    }
    /// The wait after an attempt that lasted `lasted` and ended for any reason but its login. `refused` means the
    /// camera answered and refused the session.
    pub(crate) fn next(&mut self, refused: bool, lasted: Duration) -> Wait {
        if lasted >= ESTABLISHED {
            self.slow = LOST;
        }
        if let Some((wait, left)) = self.left.split_first() {
            self.left = left;
            return Wait::Quick(*wait);
        }
        let wait = if refused {
            self.slow.max(self.refused)
        } else {
            self.slow
        };
        self.slow = (wait * 2).min(LONGEST);
        Wait::Slow(wait)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const NONE: Duration = Duration::ZERO;
    fn quick(ms: u64) -> Wait {
        Wait::Quick(Duration::from_millis(ms))
    }
    fn slow(s: u64) -> Wait {
        Wait::Slow(Duration::from_secs(s))
    }

    #[test]
    fn a_stream_that_never_recorded_waits_at_the_slow_rate() {
        let mut lost = Backoff::default();
        let mut refused = Backoff::default();
        assert_eq!(
            [(); 6].map(|()| lost.next(false, NONE)),
            [5, 10, 20, 40, 80, 120].map(slow)
        );
        assert_eq!(
            [(); 4].map(|()| refused.next(true, NONE)),
            [30, 60, 120, 120].map(slow)
        );
    }
    #[test]
    fn a_recording_that_ends_gets_four_quick_tries_then_the_slow_rate() {
        let mut b = Backoff::default();
        b.streamed(EARNED_AFTER);
        assert_eq!(
            [(); 4].map(|()| b.next(true, NONE)),
            [500, 1000, 2000, 4000].map(quick)
        );
        assert_eq!([(); 2].map(|()| b.next(true, NONE)), [30, 60].map(slow));
    }
    #[test]
    fn short_sessions_do_not_earn_quick_tries_again() {
        let mut b = Backoff::default();
        b.streamed(EARNED_AFTER);
        for _ in 0..4 {
            assert!(matches!(b.next(false, NONE), Wait::Quick(_)));
            b.streamed(EARNED_AFTER - Duration::from_millis(1));
        }
        assert_eq!(b.next(false, NONE), slow(5));
        b.streamed(EARNED_AFTER);
        assert_eq!(b.next(false, NONE), quick(500));
    }
    #[test]
    fn a_refused_login_ends_the_quick_tries() {
        let mut b = Backoff::default();
        b.streamed(EARNED_AFTER);
        assert_eq!(b.next(false, NONE), quick(500));
        b.login_refused();
        assert_eq!(b.next(true, NONE), slow(30));
    }
    #[test]
    fn an_established_session_restarts_the_slow_waits() {
        let mut b = Backoff::default();
        assert_eq!([(); 2].map(|()| b.next(false, NONE)), [5, 10].map(slow));
        assert_eq!(b.next(false, ESTABLISHED), slow(5));
    }
}
