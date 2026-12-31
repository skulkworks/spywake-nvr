//! A camera's ONVIF metadata stream, where it says itself what it sees, over a connection of its own.
//!
//! **Why not beside the pictures.** The recording takes its pictures from a connection that asks for nothing else but
//! sound. A camera that breaks the RTSP connection over its metadata (closing it, or sending what no packet can be) would
//! break the pictures with it. Some cameras also offer metadata at another address than the one that is recorded. So
//! metadata has a connection of its own, made only while the pictures arrive and given up the moment they don't; whatever
//! goes wrong here ends here.
//!
//! **Nothing is asked of a camera whose metadata nobody wants**: no connection, no login, no turn at its login gate. What
//! it offers is then known only as far as the recording's own connections were told.
//!
//! **A login is never put at risk either.** The camera has just taken the same login for its pictures. One it refuses here
//! isn't counted against the account, nor is one that was given up in the middle ([`CameraAuth`]'s `aside`), and it isn't
//! tried again until it is asked for anew. A stream of the recording that wants the camera's turn gets it at once.
//!
//! **Silence says nothing.** Cameras send no message while nothing happens, for many minutes, so a connection that stands
//! is good; the client library's keep-alives find one that doesn't.
//!
//! A message comes from outside: its size and how many are taken a second are bounded, and none is looked into or logged.
use crate::auth::Aside;
use crate::{CameraAuth, Endpoint, Monitor, wall_clock_us};
use bytes::Bytes;
use futures_util::StreamExt;
use retina::client::{
    Credentials, Described, InitialSequenceNumberPolicy, PacketItem, PlayOptions, Session,
    SessionOptions, SetupOptions, Transport,
};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::{sync::watch, time::timeout};

/// The longest message taken, in bytes; the rest of a longer one is passed over.
pub const MAX_MESSAGE_BYTES: usize = 256 * 1024;
/// The most messages passed on in a second. A camera sends one for each picture at most.
const MAX_MESSAGES_PER_S: u32 = 60;
/// For the whole handshake.
const HANDSHAKE: Duration = Duration::from_secs(5);
/// How often it is looked whether the pictures arrive, and what the camera said on their connections.
const LOOK: Duration = Duration::from_millis(500);
/// How long the recording's streams that are still connecting are waited for before another address is tried.
const OTHERS: Duration = Duration::from_secs(5);
/// A camera that offered none is asked again this often while its metadata is wanted: it may have been turned on.
const ASK_AGAIN: Duration = Duration::from_secs(300);
/// The wait after a connection that broke or was refused, doubled up to the longest while none lasts [`LASTED`].
const WAIT: Duration = Duration::from_secs(5);
const LONGEST_WAIT: Duration = Duration::from_secs(300);
const LASTED: Duration = Duration::from_secs(60);

/// What became of the connection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MetadataState {
    /// Nobody wants it.
    #[default]
    Off,
    /// The camera's pictures don't arrive, so nothing is asked of it.
    NoPictures,
    /// Being made.
    Connecting,
    /// Made.
    Connected,
    /// None of the camera's addresses comes with metadata that can be read.
    NotOffered,
    /// The camera refused another connection.
    Refused,
    /// The camera refused the login that its pictures come with.
    LoginRefused,
    /// It broke, or couldn't be made.
    Lost,
}

/// One message of the metadata stream.
#[derive(Clone, Debug)]
pub struct Message {
    /// When its last part arrived, in Unix microseconds.
    pub arrival_us: i64,
    /// The document.
    pub data: Bytes,
}

/// What there is to tell, in order.
#[derive(Clone, Debug)]
pub enum MetadataEvent {
    /// Whether the camera offers metadata; `None` while that isn't known and nobody has wanted to know.
    Offered(Option<bool>),
    /// Another state of the connection.
    State(MetadataState),
    /// A message.
    Message(Message),
}

