//! Sound beside the pictures, against a small RTSP server that treats it in the ways cameras and bridges do. Whatever it
//! does, the pictures go on.
use super::*;
use std::sync::Mutex;
use sw_media::StreamKind;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};

/// How the server treats the sound.
#[derive(Clone, Copy, PartialEq)]
enum Way {
    /// Both streams, with where each clock starts.
    Fine,
    /// Both, without RTP-Info.
    NoRtpInfo,
    /// The sound's SETUP is refused.
    Refused,
    /// The sound's SETUP answers with another session number, as go2rtc does.
    OtherSession,
    /// PLAY closes the connection when the sound was set up.
    Hangs,
    /// The sound's packets are broken.
    Broken,
    /// The description has no sound.
    Without,
    /// The sound is in a format we don't take.
    G726,
    /// No picture comes once the sound was set up, only the sound.
    NoPicture,
    /// The connection breaks after this many pictures when the sound was set up.
    Breaks(u16),
    /// A bridge: another session number for the sound, and it ends every connection after this many pictures.
    Restarts(u16),
}
const VIDEO: &str = "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=Fixture\r\nt=0 0\r\na=control:*\r\nm=video 0 RTP/AVP 96\r\n\
    a=rtpmap:96 H264/90000\r\na=fmtp:96 packetization-mode=1;sprop-parameter-sets=Z0LADNoFBn58BEAAAAMAQAAACgPFCqg=,aM4PyA==\r\n\
    a=control:track1\r\n";
const AAC: &str = "m=audio 0 RTP/AVP 97\r\na=rtpmap:97 mpeg4-generic/16000/1\r\na=fmtp:97 streamtype=5;\
    profile-level-id=1;mode=AAC-hbr;sizelength=13;indexlength=3;indexdeltalength=3;config=1408\r\na=control:track2\r\n";
const G726: &str = "m=audio 0 RTP/AVP 98\r\na=rtpmap:98 G726-32/8000\r\na=control:track2\r\n";

fn packet(channel: u8, kind: u8, n: u16, tick: u32, payload: &[u8]) -> Vec<u8> {
    let mut rtp = vec![128, kind | 128];
    rtp.extend(n.to_be_bytes());
    rtp.extend(tick.to_be_bytes());
    rtp.extend([0, 0, 0, 40 + channel]);
    rtp.extend(payload);
    let mut out = vec![b'$', channel, 0, rtp.len() as u8];
    out.append(&mut rtp);
    out
}

