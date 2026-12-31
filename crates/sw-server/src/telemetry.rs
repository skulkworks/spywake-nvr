//! Sample encoded video and operating-system counters without retaining media payloads.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
use sw_api::{Probe, ReadSetting, StreamHealth, StreamState};
use sw_control::recording::ProfilePlan;
use sw_media::{AccessUnit, Codec};

struct Bucket {
    time: Instant,
    bytes: u64,
    pictures: u64,
}
#[derive(Default)]
pub struct Observations {
    samples: VecDeque<Bucket>,
    keys: VecDeque<(Instant, u64)>,
    last: Option<(i64, Codec, u16, u16)>,
}
impl Observations {
    pub fn picture(&mut self, u: &AccessUnit) {
        let now = Instant::now();
        let bytes = u.data.len() as u64;
        while self
            .samples
            .front()
            .is_some_and(|b| now - b.time >= Duration::from_secs(60))
        {
            self.samples.pop_front();
        }
        if let Some(b) = self.samples.back_mut()
            && now - b.time < Duration::from_secs(1)
        {
            b.bytes += bytes;
            b.pictures += 1;
        } else {
            self.samples.push_back(Bucket {
                time: now,
                bytes,
                pictures: 1,
            });
        }
        if u.key {
            while self.keys.len() >= 2 && now - self.keys[1].0 >= Duration::from_secs(60) {
                self.keys.pop_front();
            }
            self.keys.push_back((now, bytes));
        }
        self.last = Some((
            u.wall_us,
            u.parameters.codec,
            u.parameters.width,
            u.parameters.height,
        ));
    }
    pub fn sample(
        &self,
        plan: &ProfilePlan,
        h: &sw_ingest::Health,
        running: bool,
        now: i64,
        old: Option<&StreamHealth>,
        mounted: bool,
    ) -> sw_control::Result<StreamHealth> {
        let state = if !running || plan.endpoint.is_none() {
            StreamState::Disabled
        } else {
            match h.state {
                sw_ingest::State::WaitingForKeyframe => StreamState::Connecting,
                sw_ingest::State::Connecting => StreamState::Connecting,
                sw_ingest::State::Live => StreamState::Live,
                sw_ingest::State::Stalled => StreamState::Stalled,
                sw_ingest::State::Refused => StreamState::Refused,
                sw_ingest::State::AuthenticationFailed => StreamState::AuthFailed,
                sw_ingest::State::Offline => StreamState::Offline,
            }
        };
        let since_us = old
            .filter(|s| std::mem::discriminant(&s.state) == std::mem::discriminant(&state))
            .map(|s| s.since_us)
            .unwrap_or(now.try_into()?);
        let instant = Instant::now();
        let mut window = self
            .samples
            .iter()
            .filter(|b| instant - b.time < Duration::from_secs(60))
            .peekable();
        let span = window
            .peek()
            .map(|b| (instant - b.time).as_secs_f64().max(1.));
        let (bytes, frames) = window.fold((0, 0), |(b, f), s| (b + s.bytes, f + s.pictures));
        let mut gaps = self
            .keys
            .iter()
            .zip(self.keys.iter().skip(1))
            .filter(|(_, b)| instant - b.0 <= Duration::from_secs(60))
            .map(|(a, b)| (b.0 - a.0).as_micros() as u64)
            .collect::<Vec<_>>();
        if gaps.is_empty() && self.keys.len() >= 2 {
            let n = self.keys.len();
            gaps.push((self.keys[n - 1].0 - self.keys[n - 2].0).as_micros() as u64);
        }
        gaps.sort_unstable();
        let median =
            (!gaps.is_empty()).then(|| (gaps[gaps.len() / 2] + gaps[(gaps.len() - 1) / 2]) / 2);
        let codec = self.last.map(|(_, c, _, _)| {
            match c {
                Codec::H264 => "avc",
                Codec::H265 => "hevc",
            }
            .to_owned()
        });
        let probe = Probe {
            codec: codec.clone(),
            width: self.last.map(|p| p.2),
            height: self.last.map(|p| p.3),
            fps: span.map(|s| frames as f64 / s),
            bitrate_bps: span
                .map(|s| ((bytes as f64 * 8. / s) as u64).try_into())
                .transpose()?,
            median_key_interval_us: median.map(TryInto::try_into).transpose()?,
            longest_key_interval_us: gaps.last().copied().map(TryInto::try_into).transpose()?,
            largest_key_bytes: self
                .keys
                .iter()
                .filter(|(t, _)| instant - *t <= Duration::from_secs(60))
                .map(|(_, n)| *n)
                .max()
                .or_else(|| self.keys.back().map(|p| p.1))
                .map(TryInto::try_into)
                .transpose()?,
        };
        let mut warnings = vec![];
        if plan.location.is_none() {
            warnings.push("storage_unconfigured".into());
        } else if !mounted {
            warnings.push("storage_unavailable".into());
        }
        if median.is_some_and(|n| n > 4_000_000) {
            warnings.push("irregular_keys".into());
        }
        if plan.kind == sw_media::StreamKind::Sub {
            if plan.endpoint.is_none() {
                warnings.push("no_sub".into());
            } else if probe.height.is_some_and(|v| v < 480) {
                warnings.push("sub_under_480".into());
            }
        }
        // Only an offline stream carries a reason (a disabled one reads as disabled whatever the ingest last saw).
        let offline_reason = h
            .offline_reason
            .filter(|_| matches!(state, StreamState::Offline))
            .map(|r| r.as_str().into());
        Ok(StreamHealth {
            state,
            recording: false,
            since_us,
            last_picture_us: self.last.map(|p| p.0.try_into()).transpose()?,
            reconnects: h.reconnect_count.try_into()?,
            key_age_us: h
                .newest_keyframe_age_s
                .map(|s| ((s * 1_000_000.) as u64).try_into())
                .transpose()?,
            probe,
            current_video: codec
                .into_iter()
                .map(|c| ReadSetting {
                    key: "codec".into(),
                    value: Some(c.into()),
                })
                .collect(),
            offered_sizes: vec![],
            accepts_key_request: None,
            osd_rects: vec![],
            warnings,
            offline_reason,
            sound: Some(sw_api::StreamSound {
                state: if plan.sound {
                    h.sound.state.as_str().into()
                } else {
                    "off".into()
                },
                offered: h.sound.offered.clone(),
                rate: h.sound.rate,
                channels: h.sound.channels,
            }),
        })
    }
}