/// An address that may come with metadata.
pub struct Candidate {
    /// The address and its login.
    pub endpoint: Endpoint,
    /// The monitor of the stream recorded from that very address, which has seen what the camera offers there.
    pub recorded: Option<Arc<Monitor>>,
}

impl Candidate {
    /// What the camera said on the recording's connection to it.
    fn said(&self) -> Option<bool> {
        self.recorded.as_ref().and_then(|m| m.status().metadata)
    }

    /// It is recorded, and that connection hasn't been made yet.
    fn connecting(&self) -> bool {
        self.recorded.is_some() && self.said().is_none()
    }
}

/// The address a camera of a known make offers its metadata at, where that isn't the address `url` of its pictures:
/// cameras made by Dahua (and sold under many names) add it only for ONVIF's clients, whom they know by the address.
pub fn metadata_address(url: &url::Url) -> Option<url::Url> {
    let named = |key: &str| url.query_pairs().any(|(k, _)| k.eq_ignore_ascii_case(key));
    if url.path() != "/cam/realmonitor" || named("proto") {
        return None;
    }
    let mut url = url.clone();
    let unicast = named("unicast");
    let mut query = url.query_pairs_mut();
    if !unicast {
        query.append_pair("unicast", "true");
    }
    query.append_pair("proto", "Onvif");
    drop(query);
    Some(url)
}

/// Which of the streams a camera describes is metadata that can be read: plain, not packed.
pub(crate) fn offered(streams: &[retina::client::Stream]) -> Option<usize> {
    streams.iter().position(|s| {
        s.media() == "application" && s.encoding_name().eq_ignore_ascii_case("vnd.onvif.metadata")
    })
}

enum Ended {
    NotOffered,
    Refused,
    Login,
    Lost,
    NoPictures,
    /// The recording wanted the camera's turn.
    GaveWay,
}
impl From<retina::Error> for Ended {
    fn from(e: retina::Error) -> Self {
        match e.status_code() {
            Some(401 | 403) => Self::Login,
            Some(400..=599) => Self::Refused,
            _ => Self::Lost,
        }
    }
}

/// While metadata is `wanted` and pictures arrive on one of `pictures`, finds out which of `candidates` offers it and keeps
/// a connection to that one, until the caller cancels the task. Otherwise nothing is sent to the camera.
pub async fn supervise_metadata(
    candidates: &[Candidate],
    pictures: &[Arc<Monitor>],
    auth: &CameraAuth,
    mut wanted: watch::Receiver<bool>,
    mut emit: impl FnMut(MetadataEvent) + Send,
) {
    let live = || pictures.iter().any(|m| m.is_live());
    let mut wait = WAIT;
    let mut found: Option<&Candidate> = None;
    let mut told = None;
    loop {
        if !*wanted.borrow_and_update() {
            emit(MetadataEvent::State(MetadataState::Off));
            wait = WAIT;
            loop {
                let offered = found.map_or_else(|| said(candidates), |_| Some(true));
                if offered != told {
                    told = offered;
                    emit(MetadataEvent::Offered(offered));
                }
                match changed_within(&mut wanted, LOOK).await {
                    Some(false) => {}
                    Some(true) => break,
                    None => return,
                }
            }
            continue;
        }
        if !live() {
            emit(MetadataEvent::State(MetadataState::NoPictures));
            while !live() {
                match changed_within(&mut wanted, LOOK).await {
                    Some(false) => {}
                    Some(true) => break,
                    None => return,
                }
            }
            continue;
        }
        emit(MetadataEvent::State(MetadataState::Connecting));
        let connection = async {
            let candidate = match found {
                Some(candidate) => candidate,
                None => match find(candidates, auth).await {
                    Ok(candidate) => candidate,
                    Err(why) => return (why, Duration::ZERO),
                },
            };
            found = Some(candidate);
            if told != Some(true) {
                told = Some(true);
                emit(MetadataEvent::Offered(told));
            }
            session(&candidate.endpoint, &live, auth, &mut emit).await
        };
        let (ended, lasted) = tokio::select! {
            done = connection => done,
            changed = wanted.changed() => match changed {
                Ok(()) => continue,
                Err(_) => return,
            },
        };
        if lasted >= LASTED {
            wait = WAIT;
        }
        let next = (wait * 2).min(LONGEST_WAIT);
        let mut longer = || std::mem::replace(&mut wait, next);
        let (state, rest) = match ended {
            // Looked at again at once.
            Ended::NoPictures => continue,
            Ended::GaveWay => (MetadataState::Connecting, WAIT),
            Ended::NotOffered => {
                found = None;
                told = Some(false);
                emit(MetadataEvent::Offered(told));
                // A stream that couldn't be reached yet may still say otherwise.
                let all = !candidates.iter().any(Candidate::connecting);
                let rest = if all { ASK_AGAIN } else { longer() };
                (MetadataState::NotOffered, rest)
            }
            Ended::Refused => (MetadataState::Refused, longer()),
            // Not until it is asked for anew.
            Ended::Login => (MetadataState::LoginRefused, Duration::MAX),
            Ended::Lost => (MetadataState::Lost, longer()),
        };
        emit(MetadataEvent::State(state));
        if changed_within(&mut wanted, rest).await.is_none() {
            return;
        }
    }
}

