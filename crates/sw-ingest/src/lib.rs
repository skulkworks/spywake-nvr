//! RTSP/TCP video supervision and independent per-stream packet distribution.
#![deny(missing_docs)]
mod auth;
pub use auth::{Attempt, AuthState, CameraAuth, OwnedAttempt, Suspended};
mod backoff;
use backoff::{Backoff, Wait};
mod bus;
mod clock;
mod health;
mod metadata;
mod sound;
pub use bus::{Announcements, LiveItem, MAX_STREAM_BYTES, PacketBus, Snapshot, Subscription};
use clock::Clock;
use futures_util::{FutureExt, StreamExt};
pub use health::{Health, Monitor, OFFLINE_AFTER, Reason, State};
pub use metadata::{
    Candidate, Message, MetadataEvent, MetadataState, metadata_address, supervise_metadata,
};
use retina::{
    client::{
        Credentials, InitialSequenceNumberPolicy, InitialTimestampPolicy, PlayOptions, Session,
        SessionOptions, SetupOptions, Transport,
    },
    codec::{CodecItem, FrameFormat, ParametersRef},
};
pub use sound::{SoundBus, SoundHealth, SoundItem, SoundState, SoundSubscription, SoundSwitch};
use std::{
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use sw_media::{AccessUnit, Codec, Parameters};
pub use sw_media::{SoundCodec, SoundFormat, SoundUnit};
use tokio::time::{timeout, timeout_at};

/// RTSP connection parameters. Credentials are intentionally excluded from diagnostics.
#[derive(Clone)]
pub struct Endpoint {
    /// RTSP URL with no embedded credentials.
    pub url: url::Url,
    /// Optional username and password.
    pub login: Option<(String, String)>,
}
/// Events delivered in source order to the stream owner.
pub enum Event {
    /// Decodable encoded picture.
    Picture(AccessUnit),
    /// Reacquire a keyframe before delivering further pictures.
    Boundary,
    /// Loss or out-of-order camera timestamps interrupted the decode chain.
    Discontinuity,
}
#[derive(Debug, thiserror::Error)]
enum Failure {
    /// Video unavailable for a reason a reconnect may cure.
    #[error("video unavailable ({0:?})")]
    Lost(Reason),
    #[error("session refused")]
    Refused,
    #[error("authentication failed")]
    Auth,
    #[error("unsupported video")]
    Unsupported,
    /// The sound was refused, or broke the connection.
    #[error("sound refused")]
    Sound,
    /// The sound was turned on or off: connect again with or without it.
    #[error("sound turned on or off")]
    SoundChanged,
}
impl From<retina::Error> for Failure {
    fn from(e: retina::Error) -> Self {
        match e.status_code() {
            Some(401 | 403) => Self::Auth,
            Some(400..=599) => Self::Refused,
            _ => Self::Lost(lost_reason(&e.to_string())),
        }
    }
}
/// Why a connection failed, from retina's message: its error kinds are not public, and a failed connect is the only one
/// it words as "Unable to connect" (with the operating system's words for the cause after it). Tested against the
/// errors a real connection gives (`a_closed_port_is_refused`).
fn lost_reason(message: &str) -> Reason {
    let lower = message.to_ascii_lowercase();
    if lower.starts_with("unable to connect") {
        if lower.contains("refused") {
            Reason::Refused
        } else if lower.contains("timed out") {
            Reason::TimedOut
        } else {
            Reason::Unreachable
        }
    } else if lower.starts_with("timeout") {
        Reason::TimedOut
    } else {
        Reason::Dropped
    }
}
const TIMED_OUT: Failure = Failure::Lost(Reason::TimedOut);
const DEADLINE: Duration = Duration::from_secs(10);
/// How many broken pieces of sound in a row before it is called refused. The pictures go on either way.
const BROKEN_SOUND: u32 = 50;
struct Timeline {
    key_wait: Duration,
    clock: Clock,
    seq: u64,
    /// When this session's first and newest pictures arrived.
    pictures: Option<(Instant, Instant)>,
}
impl Timeline {
    /// How long the session that just ended had been sending pictures. Clears it for the next one.
    fn streamed(&mut self) -> Duration {
        self.pictures
            .take()
            .map_or(Duration::ZERO, |(first, last)| last.duration_since(first))
    }
}
/// Supervise one stream until the caller cancels the task. Failures affect only this session.
pub async fn supervise(
    endpoint: Endpoint,
    monitor: Arc<Monitor>,
    wall_floor: Option<i64>,
    mut emit: impl FnMut(Event) + Send,
) {
    let auth = CameraAuth::new(AuthState::default(), |_| true);
    supervise_camera(
        endpoint,
        monitor,
        wall_floor,
        &auth,
        sw_media::StreamKind::Main,
        SoundSwitch::new(false),
        &mut emit,
    )
    .await;
}

/// Supervise a stream using its camera's shared, durable authentication budget. While `sound` wants it, the camera is
/// asked for its sound beside the pictures, on the same connection; it goes to the switch's own bus, never to `emit`.
/// Sound that is refused or breaks the connection is given up and the pictures go on without it.
pub async fn supervise_camera(
    endpoint: Endpoint,
    monitor: Arc<Monitor>,
    wall_floor: Option<i64>,
    auth: &CameraAuth,
    kind: sw_media::StreamKind,
    sound: SoundSwitch,
    emit: impl FnMut(Event) + Send,
) {
    let backoff = Backoff::default();
    supervise_with(
        endpoint, monitor, wall_floor, auth, kind, sound, backoff, emit,
    )
    .await;
}

/// The sound's side of one supervisor.
struct Listening {
    wanted: tokio::sync::watch::Receiver<bool>,
    bus: SoundBus,
    attempts: sound::Attempts,
    /// Whether this session asked the camera for its sound.
    asked: bool,
    /// How long this session's first picture took.
    first: Option<Duration>,
    sequence: u64,
}

#[allow(clippy::too_many_arguments)]
async fn supervise_with(
    endpoint: Endpoint,
    monitor: Arc<Monitor>,
    wall_floor: Option<i64>,
    auth: &CameraAuth,
    kind: sw_media::StreamKind,
    sound: SoundSwitch,
    mut backoff: Backoff,
    mut emit: impl FnMut(Event) + Send,
) {
    let mut timeline = Timeline {
        key_wait: Duration::from_secs(300),
        clock: Clock::seeded(wall_floor),
        seq: 0,
        pictures: None,
    };
    let mut listening = Listening {
        wanted: sound.subscribe(),
        bus: sound.bus(),
        attempts: Default::default(),
        asked: false,
        first: None,
        sequence: 0,
    };
    loop {
        let start = Instant::now();
        let start_us = wall_clock_us();
        let result = std::panic::AssertUnwindSafe(session(
            &endpoint,
            &monitor,
            &mut timeline,
            &mut emit,
            system_arrival,
            auth,
            kind,
            &mut listening,
        ))
        .catch_unwind()
        .await;
        listening.bus.end();
        let had_pictures = timeline.pictures.is_some();
        let streamed = timeline.streamed();
        let without_sound = listening.attempts.ended(
            sound::Ended {
                asked: listening.asked,
                first: listening.first,
                streamed: had_pictures.then_some(streamed),
                how: match &result {
                    // This clock stands still while the computer sleeps, and every connection ends with that.
                    _ if wall_clock_us() - start_us
                        > (start.elapsed() + DEADLINE).as_micros() as i64 =>
                    {
                        sound::Ending::Apart
                    }
                    Ok(Err(Failure::Sound)) => sound::Ending::Sound,
                    Ok(Err(Failure::Auth | Failure::SoundChanged)) => sound::Ending::Apart,
                    _ => sound::Ending::Other,
                },
            },
            Instant::now(),
        );
        backoff.streamed(streamed);
        // Nothing is wrong with the pictures: connect again at once, with or without the sound.
        if without_sound || matches!(result, Ok(Err(Failure::SoundChanged))) {
            monitor.state(State::Connecting);
            timeline.clock.reset();
            end_interval(&mut emit);
            continue;
        }
        // The account's own budget (auth.rs) times the next login after a refused one.
        let wait = match result {
            Ok(Err(Failure::Auth)) => {
                backoff.login_refused();
                None
            }
            Ok(Err(Failure::Refused)) => Some(backoff.next(true, start.elapsed())),
            _ => Some(backoff.next(false, start.elapsed())),
        };
        let state = match (&result, wait) {
            (Ok(Err(Failure::Auth)), _) => State::AuthenticationFailed,
            // A refusal is a state of its own once it lasts. While quick tries are left it is part of a brief gap.
            (Ok(Err(Failure::Refused)), Some(Wait::Slow(_))) => State::Refused,
            _ => State::Stalled,
        };
        monitor.state(state);
        match result {
            Ok(Err(Failure::Lost(reason))) => monitor.failed(start, reason),
            // A session that ended without an error (it cannot today) or panicked lost the stream all the same.
            Ok(Ok(())) | Err(_) => monitor.failed(start, Reason::Dropped),
            // Refusals and rejected logins keep their own states; an unsupported stream stays stalled as before.
            Ok(Err(
                Failure::Refused
                | Failure::Auth
                | Failure::Unsupported
                | Failure::Sound
                | Failure::SoundChanged,
            )) => {}
        }
        timeline.clock.reset();
        end_interval(&mut emit);
        if let Some(Wait::Quick(time) | Wait::Slow(time)) = wait {
            tokio::time::sleep(time).await;
        }
    }
}
fn end_interval(emit: &mut impl FnMut(Event)) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| emit(Event::Boundary))).is_err() {
        eprintln!("stream boundary consumer panicked");
    }
}
/// The clock pictures are stamped with, in Unix microseconds: the system clock. Anything that judges how old a picture
/// is (whether a stream still records) uses this, not the server's clock that tests may shift.
pub fn wall_clock_us() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as i64
}
fn system_arrival(arrival: Instant) -> i64 {
    wall_clock_us() - arrival.elapsed().as_micros() as i64
}
#[allow(clippy::too_many_arguments)]
async fn session(
    endpoint: &Endpoint,
    monitor: &Monitor,
    t: &mut Timeline,
    emit: &mut (impl FnMut(Event) + Send),
    mut receive_time: impl FnMut(Instant) -> i64 + Send,
    auth: &CameraAuth,
    kind: sw_media::StreamKind,
    listening: &mut Listening,
) -> Result<(), Failure> {
    listening.asked = false;
    listening.first = None;
    let mut wanted = *listening.wanted.borrow_and_update();
    if !wanted {
        listening.attempts.changed();
    }
    let permit = auth.enter(kind, monitor, endpoint.login.is_some()).await;
    let handshake = async {
        let creds = endpoint
            .login
            .clone()
            .map(|(username, password)| Credentials { username, password });
        let mut rtsp = timeout(
            DEADLINE,
            Session::describe(
                endpoint.url.clone(),
                SessionOptions::default()
                    .user_agent("rtsp-client".into())
                    .session_group(auth.sessions.clone())
                    .creds(creds),
            ),
        )
        .await
        .map_err(|_| TIMED_OUT)??;
        let id = rtsp
            .streams()
            .iter()
            .position(|s| {
                s.media() == "video"
                    && matches!(s.encoding_name(), "h264" | "h265")
                    && s.clock_rate_hz() == 90000
            })
            .ok_or(Failure::Unsupported)?;
        let codec = if rtsp.streams()[id].encoding_name() == "h265" {
            Codec::H265
        } else {
            Codec::H264
        };
        timeout(
            DEADLINE,
            rtsp.setup(
                id,
                SetupOptions::default()
                    .transport(Transport::Tcp(Default::default()))
                    .frame_format(FrameFormat::MP4),
            ),
        )
        .await
        .map_err(|_| TIMED_OUT)??;
        monitor.metadata(metadata::offered(rtsp.streams()).is_some());
        let offer = sound::Offer::read(rtsp.streams());
        let mut play = PlayOptions::default().initial_seq(InitialSequenceNumberPolicy::Ignore);
        let taken = offer
            .playable
            .filter(|_| wanted && !listening.attempts.given_up());
        let session = if let Some(sound) = taken {
            // From here on a failure may be the sound's, so the pictures are asked for alone next.
            listening.asked = true;
            timeout(
                DEADLINE,
                rtsp.setup(
                    sound,
                    SetupOptions::default().transport(Transport::Tcp(Default::default())),
                ),
            )
            .await
            .map_err(|_| Failure::Sound)?
            .map_err(|_| Failure::Sound)?;
            // Some servers don't say where each stream's clock starts. Two streams are refused for that unless it is
            // allowed; the reports and the arrivals place the sound without it.
            play = play.initial_timestamp(InitialTimestampPolicy::Permissive);
            timeout(DEADLINE, rtsp.play(play))
                .await
                .map_err(|_| Failure::Sound)?
                .map_err(|_| Failure::Sound)?
        } else {
            timeout(DEADLINE, rtsp.play(play))
                .await
                .map_err(|_| TIMED_OUT)??
        };
        Ok::<_, Failure>((session.demuxed()?, id, codec, offer, taken))
    }
    .await;
    match &handshake {
        Err(Failure::Auth) => auth.failed(kind),
        other => auth.completed(other.is_ok()),
    }
    drop(permit);
    let (mut video, id, codec, mut offer, taken) = handshake?;
    offer.health.state = offer.state(wanted, listening.attempts.given_up());
    monitor.sound(offer.health.clone());
    let mut hearing = taken.and_then(|stream| Hearing::new(&video, stream));
    let mut config = None;
    let mut prev = None;
    // The last picture's tick and time, to place the camera's own clock by.
    let mut placed: Option<(i64, i64)> = None;
    monitor.set_camera_clock(None);
    let mut nominal = 4500;
    let mut ties = 0;
    let startup = Duration::from_secs(150);
    let mut deadline = tokio::time::Instant::now() + startup;
    let mut first_key_limit = Some(tokio::time::Instant::now() + t.key_wait);
    let mut received = false;
    let mut packets = None;
    let playing = tokio::time::Instant::now();
    // Asked for its sound, a camera has to show soon that its pictures come all the same.
    let with_sound = hearing
        .as_ref()
        .map(|_| playing + listening.attempts.patience());
    loop {
        let expires = media_deadline(deadline, first_key_limit)?;
        let trial = with_sound.filter(|limit| !received && *limit < expires);
        let item = tokio::select! {
            biased;
            Ok(()) = listening.wanted.changed() => {
                wanted = *listening.wanted.borrow_and_update();
                listening.attempts.changed();
                if offer.playable.is_some() && wanted != listening.asked {
                    return Err(Failure::SoundChanged);
                }
                // The camera has no sound to take or leave: nothing to connect again for.
                offer.health.state = offer.state(wanted, false);
                monitor.sound(offer.health.clone());
                continue;
            }
            item = timeout_at(trial.unwrap_or(expires), video.next()) => {
                item.map_err(|_| if trial.is_some() { Failure::Sound } else { TIMED_OUT })?
            }
        };
        let item = match (item, hearing.as_mut()) {
            (Some(Ok(item)), _) => item,
            // A broken piece of sound. What is worse than one piece ends the stream next.
            (Some(Err(e)), Some(h)) if h.broke(&e) => {
                if h.broken.get() == BROKEN_SOUND {
                    listening.bus.end();
                    offer.health.state = SoundState::Refused;
                    monitor.sound(offer.health.clone());
                }
                continue;
            }
            (None, Some(h)) if h.broken.get() > 0 => return Err(Failure::Sound),
            (item, _) => item.ok_or(Failure::Lost(Reason::Dropped))??,
        };
        if let CodecItem::Rtcp(p) = &item
            && p.stream_id() == id
            && let Some((at, ntp)) = report(p)
            && let Some(offset) = placed.and_then(|last| metadata::offset(ntp, at, last))
        {
            monitor.set_camera_clock(Some(offset));
        }
        if let Some(h) = hearing.as_mut() {
            match &item {
                CodecItem::AudioFrame(f) => {
                    listening.sequence += u64::from(f.loss()) + 1;
                    let arrival = receive_time(f.ctx().received());
                    listening
                        .bus
                        .publish(h.block(f, arrival, listening.sequence));
                    if offer.health.state != SoundState::Ok {
                        offer.health.state = SoundState::Ok;
                        monitor.sound(offer.health.clone());
                    }
                    continue;
                }
                CodecItem::Rtcp(p) => h.report(p, id),
                _ => {}
            }
        }
        let f = match item {
            CodecItem::VideoFrame(f) => f,
            CodecItem::Rtcp(p) if !received && p.stream_id() == id => {
                if p.rtp_timestamp().is_some()
                    && let Some(bytes) = p.raw().get(20..24)
                    && let Ok(bytes) = bytes.try_into()
                    && let count = u32::from_be_bytes(bytes)
                    && packets.replace(count) != Some(count)
                {
                    deadline = tokio::time::Instant::now() + startup;
                }
                continue;
            }
            _ => continue,
        };
        received = true;
        listening.first.get_or_insert_with(|| playing.elapsed());
        deadline = tokio::time::Instant::now() + DEADLINE;
        let key = f.is_random_access_point();
        let tick = f.timestamp().timestamp();
        let delta = prev.map(|p: i64| tick - p);
        ties = if delta == Some(0) { ties + 1 } else { 0 };
        if f.loss() > 0
            || delta.is_some_and(|d| !(0..=450000).contains(&d))
            || ties > 8
            || (f.has_new_parameters() && config.is_some())
        {
            emit(if f.has_new_parameters() && config.is_some() {
                Event::Boundary
            } else {
                Event::Discontinuity
            });
            if config.take().is_some() {
                first_key_limit = Some(tokio::time::Instant::now() + t.key_wait);
                monitor.waiting_key();
            }
            prev = None;
            placed = None;
            t.clock.reset();
            ties = 0;
            if f.loss() > 0 {
                continue;
            }
        }
        if config.is_none() {
            if !key {
                continue;
            }
            let Some(ParametersRef::Video(p)) = video.streams()[id].parameters() else {
                continue;
            };
            let (w, h) = p.pixel_dimensions();
            config = Some(Arc::new(Parameters {
                codec,
                sample_entry: p
                    .mp4_sample_entry()
                    .build()
                    .map_err(|_| Failure::Unsupported)?
                    .into(),
                width: w.try_into().map_err(|_| Failure::Unsupported)?,
                height: h.try_into().map_err(|_| Failure::Unsupported)?,
            }));
            if let Some((n, d)) = p.frame_rate().filter(|(_, d)| *d > 0) {
                nominal = (u64::from(n) * 90000 / u64::from(d)).clamp(1, 90000) as u32;
            }
        } else if prev.is_some()
            && let Some(d) = delta.filter(|d| *d > 0)
        {
            nominal = d as u32;
        }
        let arrival = f.start_ctx().received();
        let utc = receive_time(arrival);
        first_key_limit = None;
        t.pictures.get_or_insert((arrival, arrival)).1 = arrival;
        t.seq += 1;
        monitor.observe(arrival, f.data().len(), key);
        let wall_us = t.clock.map(tick, utc);
        placed = Some((tick, wall_us));
        if let Some(h) = hearing.as_mut() {
            h.clock.picture(tick, wall_us);
        }
        emit(Event::Picture(AccessUnit {
            wall_us,
            arrival_us: utc,
            camera_tick: tick,
            key,
            sequence: t.seq,
            parameters: config.clone().ok_or(Failure::Unsupported)?,
            nominal_ticks: nominal,
            data: f.into_data().into(),
        }));
        prev = Some(tick);
    }
}

