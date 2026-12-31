//! Bounded measurements of compressed video frames over interleaved RTSP.
use crate::{
    Error, Login, Result,
    settings::{Field, Settings, Value},
};
use futures_util::StreamExt;
use retina::{
    client::{
        InitialSequenceNumberPolicy, PlayOptions, Session, SessionGroup, SessionOptions,
        SetupOptions, TeardownPolicy, Transport,
    },
    codec::{CodecItem, FrameFormat, ParametersRef},
};
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, sync::Arc, time::Duration};
use tokio::time::{Instant, timeout, timeout_at};
use url::Url;

/// Observations over one RTSP sampling window. Unknown values remain absent.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Measurement {
    /// Compressed video codec.
    pub codec: String,
    /// Width and height from parsed codec parameters.
    pub size: Option<[u32; 2]>,
    /// Number of video access units observed.
    pub frames: u64,
    /// Frame rate from the presentation timeline.
    pub fps: Option<f64>,
    /// Compressed video bits per second.
    pub bitrate_bps: Option<u64>,
    /// Median completed GOP interval in microseconds.
    pub median_key_interval_us: Option<u64>,
    /// Longest completed GOP interval in microseconds.
    pub longest_key_interval_us: Option<u64>,
    /// Unclosed interval from the last key (or the first picture) to the latest picture on the RTP timeline.
    pub open_key_interval_us: Option<u64>,
    /// Size of the largest observed random-access picture.
    pub largest_key_bytes: Option<usize>,
    /// Server UTC receive time of the latest frame, in microseconds.
    pub last_picture_us: Option<i64>,
    /// Time since receipt of the most recent keyframe, in microseconds.
    pub key_age_us: Option<u64>,
}
/// Compact recorder observation; compressed image bytes are never retained.
#[derive(Clone, Copy, Debug)]
pub struct Picture {
    /// Presentation time in microseconds on the current RTP timeline.
    pub pts_us: i64,
    /// Server UTC receive time in microseconds.
    pub received_us: i64,
    /// Size of the compressed video access unit.
    pub bytes: usize,
    /// True for random-access frames.
    pub key: bool,
}