/// Whether it became wanted, or wanted no more, within `time`; `None` when nobody can want it any longer.
async fn changed_within(wanted: &mut watch::Receiver<bool>, time: Duration) -> Option<bool> {
    match timeout(time, wanted.changed()).await {
        Ok(changed) => changed.ok().map(|()| true),
        Err(_) => Some(false),
    }
}

/// What the recording's own connections were told: whether any of `candidates` offers metadata, `None` while not all are
/// known. An address that isn't recorded never is.
fn said(candidates: &[Candidate]) -> Option<bool> {
    if candidates.iter().any(|c| c.said() == Some(true)) {
        return Some(true);
    }
    (candidates.iter().all(|c| c.said() == Some(false))).then_some(false)
}

/// The first of `candidates` that offers metadata. An address that is recorded isn't asked: the camera says so on that
/// connection, which is waited for a little while it is being made.
async fn find<'a>(candidates: &'a [Candidate], auth: &CameraAuth) -> Result<&'a Candidate, Ended> {
    let start = Instant::now();
    loop {
        if let Some(candidate) = candidates.iter().find(|c| c.said() == Some(true)) {
            return Ok(candidate);
        }
        if start.elapsed() >= OTHERS || !candidates.iter().any(Candidate::connecting) {
            break;
        }
        tokio::time::sleep(LOOK).await;
    }
    for candidate in candidates.iter().filter(|c| c.recorded.is_none()) {
        let described = handshake(&candidate.endpoint, auth, |rtsp| async move {
            Ok(offered(rtsp.streams()).is_some())
        });
        match described.await {
            Ok(true) => return Ok(candidate),
            // An address made up here may not be known to the camera at all.
            Ok(false) | Err(Ended::Refused) => {}
            Err(why) => return Err(why),
        }
    }
    Err(Ended::NotOffered)
}

/// Asks the camera to describe `endpoint`, then does the rest of the handshake, in the camera's turn for logging in.
async fn handshake<T, F: Future<Output = Result<T, Ended>>>(
    endpoint: &Endpoint,
    auth: &CameraAuth,
    rest: impl FnOnce(Session<Described>) -> F,
) -> Result<T, Ended> {
    let all = async {
        let creds = endpoint
            .login
            .clone()
            .map(|(username, password)| Credentials { username, password });
        let options = SessionOptions::default()
            .user_agent("rtsp-client".into())
            .session_group(auth.sessions.clone())
            .creds(creds);
        rest(Session::describe(endpoint.url.clone(), options).await?).await
    };
    let all = async { timeout(HANDSHAKE, all).await.unwrap_or(Err(Ended::Lost)) };
    if endpoint.login.is_none() {
        return all.await;
    }
    match auth.aside(all).await {
        Ok(done) => done,
        // The pictures' own retry clears it.
        Err(Aside::Suspended) => Err(Ended::Lost),
        Err(Aside::GaveWay) => Err(Ended::GaveWay),
    }
}

