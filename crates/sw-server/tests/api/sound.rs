//! Hearing a camera live across the socket, against a small camera with sound inside the test.
use super::Service;
use super::api::Ws;
use super::review1::{media_path, timeout};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use sw_wire::{Payload, Sound};

const ID: &str = "00000000-0000-4000-8000-0000000000e1";
const SDP: &str = "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=Fixture\r\nt=0 0\r\na=control:*\r\nm=video 0 RTP/AVP 96\r\n\
    a=rtpmap:96 H264/90000\r\na=fmtp:96 packetization-mode=1;sprop-parameter-sets=Z0LADNoFBn58BEAAAAMAQAAACgPFCqg=,aM4PyA==\r\n\
    a=control:track1\r\nm=audio 0 RTP/AVP 97\r\na=rtpmap:97 mpeg4-generic/16000/1\r\na=fmtp:97 streamtype=5;\
    profile-level-id=1;mode=AAC-hbr;sizelength=13;indexlength=3;indexdeltalength=3;config=1408\r\na=control:track2\r\n";

/// A camera with a picture every 64 ms and a block of AAC beside it for a connection that sets it up. Notes each request.
fn camera() -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let asked = Arc::new(Mutex::new(vec![]));
    let seen = asked.clone();
    std::thread::spawn(move || {
        for socket in listener.incoming().flatten() {
            let seen = seen.clone();
            std::thread::spawn(move || serve(socket, &seen));
        }
    });
    (port, asked)
}
fn packet(channel: u8, kind: u8, n: u16, tick: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![b'$', channel, 0, 12 + payload.len() as u8, 128, kind | 128];
    out.extend(n.to_be_bytes());
    out.extend(tick.to_be_bytes());
    out.extend([0, 0, 0, 40 + channel]);
    out.extend(payload);
    out
}
fn serve(mut socket: std::net::TcpStream, seen: &Mutex<Vec<String>>) -> Option<()> {
    let mut reader = BufReader::new(socket.try_clone().ok()?);
    let mut sound = false;
    loop {
        let mut request = String::new();
        while !request.ends_with("\r\n\r\n") {
            if reader.read_line(&mut request).ok()? == 0 {
                return None;
            }
        }
        let mut words = request.split(' ');
        let (method, track2) = (words.next()?, words.next()?.ends_with("track2"));
        let cseq = request.lines().find_map(|l| l.strip_prefix("CSeq: "))?;
        sound |= track2;
        if method == "SETUP" {
            let which = if track2 { "sound" } else { "picture" };
            seen.lock().unwrap().push(which.into());
        }
        let at = if track2 { "2-3" } else { "0-1" };
        let (headers, body) = match method {
            "DESCRIBE" => ("Content-Type: application/sdp\r\n".to_owned(), SDP),
            "SETUP" => (
                format!(
                    "Session: one;timeout=60\r\nTransport: RTP/AVP/TCP;unicast;interleaved={at}\r\n"
                ),
                "",
            ),
            _ => ("Session: one\r\n".to_owned(), ""),
        };
        let length = body.len();
        write!(
            socket,
            "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\n{headers}Content-Length: {length}\r\n\r\n{body}"
        )
        .ok()?;
        if method == "PLAY" {
            for n in 0u16.. {
                let tick = u32::from(n);
                let picture = [0x65, 0x88, 0x84, 0x3a, 0x11, 0x8a];
                socket
                    .write_all(&packet(0, 96, n, tick * 5760, &picture))
                    .ok()?;
                if sound {
                    let block = [0, 16, 0, 32, 1, 64, 32, 7];
                    socket
                        .write_all(&packet(2, 97, n, tick * 1024, &block))
                        .ok()?;
                }
                std::thread::sleep(Duration::from_millis(64));
            }
        }
    }
}