/// A sender report's place on its stream's clock, and the time the camera gives it.
fn report(packet: &retina::rtcp::ReceivedCompoundPacket) -> Option<(i64, u64)> {
    let at = packet.rtp_timestamp()?.timestamp();
    let report = packet
        .pkts()
        .find_map(|p| p.as_sender_report().ok().flatten())?;
    Some((at, report.ntp_timestamp().0))
}

/// The sound of a session that took it.
struct Hearing {
    stream: usize,
    /// How the client library names the sound's stream in its errors.
    name: Option<String>,
    format: Arc<SoundFormat>,
    clock: sound::SoundClock,
    /// Broken pieces since the last good one.
    broken: std::cell::Cell<u32>,
}
impl Hearing {
    fn new(session: &retina::client::Demuxed, stream: usize) -> Option<Self> {
        let s = &session.streams()[stream];
        let format = sound::format_of(s)?;
        Some(Self {
            stream,
            name: s.ctx().map(|ctx| format!("stream: {ctx}\n")),
            clock: sound::SoundClock::new(format.rate),
            format: Arc::new(format),
            broken: Default::default(),
        })
    }
    /// Whether an error is the sound's, by the stream it names. Counts it.
    fn broke(&self, error: &retina::Error) -> bool {
        let ours = self
            .name
            .as_ref()
            .is_some_and(|name| error.to_string().contains(name));
        self.broken.set(self.broken.get() + u32::from(ours));
        ours
    }
    fn report(&mut self, packet: &retina::rtcp::ReceivedCompoundPacket, video: usize) {
        let of_sound = packet.stream_id() == self.stream;
        if !of_sound && packet.stream_id() != video {
            return;
        }
        if let Some((at, ntp)) = report(packet) {
            self.clock.report(of_sound, ntp, at);
        }
    }
    fn block(
        &mut self,
        f: &retina::codec::AudioFrame,
        arrival_us: i64,
        sequence: u64,
    ) -> SoundUnit {
        self.broken.set(0);
        let ticks = f.frame_length().get();
        SoundUnit {
            wall_us: self.clock.map(f.timestamp().timestamp(), ticks, arrival_us),
            duration_us: (u64::from(ticks) * 1_000_000 / u64::from(self.format.rate)) as u32,
            data: bytes::Bytes::copy_from_slice(f.data()),
            format: self.format.clone(),
            sequence,
        }
    }
}