/// One connection, and for how long it was up.
async fn session(
    endpoint: &Endpoint,
    live: &(impl Fn() -> bool + Sync),
    auth: &CameraAuth,
    emit: &mut (impl FnMut(MetadataEvent) + Send),
) -> (Ended, Duration) {
    let connected = handshake(endpoint, auth, |mut rtsp| async move {
        // The wait for the turn may have been long.
        if !live() {
            return Err(Ended::NoPictures);
        }
        let stream = offered(rtsp.streams()).ok_or(Ended::NotOffered)?;
        let tcp = SetupOptions::default().transport(Transport::Tcp(Default::default()));
        rtsp.setup(stream, tcp).await?;
        let play = PlayOptions::default().initial_seq(InitialSequenceNumberPolicy::Ignore);
        Ok(rtsp.play(play).await?)
    });
    let mut packets = match connected.await {
        Ok(packets) => packets,
        Err(ended) => return (ended, Duration::ZERO),
    };
    emit(MetadataEvent::State(MetadataState::Connected));
    let start = Instant::now();
    let mut messages = Messages::default();
    let mut look = tokio::time::interval(LOOK);
    let ended = loop {
        let item = tokio::select! {
            item = packets.next() => item,
            _ = look.tick() => {
                if live() { continue } else { break Ended::NoPictures }
            }
        };
        match item {
            Some(Ok(PacketItem::Rtp(p))) => {
                let arrival = wall_clock_us() - p.ctx().received().elapsed().as_micros() as i64;
                let part = Part {
                    lost: p.loss() > 0,
                    ends: p.mark(),
                    stamp: p.timestamp().timestamp(),
                    data: p.payload(),
                };
                for message in messages.push(part, arrival) {
                    emit(MetadataEvent::Message(message));
                }
            }
            Some(Ok(_)) => {}
            Some(Err(_)) | None => break Ended::Lost,
        }
    };
    (ended, start.elapsed())
}

/// One RTP packet of the stream.
struct Part<'a> {
    /// Packets before it are missing.
    lost: bool,
    /// It is marked as the last of its message.
    ends: bool,
    stamp: i64,
    data: &'a [u8],
}

/// Messages from their packets. The mark ends one; a camera that sets no marks begins another with a new timestamp.
#[derive(Default)]
struct Messages {
    data: Vec<u8>,
    stamp: Option<i64>,
    arrival_us: i64,
    /// The message being received is missing a part, or is too long: passed over up to its end.
    spoilt: bool,
    /// The second that messages are counted in, and how many it had.
    second: (i64, u32),
}
impl Messages {
    fn push(&mut self, part: Part<'_>, arrival_us: i64) -> Vec<Message> {
        let mut out = Vec::new();
        if self.stamp.is_some_and(|stamp| stamp != part.stamp) {
            out.extend(self.finish());
        }
        self.stamp = Some(part.stamp);
        self.spoilt |= part.lost || self.data.len() + part.data.len() > MAX_MESSAGE_BYTES;
        if self.spoilt {
            self.data.clear();
        } else {
            self.data.extend_from_slice(part.data);
        }
        self.arrival_us = arrival_us;
        if part.ends {
            out.extend(self.finish());
        }
        out
    }
    fn finish(&mut self) -> Option<Message> {
        self.stamp = None;
        let data = std::mem::take(&mut self.data);
        if std::mem::take(&mut self.spoilt) || data.is_empty() {
            return None;
        }
        let second = self.arrival_us.div_euclid(1_000_000);
        if self.second.0 != second {
            self.second = (second, 0);
        }
        self.second.1 += 1;
        (self.second.1 <= MAX_MESSAGES_PER_S).then(|| Message {
            arrival_us: self.arrival_us,
            data: data.into(),
        })
    }
}