async fn serve(mut socket: TcpStream, way: Way, asked: Arc<Mutex<Vec<String>>>) -> Option<()> {
    let (reader, mut writer) = socket.split();
    let mut reader = BufReader::new(reader);
    let mut sound = false;
    loop {
        let mut request = String::new();
        while !request.ends_with("\r\n\r\n") {
            if reader.read_line(&mut request).await.ok()? == 0 {
                return None;
            }
        }
        let mut words = request.split(' ');
        let method = words.next()?;
        let track2 = words.next()?.ends_with("track2");
        let cseq = request.lines().find_map(|l| l.strip_prefix("CSeq: "))?;
        asked
            .lock()
            .unwrap()
            .push(format!("{method}{}", if track2 { " sound" } else { "" }));
        let (mut status, mut headers, mut body) =
            ("200 OK", "Session: one\r\n".to_owned(), String::new());
        match method {
            "DESCRIBE" => {
                headers = "Content-Type: application/sdp\r\n".into();
                body = VIDEO.to_owned()
                    + match way {
                        Way::Without => "",
                        Way::G726 => G726,
                        _ => AAC,
                    };
            }
            "SETUP" => {
                let at = if track2 { "2-3" } else { "0-1" };
                let session = if track2 && matches!(way, Way::OtherSession | Way::Restarts(_)) {
                    "two"
                } else {
                    "one"
                };
                headers = format!(
                    "Session: {session};timeout=60\r\nTransport: RTP/AVP/TCP;unicast;interleaved={at}\r\n"
                );
                sound |= track2;
                if track2 && way == Way::Refused {
                    status = "461 Unsupported Transport";
                }
            }
            "PLAY" if way == Way::Hangs && sound => return None,
            "PLAY" if way != Way::NoRtpInfo => {
                headers += "RTP-Info: url=track1;seq=0;rtptime=0,url=track2;seq=0;rtptime=0\r\n";
            }
            _ => {}
        }
        let length = body.len();
        writer
            .write_all(
                format!("RTSP/1.0 {status}\r\nCSeq: {cseq}\r\n{headers}Content-Length: {length}\r\n\r\n{body}")
                    .as_bytes(),
            )
            .await
            .ok()?;
        if method == "PLAY" {
            for n in 0u16.. {
                match way {
                    Way::Breaks(after) if sound && n == after => return None,
                    Way::Restarts(after) if n == after => return None,
                    _ => {}
                }
                let picture = [0x65, 0x88, 0x84, 0x3a, 0x11, 0x8a];
                if !(sound && way == Way::NoPicture) {
                    writer
                        .write_all(&packet(0, 96, n, u32::from(n) * 1800, &picture))
                        .await
                        .ok()?;
                }
                if sound {
                    // One block of four bytes, or headers that say more than there is.
                    let block: &[u8] = if way == Way::Broken {
                        &[0, 32, 0xff, 0xf8, 1]
                    } else {
                        &[0, 16, 0, 32, 1, 64, 32, 7]
                    };
                    writer
                        .write_all(&packet(2, 97, n, u32::from(n) * 1024, block))
                        .await
                        .ok()?;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }
}

struct Camera {
    asked: Arc<Mutex<Vec<String>>>,
    pictures: Arc<Mutex<Vec<Instant>>>,
    monitor: Arc<Monitor>,
    switch: SoundSwitch,
    tasks: [tokio::task::JoinHandle<()>; 2],
}
impl Drop for Camera {
    fn drop(&mut self) {
        self.tasks.iter().for_each(|t| t.abort());
    }
}
impl Camera {
    async fn start(way: Way, wanted: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("rtsp://{}/cam", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(vec![]));
        let seen = asked.clone();
        let server = tokio::spawn(async move {
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                seen.lock().unwrap().push("connect".into());
                tokio::spawn(serve(socket, way, seen.clone()));
            }
        });
        let (monitor, switch) = (Arc::new(Monitor::default()), SoundSwitch::new(wanted));
        let pictures = Arc::new(Mutex::new(vec![]));
        let (watched, sound, sink) = (monitor.clone(), switch.clone(), pictures.clone());
        let client = tokio::spawn(async move {
            let endpoint = Endpoint {
                url: url.parse().unwrap(),
                login: None,
            };
            let auth = CameraAuth::new(AuthState::default(), |_| true);
            // The product's schedule, but for not waiting seconds between a bridge's restarts.
            let brief = Duration::from_millis(50);
            supervise_with(
                endpoint,
                watched,
                None,
                &auth,
                StreamKind::Main,
                sound,
                Backoff::default().with_slow(brief, brief),
                |e| {
                    if let Event::Picture(_) = e {
                        sink.lock().unwrap().push(Instant::now());
                    }
                },
            )
            .await;
        });
        Self {
            asked,
            pictures,
            monitor,
            switch,
            tasks: [server, client],
        }
    }
    async fn until(&self, what: &str, done: impl Fn(&Self) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "{what}: {:?} {:?}",
                self.asked.lock().unwrap(),
                self.monitor.status().sound
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
    async fn more_pictures(&self, n: usize) {
        let before = self.pictures.lock().unwrap().len();
        self.until("more pictures", |c| {
            c.pictures.lock().unwrap().len() >= before + n
        })
        .await;
    }
    fn state(&self) -> SoundState {
        self.monitor.status().sound.state
    }
    /// The requests of each connection, without the keepalives and goodbyes.
    fn connections(&self) -> Vec<Vec<String>> {
        let asked = self.asked.lock().unwrap();
        asked
            .split(|r| r == "connect")
            .skip(1)
            .map(|c| {
                c.iter()
                    .filter(|r| !r.starts_with("TEARDOWN") && !r.starts_with("OPTIONS"))
                    .cloned()
                    .collect()
            })
            .collect()
    }
}
const PICTURE_ONLY: [&str; 3] = ["DESCRIBE", "SETUP", "PLAY"];
const WITH_SOUND: [&str; 4] = ["DESCRIBE", "SETUP", "SETUP sound", "PLAY"];

#[tokio::test]
async fn a_camera_whose_sound_is_off_is_asked_for_nothing_of_it() {
    let camera = Camera::start(Way::Fine, false).await;
    let mut sub = camera.switch.bus().subscribe();
    camera.more_pictures(10).await;
    assert_eq!(camera.connections(), [PICTURE_ONLY]);
    let sound = camera.monitor.status().sound;
    assert_eq!(sound.state, SoundState::Off);
    assert_eq!(sound.offered.as_deref(), Some("AAC"));
    assert!(sub.next().now_or_never().is_none());
}

#[tokio::test]
async fn sound_and_pictures_come_on_one_connection_and_the_switch_takes_it_away_again() {
    for way in [Way::Fine, Way::NoRtpInfo] {
        let camera = Camera::start(way, true).await;
        let mut sub = camera.switch.bus().subscribe();
        let mut last: Option<SoundUnit> = None;
        for _ in 0..20 {
            let Some(SoundItem::Block(unit)) = sub.next().await else {
                panic!("no sound")
            };
            assert_eq!(unit.data, [1u8, 64, 32, 7][..]);
            assert_eq!(unit.duration_us, 64_000);
            assert_eq!(unit.format.codec, SoundCodec::Aac);
            assert_eq!(unit.format.config, [0x14u8, 0x08][..]);
            assert!(last.is_none_or(|l| l.sequence + 1 == unit.sequence));
            last = Some(unit);
        }
        camera.more_pictures(5).await;
        assert_eq!(camera.connections(), [WITH_SOUND]);
        assert_eq!(camera.state(), SoundState::Ok);
        camera.switch.set(false);
        camera
            .until("a connection without sound", |c| {
                c.connections().len() == 2 && c.state() == SoundState::Off
            })
            .await;
        camera.more_pictures(5).await;
        assert_eq!(camera.connections()[1], PICTURE_ONLY);
        camera.switch.set(true);
        camera
            .until("the sound again", |c| c.state() == SoundState::Ok)
            .await;
        assert_eq!(camera.connections()[2], WITH_SOUND);
    }
}

#[tokio::test]
async fn a_camera_that_refuses_its_sound_or_breaks_with_it_keeps_its_picture() {
    for way in [Way::Refused, Way::OtherSession, Way::Hangs] {
        let start = Instant::now();
        let camera = Camera::start(way, true).await;
        camera.more_pictures(20).await;
        // One try with the sound, then at once without, and no other.
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{:?}",
            start.elapsed()
        );
        let connections = camera.connections();
        assert_eq!(connections.len(), 2, "{connections:?}");
        assert_eq!(connections[1], PICTURE_ONLY);
        assert_eq!(camera.state(), SoundState::Refused);
        assert!(!camera.switch.bus().flowing());
        // Off and on again is a change, so the sound is tried again.
        camera.switch.set(false);
        camera.until("off", |c| c.state() == SoundState::Off).await;
        camera.switch.set(true);
        camera
            .until("another try", |c| c.connections().len() >= 4)
            .await;
        camera.more_pictures(5).await;
        assert_eq!(camera.state(), SoundState::Refused);
    }
}

#[tokio::test]
async fn a_camera_that_shows_nothing_or_breaks_later_with_its_sound_is_connected_to_once_more_and_left_alone()
 {
    let settles = |way, within| async move {
        let start = Instant::now();
        let camera = Camera::start(way, true).await;
        camera
            .until("the picture alone", |c| c.connections().len() == 2)
            .await;
        camera.more_pictures(150).await;
        assert!(start.elapsed() < within, "{:?}", start.elapsed());
        assert_eq!(camera.connections(), [&WITH_SOUND[..], &PICTURE_ONLY]);
        assert_eq!(camera.state(), SoundState::Refused);
        // The longest time without a picture once there was one.
        let pictures = camera.pictures.lock().unwrap().clone();
        pictures.windows(2).map(|w| w[1] - w[0]).max().unwrap()
    };
    let second = Duration::from_secs(1);
    let (_, gap) = tokio::join!(
        settles(Way::NoPicture, second * 16),
        settles(Way::Breaks(50), second * 10)
    );
    assert!(gap < second, "{gap:?}");
}

#[tokio::test]
async fn a_bridge_that_refuses_its_sound_is_not_asked_again_after_each_restart() {
    let camera = Camera::start(Way::Restarts(20), true).await;
    camera
        .until("six connections", |c| {
            c.connections().iter().filter(|c| c.len() == 3).count() > 5
        })
        .await;
    let connections = camera.connections();
    assert_eq!(connections[0], ["DESCRIBE", "SETUP", "SETUP sound"]);
    assert!(
        connections[1..]
            .iter()
            .all(|c| !c.contains(&WITH_SOUND[2].to_owned())),
        "{connections:?}"
    );
    assert_eq!(camera.state(), SoundState::Refused);
}

#[tokio::test]
async fn broken_sound_leaves_the_pictures_alone() {
    let camera = Camera::start(Way::Broken, true).await;
    camera
        .until("the sound called refused", |c| {
            c.state() == SoundState::Refused
        })
        .await;
    camera.more_pictures(20).await;
    assert!(!camera.switch.bus().flowing());
}

#[tokio::test]
async fn a_camera_without_sound_we_take_is_told_apart_and_not_connected_anew() {
    for (way, state, offered) in [
        (Way::Without, SoundState::None, None),
        (Way::G726, SoundState::Unsupported, Some("G.726")),
    ] {
        let camera = Camera::start(way, true).await;
        camera.more_pictures(5).await;
        let sound = camera.monitor.status().sound;
        assert_eq!((sound.state, sound.offered.as_deref()), (state, offered));
        camera.switch.set(false);
        camera.until("off", |c| c.state() == SoundState::Off).await;
        camera.switch.set(true);
        camera.until("on", |c| c.state() == state).await;
        assert_eq!(camera.connections(), [PICTURE_ONLY]);
    }
}
