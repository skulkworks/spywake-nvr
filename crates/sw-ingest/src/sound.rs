//! The sound beside a stream's pictures: whether it is asked for, what became of it, its place on the pictures' clock and
//! its own small bus. Nothing here is on the pictures' way: sound never enters the packet bus, the recorder or a file.
use bytes::Bytes;
use serde::Serialize;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{broadcast, watch};

/// The kinds of sound taken from a camera, passed on as they come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoundCodec {
    /// AAC-LC access units without framing.
    Aac,
    /// G.711 µ-law.
    Ulaw,
    /// G.711 A-law.
    Alaw,
    /// Opus packets.
    Opus,
}
impl SoundCodec {
    pub(crate) fn of(encoding: &str) -> Option<Self> {
        Some(match encoding {
            "mpeg4-generic" => Self::Aac,
            "pcmu" => Self::Ulaw,
            "pcma" => Self::Alaw,
            "opus" => Self::Opus,
            _ => return None,
        })
    }
}
/// What a decoder needs to know, shared by the blocks it is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoundFormat {
    /// Codec.
    pub codec: SoundCodec,
    /// Samples a second.
    pub rate: u32,
    /// Channels, 1 or 2.
    pub channels: u8,
    /// AAC's AudioSpecificConfig, otherwise empty.
    pub config: Bytes,
}
/// One block of sound. Cloning shares its bytes.
#[derive(Clone, Debug)]
pub struct SoundUnit {
    /// The bytes the camera sent.
    pub data: Bytes,
    /// Its format.
    pub format: Arc<SoundFormat>,
    /// When its first sample was heard, on the clock of the stream's pictures.
    pub wall_us: i64,
    /// How long it lasts.
    pub duration_us: u32,
    /// Monotonic per stream, across reconnects. Packets lost on the way leave a gap in it.
    pub sequence: u64,
}
/// What a listener receives.
#[derive(Clone, Debug)]
pub enum SoundItem {
    /// The next block.
    Block(SoundUnit),
    /// No sound from here on, until the next block.
    End,
    /// The listener fell behind and missed some.
    Lagged,
}

/// One stream's sound for whoever listens now. It keeps nothing: a listener hears from the next block on.
#[derive(Clone)]
pub struct SoundBus {
    tx: broadcast::Sender<SoundItem>,
    flowing: Arc<AtomicBool>,
}
impl Default for SoundBus {
    fn default() -> Self {
        Self {
            tx: broadcast::channel(128).0,
            flowing: Arc::default(),
        }
    }
}
/// One listener's place on a [`SoundBus`].
pub struct SoundSubscription {
    rx: broadcast::Receiver<SoundItem>,
}
impl SoundSubscription {
    /// The next item. None once the stream's bus is gone.
    pub async fn next(&mut self) -> Option<SoundItem> {
        match self.rx.recv().await {
            Ok(item) => Some(item),
            Err(broadcast::error::RecvError::Lagged(_)) => Some(SoundItem::Lagged),
            Err(broadcast::error::RecvError::Closed) => None,
        }
    }
}
impl SoundBus {
    /// Listen from the next block on.
    pub fn subscribe(&self) -> SoundSubscription {
        SoundSubscription {
            rx: self.tx.subscribe(),
        }
    }
    /// Whether the camera is sending sound now.
    pub fn flowing(&self) -> bool {
        self.flowing.load(Ordering::Relaxed)
    }
    /// Pass a block to the listeners.
    pub fn publish(&self, unit: SoundUnit) {
        self.flowing.store(true, Ordering::Relaxed);
        let _ = self.tx.send(SoundItem::Block(unit));
    }
    /// Tell the listeners there is no more for now.
    pub fn end(&self) {
        if self.flowing.swap(false, Ordering::Relaxed) {
            let _ = self.tx.send(SoundItem::End);
        }
    }
}