/// The camera's clock beside the pictures' times: what to add to the first to have the second, from a sender report of the
/// picture stream (`ntp`, for the picture at `tick`) and the last picture (its tick and its time).
pub(crate) fn offset(ntp: u64, tick: i64, last: (i64, i64)) -> Option<i64> {
    // From 1900 to 1970.
    let seconds = i64::try_from(ntp >> 32).ok()? - 2_208_988_800;
    let micros = ((ntp & 0xffff_ffff) * 1_000_000) >> 32;
    let camera_us = seconds * 1_000_000 + i64::try_from(micros).ok()?;
    let ahead = tick.checked_sub(last.0)?;
    // A report is about now: one far from the last picture belongs to another timeline.
    (ahead.abs() < 10 * 90_000).then(|| last.1 + ahead * 100 / 9 - camera_us)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(stamp: i64, ends: bool, data: &str) -> Part<'_> {
        Part {
            lost: false,
            ends,
            stamp,
            data: data.as_bytes(),
        }
    }

    fn texts(messages: Vec<Message>) -> Vec<String> {
        messages
            .into_iter()
            .map(|m| String::from_utf8(m.data.to_vec()).unwrap())
            .collect()
    }

    /// A message is put together up to its mark, or up to the next timestamp where a camera sets none.
    #[test]
    fn messages_end_with_a_mark_or_a_new_timestamp() {
        let mut m = Messages::default();
        assert!(m.push(part(1, false, "<a>"), 1).is_empty());
        assert_eq!(texts(m.push(part(1, true, "</a>"), 2)), ["<a></a>"]);
        assert!(m.push(part(2, false, "<b/>"), 3).is_empty());
        assert_eq!(texts(m.push(part(3, false, "<c/>"), 4)), ["<b/>"]);
        assert_eq!(texts(m.push(part(4, true, "<d/>"), 5)), ["<c/>", "<d/>"]);
    }

    /// A message with a lost packet or without an end costs itself alone, and no more memory than the longest one allowed.
    #[test]
    fn a_broken_or_endless_message_is_passed_over() {
        let mut m = Messages::default();
        m.push(part(1, false, "<a>"), 1);
        let lost = Part {
            lost: true,
            ..part(1, true, "</a>")
        };
        assert!(m.push(lost, 2).is_empty());
        assert_eq!(texts(m.push(part(2, true, "<b/>"), 3)), ["<b/>"]);
        let much = "x".repeat(60_000);
        for _ in 0..100 {
            assert!(m.push(part(3, false, &much), 4).is_empty());
            assert!(m.data.capacity() <= 2 * MAX_MESSAGE_BYTES);
        }
        assert!(m.push(part(3, true, "x"), 4).is_empty());
        assert_eq!(texts(m.push(part(4, true, "<c/>"), 5)), ["<c/>"]);
    }

    #[test]
    fn a_dahua_address_is_completed_for_metadata() {
        let of = |url: &str| metadata_address(&url.parse().unwrap()).map(String::from);
        let plain = "rtsp://192.0.2.7:554/cam/realmonitor?channel=1&subtype=1";
        let whole = format!("{plain}&unicast=true&proto=Onvif");
        assert_eq!(of(plain), Some(whole.clone()));
        assert_eq!(of(&format!("{plain}&unicast=true")), Some(whole.clone()));
        assert_eq!(of(&whole), None);
        assert_eq!(of("rtsp://192.0.2.7/Streaming/Channels/101"), None);
    }

    #[test]
    fn no_more_than_so_many_messages_a_second() {
        let mut m = Messages::default();
        let taken = |m: &mut Messages, second: i64| {
            (0..500)
                .filter(|n| {
                    !m.push(
                        part(second * 1_000 + n, true, "<a/>"),
                        second * 1_000_000 + n,
                    )
                    .is_empty()
                })
                .count()
        };
        assert_eq!(taken(&mut m, 1), MAX_MESSAGES_PER_S as usize);
        assert_eq!(taken(&mut m, 2), MAX_MESSAGES_PER_S as usize);
    }

    /// A report half a second after the last picture, from a camera whose clock is an hour behind.
    #[test]
    fn a_report_places_the_cameras_clock_on_the_pictures() {
        let picture_us = 1_800_000_000_000_000;
        let camera_us = picture_us + 500_000 - 3_600_000_000;
        let ntp = ((camera_us as u64 / 1_000_000 + 2_208_988_800) << 32)
            | (((camera_us as u64 % 1_000_000) << 32) / 1_000_000);
        let got = offset(ntp, 1_045_000, (1_000_000, picture_us)).unwrap();
        assert!((got - 3_600_000_000).abs() <= 1, "{got}");
        assert_eq!(offset(ntp, i64::MAX, (-5, picture_us)), None);
        assert_eq!(offset(ntp, 9_000_000, (0, picture_us)), None);
    }

    /// Nothing is sent to a camera nobody asks for its detections. Once they are wanted, a handshake that is given up in the
    /// middle, because they are wanted no more or a stream of the recording needs the turn, frees the turn at once and
    /// leaves no trace on the login.
    #[tokio::test]
    async fn a_handshake_given_up_costs_the_recording_nothing() {
        const SOON: Duration = Duration::from_secs(2);
        let camera = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = |path: &str| Endpoint {
            url: format!("rtsp://{}/{path}", camera.local_addr().unwrap())
                .parse()
                .unwrap(),
            login: Some(("viewer".into(), "secret".into())),
        };
        let recorded = Arc::new(Monitor::default());
        recorded.metadata(false);
        recorded.state(crate::State::Live);
        assert!(recorded.is_live());
        let candidates = [
            Candidate {
                endpoint: endpoint("main"),
                recorded: Some(recorded.clone()),
            },
            Candidate {
                endpoint: endpoint("made-up"),
                recorded: None,
            },
        ];
        let saves = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = saves.clone();
        let auth = Arc::new(CameraAuth::new(Default::default(), move |_| {
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            true
        }));
        let (want, wanted) = watch::channel(false);
        let told = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (tell, gate) = (told.clone(), auth.clone());
        let task = tokio::spawn(async move {
            let emit = |event| {
                if let MetadataEvent::Offered(offered) = event {
                    tell.lock().unwrap().push(offered);
                }
            };
            supervise_metadata(&candidates, &[recorded], &gate, wanted, emit).await;
        });
        let nobody = timeout(LOOK * 3, camera.accept()).await;
        assert!(
            nobody.is_err(),
            "the camera was asked for what nobody wants"
        );
        // It accepts and never answers.
        want.send_replace(true);
        let first = timeout(SOON, camera.accept()).await.unwrap().unwrap();
        want.send_replace(false);
        let turn = |kind| {
            let auth = auth.clone();
            async move {
                let monitor = Monitor::default();
                drop(
                    timeout(SOON, auth.enter(kind, &monitor, false))
                        .await
                        .unwrap(),
                );
            }
        };
        turn(sw_media::StreamKind::Main).await;
        want.send_replace(true);
        let second = timeout(SOON, camera.accept()).await.unwrap().unwrap();
        turn(sw_media::StreamKind::Sub).await;
        assert!(!auth.has_refusal());
        assert_eq!(saves.load(std::sync::atomic::Ordering::Relaxed), 0);
        assert!(told.lock().unwrap().is_empty(), "nothing is known yet");
        task.abort();
        drop((first, second));
    }
}