/// What came on the socket until something was found.
#[derive(Default)]
struct Heard {
    /// (epoch, sequence, time) of each picture.
    pictures: Vec<(u32, u64, i64)>,
    blocks: Vec<(u64, bool, i64)>,
    ends: usize,
    replies: Vec<Value>,
}
fn listen(w: &mut Ws, done: impl Fn(&Heard) -> bool) -> Heard {
    let mut heard = Heard::default();
    let start = Instant::now();
    while !done(&heard) {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "nothing came of it: {:?}",
            heard.replies
        );
        match w.read().unwrap() {
            tungstenite::Message::Text(t) => heard.replies.push(serde_json::from_str(&t).unwrap()),
            tungstenite::Message::Binary(data) => {
                let record = sw_wire::Record::decode(data).unwrap();
                match record.payload {
                    Payload::Picture(p) => {
                        heard.pictures.push((record.epoch, p.sequence, p.pts_us))
                    }
                    Payload::Sound(Sound::Block(b)) => {
                        assert_eq!(b.data, [1u8, 64, 32, 7][..]);
                        assert_eq!((b.rate, b.channels, b.duration_us), (16_000, 1, 64_000));
                        heard.blocks.push((b.sequence, b.reset, b.pts_us));
                    }
                    Payload::Sound(Sound::End { .. }) => heard.ends += 1,
                    _ => {}
                }
            }
            tungstenite::Message::Close(frame) => panic!("the socket closed: {frame:?}"),
            _ => {}
        }
    }
    heard
}
fn lane(sound: bool) -> Value {
    let mut lane = json!({"lane":1,"camera_id":ID,"stream":"main","source":{"kind":"live"},"tracks":false,"codecs":["avc"]});
    if sound {
        lane["sound"] = json!(true);
    }
    lane
}
fn ask(w: &mut Ws, request: u64, sound: bool) {
    let set = json!({"type":"subscribe","request":request,"lanes":[lane(sound)]});
    w.send(tungstenite::Message::Text(set.to_string().into()))
        .unwrap();
}
fn code(heard: &Heard) -> &str {
    heard.replies[0]["error"]["code"]
        .as_str()
        .unwrap_or("accepted")
}
/// The pictures went on in the same epoch, none missing.
fn unbroken(heard: &[&Heard]) {
    let pictures: Vec<_> = heard.iter().flat_map(|h| &h.pictures).collect();
    for pair in pictures.windows(2) {
        assert_eq!((pair[0].0, pair[0].1 + 1), (pair[1].0, pair[1].1));
    }
}

