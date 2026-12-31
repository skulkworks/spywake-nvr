//! Measurements use monotonic receive times, independent of camera or host clock changes.
use crate::sound::SoundHealth;
use serde::Serialize;
use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{Duration, Instant},
};
/// Supervisor state for one stream.
#[derive(Clone, Copy, Debug, Default, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Establishing an RTSP session or waiting for its first decodable picture.
    #[default]
    Connecting,
    /// An established session needs a new independent picture after loss or a format change.
    WaitingForKeyframe,
    /// Receiving decodable video.
    Live,
    /// No recent video, or the connection was lost.
    Stalled,
    /// Camera rejected a session request.
    Refused,
    /// Camera rejected credentials.
    AuthenticationFailed,
    /// No picture for [`OFFLINE_AFTER`] while at least one reconnect has failed since the stream was lost (or since the
    /// first attempt, for a stream that never sent one). Kept through further attempts until a picture arrives.
    Offline,
}

/// How long a stream must have sent nothing, with a failed reconnect in that time, before it is offline rather than
/// stalled. The web client called a stall of this length offline before servers said so, so old
/// and new servers agree for a source that dies; a stall shorter than this stays a brief gap.
pub const OFFLINE_AFTER: Duration = Duration::from_secs(10);

/// Why the last attempt to reach a stream failed, as the ingest knows it: carried by an offline stream.
#[derive(Clone, Copy, Debug, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// The connection could not be made: no route to the camera, or its name did not resolve.
    Unreachable,
    /// The camera's address answered, but refused the connection (nothing listens on the RTSP port).
    Refused,
    /// The camera did not answer, or sent no picture, within the ingest's deadline.
    TimedOut,
    /// The camera closed the connection, or it failed, after it was made.
    Dropped,
}
impl Reason {
    /// The name the API gives this reason (`StreamHealth.offline_reason`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unreachable => "unreachable",
            Self::Refused => "refused",
            Self::TimedOut => "timed_out",
            Self::Dropped => "dropped",
        }
    }
}
/// Current per-stream status.
#[derive(Serialize)]
pub struct Health {
    /// Last observed connection state.
    pub state: State,
    /// Bits received per second over the trailing five seconds.
    pub bitrate_bps: f64,
    /// Pictures received per second over the same window.
    pub frames_per_second: f64,
    /// Median of up to 128 keyframe intervals in this session.
    pub median_keyframe_gap_s: Option<f64>,
    /// Longest measured keyframe interval.
    pub longest_keyframe_gap_s: Option<f64>,
    /// Elapsed time since the newest keyframe.
    pub newest_keyframe_age_s: Option<f64>,
    /// Largest independent picture received for this stream, in bytes.
    pub largest_key_bytes: Option<usize>,
    /// Successful reconnections after the first live session.
    pub reconnect_count: u64,
    /// While [`State::Offline`]: why the last attempt failed.
    pub offline_reason: Option<Reason>,
    /// The stream's sound.
    pub sound: SoundHealth,
    /// Whether the stream comes with ONVIF metadata that can be read; `None` until the camera has described it.
    pub metadata: Option<bool>,
}
#[derive(Default)]
struct Stats {
    state: State,
    recent: VecDeque<(Instant, usize)>,
    gaps: VecDeque<Duration>,
    last_key: Option<Instant>,
    session_key: Option<Instant>,
    longest: Option<Duration>,
    largest_key_bytes: Option<usize>,
    reconnects: u64,
    ever_live: bool,
    /// When the stream went quiet: its last picture, or the start of the first attempt for one that never sent one.
    /// None while pictures arrive.
    quiet_since: Option<Instant>,
    /// Attempts that failed since then (the one that lost the stream counts), and why the last did.
    failures: u32,
    reason: Option<Reason>,
    last_picture: Option<Instant>,
    sound: SoundHealth,
    metadata: Option<bool>,
    camera_clock: Option<i64>,
}
/// Shared measurement handle for a supervisor.
#[derive(Default)]
pub struct Monitor(Mutex<Stats>);
impl Monitor {
    /// Monitor for a configured stream whose local credentials cannot be loaded.
    pub fn credentials_unavailable() -> Self {
        let monitor = Self::default();
        monitor.state(State::AuthenticationFailed);
        monitor
    }
    pub(crate) fn state(&self, state: State) {
        let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        s.state = state;
        s.session_key = None;
    }
    /// An attempt begun at `start` ended in a failure that a reconnect may cure (not a refusal or a rejected login).
    pub(crate) fn failed(&self, start: Instant, reason: Reason) {
        let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let quiet = s.last_picture.unwrap_or(start);
        s.quiet_since.get_or_insert(quiet);
        s.failures = s.failures.saturating_add(1);
        s.reason = Some(reason);
    }
    /// When the newest picture arrived, on the clock that sessions are measured by.
    #[cfg(test)]
    pub(crate) fn last_arrival(&self) -> Option<Instant> {
        self.0.lock().unwrap().last_picture
    }
    pub(crate) fn sound(&self, sound: SoundHealth) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).sound = sound;
    }
    /// Whether pictures arrive now.
    pub(crate) fn is_live(&self) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).state == State::Live
    }
    pub(crate) fn metadata(&self, offered: bool) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).metadata = Some(offered);
    }
    pub(crate) fn set_camera_clock(&self, offset: Option<i64>) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .camera_clock = offset;
    }
    /// What to add to a time by the camera's own clock to have it on this stream's pictures, in microseconds, by the
    /// camera's last report on them; `None` when it sends none.
    pub fn camera_clock(&self) -> Option<i64> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .camera_clock
    }
    pub(crate) fn waiting_key(&self) {
        self.state(State::WaitingForKeyframe);
    }
    pub(crate) fn observe(&self, now: Instant, size: usize, key: bool) {
        let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        s.last_picture = Some(now);
        s.quiet_since = None;
        s.failures = 0;
        s.reason = None;
        if s.state != State::Live {
            s.reconnects += u64::from(s.ever_live && s.state != State::WaitingForKeyframe);
            s.ever_live = true;
            s.gaps.clear();
            s.state = State::Live;
        }
        s.recent.push_back((now, size));
        while s
            .recent
            .front()
            .is_some_and(|(t, _)| now.duration_since(*t) > Duration::from_secs(5))
        {
            s.recent.pop_front();
        }
        if key {
            s.largest_key_bytes = Some(size.max(s.largest_key_bytes.unwrap_or(0)));
            if let Some(last) = s.session_key {
                let gap = now.duration_since(last);
                s.gaps.push_back(gap);
                if s.gaps.len() > 128 {
                    s.gaps.pop_front();
                }
                s.longest = Some(s.longest.unwrap_or_default().max(gap));
            }
            s.last_key = Some(now);
            s.session_key = Some(now);
        }
    }
    /// Sample the current status. A silent stream's measured rate falls to zero.
    pub fn status(&self) -> Health {
        self.status_at(Instant::now())
    }
    /// The status as it stands at `now` (tests pass their own clock).
    pub fn status_at(&self, now: Instant) -> Health {
        let s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        // Offline: quiet for OFFLINE_AFTER with a failed reconnect (the attempt that lost the stream, or the first for
        // one never live, plus one more), and kept through the attempts after it, which sample as connecting. A
        // refusal or a rejected login keeps its own state.
        let offline = matches!(s.state, State::Stalled | State::Connecting)
            && s.failures >= 2
            && s.quiet_since
                .is_some_and(|q| now.saturating_duration_since(q) >= OFFLINE_AFTER);
        let mut gaps: Vec<_> = s.gaps.iter().map(|g| g.as_secs_f64()).collect();
        gaps.sort_by(f64::total_cmp);
        let mut frames = 0;
        let mut bytes = 0;
        for (_, size) in s
            .recent
            .iter()
            .filter(|(t, _)| now.saturating_duration_since(*t) <= Duration::from_secs(5))
        {
            frames += 1;
            bytes += size;
        }
        Health {
            state: if offline { State::Offline } else { s.state },
            offline_reason: if offline { s.reason } else { None },
            largest_key_bytes: s.largest_key_bytes,
            bitrate_bps: bytes as f64 * 8. / 5.,
            frames_per_second: frames as f64 / 5.,
            median_keyframe_gap_s: (!gaps.is_empty())
                .then(|| (gaps[gaps.len() / 2] + gaps[(gaps.len() - 1) / 2]) / 2.),
            longest_keyframe_gap_s: s.longest.map(|d| d.as_secs_f64()),
            newest_keyframe_age_s: s
                .last_key
                .map(|k| now.saturating_duration_since(k).as_secs_f64()),
            reconnect_count: s.reconnects,
            sound: s.sound.clone(),
            metadata: s.metadata,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(start: Instant, seconds: f64) -> Instant {
        start + Duration::from_secs_f64(seconds)
    }

    /// A stream that dies: stalled while the first reconnect has not failed or the quiet is under 10 s, offline from
    /// 10 s after its last picture once one has, with the last attempt's reason, kept through the next attempt (which
    /// samples as connecting), and live again with no reason at the next picture.
    #[test]
    fn a_dead_source_is_offline_ten_seconds_after_its_last_picture_once_a_reconnect_has_failed() {
        let t0 = Instant::now();
        let m = Monitor::default();
        m.state(State::Connecting);
        m.observe(at(t0, 0.), 1000, true);
        m.observe(at(t0, 1.), 500, false);
        // The session ends at once (the source closed it).
        m.state(State::Stalled);
        m.failed(at(t0, 0.), Reason::Dropped);
        assert_eq!(m.status_at(at(t0, 4.)).state, State::Stalled);
        // The first reconnect, 5 s on, is refused.
        m.state(State::Connecting);
        assert_eq!(m.status_at(at(t0, 6.)).state, State::Connecting);
        m.state(State::Stalled);
        m.failed(at(t0, 6.), Reason::Refused);
        let before = m.status_at(at(t0, 10.99));
        assert_eq!(
            (before.state, before.offline_reason),
            (State::Stalled, None)
        );
        let after = m.status_at(at(t0, 11.));
        assert_eq!(
            (after.state, after.offline_reason),
            (State::Offline, Some(Reason::Refused))
        );
        // The next attempt keeps it offline while it is made, and a timeout replaces the reason.
        m.state(State::Connecting);
        assert_eq!(m.status_at(at(t0, 16.)).state, State::Offline);
        m.state(State::Stalled);
        m.failed(at(t0, 16.), Reason::TimedOut);
        assert_eq!(
            m.status_at(at(t0, 26.)).offline_reason,
            Some(Reason::TimedOut)
        );
        // A picture ends it.
        m.state(State::Connecting);
        m.observe(at(t0, 40.), 1000, true);
        let live = m.status_at(at(t0, 40.5));
        assert_eq!((live.state, live.offline_reason), (State::Live, None));
        // Lost again: the count starts over from the new last picture.
        m.state(State::Stalled);
        m.failed(at(t0, 39.), Reason::Dropped);
        assert_eq!(m.status_at(at(t0, 55.)).state, State::Stalled);
    }

    /// A long quiet with no failed reconnect yet (a source that went silent: the session waits out its deadline, and
    /// the reconnect after it is still being made) stays stalled.
    #[test]
    fn a_long_quiet_without_a_failed_reconnect_is_still_stalled() {
        let t0 = Instant::now();
        let m = Monitor::default();
        m.observe(at(t0, 0.), 1000, true);
        m.state(State::Stalled);
        m.failed(at(t0, 0.), Reason::TimedOut);
        m.state(State::Connecting);
        assert_eq!(m.status_at(at(t0, 24.)).state, State::Connecting);
        m.state(State::Stalled);
        m.failed(at(t0, 15.), Reason::TimedOut);
        let h = m.status_at(at(t0, 25.));
        assert_eq!(
            (h.state, h.offline_reason),
            (State::Offline, Some(Reason::TimedOut))
        );
    }

    /// A stream that never sent a picture counts from its first attempt; a refusal or a rejected login keeps its own
    /// state however long it lasts.
    #[test]
    fn a_stream_never_live_counts_from_its_first_attempt_and_refusals_keep_their_state() {
        let t0 = Instant::now();
        let m = Monitor::default();
        m.state(State::Stalled);
        m.failed(at(t0, 0.), Reason::Unreachable);
        m.failed(at(t0, 5.), Reason::Unreachable);
        assert_eq!(m.status_at(at(t0, 9.9)).state, State::Stalled);
        let h = m.status_at(at(t0, 10.));
        assert_eq!(
            (h.state, h.offline_reason),
            (State::Offline, Some(Reason::Unreachable))
        );
        m.state(State::Refused);
        assert_eq!(m.status_at(at(t0, 60.)).state, State::Refused);
        m.state(State::AuthenticationFailed);
        let h = m.status_at(at(t0, 60.));
        assert_eq!(
            (h.state, h.offline_reason),
            (State::AuthenticationFailed, None)
        );
    }
}