/// A rolling 60-second health window, reusable directly by the recorder.
/// Start a new window on reconnect, codec change or RTP discontinuity.
#[derive(Default)]
pub struct HealthWindow {
    frames: VecDeque<Picture>,
    last_key: Option<Picture>,
    first_pts: Option<i64>,
    completed: Option<(u64, usize)>,
}
impl HealthWindow {
    /// Add a frame and evict entries older than one minute by arrival time.
    pub fn observe(&mut self, p: Picture) {
        self.first_pts.get_or_insert(p.pts_us);
        if p.key {
            if let Some(previous) = self.last_key
                && p.pts_us > previous.pts_us
            {
                self.completed = Some((p.pts_us.abs_diff(previous.pts_us), previous.bytes));
            }
            self.last_key = Some(p);
        }
        self.frames.push_back(p);
        let cutoff = p.received_us.saturating_sub(60_000_000);
        while self.frames.front().is_some_and(|f| f.received_us < cutoff) {
            self.frames.pop_front();
        }
    }
    /// Calculate statistics at server UTC time. When no GOP finishes in the window,
    /// retain the most recent complete GOP interval, without inventing one at startup.
    pub fn measurement(&self, codec: &str, size: Option<[u32; 2]>, now_us: i64) -> Measurement {
        let cutoff = now_us.saturating_sub(60_000_000);
        let mut lo = i64::MAX;
        let mut hi = i64::MIN;
        let mut bytes = 0u64;
        let mut frames = 0;
        let mut keys = Vec::new();
        let mut largest = None;
        for p in self.frames.iter().filter(|p| p.received_us >= cutoff) {
            bytes = bytes.saturating_add(p.bytes as u64);
            frames += 1;
            lo = lo.min(p.pts_us);
            hi = hi.max(p.pts_us);
            if p.key {
                keys.push(p.pts_us);
                largest = Some(largest.unwrap_or(0).max(p.bytes));
            }
        }
        keys.sort_unstable();
        let mut gaps: Vec<_> = keys.windows(2).map(|p| p[0].abs_diff(p[1])).collect();
        if gaps.is_empty()
            && let Some((interval, size)) = self.completed
        {
            gaps.push(interval);
            largest = Some(largest.unwrap_or(0).max(size));
        }
        gaps.sort_unstable();
        let n = gaps.len();
        let median = (n > 0).then(|| u64::midpoint(gaps[(n - 1) / 2], gaps[n / 2]));
        let seconds = if hi > lo {
            hi.abs_diff(lo) as f64 / 1e6
        } else {
            0.
        };
        // One full GOP includes its opening key and excludes the next GOP's key.
        let bitrate_bps = match keys.first().zip(keys.last()) {
            Some((&start, &end)) if end > start => {
                let bytes: u64 = self
                    .frames
                    .iter()
                    .filter(|p| p.received_us >= cutoff && (start..end).contains(&p.pts_us))
                    .map(|p| p.bytes as u64)
                    .sum();
                Some((bytes as f64 * 8e6 / (end - start) as f64).round() as u64)
            }
            _ if seconds > 0. => Some(
                (bytes as f64 * 8. / (seconds * frames as f64 / (frames - 1) as f64)).round()
                    as u64,
            ),
            _ => None,
        };
        Measurement {
            codec: codec.into(),
            size,
            frames,
            fps: (seconds > 0.).then(|| (frames - 1) as f64 / seconds),
            bitrate_bps,
            median_key_interval_us: median,
            longest_key_interval_us: gaps.last().copied(),
            open_key_interval_us: self
                .frames
                .back()
                .zip(self.last_key.map(|p| p.pts_us).or(self.first_pts))
                .map(|(end, start)| end.pts_us.saturating_sub(start).max(0) as u64),
            largest_key_bytes: largest,
            last_picture_us: self.frames.back().map(|p| p.received_us),
            key_age_us: self
                .last_key
                .map(|p| now_us.saturating_sub(p.received_us).max(0) as u64),
        }
    }
}
fn utc_us() -> i64 {
    (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1000) as i64
}
fn rtsp_error(e: retina::Error) -> Error {
    match e.status_code() {
        Some(401 | 403) => Error::Protocol,
        Some(423 | 429) => Error::Locked,
        Some(453 | 503) => Error::SessionRefused,
        Some(415 | 461) => Error::Unsupported,
        _ => Error::Offline,
    }
}
/// Sample one caller-approved, credential-free RTSP URL with a pinned IP literal for up to 60 seconds.
pub async fn measure(url: &Url, login: &Login, window: Duration) -> Result<Measurement> {
    measure_proving(url, login, window, None).await
}
/// Like `measure`, and sets `proven` when an RTSP request that carried the login is answered with success.
pub(crate) async fn measure_proving(
    url: &Url,
    login: &Login,
    window: Duration,
    proven: Option<Arc<std::sync::atomic::AtomicBool>>,
) -> Result<Measurement> {
    if window.is_zero()
        || window > Duration::from_secs(60)
        || url.scheme() != "rtsp"
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(Error::Invalid);
    }
    let deadline = Instant::now() + window;
    let mut relay = crate::rtsp::Relay::start(url, login, proven).await?;
    let group = Arc::new(SessionGroup::default());
    let result = timeout_at(deadline, async {
        let mut s = Session::describe(
            relay.url.clone(),
            SessionOptions::default()
                .session_group(group.clone())
                .teardown(TeardownPolicy::Always)
                .user_agent("camera-client".into()),
        )
        .await
        .map_err(rtsp_error)?;
        let (id, track) = s
            .streams()
            .iter()
            .enumerate()
            .find(|(_, s)| s.media() == "video" && matches!(s.encoding_name(), "h264" | "h265"))
            .ok_or(Error::Unsupported)?;
        let codec = track.encoding_name().to_ascii_uppercase();
        s.setup(
            id,
            SetupOptions::default()
                .transport(Transport::Tcp(Default::default()))
                .frame_format(FrameFormat::MP4),
        )
        .await
        .map_err(rtsp_error)?;
        let stream = s
            .play(PlayOptions::default().initial_seq(InitialSequenceNumberPolicy::Ignore))
            .await
            .map_err(rtsp_error)?
            .demuxed()
            .map_err(|_| Error::Protocol)?;
        Ok((stream, id, codec))
    })
    .await
    .unwrap_or(Err(Error::Offline));
    let result = match result {
        Ok((mut stream, id, codec)) => {
            let mut samples = HealthWindow::default();
            let mut size = None;
            let mut failed = false;
            loop {
                match timeout_at(deadline, stream.next()).await {
                    Err(_) => break,
                    Ok(Some(Ok(CodecItem::VideoFrame(f)))) => {
                        if let Some(ParametersRef::Video(p)) = stream.streams()[id].parameters() {
                            let (w, h) = p.pixel_dimensions();
                            size = Some([w, h]);
                        }
                        // Lost packets do not erase observed intervals on this RTP timeline.
                        samples.observe(Picture {
                            pts_us: (f.timestamp().elapsed_secs() * 1e6).round() as i64,
                            received_us: utc_us(),
                            bytes: f.data().len(),
                            key: f.is_random_access_point(),
                        });
                    }
                    Ok(Some(Ok(_))) => {}
                    _ => {
                        failed = true;
                        break;
                    }
                }
            }
            drop(stream);
            if failed {
                Err(Error::Offline)
            } else {
                let now = utc_us();
                let m = samples.measurement(&codec, size, now);
                let grace = m
                    .fps
                    .filter(|f| *f > 0.)
                    .map(|f| (3e6 / f) as i64)
                    .unwrap_or(0)
                    .max(2_000_000);
                if m.frames == 0
                    || m.last_picture_us
                        .is_none_or(|t| now.saturating_sub(t) > grace)
                {
                    Err(Error::Offline)
                } else {
                    Ok(m)
                }
            }
        }
        Err(e) => Err(e),
    };
    let _ = timeout(Duration::from_secs(2), group.await_teardown()).await;
    relay.finish(result).await
}
/// Stable warning codes for differences between the configured profile and the wire.
pub fn warnings(
    s: &Settings,
    m: &Measurement,
    offers_hevc: bool,
    clock_offset_us: Option<i64>,
) -> Vec<&'static str> {
    let number = |f| s.get(&f).and_then(Value::number);
    let mut out = Vec::new();
    let observed_gap = m.longest_key_interval_us.max(m.open_key_interval_us);
    if let (Some(median), Some(fps)) = (m.median_key_interval_us, m.fps)
        && fps.is_finite()
        && fps > 0.0
        && median as f64 > 4_000_000.0 + 1_000_000.0 / fps
    {
        out.push("irregular_keys");
    }
    if let (Some(g), Some(f)) = (number(Field::GopFrames), number(Field::Fps))
        && g > 0.
        && f > 0.
    {
        if observed_gap.is_some_and(|v| v as f64 > 2.0 * g / f * 1e6) {
            out.push("skipped_keys");
        }
        if let (Some(k), Some(cap)) = (m.largest_key_bytes, number(Field::CapKbps))
            && cap > 0.
            && k as f64 * 8. * f / g > cap * 1000.
        {
            out.push("bitrate_cap_low");
        }
    }
    if offers_hevc && m.codec == "H264" {
        out.push("hevc_available");
    }
    if let (Some(actual), Some(target)) = (m.fps, number(Field::Fps))
        && (actual - target).abs() > target * 0.1
    {
        out.push("fps_mismatch");
    }
    if clock_offset_us.is_some_and(|s| s.unsigned_abs() > 5_000_000) {
        out.push("clock_skew");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rolling_window_retains_last_complete_gop_and_reports_unknown_at_start() {
        let mut w = HealthWindow::default();
        let empty = w.measurement("H264", None, 0);
        assert_eq!(
            (empty.frames, empty.longest_key_interval_us, empty.fps),
            (0, None, None)
        );
        for (s, key, size) in [
            (0, true, 1000),
            (4, true, 1500),
            (60, false, 31),
            (66, false, 32),
        ] {
            w.observe(Picture {
                pts_us: s * 1_000_000,
                received_us: s * 1_000_000,
                bytes: size,
                key,
            });
        }
        let data = w.measurement("H264", None, 66_000_000);
        assert_eq!(data.frames, 2);
        assert_eq!(data.median_key_interval_us, Some(4_000_000));
        assert_eq!(data.key_age_us, Some(62_000_000));
        assert_eq!(data.largest_key_bytes, Some(1000));
    }
}
