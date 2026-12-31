//! The supervisor's reconnects, against a small RTSP server that ends its video and answers the next connections as a
//! test tells it to.
use super::*;
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};
use sw_media::StreamKind;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::Notify,
};

/// How the server treats one connection. The last answer repeats.
#[derive(Clone, Copy)]
enum Answer {
    /// Video until the test hangs up, then the connection closes.
    Video,
    /// The connection closes at the first request.
    Close,
    /// Every DESCRIBE gets this status.
    Status(&'static str),
}
/// The tests' stand-in for the 30 s of video that earn the quick tries.
const EARNED: Duration = Duration::from_millis(200);
/// How long a test waits for something that takes a few seconds at most on an idle machine.
const PATIENCE: Duration = Duration::from_secs(60);
/// How long a test watches for a connection that must not come. The slow rate after a refusal and the login budget
/// both wait 30 s, and the quick try it would catch comes within 1 s.
const QUIET: Duration = Duration::from_secs(3);
const SDP: &str = "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=Fixture\r\nt=0 0\r\na=control:*\r\nm=video 0 RTP/AVP 96\r\n\
    a=rtpmap:96 H264/90000\r\na=fmtp:96 packetization-mode=1;sprop-parameter-sets=Z0LADNoFBn58BEAAAAMAQAAACgPFCqg=,aM4PyA==\r\n\
    a=control:track1\r\n";

async fn serve(mut socket: TcpStream, answer: Answer, hang_up: &Notify) -> std::io::Result<()> {
    let (reader, mut writer) = socket.split();
    let mut reader = BufReader::new(reader);
    loop {
        let mut request = String::new();
        while !request.ends_with("\r\n\r\n") {
            if reader.read_line(&mut request).await? == 0 {
                return Ok(());
            }
        }
        if matches!(answer, Answer::Close) {
            return Ok(());
        }
        let method = request.split(' ').next().unwrap();
        let cseq = request
            .lines()
            .find_map(|l| l.strip_prefix("CSeq: "))
            .unwrap();
        let (status, headers, body) = match (method, answer) {
            ("DESCRIBE", Answer::Status(status)) => {
                (status, "WWW-Authenticate: Basic realm=\"fixture\"\r\n", "")
            }
            ("DESCRIBE", _) => ("200 OK", "Content-Type: application/sdp\r\n", SDP),
            ("SETUP", _) => (
                "200 OK",
                "Session: fixture;timeout=60\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n",
                "",
            ),
            _ => ("200 OK", "Session: fixture\r\n", ""),
        };
        let length = body.len();
        let response = format!(
            "RTSP/1.0 {status}\r\nCSeq: {cseq}\r\n{headers}Content-Length: {length}\r\n\r\n{body}"
        );
        writer.write_all(response.as_bytes()).await?;
        if let ("PLAY", Answer::Video) = (method, answer) {
            let send = async {
                for i in 0u16.. {
                    // One small key picture per packet, 20 a second.
                    let mut rtp = vec![128, 96 | 128];
                    rtp.extend(i.to_be_bytes());
                    rtp.extend((u32::from(i) * 4500).to_be_bytes());
                    rtp.extend([0, 0, 0, 42, 0x65, 0x88, 0x84, 0x3a, 0x11, 0x8a]);
                    let mut packet = vec![b'$', 0, 0, rtp.len() as u8];
                    packet.append(&mut rtp);
                    writer.write_all(&packet).await?;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Ok::<_, std::io::Error>(())
            };
            // The client's receiver reports are not read; a short run fits in the socket's buffer.
            return tokio::select! {
                result = send => result,
                _ = hang_up.notified() => Ok(()),
            };
        }
    }
}

/// What the supervisor told its consumer, in order.
#[derive(Clone, Copy)]
enum Heard {
    /// A picture, and when its packet arrived.
    Picture { at: Instant, arrival: Instant },
    /// An attempt ended and left the stream in this state.
    Ended { at: Instant, state: State },
}

struct Camera {
    connections: Arc<AtomicUsize>,
    heard: Arc<Mutex<Vec<Heard>>>,
    hang_up: Arc<Notify>,
    auth: Arc<CameraAuth>,
    tasks: [tokio::task::JoinHandle<()>; 2],
}
impl Drop for Camera {
    fn drop(&mut self) {
        self.tasks.iter().for_each(|t| t.abort());
    }
}
impl Camera {
    /// Start a server that gives `answers` in turn, and supervise it.
    async fn start(answers: &'static [Answer], backoff: Backoff) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("rtsp://{}/cam", listener.local_addr().unwrap());
        let connections = Arc::new(AtomicUsize::new(0));
        let heard = Arc::new(Mutex::new(vec![]));
        let hang_up = Arc::new(Notify::new());
        let (count, end, sink) = (connections.clone(), hang_up.clone(), heard.clone());
        let server = tokio::spawn(async move {
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                let n = count.fetch_add(1, Ordering::Relaxed);
                let end = end.clone();
                tokio::spawn(async move {
                    serve(socket, answers[n.min(answers.len() - 1)], &end).await
                });
            }
        });
        let auth = Arc::new(CameraAuth::new(AuthState::default(), |_| true));
        let budget = auth.clone();
        let client = tokio::spawn(async move {
            let endpoint = Endpoint {
                url: url.parse().unwrap(),
                login: Some(("viewer".into(), "wrong".into())),
            };
            let monitor = Arc::new(Monitor::default());
            let watched = monitor.clone();
            let emit = |event| {
                let at = Instant::now();
                sink.lock().unwrap().push(match event {
                    // The session observes each picture before it hands it over, so this is that picture's arrival.
                    Event::Picture(_) => Heard::Picture {
                        at,
                        arrival: watched.last_arrival().unwrap(),
                    },
                    // The supervisor sets the state, then ends the interval, so this is the state it chose.
                    Event::Boundary | Event::Discontinuity => Heard::Ended {
                        at,
                        state: watched.status().state,
                    },
                });
            };
            supervise_with(
                endpoint,
                monitor,
                None,
                &budget,
                StreamKind::Main,
                SoundSwitch::new(false),
                backoff,
                emit,
            )
            .await;
        });
        Self {
            connections,
            heard,
            hang_up,
            auth,
            tasks: [server, client],
        }
    }
    /// Poll what was heard until `find` answers.
    async fn wait_for<T>(&self, what: &str, find: impl Fn(&[Heard]) -> Option<T>) -> T {
        let start = Instant::now();
        loop {
            if let Some(found) = find(&self.heard.lock().unwrap()) {
                return found;
            }
            assert!(start.elapsed() < PATIENCE, "{what} did not happen");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    /// Let the first session record until the supervisor's own measure of it has earned the quick tries, then end it.
    /// The packets' arrival times decide, so a slow machine makes this longer and never too short.
    async fn record_then_hang_up(&self) {
        self.wait_for("a recording", |heard| {
            let mut arrivals = heard.iter().filter_map(|h| match h {
                Heard::Picture { arrival, .. } => Some(*arrival),
                Heard::Ended { .. } => None,
            });
            let first = arrivals.next()?;
            (arrivals.next_back()? - first >= EARNED).then_some(())
        })
        .await;
        self.hang_up.notify_one();
    }
    /// Wait until this many attempts have ended, and give when and in what state.
    async fn ended(&self, attempts: usize) -> Vec<(Instant, State)> {
        self.wait_for("the end of an attempt", |heard| {
            let ends: Vec<_> = heard
                .iter()
                .filter_map(|h| match h {
                    Heard::Ended { at, state } => Some((*at, *state)),
                    Heard::Picture { .. } => None,
                })
                .collect();
            (ends.len() >= attempts).then_some(ends)
        })
        .await
    }
    /// The next `states.len()` attempts end in these states, and then no other attempt follows at a quick rate.
    async fn ends_in(&self, states: &[State]) {
        let ended = self.ended(states.len()).await;
        assert_eq!(ended.iter().map(|e| e.1).collect::<Vec<_>>(), states);
        tokio::time::sleep(QUIET).await;
        assert_eq!(self.connections.load(Ordering::Relaxed), states.len());
    }
}

#[tokio::test]
async fn a_recording_refused_twice_by_a_restarting_relay_is_back_in_seconds() {
    // go2rtc's answer while its source is being torn down, as measured by tests/relay_gap.py.
    const GONE: Answer = Answer::Status("404 Not Found");
    let camera = Camera::start(
        &[Answer::Video, GONE, GONE, Answer::Video],
        Backoff::with_earned_after(EARNED),
    )
    .await;
    camera.record_then_hang_up().await;
    let ended = camera.ended(3).await;
    // While the quick tries last this is a brief gap, not a camera that refuses.
    assert_eq!(
        ended.iter().map(|e| e.1).collect::<Vec<_>>(),
        [State::Stalled; 3]
    );
    let back = camera
        .wait_for("video after the refusals", |heard| {
            heard.iter().find_map(|h| match h {
                Heard::Picture { at, .. } if *at > ended[2].0 => Some(*at),
                _ => None,
            })
        })
        .await;
    // The quick waits are 0.5, 1 and 2 s. One slow wait after a refusal is 30 s on its own, so the upper bound tells
    // the two rates apart and leaves a busy machine 16 s.
    let gap = back - ended[0].0;
    assert!(
        gap >= Duration::from_millis(3500) && gap < Duration::from_secs(20),
        "{gap:?}"
    );
    assert_eq!(camera.connections.load(Ordering::Relaxed), 4);
}

/// Let a recording end and both quick tries fail, then give the state that left and the time from there to the end of
/// the next attempt. The last answer must end that one at once.
async fn after_the_quick_tries(
    answers: &'static [Answer],
    lost: Duration,
    refused: Duration,
) -> (State, Duration) {
    const QUICK: &[Duration] = &[Duration::from_millis(50), Duration::from_millis(100)];
    let camera = Camera::start(
        answers,
        Backoff::with_earned_after(EARNED)
            .with_quick(QUICK)
            .with_slow(lost, refused),
    )
    .await;
    camera.record_then_hang_up().await;
    // The recording, the two quick tries, and the first attempt at the slow rate.
    let ended = camera.ended(4).await;
    assert_eq!([ended[0].1, ended[1].1], [State::Stalled; 2]);
    (ended[2].1, ended[3].0 - ended[2].0)
}
// These two choose slow waits far enough apart to tell which one was used. backoff.rs checks the shipped values.
#[tokio::test]
async fn a_path_that_stays_refused_falls_back_to_the_refusal_rate() {
    let (lost, refused) = (Duration::from_millis(50), Duration::from_millis(1500));
    let answers = &[Answer::Video, Answer::Status("404 Not Found")];
    let (state, wait) = after_the_quick_tries(answers, lost, refused).await;
    assert_eq!(state, State::Refused);
    assert!(wait >= refused, "{wait:?}");
}
#[tokio::test]
async fn a_camera_that_stays_lost_falls_back_to_the_lost_rate() {
    let (lost, refused) = (Duration::from_millis(500), Duration::from_secs(30));
    let answers = &[Answer::Video, Answer::Close];
    let (state, wait) = after_the_quick_tries(answers, lost, refused).await;
    assert_eq!(state, State::Stalled);
    assert!(wait >= lost && wait < refused, "{wait:?}");
}

#[tokio::test]
async fn a_path_that_never_recorded_gets_no_quick_tries() {
    let camera = Camera::start(
        &[Answer::Status("404 Not Found")],
        Backoff::with_earned_after(EARNED),
    )
    .await;
    camera.ends_in(&[State::Refused]).await;
}

/// After a recording ends, a refused login still waits for the account's own 30 s.
async fn refused_login_waits(answers: &'static [Answer]) {
    let camera = Camera::start(answers, Backoff::with_earned_after(EARNED)).await;
    camera.record_then_hang_up().await;
    // The recording, then one quick reconnect, whose login is refused.
    camera
        .ends_in(&[State::Stalled, State::AuthenticationFailed])
        .await;
}
#[tokio::test]
async fn a_401_after_a_recording_keeps_the_login_budget() {
    refused_login_waits(&[Answer::Video, Answer::Status("401 Unauthorized")]).await;
}
#[tokio::test]
async fn a_403_after_a_recording_keeps_the_login_budget() {
    refused_login_waits(&[Answer::Video, Answer::Status("403 Forbidden")]).await;
}

/// The login's own 30 s would hide quick tries left over from the recording, so this ends that wait and lets the next
/// attempt fail for another reason: that failure must get the slow rate.
#[tokio::test]
async fn a_refused_login_cancels_the_quick_tries_left() {
    let camera = Camera::start(
        &[
            Answer::Video,
            Answer::Status("401 Unauthorized"),
            Answer::Status("404 Not Found"),
        ],
        Backoff::with_earned_after(EARNED),
    )
    .await;
    camera.record_then_hang_up().await;
    camera.ended(2).await;
    camera.auth.end_login_wait();
    // A quick try would leave the stream stalled, and connect again within QUIET.
    camera
        .ends_in(&[State::Stalled, State::AuthenticationFailed, State::Refused])
        .await;
}