#[test]
fn only_a_lane_that_asks_and_may_hears_a_camera_and_its_picture_never_changes_for_it() {
    let (port, asked) = camera();
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let put = |s: &Service, version: Option<&str>, sound: Option<&str>| {
        let mut body = json!({"name":"Gate","enabled":true,"endpoints":{"main":format!("rtsp://127.0.0.1:{port}/main"),"sub":null},
            "settings":{"main":[],"sub":[]}});
        if let Some(sound) = sound {
            body["sound"] = json!(sound);
        }
        let condition = version.map_or(("If-None-Match", "*".to_owned()), |v| {
            ("If-Match", v.to_owned())
        });
        let r = s.request(
            "PUT",
            &format!("/v0/cameras/{ID}"),
            &[("Authorization", &owner), (condition.0, &condition.1)],
            Some(&body),
        );
        assert!(r.status < 300, "{} {}", r.status, r.json);
        format!("\"{}\"", r.json["version"])
    };
    let etag = put(&s, None, Some("off"));
    let open = |s: &mut Service, auth: &str, lanes: Value| {
        let instance = s.key();
        let path = media_path(&instance, "live", &json!({"request":1,"lanes":lanes}));
        let w = s.try_socket(&path, auth, "sw.media.v0")?;
        timeout(&w, 10);
        Ok::<_, u16>(w)
    };
    let mut w = open(&mut s, &owner, json!([lane(false)])).unwrap();
    listen(&mut w, |h| h.pictures.len() > 5);
    assert_eq!(
        *asked.lock().unwrap(),
        ["picture"],
        "sound was asked for while it is off"
    );
    // Off means there is nothing to hear, for an administrator too, and the picture goes on.
    ask(&mut w, 2, true);
    let refused = listen(&mut w, |h| !h.replies.is_empty() && h.pictures.len() > 5);
    assert_eq!(code(&refused), "unsupported_feature");
    let etag = put(&s, Some(&etag), Some("live"));
    // The camera is connected to anew, with its sound, which nobody gets who didn't ask.
    let start = Instant::now();
    while asked.lock().unwrap().last().unwrap() != "sound" {
        assert!(start.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(20));
    }
    let silent = listen(&mut w, |h| h.pictures.len() > 40);
    assert_eq!((silent.blocks.len(), silent.ends), (0, 0));

    // Two people who may watch: one may hear as well.
    let person = |s: &mut Service, id: &str, sound: bool| {
        let r = s.request("PUT", &format!("/v0/users/{id}"),
            &[("Authorization", &owner), ("If-None-Match", "*")],
            Some(&json!({"name":"Person","role":"viewer","grants":[{"camera_id":ID,"live":true,"playback":true,"sound":sound}]})));
        assert_eq!(r.status, 201, "{}", r.json);
        let action = s.key();
        let r = s.request("POST", "/v0/keys", &[("Authorization", &owner), ("Idempotency-Key", &action)],
            Some(&json!({"user_id":id,"name":"Key","expires_us":null,"grants":[{"camera_id":ID,"live":true,"playback":true,"sound":true}]})));
        assert_eq!(r.status, 201, "{}", r.json);
        format!("Bearer {}", r.json["token"].as_str().unwrap())
    };
    let watcher = person(&mut s, "00000000-0000-4000-8000-0000000000f1", false);
    let listener = "00000000-0000-4000-8000-0000000000f2";
    let hearing = person(&mut s, listener, true);
    assert!(open(&mut s, &watcher, json!([lane(true)])).is_err());
    let mut watching = open(&mut s, &watcher, json!([lane(false)])).unwrap();
    listen(&mut watching, |h| !h.pictures.is_empty());
    ask(&mut watching, 2, true);
    let refused = listen(&mut watching, |h| {
        h.replies.iter().any(|r| r["request"] == 2) && h.pictures.len() > 5
    });
    assert_eq!(
        refused.replies.last().unwrap()["error"]["code"],
        "forbidden"
    );
    assert!(refused.blocks.is_empty());

    let mut w = open(&mut s, &hearing, json!([lane(false)])).unwrap();
    let before = listen(&mut w, |h| h.pictures.len() > 5);
    ask(&mut w, 2, true);
    let on = listen(&mut w, |h| h.blocks.len() > 20 && h.pictures.len() > 20);
    assert_eq!(code(&on), "accepted");
    unbroken(&[&before, &on]);
    assert!(
        on.blocks[0].1 && on.blocks[1..].iter().all(|b| !b.1),
        "the format comes once"
    );
    assert!(on.blocks.windows(2).all(|b| b[0].0 + 1 == b[1].0));
    // On the pictures' clock: each block was sent with its picture, and says it began a block's length earlier at most.
    let (last_block, last_picture) = (on.blocks.last().unwrap().2, on.pictures.last().unwrap().2);
    assert!(
        (last_picture - last_block).abs() < 300_000,
        "{last_picture} {last_block}"
    );
    // Off again, and on, with the picture untouched.
    ask(&mut w, 3, false);
    let turned_off = listen(&mut w, |h| !h.replies.is_empty());
    let off = listen(&mut w, |h| h.pictures.len() > 10);
    assert!(off.blocks.is_empty());
    ask(&mut w, 4, true);
    let again = listen(&mut w, |h| h.blocks.len() > 3);
    assert!(again.blocks[0].1);
    unbroken(&[&on, &turned_off, &off, &again]);

    // The permission is taken away while it is heard: one last word, then only the picture, on the same lane.
    let r = s.request(
        "GET",
        &format!("/v0/users/{listener}"),
        &[("Authorization", &owner)],
        None,
    );
    let mut user = r.json["value"].clone();
    user["grants"][0]["sound"] = json!(false);
    let r2 = s.request(
        "PUT",
        &format!("/v0/users/{listener}"),
        &[
            ("Authorization", &owner),
            ("If-Match", &format!("\"{}\"", r.json["version"])),
        ],
        Some(&user),
    );
    assert_eq!(r2.status, 200, "{}", r2.json);
    let withdrawn = listen(&mut w, |h| h.ends > 0);
    let after = listen(&mut w, |h| h.pictures.len() > 15);
    assert!(after.blocks.is_empty());
    // Asked for again it is checked again: refused as long as it is withdrawn, and heard once it is given back.
    ask(&mut w, 5, true);
    let asked_again = listen(&mut w, |h| !h.replies.is_empty());
    assert_eq!(code(&asked_again), "forbidden");
    user["grants"][0]["sound"] = json!(true);
    let r3 = s.request(
        "PUT",
        &format!("/v0/users/{listener}"),
        &[
            ("Authorization", &owner),
            ("If-Match", &format!("\"{}\"", r2.json["version"])),
        ],
        Some(&user),
    );
    assert_eq!(r3.status, 200, "{}", r3.json);
    let given = listen(&mut w, |h| h.pictures.len() > 5);
    assert!(given.blocks.is_empty(), "nobody asked yet");
    ask(&mut w, 6, true);
    let back = listen(&mut w, |h| h.blocks.len() > 3);
    assert_eq!(code(&back), "accepted");
    assert!(back.blocks[0].1);
    unbroken(&[&again, &withdrawn, &after, &asked_again, &given, &back]);

    // Recordings have none.
    let mut recorded = lane(true);
    recorded["source"] = json!({"kind":"recorded","range":{"start_us":1,"end_us":60_000_000}});
    let instance = s.key();
    let path = media_path(
        &instance,
        "archive",
        &json!({"request":1,"lanes":[recorded]}),
    );
    assert!(s.try_socket(&path, &owner, "sw.media.v0").is_err());

    // A write that says nothing of it, as an older app's, leaves it on. Turned off on the camera's page, the camera is
    // connected to without it.
    let etag = put(&s, Some(&etag), None);
    assert_eq!(asked.lock().unwrap().last().unwrap(), "sound");
    put(&s, Some(&etag), Some("off"));
    let start = Instant::now();
    while asked.lock().unwrap().last().unwrap() != "picture" {
        assert!(start.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(20));
    }
}