fn media_deadline(
    progress: tokio::time::Instant,
    first_key: Option<tokio::time::Instant>,
) -> Result<tokio::time::Instant, Failure> {
    let deadline = first_key.map_or(progress, |absolute| absolute.min(progress));
    if tokio::time::Instant::now() >= deadline {
        return Err(TIMED_OUT);
    }
    Ok(deadline)
}

#[cfg(test)]
mod reconnect_tests;
#[cfg(test)]
mod sound_tests;

#[cfg(test)]
mod fixture_tests {
    use super::*;
    use sw_media::{StreamKey, StreamKind, UnitSink};
    fn silent() -> Listening {
        let sound = SoundSwitch::new(false);
        Listening {
            wanted: sound.subscribe(),
            bus: sound.bus(),
            attempts: Default::default(),
            asked: false,
            first: None,
            sequence: 0,
        }
    }
    #[test]
    fn advancing_reports_and_predictive_pictures_cannot_extend_first_key_deadline() {
        let now = tokio::time::Instant::now();
        let progress = now + Duration::from_secs(150);
        assert!(media_deadline(progress, Some(now)).is_err());
        let limit = now + Duration::from_secs(10);
        assert_eq!(media_deadline(progress, Some(limit)).unwrap(), limit);
        assert_eq!(media_deadline(progress, None).unwrap(), progress);
    }
    #[test]
    fn boundary_consumer_panic_is_isolated() {
        end_interval(&mut |_| panic!("fixture callback"));
    }
    #[tokio::test]
    #[ignore = "run recorder.py key-deadline against the RTSP relay"]
    async fn fixture_session_key_deadline() {
        let mode = std::env::var("SW_KEY_FIXTURE_MODE").unwrap();
        let port: u16 = std::env::var("SW_KEY_FIXTURE_PORT")
            .unwrap()
            .parse()
            .unwrap();
        let path = std::env::var_os("SW_KEY_FIXTURE_READY").unwrap();
        let endpoint = Endpoint {
            url: format!("rtsp://127.0.0.1:{port}/cam01/main")
                .parse()
                .unwrap(),
            login: None,
        };
        let monitor = Monitor::default();
        let mut timeline = Timeline {
            seq: 0,
            clock: Clock::default(),
            key_wait: Duration::from_secs(6),
            pictures: None,
        };
        let auth = CameraAuth::new(AuthState::default(), |_| true);
        let mut received = 0;
        let mut last_good = None;
        let start = Instant::now();
        let mut emit = |event| {
            if let Event::Picture(_) = event {
                received += 1;
                if received == 6 {
                    std::fs::write(&path, []).unwrap();
                }
                last_good = Some(Instant::now());
            }
        };
        let result = timeout(
            Duration::from_secs(18),
            session(
                &endpoint,
                &monitor,
                &mut timeline,
                &mut emit,
                system_arrival,
                &auth,
                StreamKind::Main,
                &mut silent(),
            ),
        )
        .await
        .unwrap();
        assert!(matches!(result, Err(Failure::Lost(Reason::TimedOut))));
        if mode == "reacquire" {
            assert!(received >= 6);
            assert_eq!(monitor.status().state, State::WaitingForKeyframe);
            assert!(monitor.status().largest_key_bytes.unwrap() > 0);
        } else {
            assert_eq!(received, 0);
            assert_eq!(monitor.status().state, State::Connecting);
        }
        let elapsed = last_good.unwrap_or(start).elapsed();
        assert!(
            elapsed >= Duration::from_secs(5) && elapsed < DEADLINE,
            "{elapsed:?}"
        );
    }
    #[tokio::test]
    #[ignore = "run recorder.py clock with a loopback camera simulator"]
    async fn step_arrival_clock_during_rtsp_recording() {
        let port: u16 = std::env::var("SW_CLOCK_FIXTURE_PORT")
            .unwrap()
            .parse()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("index.db");
        let volume = sw_store::initialize(dir.path()).unwrap();
        let mut archive = sw_store::Archive::open(sw_store::Config {
            root: dir.path().into(),
            volume: Some(volume),
            index: index.clone(),
            segment_seconds: 60,
            quota_bytes: None,
            retention: Default::default(),
            removing: Default::default(),
        })
        .unwrap();
        let key = StreamKey::new("clock", StreamKind::Main).unwrap();
        let writer = archive.writer(&key, false).unwrap();
        let endpoint = Endpoint {
            url: format!("rtsp://127.0.0.1:{port}/cam01/main")
                .parse()
                .unwrap(),
            login: None,
        };
        let monitor = Monitor::default();
        let mut timeline = Timeline {
            key_wait: Duration::from_secs(300),
            clock: Clock::default(),
            seq: 0,
            pictures: None,
        };
        let mut count = 0;
        let mut stamps = vec![];
        let (ready, mut done) = tokio::sync::mpsc::channel(1);
        let mut consume = |event| match event {
            Event::Picture(unit) => {
                let seq = unit.sequence;
                stamps.push((seq, unit.wall_us, unit.arrival_us));
                writer.push(unit).unwrap();
                if seq == 65 {
                    let _ = ready.try_send(());
                }
            }
            Event::Boundary | Event::Discontinuity => writer.discontinuity().unwrap(),
        };
        let clock = |arrival| {
            count += 1;
            system_arrival(arrival)
                + match count {
                    21..=40 => 3_600_000_000,
                    41..=60 => -3_600_000_000,
                    _ => 0,
                }
        };
        let auth = CameraAuth::new(AuthState::default(), |_| true);
        let mut listening = silent();
        tokio::select! {
            err=session(&endpoint,&monitor,&mut timeline,&mut consume,clock,&auth,StreamKind::Main,&mut listening)=>panic!("session ended: {err:?}"),
            _=done.recv()=>{},
            _=tokio::time::sleep(Duration::from_secs(20))=>panic!("simulator timed out"),
        }
        archive.shutdown().unwrap();
        let db = rusqlite::Connection::open(index).unwrap();
        let frames = db
            .prepare("SELECT wall,tick FROM frames ORDER BY off")
            .unwrap()
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert!(frames.len() >= 65);
        let mut forward = false;
        let mut backward = false;
        for pair in frames.windows(2) {
            let step = (pair[1].1 - pair[0].1) * 1_000_000 / 90_000;
            let delta = pair[1].0 - pair[0].0;
            // Later by at most 0.2% of a step, earlier by at most 2% (clock.rs): the simulator sends no bursts, and the
            // stepped clock is slewed, so no step is cut short.
            assert!(delta >= 0 && delta - step <= step / 500 + 1 && step - delta <= step / 50 + 1);
            forward |= delta - step >= step / 500 && step > 500;
            backward |= step - delta >= step / 50 && step > 500;
        }
        assert!(forward && backward);
        // Arrival keeps the stepped host clock exactly; only the timeline is slewed.
        let lead = |seq: u64| {
            stamps
                .iter()
                .find(|s| s.0 == seq)
                .map(|s| s.2 - s.1)
                .unwrap()
        };
        assert!(lead(10).abs() < 1_000_000, "{}", lead(10));
        assert!(lead(30) > 3_590_000_000, "{}", lead(30));
        assert!(lead(50) < -3_590_000_000, "{}", lead(50));
    }
}