pub struct Process {
    start: Instant,
    previous: Option<(Instant, f64)>,
}
impl Default for Process {
    fn default() -> Self {
        Self {
            start: Instant::now(),
            previous: None,
        }
    }
}
impl Process {
    pub fn sample(&mut self) -> (u64, f64, u64) {
        let now = Instant::now();
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
        // getrusage writes the complete output structure on success.
        let cpu = if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } == 0 {
            let usage = unsafe { usage.assume_init() };
            let seconds = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
            seconds(usage.ru_utime) + seconds(usage.ru_stime)
        } else {
            0.
        };
        let percent = self
            .previous
            .replace((now, cpu))
            .map(|(t, c)| 100. * (cpu - c) / (now - t).as_secs_f64().max(0.000001))
            .unwrap_or(0.);
        (
            self.start.elapsed().as_micros() as u64,
            percent.max(0.),
            resident(),
        )
    }
}
#[cfg(target_os = "macos")]
fn resident() -> u64 {
    let mut info = std::mem::MaybeUninit::<libc::proc_taskinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_taskinfo>() as i32;
    // Query only this process; a complete proc_taskinfo is required before reading it.
    let n = unsafe {
        libc::proc_pidinfo(
            std::process::id() as i32,
            libc::PROC_PIDTASKINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if n == size {
        unsafe { info.assume_init() }.pti_resident_size
    } else {
        0
    }
}
#[cfg(target_os = "linux")]
fn resident() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmRSS:"))
                .and_then(|l| l.split_whitespace().nth(1))?
                .parse::<u64>()
                .ok()
        })
        .unwrap_or(0)
        * 1024
}
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn resident() -> u64 {
    0
}

/// One footage location's write counter, sampled at minute boundaries over a rolling window of up to 24 hours, which
/// bounds memory while keeping the cumulative counter. A location opened again starts a new one, as its counter does.
pub struct WriteRate {
    started: std::time::Instant,
    history: std::collections::VecDeque<(u64, u64)>,
}
impl Default for WriteRate {
    fn default() -> Self {
        Self {
            started: std::time::Instant::now(),
            history: [(0, 0)].into_iter().collect(),
        }
    }
}

/// What one [`WriteRate::sample`] found.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Written {
    /// Bytes per second over the window: from the oldest minute sample kept to now.
    pub rate: Option<f64>,
    /// Bytes written over the last 24 hours: from the newest minute sample at least 24 hours old to now, so over
    /// 24 hours and up to a minute more. `None` until the counter has been sampled for 24 hours, that is, until the
    /// window is complete, and while that sample is more than a minute older than 24 hours (a gap in the samples).
    pub last_day: Option<u64>,
}

