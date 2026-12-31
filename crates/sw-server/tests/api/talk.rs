//! Talking through the pretend camera, from the socket to its speaker. Nothing is played: the camera writes down what it got.
use super::Service;
use super::api::Ws;
use super::review1::{media_path, timeout};
use super::setup::{Fakecam, credential};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use sw_wire::Payload;

const ID: &str = "00000000-0000-4000-8000-0000000000e2";
const LOGIN: &str = "00000000-0000-4000-8000-0000000000e3";
const LONG: Duration = Duration::from_secs(30);

fn until<T>(what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(found) = look() {
            return found;
        }
        assert!(start.elapsed() < LONG, "{what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

struct Scene {
    s: Service,
    cam: Fakecam,
    owner: String,
    log: tempfile::TempDir,
}
impl Scene {
    /// A server that records a camera with a speaker, and has found out by itself that it has one.
    fn new(speaker: &[&str]) -> Self {
        let log = tempfile::tempdir().unwrap();
        let file = log.path().join("talk");
        let args = [&["--talk-log", file.to_str().unwrap()], speaker].concat();
        let cam = Fakecam::start(&args);
        let mut s = Service::with_env(&[("SW_TEST_SPEAKERS", "1")]);
        let (_, owner) = s.owner();
        credential(&s, &owner, LOGIN, "fixture", "fixture-secret");
        let scene = Self { s, cam, owner, log };
        scene.put(&scene.camera(), ("If-None-Match", "*"));
        until("the camera was never found to have a speaker", || {
            let health = scene.get(&format!("/v0/cameras/{ID}/health"));
            (health["value"]["speaker"]["state"] == "yes").then_some(())
        });
        scene
    }
    fn camera(&self) -> Value {
        let url = |subtype| {
            let port = self.cam.rtsp;
            format!("rtsp://127.0.0.1:{port}/cam/realmonitor?channel=1&subtype={subtype}")
        };
        json!({"name":"Gate","enabled":true,"credential_id":LOGIN,"settings":{"main":[],"sub":[]},
            "management":{"url":format!("http://127.0.0.1:{}/", self.cam.http),"driver":"dahua"},
            "endpoints":{"main":url(0),"sub":url(1)}})
    }
    fn put(&self, camera: &Value, condition: (&str, &str)) {
        let path = format!("/v0/cameras/{ID}");
        let headers = [("Authorization", self.owner.as_str()), condition];
        let r = self.s.request("PUT", &path, &headers, Some(camera));
        assert!(r.status < 300, "{} {}", r.status, r.json);
    }
    fn get(&self, path: &str) -> Value {
        let headers = [("Authorization", self.owner.as_str())];
        self.s.request("GET", path, &headers, None).json
    }
    fn talker(&self) -> Talker {
        let path = format!("/v0/cameras/{ID}/talk");
        let ws = self.s.socket(&path, &self.owner, "sw.talk.v0");
        timeout(&ws, 10);
        Talker { ws, talk: 0 }
    }
    fn live(&self) -> bool {
        let streams = &self.get(&format!("/v0/cameras/{ID}/health"))["value"]["streams"];
        streams["main"]["state"] == "live" && streams["sub"]["state"] == "live"
    }
    fn log(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(self.log.path().join("talk")).unwrap();
        // The last line may still be on its way.
        let lines = text.split_inclusive('\n').filter(|l| l.ends_with('\n'));
        lines.map(|l| serde_json::from_str(l).unwrap()).collect()
    }
}

struct Talker {
    ws: Ws,
    talk: u32,
}
impl Talker {
    fn send(&mut self, message: Value) {
        let text = message.to_string();
        self.ws.send(tungstenite::Message::text(text)).unwrap();
    }
    fn start(&mut self) {
        self.talk += 1;
        self.send(json!({"type":"start","talk":self.talk}));
    }
    fn stop(&mut self) {
        self.send(json!({"type":"stop","talk":self.talk}));
    }
    fn hears(&mut self) -> Value {
        loop {
            match self.ws.read().unwrap() {
                tungstenite::Message::Text(t) => return serde_json::from_str(&t).unwrap(),
                tungstenite::Message::Close(frame) => panic!("the socket closed: {frame:?}"),
                _ => {}
            }
        }
    }
    fn starts(&mut self) {
        self.start();
        let ready = json!({"type":"ready","talk":self.talk,"rate":16_000,"block_samples":320,"longest_us":60_000_000});
        assert_eq!(self.hears(), ready);
    }
    fn ends(&mut self, reason: &str) {
        let ended = json!({"type":"ended","talk":self.talk,"reason":reason});
        assert_eq!(self.hears(), ended);
    }
    /// Says one note after another, 0.4 s each, as a microphone would.
    fn say(&mut self, notes: &[f64]) {
        let start = Instant::now();
        for n in 0..notes.len() * 20 {
            let mut block = (5_000_000 + n as i64 * 20_000).to_be_bytes().to_vec();
            for i in 0..320 {
                let at = (n * 320 + i) as f64 / 16_000.0;
                let sample = (at * notes[n / 20] * std::f64::consts::TAU).sin() * 3_000.0;
                block.extend((sample as i16).to_le_bytes());
            }
            self.ws.send(tungstenite::Message::binary(block)).unwrap();
            let next = Duration::from_millis(20 * (n as u64 + 1));
            std::thread::sleep(next.saturating_sub(start.elapsed()));
        }
    }
}

/// The notes a camera got, in order, each once.
fn notes(packets: &[Vec<u8>], known: &[f64]) -> Vec<f64> {
    if packets.is_empty() {
        return vec![];
    }
    let dir = tempfile::tempdir().unwrap();
    let (rate, samples): (f64, Vec<f64>) = if cfg!(target_os = "macos") {
        // Its AAC blocks, each with the header a file needs, for the system's own decoder.
        let mut file = vec![];
        for packet in packets {
            assert_eq!(packet[1], 0x80 | 104);
            let block = &packet[16..];
            let long = block.len() + 7;
            assert_eq!(
                usize::from(packet[14]) << 5 | usize::from(packet[15]) >> 3,
                block.len()
            );
            file.extend([
                0xff,
                0xf1,
                0x60,
                0x40 | (long >> 11) as u8,
                (long >> 3) as u8,
            ]);
            file.extend([(long << 5) as u8 | 0x1f, 0xfc]);
            file.extend(block);
        }
        let (from, to) = (dir.path().join("a.aac"), dir.path().join("a.wav"));
        std::fs::write(&from, file).unwrap();
        let done = std::process::Command::new("afconvert")
            .args(["-f", "WAVE", "-d", "LEI16"])
            .args([&from, &to])
            .status();
        assert!(done.unwrap().success());
        let wav = std::fs::read(to).unwrap();
        let data = wav.windows(4).position(|w| w == b"data").unwrap() + 8;
        let samples = wav[data..].as_chunks::<2>().0.iter();
        (
            16_000.0,
            samples.map(|s| f64::from(i16::from_le_bytes(*s))).collect(),
        )
    } else {
        let expand = |byte: &u8| {
            let a = byte ^ 0x55;
            let (step, part) = (a >> 4 & 7, f64::from(a & 15) * 16.0 + 8.0);
            let size = if step == 0 {
                part
            } else {
                (part + 256.0) * f64::from(1 << (step - 1))
            };
            if a & 128 == 0 { -size } else { size }
        };
        let samples = packets.iter().flat_map(|p| p[12..].iter().map(expand));
        (8_000.0, samples.collect())
    };
    let mut heard: Vec<f64> = vec![];
    for part in samples.chunks_exact(rate as usize / 20) {
        let loud = |note: f64| {
            let (mut re, mut im) = (0.0, 0.0);
            for (n, s) in part.iter().enumerate() {
                let turn = n as f64 / rate * note * std::f64::consts::TAU;
                re += s * turn.cos();
                im += s * turn.sin();
            }
            re.hypot(im) / part.len() as f64
        };
        let (note, size) = known
            .iter()
            .map(|n| (*n, loud(*n)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap();
        // A part that is all one note, and not the edge between two.
        if size > 1_500.0 && heard.last() != Some(&note) {
            heard.push(note);
        }
    }
    heard
}

/// The times of the recorded pictures between two moments.
fn recorded(scene: &mut Scene, start: i64, end: i64) -> Vec<i64> {
    let path = format!("/v0/cameras/{ID}/coverage?stream=main&start_us={start}&end_us={end}");
    until("the recording of the talk never came", || {
        let ranges = scene.get(&path)["items"].as_array()?.clone();
        (ranges.last()?["end_us"].as_i64()? >= end)
            .then(|| assert_eq!(ranges.len(), 1, "{ranges:?}"))
    });
    let instance = scene.s.key();
    let lanes = json!({"request":1,"lanes":[{"lane":1,"camera_id":ID,"stream":"main","tracks":false,"codecs":["avc","hevc"],
        "source":{"kind":"recorded","range":{"start_us":start,"end_us":end}}}]});
    let path = media_path(&instance, "archive", &lanes);
    let mut ws = scene.s.socket(&path, &scene.owner, "sw.media.v0");
    // Nothing says that the range is over: then no more comes.
    timeout(&ws, 2);
    for (request, action) in [
        (2, json!({"op":"play","at_us":start,"rate_quarters":4})),
        (3, json!({"op":"credit","for_request":2,"pictures":60})),
    ] {
        let ask = json!({"type":"playback","lane":1,"request":request,"action":action});
        ws.send(tungstenite::Message::text(ask.to_string()))
            .unwrap();
    }
    let mut times = vec![];
    while let Ok(message) = ws.read() {
        match message {
            tungstenite::Message::Binary(data) => {
                let record = sw_wire::Record::decode(data).unwrap();
                if let Payload::Picture(p) = record.payload {
                    times.push(p.pts_us);
                }
            }
            tungstenite::Message::Close(frame) => panic!("the socket closed: {frame:?}"),
            _ => {}
        }
    }
    times
}

#[test]
fn words_arrive_in_order_as_the_camera_takes_them_and_its_recording_loses_no_picture() {
    let format = if cfg!(target_os = "macos") {
        "aac"
    } else {
        "alaw"
    };
    let mut scene = Scene::new(&["--speaker", format]);
    let now = || sw_control::now_us().unwrap();
    until("the camera never came", || scene.live().then_some(()));
    assert_eq!(scene.get("/v0/catalog")["items"][0]["value"]["talk"], true);

    // A key can't talk, whatever its person may.
    let key = scene.s.key();
    let user = scene.get("/v0/session")["user_id"].clone();
    let headers = [
        ("Authorization", scene.owner.as_str()),
        ("Idempotency-Key", &key),
    ];
    let body = json!({"user_id":user,"name":"Key","expires_us":null,"grants":[{"camera_id":ID,"live":true,"playback":true}]});
    let r = scene.s.request("POST", "/v0/keys", &headers, Some(&body));
    let token = format!("Bearer {}", r.json["token"].as_str().unwrap());
    let path = format!("/v0/cameras/{ID}/talk");
    assert_eq!(
        scene.s.try_socket(&path, &token, "sw.talk.v0").err(),
        Some(403)
    );

    let (mut one, mut two) = (scene.talker(), scene.talker());
    let from = now();
    one.starts();
    let notes_said = [500.0, 1_000.0, 1_500.0, 2_000.0];
    one.say(&notes_said);
    two.start();
    let name = scene.get(&format!("/v0/users/{}", user.as_str().unwrap()))["value"]["name"].clone();
    let busy = json!({"type":"refused","talk":1,"reason":"busy","name":name});
    assert_eq!(two.hears(), busy);
    one.stop();
    one.ends("stopped");
    // The next may at once, without a tone. Who says nothing for a second is done.
    two.starts();
    two.ends("silence");
    let to = now();
    // And whoever talks when the speaker is turned off.
    one.starts();
    let etag = format!("\"{}\"", scene.get(&format!("/v0/cameras/{ID}"))["version"]);
    let mut camera = scene.camera();
    camera["speaker"] = json!("off");
    scene.put(&camera, ("If-Match", &etag));
    one.ends("off");
    one.start();
    assert_eq!(one.hears()["reason"], "off");

    let log = until("the last talk's connection never ended", || {
        let log = scene.log();
        let over = log.iter().filter(|l| l["over"] == true).count();
        // The question, and three talks.
        (over == 4).then_some(log)
    });
    let spoken: Vec<_> = log
        .iter()
        .filter(|l| l["set_up"] == "speaker")
        .map(|l| l["connection"].clone())
        .collect();
    assert_eq!(spoken.len(), 3);
    // Whoever asks about the speaker never takes a picture, and whoever takes pictures never asks.
    for line in &log {
        let asks = |l: &&Value| l["connection"] == line["connection"] && l["asked"] == "speaker";
        assert!(line["set_up"] != "picture" || !log.iter().any(|l| asks(&l)));
    }
    let packets = |connection: &Value| -> Vec<Vec<u8>> {
        let lines = log
            .iter()
            .filter(|l| l["connection"] == *connection && !l["packet"].is_null());
        lines
            .map(|l| {
                assert_eq!(l["channel"], 10, "not where the camera listens");
                let hex = l["packet"].as_str().unwrap();
                let bytes = (0..hex.len()).step_by(2);
                bytes
                    .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
                    .collect()
            })
            .collect()
    };
    let first = packets(&spoken[0]);
    assert!(!first.is_empty());
    for pair in first.windows(2) {
        let number = |p: &[u8]| u16::from_be_bytes([p[2], p[3]]);
        let tick = |p: &[u8]| u32::from_be_bytes([p[4], p[5], p[6], p[7]]);
        let block = if cfg!(target_os = "macos") {
            1_024
        } else {
            160
        };
        assert_eq!(number(&pair[1]), number(&pair[0]).wrapping_add(1));
        assert_eq!(tick(&pair[1]), tick(&pair[0]) + block);
    }
    let known = [660.0, 880.0, 500.0, 1_000.0, 1_500.0, 2_000.0];
    assert_eq!(notes(&first, &known), known);
    assert!(
        notes(&packets(&spoken[1]), &known).is_empty(),
        "a second tone"
    );

    let talks = scene.get(&format!("/v0/cameras/{ID}/talks"));
    let talks = talks["items"].as_array().unwrap();
    assert_eq!(talks.len(), 3, "{talks:?}");
    assert!(
        talks
            .iter()
            .all(|t| t["by_name"] == name && t["by_device"] == "Test device")
    );
    let lasted = talks[2]["duration_us"].as_i64().unwrap();
    assert!((1_600_000..5_000_000).contains(&lasted), "{lasted}");

    let times = recorded(&mut scene, from, to);
    let mut gaps: Vec<_> = times.windows(2).map(|t| t[1] - t[0]).collect();
    gaps.sort_unstable();
    let usual = gaps[gaps.len() / 2];
    assert!(
        times.len() as i64 >= (to - from) / usual - 2,
        "{}",
        times.len()
    );
    assert!(gaps.iter().all(|g| *g < usual * 3 / 2), "{usual} {gaps:?}");
}

#[test]
fn a_camera_that_drops_its_recording_for_a_talk_loses_its_speaker_after_the_second() {
    let format = if cfg!(target_os = "macos") {
        "aac"
    } else {
        "alaw"
    };
    let scene = Scene::new(&["--speaker", format, "--speaker-evicts"]);
    let speaker = || scene.get(&format!("/v0/cameras/{ID}/health"))["value"]["speaker"].clone();
    let mut talker = scene.talker();
    for _ in 0..2 {
        until("the camera never came back", || scene.live().then_some(()));
        assert!(speaker()["turned_off"].is_null());
        talker.starts();
        talker.stop();
        talker.ends("stopped");
        // The recording is looked at after five.
        std::thread::sleep(Duration::from_secs(6));
    }
    assert_eq!(speaker()["turned_off"], "recording_broke");
    let camera = scene.get(&format!("/v0/cameras/{ID}"));
    assert_eq!(camera["value"]["speaker"], "off");
    talker.start();
    assert_eq!(talker.hears()["reason"], "off");
}
