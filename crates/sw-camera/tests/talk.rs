//! Speaking to the pretend camera (tools/fakecam), which does what a real one did.
use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
};
use sw_camera::{Error, Login, talk};
use url::Url;

struct Camera {
    child: Child,
    dir: tempfile::TempDir,
    http: u16,
    rtsp: u16,
}
impl Camera {
    fn start(args: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tools/fakecam/camera.py");
        let mut child = Command::new("python3")
            .arg(script)
            .args(args)
            .arg("--talk-log")
            .arg(dir.path().join("talk"))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let ports: serde_json::Value = serde_json::from_str(&line).unwrap();
        let port = |name: &str| ports[name].as_u64().unwrap() as u16;
        Self {
            child,
            dir,
            http: port("http"),
            rtsp: port("rtsp"),
        }
    }
    fn url(&self) -> Url {
        let address = format!("rtsp://127.0.0.1:{}/live?channel=1&subtype=1", self.rtsp);
        address.parse().unwrap()
    }
    fn management(&self) -> Url {
        format!("http://127.0.0.1:{}/", self.http).parse().unwrap()
    }
    fn log(&self) -> Vec<serde_json::Value> {
        let text = std::fs::read_to_string(self.dir.path().join("talk")).unwrap_or_default();
        text.lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
}
impl Drop for Camera {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
fn login(password: &str) -> Option<Login> {
    Some(Login::new("fixture".into(), password.into()))
}

#[tokio::test]
async fn blocks_go_on_the_channel_the_camera_chose_and_packed_as_it_takes_them() {
    let camera = Camera::start(&["--speaker", "aac"]);
    let way = talk::BackChannel::ask(&camera.url(), login("fixture-secret"))
        .await
        .unwrap();
    let format = way.formats[0].clone();
    assert_eq!(
        (format.encoding.as_str(), format.rate),
        ("MPEG4-GENERIC", 16_000)
    );
    let mut speaker = way.open(&format).await.unwrap();
    for n in 0..3u32 {
        let block = vec![n as u8 + 1; 200];
        speaker.send(&block, n * 1_024, n == 0).await.unwrap();
    }
    speaker.close().await;

    let log = camera.log();
    let packets: Vec<(u64, Vec<u8>)> = log
        .iter()
        .filter_map(|l| {
            let hex = l["packet"].as_str()?;
            let bytes = (0..hex.len()).step_by(2);
            let bytes = bytes.map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap());
            Some((l["channel"].as_u64().unwrap(), bytes.collect()))
        })
        .collect();
    assert_eq!(packets.len(), 3);
    let number = |p: &[u8], at: usize| u16::from_be_bytes([p[at], p[at + 1]]);
    for (n, (channel, packet)) in packets.iter().enumerate() {
        // Asked for 0 and 1, it gave 10 and 11.
        assert_eq!(*channel, 10);
        assert_eq!((packet[0], packet[1]), (0x80, 0x80 | 104));
        assert_eq!(
            number(packet, 2),
            number(&packets[0].1, 2).wrapping_add(n as u16)
        );
        assert_eq!(packet[4..8], (n as u32 * 1_024).to_be_bytes());
        // 16 bits of headers, then 13 of the size and 3 of the number.
        assert_eq!((number(packet, 12), number(packet, 14)), (16, 200 << 3));
        assert_eq!(packet[16..], vec![n as u8 + 1; 200]);
    }
    // It never asked for a picture.
    assert!(log.iter().all(|l| l["set_up"] != "picture"));
}

#[tokio::test]
async fn a_camera_without_a_speaker_says_so_and_a_refused_login_is_told_apart() {
    let mute = Camera::start(&["--speaker", "none"]);
    let way = talk::BackChannel::ask(&mute.url(), login("fixture-secret")).await;
    assert!(way.unwrap().formats.is_empty());
    let outputs = talk::outputs(&mute.management(), login("fixture-secret")).await;
    assert_eq!(outputs, Ok(Some(0)));

    let camera = Camera::start(&["--speaker", "many"]);
    let outputs = talk::outputs(&camera.management(), login("fixture-secret")).await;
    assert_eq!(outputs, Ok(Some(1)));
    let wrong = talk::BackChannel::ask(&camera.url(), login("another")).await;
    let wrong = wrong.unwrap_err();
    assert!(wrong.login_sent, "{wrong:?}");
    // Nothing was sent to one that isn't there.
    let nowhere = "rtsp://127.0.0.1:1/".parse().unwrap();
    let away = talk::BackChannel::ask(&nowhere, login("fixture-secret")).await;
    let away = away.unwrap_err();
    assert_eq!((away.error, away.login_sent), (Error::Offline, false));
}

/// A camera that gives these answers, one a request, on one connection after another, and then nothing.
fn scripted(answers: Vec<String>) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut answers = answers.into_iter().peekable();
        while answers.peek().is_some() {
            let (mut socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(socket.try_clone().unwrap());
            loop {
                let mut request = String::new();
                while !request.ends_with("\r\n\r\n") {
                    if reader.read_line(&mut request).unwrap_or(0) == 0 {
                        break;
                    }
                }
                if request.is_empty() {
                    break;
                }
                // An empty one hangs up.
                let Some(answer) = answers.next().filter(|a| !a.is_empty()) else {
                    return;
                };
                let cseq = request.lines().find_map(|l| l.strip_prefix("CSeq: "));
                let answer = answer.replace("CSEQ", cseq.unwrap_or_default());
                std::io::Write::write_all(&mut socket, answer.as_bytes()).unwrap();
            }
        }
    });
    port
}
const DIGEST: &str = "WWW-Authenticate: Digest realm=\"camera\", nonce=\"one\", qop=\"auth\"\r\n";