/// The window, in seconds.
const DAY: u64 = 86_400;
/// How much longer than [`DAY`] the window of [`Written::last_day`] may run: the minute samples' spacing.
const MINUTE: u64 = 60;

impl WriteRate {
    /// Samples the counter `total` now.
    pub fn sample(&mut self, total: u64) -> Written {
        self.sample_at(self.started.elapsed().as_secs(), total)
    }

    /// Samples the counter `total` at `elapsed` seconds after this rate started: the clock is passed in, so a test can
    /// run 24 hours without waiting for them.
    fn sample_at(&mut self, elapsed: u64, total: u64) -> Written {
        if self
            .history
            .back()
            .is_none_or(|(at, _)| elapsed / 60 > at / 60)
        {
            self.history.push_back((elapsed, total));
        }
        let cutoff = elapsed.saturating_sub(DAY);
        while self.history.get(1).is_some_and(|(at, _)| *at <= cutoff) {
            self.history.pop_front();
        }
        let Some(&(at, bytes)) = self.history.front() else {
            return Written {
                rate: None,
                last_day: None,
            };
        };
        Written {
            rate: (total > bytes && elapsed > at)
                .then(|| (total - bytes) as f64 / (elapsed - at) as f64),
            // The front is the newest sample at or before the cutoff once a day has passed. One more than a minute older
            // than the cutoff (a gap in the samples: a stalled loop, a sleep) would count a longer span: unknown then.
            last_day: (elapsed >= DAY && at <= cutoff && cutoff - at <= MINUTE)
                .then(|| total.saturating_sub(bytes)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The 24-hour figure is null until the window is complete and then the bytes written over the last day; the
    /// rate is as before. The clock is passed in: nothing waits.
    #[test]
    fn the_last_day_is_unknown_until_a_day_has_been_sampled_then_counts_that_day() {
        let mut rate = WriteRate::default();
        // 1,000 bytes a second, sampled every 30 seconds for a day less a second.
        let mut at = 0;
        while at < DAY {
            let written = rate.sample_at(at, at * 1000);
            assert_eq!(written.last_day, None, "at {at}");
            if at > 0 {
                assert_eq!(written.rate, Some(1000.));
            }
            at += 30;
        }
        assert_eq!(rate.sample_at(DAY - 1, (DAY - 1) * 1000).last_day, None);
        // A day in: everything since the start.
        assert_eq!(rate.sample_at(DAY, DAY * 1000).last_day, Some(DAY * 1000));
        // Two hours more, half as fast: the day from the newest minute sample at least a day old.
        let mut total = DAY * 1000;
        for at in (DAY + 30..=DAY + 7200).step_by(30) {
            total += 500 * 30;
            rate.sample_at(at, total);
        }
        let written = rate.sample_at(DAY + 7200, total);
        // The minute samples are taken at the first sample of each minute: 7,200 s is one of them.
        assert_eq!(written.last_day, Some(total - 7200 * 1000));
        assert_eq!(
            written.rate,
            Some((total - 7200 * 1000) as f64 / DAY as f64)
        );
        // A location opened again starts again: nothing known for a day.
        assert_eq!(WriteRate::default().sample_at(60, 10).last_day, None);
    }

    /// A gap in the minute samples leaves the front older than the window allows (24 hours and a
    /// minute), and the figure is null rather than counted over the longer span, until a sample inside the window is
    /// the front again. The rate is as before.
    #[test]
    fn the_last_day_is_unknown_while_the_oldest_sample_is_older_than_the_window_allows() {
        let mut rate = WriteRate::default();
        // A baseline at second 0, nothing until second 600, then minute samples of a writer at a byte a second.
        assert_eq!(rate.sample_at(0, 0).last_day, None);
        for at in (600..86_700).step_by(60) {
            rate.sample_at(at, at);
        }
        let written = rate.sample_at(86_700, 86_700);
        assert_eq!(written.last_day, None);
        assert_eq!(written.rate, Some(1.));
        // From second 87,000 the sample at 600 is the newest at least a day old, and inside the window.
        for at in (86_760..87_000).step_by(60) {
            assert_eq!(rate.sample_at(at, at).last_day, None, "at {at}");
        }
        assert_eq!(rate.sample_at(87_000, 87_000).last_day, Some(86_400));
        assert_eq!(rate.sample_at(87_059, 87_059).last_day, Some(86_459));
    }
}