/// Whether a stream's sound is wanted, changed while its supervisor runs, and where the sound goes.
#[derive(Clone)]
pub struct SoundSwitch {
    wanted: watch::Sender<bool>,
    bus: SoundBus,
}
impl SoundSwitch {
    /// A stream whose sound is wanted or not.
    pub fn new(wanted: bool) -> Self {
        Self {
            wanted: watch::channel(wanted).0,
            bus: SoundBus::default(),
        }
    }
    /// Want the sound, or no longer. The same answer again changes nothing; another one connects to the camera anew,
    /// where the camera has sound to take or leave.
    pub fn set(&self, wanted: bool) {
        self.wanted
            .send_if_modified(|now| std::mem::replace(now, wanted) != wanted);
        if !wanted {
            self.bus.end();
        }
    }
    pub(crate) fn subscribe(&self) -> watch::Receiver<bool> {
        self.wanted.subscribe()
    }
    /// The stream's sound.
    pub fn bus(&self) -> SoundBus {
        self.bus.clone()
    }
}

/// What became of a stream's sound.
#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SoundState {
    /// Not known: the camera hasn't been reached.
    #[default]
    Unknown,
    /// Not wanted, so it isn't taken.
    Off,
    /// Wanted, and the camera offers none.
    None,
    /// Wanted, in a format that isn't taken.
    Unsupported,
    /// Wanted, but the camera refused it or its video broke with it. The stream goes on without.
    Refused,
    /// Taken, with nothing received yet.
    Waiting,
    /// Arriving.
    Ok,
}
impl SoundState {
    /// The name the API gives this state (`StreamSound.state`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Off => "off",
            Self::None => "none",
            Self::Unsupported => "unsupported",
            Self::Refused => "refused",
            Self::Waiting => "waiting",
            Self::Ok => "ok",
        }
    }
}
/// A stream's sound as its health tells it.
#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct SoundHealth {
    /// What became of it.
    pub state: SoundState,
    /// The format the camera offers, by the name people know it: read from its description of the stream, which is
    /// asked for with sound off too.
    pub offered: Option<String>,
    /// Samples a second, when known.
    pub rate: Option<u32>,
    /// Channels, when known.
    pub channels: Option<u8>,
}

/// The sound a camera's description offers.
pub(crate) struct Offer {
    /// The stream to take, when its format is one we take.
    pub playable: Option<usize>,
    pub health: SoundHealth,
}
impl Offer {
    /// The first sound that can be taken, or else the first there is. A later one may be the way to talk back.
    pub fn read(streams: &[retina::client::Stream]) -> Self {
        let mut offer = Self {
            playable: None,
            health: SoundHealth::default(),
        };
        for (i, s) in streams.iter().enumerate() {
            if s.media() != "audio" {
                continue;
            }
            let playable = format_of(s).is_some();
            if playable || offer.health.offered.is_none() {
                offer.health.offered = Some(label(s));
                offer.health.rate = Some(s.clock_rate_hz());
                offer.health.channels = s.channels().and_then(|n| u8::try_from(n.get()).ok());
            }
            if playable {
                offer.playable = Some(i);
                break;
            }
        }
        offer
    }
    /// What there is to say while the sound isn't being taken.
    pub fn state(&self, wanted: bool, given_up: bool) -> SoundState {
        match (wanted, self.playable) {
            (false, _) => SoundState::Off,
            (true, Some(_)) if given_up => SoundState::Refused,
            (true, Some(_)) => SoundState::Waiting,
            (true, None) if self.health.offered.is_some() => SoundState::Unsupported,
            (true, None) => SoundState::None,
        }
    }
}
/// The name people know a format by.
fn label(s: &retina::client::Stream) -> String {
    match s.encoding_name() {
        "mpeg4-generic" | "mp4a-latm" if format_of(s).is_none() => "another kind of AAC".into(),
        "mpeg4-generic" => "AAC".into(),
        "pcmu" | "pcma" => "G.711".into(),
        "opus" => "Opus".into(),
        other if other.starts_with("g726") || other.starts_with("aal2-g726") => "G.726".into(),
        "g722" => "G.722".into(),
        "g723" => "G.723.1".into(),
        "g729" => "G.729".into(),
        other => other.chars().take(24).collect::<String>().to_uppercase(),
    }
}
/// The format of a stream we can take: AAC only in its common kind (LC), one or two channels.
pub(crate) fn format_of(s: &retina::client::Stream) -> Option<SoundFormat> {
    let codec = SoundCodec::of(s.encoding_name())?;
    let Some(retina::codec::ParametersRef::Audio(p)) = s.parameters() else {
        return None;
    };
    let channels = u8::try_from(p.channels().get()).ok()?;
    let config = match codec {
        SoundCodec::Aac => Bytes::copy_from_slice(p.extra_data()),
        _ => Bytes::new(),
    };
    // The first five bits of the configuration are the kind of AAC, 2 for LC.
    let common = codec != SoundCodec::Aac || config.first().is_some_and(|b| b >> 3 == 2);
    (common && (1..=2).contains(&channels) && (8_000..=96_000).contains(&p.clock_rate())).then_some(
        SoundFormat {
            codec,
            rate: p.clock_rate(),
            channels,
            config,
        },
    )
}