#[tokio::test]
async fn asking_for_the_sound_outputs_never_costs_the_login_unless_it_is_refused() {
    let http =
        |status: &str, more: &str| format!("HTTP/1.1 {status}\r\n{more}Content-Length: 0\r\n\r\n");
    let asks = http("401 Unauthorized", DIGEST);
    let cases = [
        // A camera without the question, one that stumbles over it, and one that forbids it before any login.
        (vec![asks.clone(), http("400 Bad Request", "")], false),
        (
            vec![asks.clone(), http("500 Internal Server Error", "")],
            false,
        ),
        (vec![http("403 Forbidden", "")], false),
        // It hangs up instead of an answer.
        (vec![asks.clone(), String::new()], false),
        (vec![asks.clone(), asks], true),
    ];
    for (n, (answers, refused)) in cases.into_iter().enumerate() {
        let url = format!("http://127.0.0.1:{}/", scripted(answers));
        let url = url.parse().unwrap();
        let answer = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            talk::outputs(&url, login("fixture-secret")),
        );
        let sent = answer.await.unwrap().unwrap_err().login_sent;
        assert_eq!(sent, refused, "case {n}");
    }
    let nowhere = "http://127.0.0.1:1/".parse().unwrap();
    let away = talk::outputs(&nowhere, login("fixture-secret")).await;
    assert!(!away.unwrap_err().login_sent);
}

#[tokio::test]
async fn a_login_refused_only_as_the_speaker_opens_counts_and_so_does_the_cameras_channel() {
    let rtsp = |status: &str, more: &str, body: &str| {
        let long = body.len();
        format!("RTSP/1.0 {status}\r\nCSeq: CSEQ\r\n{more}Content-Length: {long}\r\n\r\n{body}")
    };
    let sdp = "v=0\r\nm=audio 0 RTP/AVP 8\r\na=control:track5\r\na=sendonly\r\n";
    let describe = rtsp("200 OK", "", sdp);
    let asks = rtsp("401 Unauthorized", DIGEST, "");
    let set_up = |transport: &str| {
        let more = format!("Session: 1\r\nTransport: RTP/AVP/TCP;unicast{transport}\r\n");
        rtsp("200 OK", &more, "")
    };
    let open = async |rest: Vec<String>| {
        let answers = [vec![describe.clone()], rest].concat();
        let url = format!("rtsp://127.0.0.1:{}/live", scripted(answers));
        let way = talk::BackChannel::ask(&url.parse().unwrap(), login("another")).await;
        let way = way.unwrap();
        assert!(!way.login_accepted(), "nobody asked for it");
        let format = way.formats[0].clone();
        way.open(&format).await.map(|s| s.login_accepted())
    };
    let refused = open(vec![asks.clone(), asks.clone()]).await.unwrap_err();
    assert_eq!((refused.error, refused.login_sent), (Error::Refused, true));
    // Taken at SETUP. Then a new number without a word about the old one is no refusal.
    let fresh = asks.replace("\"one\"", "\"two\"");
    let play = rtsp("200 OK", "", "");
    let taken = vec![asks, set_up(";Interleaved = 10-11"), fresh, play.clone()];
    assert_eq!(open(taken).await, Ok(true));
    // No channel is no answer: what is sent on a guess goes nowhere.
    let silent = open(vec![set_up(";server_port=5000-5001"), play]).await;
    let silent = silent.unwrap_err();
    assert_eq!((silent.error, silent.login_sent), (Error::Protocol, false));
}