#[cfg(test)]
mod reason_tests {
    use super::*;

    /// A connection to a loopback port nothing listens on is refused, in retina's words as this system gives them.
    #[tokio::test]
    async fn a_closed_port_is_refused() {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let url = format!("rtsp://127.0.0.1:{port}/cam01/main")
            .parse()
            .unwrap();
        let error = Session::describe(url, SessionOptions::default())
            .await
            .err()
            .unwrap();
        assert!(matches!(
            Failure::from(error),
            Failure::Lost(Reason::Refused)
        ));
    }

    #[test]
    fn retina_messages_name_their_reasons() {
        for (message, reason) in [
            (
                "Unable to connect to RTSP server: Connection refused (os error 61)",
                Reason::Refused,
            ),
            (
                "Unable to connect to RTSP server: No route to host (os error 65)",
                Reason::Unreachable,
            ),
            (
                "Unable to connect to RTSP server: failed to lookup address information",
                Reason::Unreachable,
            ),
            (
                "Unable to connect to RTSP server: Operation timed out (os error 60)",
                Reason::TimedOut,
            ),
            ("Timeout", Reason::TimedOut),
            (
                "Error reading from RTSP peer: Connection reset by peer",
                Reason::Dropped,
            ),
        ] {
            assert_eq!(lost_reason(message), reason, "{message}");
        }
    }
}