/// A connection with sound that breaks sooner than this is held against the sound at once.
const SHORT: Duration = Duration::from_secs(3600);
/// One that lasted this long shows that the sound works, however it ended.
const TRUSTED: Duration = Duration::from_secs(24 * 3600);
/// How many between the two may break in a row.
const BREAKS_ALLOWED: u32 = 3;
/// How long sound that was given up is left alone. Then it is asked for again the next time the camera has to be
/// connected to anyway: a connection that works is never ended for it.
const LEFT_ALONE: Duration = Duration::from_secs(24 * 3600);
/// A camera that gives nothing without the sound either, for this long and over more than one try, was away.
const AWAY: Duration = Duration::from_secs(30);
/// How often a break is put down to the camera's own habit before the pictures are watched alone once more.
const HABIT_TRUSTED: u32 = 10;
/// How long the first picture may take when the sound was asked for, unless the camera is known to take longer.
const FIRST_PICTURE: Duration = Duration::from_secs(10);
/// And at most.
const FIRST_PICTURE_LIMIT: Duration = Duration::from_secs(150);

/// How a session ended, as far as sound is concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ending {
    /// The sound itself was refused or broke the connection.
    Sound,
    /// The login was refused, the sound was turned on or off, or this computer slept: says nothing about the sound.
    Apart,
    /// Anything else.
    Other,
}
/// A session that ended.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Ended {
    /// Whether the camera was asked for its sound in it.
    pub asked: bool,
    /// How long its first picture took. None when none came.
    pub first: Option<Duration>,
    /// How long it sent pictures. None when none came.
    pub streamed: Option<Duration>,
    pub how: Ending,
}
/// Sound that isn't asked for any more.
#[derive(Clone, Copy, Debug)]
struct GivenUp {
    at: Instant,
    /// How long the pictures lasted with it, and how long the first was waited for if there was none.
    lasted: Duration,
    waited: Option<Duration>,
    /// How often the camera was tried without it before a picture came. None since one has.
    failed: Option<u32>,
}
/// Whether to ask a camera for its sound. The picture comes first: sound that costs a connection is given up at once, and
/// the camera isn't asked again for a day, unless the pictures alone turn out to do no better.
#[derive(Default)]
pub(crate) struct Attempts {
    given_up: Option<GivenUp>,
    /// Connections with sound in a row that broke after more than a short while.
    breaks: u32,
    /// How long this camera's connections last without the sound too, and how often that has excused a break.
    habit: Option<(Duration, u32)>,
    /// How long its first picture took without the sound, where that is long.
    slow: Option<Duration>,
}
impl Attempts {
    pub fn given_up(&self) -> bool {
        self.given_up.is_some()
    }
    /// The person turned the sound on or off: a fresh start.
    pub fn changed(&mut self) {
        *self = Self::default();
    }
    /// How long to wait for the first picture beside the sound.
    pub fn patience(&self) -> Duration {
        self.slow.map_or(FIRST_PICTURE, |slow| {
            (slow * 2).clamp(FIRST_PICTURE, FIRST_PICTURE_LIMIT)
        })
    }
    /// A session ended at `now`. Returns whether to connect again at once, without the sound.
    pub fn ended(&mut self, session: Ended, now: Instant) -> bool {
        if session.how == Ending::Apart {
            return false;
        }
        if !session.asked {
            self.without(session, now);
            return false;
        }
        if !self.blames(session) {
            return false;
        }
        self.given_up = Some(GivenUp {
            at: now,
            lasted: session.streamed.unwrap_or_default(),
            waited: session.first.is_none().then(|| self.patience()),
            failed: Some(0),
        });
        (self.breaks, self.habit) = (0, None);
        true
    }
    /// Whether the end of a session with sound is held against the sound.
    fn blames(&mut self, session: Ended) -> bool {
        let Some(lasted) = session.streamed else {
            return true;
        };
        if lasted >= TRUSTED {
            self.breaks = 0;
            return false;
        }
        if session.how == Ending::Sound {
            return true;
        }
        if let Some((alone, excused)) = &mut self.habit
            && *excused < HABIT_TRUSTED
            && (*alone / 2..=*alone * 2).contains(&lasted)
        {
            *excused += 1;
            return false;
        }
        self.breaks += 1;
        lasted < SHORT || self.breaks >= BREAKS_ALLOWED
    }
    /// A session without the sound ended.
    fn without(&mut self, session: Ended, now: Instant) {
        let Some(given_up) = &mut self.given_up else {
            return;
        };
        let since = now.saturating_duration_since(given_up.at);
        let mut again = since >= LEFT_ALONE;
        if let (Some(streamed), Some(first)) = (session.streamed, session.first) {
            // It takes this long for a picture without the sound too.
            if given_up.failed.is_some() && given_up.waited.is_some_and(|waited| first > waited) {
                self.slow = Some(first);
                again = true;
            }
            // Its connections end about as soon without the sound.
            if streamed <= given_up.lasted * 2 {
                self.habit = Some((streamed, 0));
                again = true;
            }
            given_up.failed = None;
        } else if let Some(failed) = &mut given_up.failed {
            *failed += 1;
            again |= *failed > 1 && since >= AWAY;
        }
        if again {
            self.given_up = None;
        }
    }
}

/// How much later than its arrival the reports may put a block. Pictures are timed by when they arrive, and a camera
/// takes longer over a picture than over sound, so sound may well arrive before the picture it belongs to.
const EARLY_US: i64 = 400_000;
/// How long before its arrival the reports may put it.
const LATE_US: i64 = 3_000_000;
/// How far the time by arrival may be off before it moves at once instead of little by little: a block that waited less
/// than any before proves the time was too late, while later ones may only have waited.
const TOO_LATE_US: i64 = 20_000;
const TOO_EARLY_US: i64 = 100_000;
/// How long the freshest block counts, in media time: between one and two of these.
const WINDOW_US: i64 = 5_000_000;

/// Puts the sound on the pictures' clock: by the camera's own reports (RTCP) once they have been possible for a second,
/// otherwise by when the blocks arrive.
pub(crate) struct SoundClock {
    rate: i64,
    /// The newest report of each stream: the camera's time (NTP, 32.32) and the stream's tick at it.
    pictures: Option<(u64, i64)>,
    sound: Option<(u64, i64)>,
    /// The newest picture's tick and server time.
    last: Option<(i64, i64)>,
    /// The reports said something that cannot be, and are not used for this connection.
    impossible: bool,
    /// Ticks of sound whose reported time was possible.
    possible: i64,
    /// Server time less media time, by arrival.
    offset: Option<i64>,
    /// The smallest offset seen in this window and in the one before, and the media time this one began.
    freshest: (i64, i64),
    window: i64,
}
impl SoundClock {
    pub fn new(rate: u32) -> Self {
        Self {
            rate: i64::from(rate).max(1),
            pictures: None,
            sound: None,
            last: None,
            impossible: false,
            possible: 0,
            offset: None,
            freshest: (i64::MAX, i64::MAX),
            window: 0,
        }
    }
    pub fn picture(&mut self, tick: i64, wall_us: i64) {
        self.last = Some((tick, wall_us));
    }
    pub fn report(&mut self, of_sound: bool, ntp: u64, tick: i64) {
        *(if of_sound {
            &mut self.sound
        } else {
            &mut self.pictures
        }) = Some((ntp, tick));
    }
    /// Server time of a block's first sample.
    pub fn map(&mut self, tick: i64, ticks: u32, arrival_us: i64) -> i64 {
        let by_arrival = self.by_arrival(tick, i64::from(ticks), arrival_us);
        let Some(reported) = self.by_report(tick).filter(|_| !self.impossible) else {
            return by_arrival;
        };
        if !(arrival_us - LATE_US..=arrival_us + EARLY_US).contains(&reported) {
            self.impossible = true;
            return by_arrival;
        }
        self.possible = self.possible.saturating_add(i64::from(ticks));
        if self.possible > self.rate {
            reported
        } else {
            by_arrival
        }
    }
    fn by_report(&self, tick: i64) -> Option<i64> {
        let ((video_ntp, video_tick), (sound_ntp, sound_tick)) = (self.pictures?, self.sound?);
        let (last_tick, last_wall) = self.last?;
        let ntp = ((i128::from(sound_ntp) - i128::from(video_ntp)) * 1_000_000) >> 32;
        let since = i128::from(tick - sound_tick) * 1_000_000 / i128::from(self.rate);
        let pictures = i128::from(last_tick - video_tick) * 1_000_000 / 90_000;
        i64::try_from(i128::from(last_wall) + ntp + since - pictures).ok()
    }
    /// A block can only be sent once it is over, so the one that waited least gives the clocks' difference. Blocks sent
    /// several to a packet arrive together, and only the last of them did not wait.
    fn by_arrival(&mut self, tick: i64, ticks: i64, arrival_us: i64) -> i64 {
        let media = |t: i64| (i128::from(t) * 1_000_000 / i128::from(self.rate)) as i64;
        let (start, length) = (media(tick), media(ticks));
        let seen = arrival_us - (start + length);
        if self.offset.is_none() {
            self.window = start;
        }
        if !(0..WINDOW_US).contains(&(start - self.window)) {
            self.freshest = (i64::MAX, self.freshest.0);
            self.window = start;
        }
        self.freshest.0 = self.freshest.0.min(seen);
        let target = self.freshest.0.min(self.freshest.1);
        let offset = match self.offset {
            Some(now) if (-TOO_LATE_US..=TOO_EARLY_US).contains(&(target - now)) => {
                now + (target - now).clamp(-(length / 100), length / 100)
            }
            _ => target,
        };
        self.offset = Some(offset);
        start + offset
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NTP: u64 = 3_976_000_000 << 32;
    fn ntp(us: i64) -> u64 {
        (i128::from(NTP) + (i128::from(us) << 32).div_euclid(1_000_000)) as u64
    }
    /// A camera whose picture takes `picture_us` to arrive and whose sound takes `sound_us` after a block is over, with
    /// reports that put the sound `wrong_us` too late. Returns how far the last block's time is from its picture's.
    fn camera(picture_us: i64, sound_us: i64, wrong_us: Option<i64>) -> i64 {
        const START: i64 = 1_798_000_000_000_000;
        let mut clock = SoundClock::new(16_000);
        let mut off = 0;
        for n in 0..200_i64 {
            let taken = n * 64_000;
            // The picture taken as the block starts, on the pictures' own clock: its arrival.
            clock.picture(500 + taken * 9 / 100, START + taken + picture_us);
            if let Some(wrong) = wrong_us
                && n % 40 == 0
            {
                clock.report(false, ntp(taken), 500 + taken * 9 / 100);
                clock.report(true, ntp(taken + wrong), 7_000 + taken * 16 / 1000);
            }
            let wall = clock.map(7_000 + n * 1024, 1024, START + taken + 64_000 + sound_us);
            off = wall - (START + taken + picture_us);
        }
        off
    }

    #[test]
    fn the_cameras_reports_put_sound_on_its_picture_however_long_each_takes() {
        for (picture, sound) in [(20_000, 5_000), (300_000, 10_000), (15_000, 400_000)] {
            let off = camera(picture, sound, Some(0));
            assert!(off.abs() < 100, "{picture} {sound}: {off} µs");
        }
    }

    #[test]
    fn a_report_that_says_a_block_came_before_it_was_heard_is_not_believed() {
        // As a test server's reports did, by 0.6 s: by arrival it is as far off as the two ways differ.
        assert_eq!(camera(20_000, 5_000, Some(600_000)), -15_000);
        // Clocks that have nothing to do with each other.
        assert_eq!(camera(20_000, 5_000, Some(-60_000_000)), -15_000);
    }

    #[test]
    fn without_reports_sound_goes_by_when_it_arrives() {
        assert_eq!(camera(20_000, 5_000, None), -15_000);
    }

    #[test]
    fn blocks_sent_ten_to_a_packet_go_by_the_last_of_them() {
        let mut clock = SoundClock::new(16_000);
        for n in 0..300_i64 {
            let arrival = (n / 10 + 1) * 640_000;
            let wall = clock.map(n * 1024, 1024, arrival);
            if n >= 10 {
                assert!(
                    (0..=TOO_LATE_US).contains(&(wall - n * 64_000)),
                    "{n}: {wall}"
                );
            }
            if n >= 100 {
                assert_eq!(wall, n * 64_000);
            }
        }
    }

    #[test]
    fn a_clock_that_runs_off_is_followed_without_a_jump() {
        // 0.3% fast and slow for five minutes.
        for ppm in [3_000, -3_000] {
            let mut clock = SoundClock::new(8_000);
            let mut last = None;
            for n in 0..(300 * 50_i64) {
                let heard = n * 20_000 * (1_000_000 - ppm) / 1_000_000;
                let wall = clock.map(n * 160, 160, heard + 20_000);
                if let Some(last) = last {
                    let step: i64 = wall - last;
                    assert!((step - 20_000).abs() <= 200, "{ppm}: a step of {step} µs");
                }
                last = Some(wall);
                assert!((wall - heard).abs() < 40_000, "{ppm}: {} µs", wall - heard);
            }
        }
    }

    const SECOND: Duration = Duration::from_secs(1);
    const MINUTE: Duration = Duration::from_secs(60);
    const HOUR: Duration = Duration::from_secs(3600);

    /// A camera over time: how often it was asked for its sound, and how often it had to be connected to.
    struct Days {
        attempts: Attempts,
        now: Instant,
        asked: u32,
        connected: u32,
    }
    impl Days {
        fn new() -> Self {
            Self {
                attempts: Attempts::default(),
                now: Instant::now(),
                asked: 0,
                connected: 0,
            }
        }
        /// Lets connections come and go for `time`. Each lasts as long as `lasts` says, with the sound and without:
        /// none for one that never sends a picture. A second passes between two.
        fn pass(&mut self, time: Duration, lasts: impl Fn(bool) -> Option<Duration>) -> &mut Self {
            let until = self.now + time;
            while self.now < until {
                let asked = !self.attempts.given_up();
                self.asked += u32::from(asked);
                self.connected += 1;
                let streamed = lasts(asked);
                self.now += streamed.unwrap_or(self.attempts.patience()) + SECOND;
                let session = Ended {
                    asked,
                    first: streamed.map(|_| SECOND),
                    streamed,
                    how: Ending::Other,
                };
                self.attempts.ended(session, self.now);
            }
            self
        }
    }

    #[test]
    fn sound_a_camera_cannot_give_costs_one_connection_a_day_at_most() {
        // No picture with it, or a break after a while: once, and the pictures then go on for days.
        for with in [None, Some(5 * SECOND), Some(7 * MINUTE), Some(50 * MINUTE)] {
            let mut days = Days::new();
            days.pass(
                HOUR * 72,
                |sound| if sound { with } else { Some(HOUR * 80) },
            );
            assert_eq!((days.asked, days.connected), (1, 2), "{with:?}");
        }
        // A break after hours is no proof. Three in a row are.
        let mut days = Days::new();
        days.pass(HOUR * 200, |sound| {
            Some(if sound { HOUR * 3 } else { HOUR * 300 })
        });
        assert_eq!((days.asked, days.connected), (3, 4));
    }

    #[test]
    fn a_bridge_that_restarts_all_the_time_is_asked_for_refused_sound_once_a_day() {
        let mut days = Days::new();
        days.pass(HOUR * 72, |sound| (!sound).then_some(10 * MINUTE));
        assert_eq!(days.asked, 3);
    }

    #[test]
    fn a_camera_whose_connections_end_anyway_keeps_its_sound() {
        // The restarts are the bridge's own, and once that is known the sound goes on through them.
        let mut days = Days::new();
        days.pass(HOUR * 24, |_| Some(10 * MINUTE));
        assert!(
            days.asked * 10 >= days.connected * 9,
            "{} of {}",
            days.asked,
            days.connected
        );
        // A good camera that breaks now and then is never without.
        let mut days = Days::new();
        days.pass(HOUR * 500, |_| Some(HOUR * 30));
        assert_eq!(days.asked, days.connected);
    }

    #[test]
    fn a_camera_that_was_away_or_is_slow_is_asked_again() {
        // Gone with the sound and without it: when it is back it is asked for both.
        let mut days = Days::new();
        days.pass(MINUTE * 10, |_| Some(MINUTE * 20))
            .pass(MINUTE * 5, |_| None);
        let (asked, _) = (days.asked, days.pass(SECOND, |_| Some(HOUR * 30)));
        assert!(asked > 1);
        // It takes 40 s for a picture either way: then it gets the time.
        let (mut slow, now) = (Attempts::default(), Instant::now());
        let session = |asked, first: Option<u32>| Ended {
            asked,
            first: first.map(|s| SECOND * s),
            streamed: first.map(|_| HOUR),
            how: Ending::Other,
        };
        assert_eq!(slow.patience(), SECOND * 10);
        assert!(slow.ended(session(true, None), now));
        assert!(slow.given_up());
        assert!(!slow.ended(session(false, Some(40)), now + HOUR));
        assert!(!slow.given_up());
        assert_eq!(slow.patience(), SECOND * 80);
    }

    #[test]
    fn what_says_nothing_about_the_sound_changes_nothing_and_its_switch_starts_afresh() {
        let (mut a, now) = (Attempts::default(), Instant::now());
        let ended = |how| Ended {
            asked: true,
            first: None,
            streamed: None,
            how,
        };
        assert!(!a.ended(ended(Ending::Apart), now));
        assert!(!a.given_up());
        assert!(a.ended(ended(Ending::Sound), now));
        assert!(a.given_up());
        a.changed();
        assert!(!a.given_up());
    }

    #[tokio::test]
    async fn listeners_hear_an_end_once() {
        let switch = SoundSwitch::new(true);
        let mut sub = switch.bus().subscribe();
        switch.bus().end();
        let unit = SoundUnit {
            data: Bytes::from_static(b"x"),
            format: Arc::new(SoundFormat {
                codec: SoundCodec::Ulaw,
                rate: 8000,
                channels: 1,
                config: Bytes::new(),
            }),
            wall_us: 1,
            duration_us: 20_000,
            sequence: 1,
        };
        switch.bus().publish(unit);
        assert!(switch.bus().flowing());
        switch.set(false);
        switch.set(false);
        assert!(!switch.bus().flowing());
        assert!(matches!(sub.next().await, Some(SoundItem::Block(_))));
        assert!(matches!(sub.next().await, Some(SoundItem::End)));
        drop(switch);
        assert!(sub.next().await.is_none());
    }
}
