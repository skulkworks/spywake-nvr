//! The archive producer is fixture setup only. All protocol observations are from the real TLS listener.
use super::{Service, api::Ws, media_socket, ws_json};
use serde_json::{Value, json};
use std::sync::Arc;
use sw_media::{AccessUnit, Parameters, StreamKey, StreamKind, UnitSink};

const A: &str = "00000000-0000-4000-8000-000000000002";
const B: &str = "00000000-0000-4000-8000-000000000003";
const INSTANCE: &str = "00000000-0000-4000-8000-000000000004";
fn create(s: &Service, auth: &str, id: &str, url: Option<&str>) -> Value {
    // A camera with no endpoints records nothing; it stays enabled, since a Disabled camera's video is refused.
    let v = json!({"name":"Fixture","enabled":true,"endpoints":{"main":url,"sub":url},"settings":{"main":[],"sub":[]}});
    assert_eq!(
        s.request(
            "PUT",
            &format!("/v0/cameras/{id}"),
            &[("Authorization", auth), ("If-None-Match", "*")],
            Some(&v)
        )
        .status,
        201
    );
    v
}
fn seed(s: &mut Service, auth: &str) -> i64 {
    create(s, auth, A, None);
    create(s, auth, B, None);
    s.stop();
    let root = s.dir.path().join("footage");
    let mut archive = sw_store::Archive::open(sw_store::Config {
        volume: Some(sw_store::initialize(&root).unwrap()),
        root,
        index: s.dir.path().join("index.db"),
        segment_seconds: 60,
        quota_bytes: None,
        retention: Default::default(),
        removing: Default::default(),
    })
    .unwrap();
    let base = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        * 1_000_000
        - 60_000_000;
    let init = include_bytes!("../../../sw-store/tests/synthetic-avc.init");
    let at = init.windows(4).rposition(|p| p == b"avc1").unwrap() - 4;
    let len = u32::from_be_bytes(init[at..at + 4].try_into().unwrap()) as usize;
    let params = Arc::new(Parameters {
        codec: sw_media::Codec::H264,
        width: 640,
        height: 360,
        sample_entry: init[at..at + len].to_vec().into(),
    });
    for (id, n) in [(A, 621), (B, 400)] {
        let key = StreamKey::new(id, StreamKind::Main).unwrap();
        let w = archive.writer(&key, false).unwrap();
        for seq in 0..n {
            let gap = id == B && seq >= 200;
            if id == B && seq == 200 {
                w.discontinuity().unwrap();
            }
            let wall = base + seq as i64 * 50_000 + if gap { 10_000_000 } else { 0 };
            w.push(AccessUnit {
                parameters: params.clone(),
                key: seq == 0 || (id == A && seq == 600) || (id == B && seq == 200),
                wall_us: wall,
                arrival_us: wall,
                sequence: seq,
                camera_tick: (wall - base) * 9 / 100,
                nominal_ticks: 4500,
                data: vec![0, 0, 0, 2, 0x65, 1].into(),
            })
            .unwrap();
        }
        archive.close_writer(&key).unwrap();
    }
    archive.shutdown().unwrap();
    drop(archive);
    s.restart(true);
    base
}
fn socket(s: &Service, auth: &str, id: &str, base: i64) -> Ws {
    let set = json!({"request":2,"lanes":[{"lane":2,"camera_id":id,"stream":"main","source":{"kind":"recorded","range":{"start_us":base,"end_us":base+40_000_000}},"tracks":false,"codecs":["avc"]}]});
    let mut socket = media_socket(s, auth, "archive", &set, INSTANCE);
    assert_eq!(ws_json(&mut socket), json!({"type":"accepted","request":2}));
    socket
}
fn send(w: &mut Ws, v: &Value) {
    w.send(tungstenite::Message::text(v.to_string())).unwrap();
}
fn action(w: &mut Ws, request: u64, v: Value) {
    send(
        w,
        &json!({"type":"playback","lane":2,"request":request,"action":v}),
    );
}
fn record(w: &mut Ws) -> sw_wire::Record {
    let message = w.read().unwrap();
    assert!(message.is_binary(), "expected media, got {message}");
    sw_wire::Record::decode(message.into_data()).unwrap()
}
fn adjust(v: &mut Value, base: i64) {
    if let Some(obj) = v.as_object_mut() {
        for (k, v) in obj {
            if matches!(
                k.as_str(),
                "at_us" | "from_us" | "target_us" | "start_us" | "end_us" | "pts_us"
            ) {
                *v = (base + v.as_i64().unwrap()).into();
            } else {
                adjust(v, base);
            }
        }
    }
}
fn replay(w: &mut Ws, raw: &str, base: i64) {
    let steps: Vec<Value> = serde_json::from_str(raw).unwrap();
    for mut step in steps {
        adjust(&mut step, base);
        if let Some(v) = step.get("client") {
            send(w, v);
        } else if let Some(v) = step.get("server") {
            let r = ws_json(w);
            if v["type"] == "rejected" {
                assert_eq!(r["error"]["code"], v["error"]["code"]);
                assert_eq!(r["request"], v["request"]);
            } else {
                assert_eq!(&r, v);
            }
        } else {
            let r = record(w);
            let v = step.get("timing").or(step.get("picture")).unwrap();
            assert_eq!(r.lane as u64, v["lane"].as_u64().unwrap());
            assert_eq!(r.epoch as u64, v["epoch"].as_u64().unwrap());
            match r.payload {
                sw_wire::Payload::Timing { .. } => assert!(step.get("timing").is_some()),
                sw_wire::Payload::Picture(p) => {
                    assert_eq!(p.sequence, v["sequence"].as_u64().unwrap());
                    assert_eq!(p.pts_us, v["pts_us"].as_i64().unwrap());
                    assert_eq!(
                        p.reset && p.key && !p.config.is_empty(),
                        v["configured_reset"].as_bool().unwrap()
                    );
                }
                _ => panic!("unexpected overlay"),
            }
        }
    }
}
fn prime(w: &mut Ws, base: i64, sequence: u64) {
    action(
        w,
        3,
        json!({"op":"play","at_us":base+sequence as i64*50_000,"rate_quarters":4,"exact_start":true}),
    );
    let p = ws_json(w);
    assert_eq!(p["preroll_pictures"], sequence);
}
#[test]
fn archive_transcripts_and_export() {
    let mut s = Service::new();
    let (_, auth) = s.owner();
    let base = seed(&mut s, &auth);
    // Establish the first epoch on a distinct binding request counter: the example begins at epoch 2.
    let set = json!({"request":0,"lanes":[{"lane":2,"camera_id":A,"stream":"main","source":{"kind":"recorded","range":{"start_us":base,"end_us":base+40_000_000}},"tracks":false,"codecs":["avc"]}]});
    let mut w = media_socket(&s, &auth, "archive", &set, INSTANCE);
    ws_json(&mut w);
    action(&mut w, 1, json!({"op":"scrub","at_us":base+30_000_000}));
    assert_eq!(ws_json(&mut w)["type"], "positioned");
    record(&mut w);
    record(&mut w);
    replay(
        &mut w,
        include_str!("../../../sw-api/fixtures/backward-step.json"),
        base,
    );
    // Fixture request numbers need room for the extra credit commands used to set up their starting state.
    for (id, target, extra, file) in [
        (
            A,
            400,
            0,
            include_str!("../../../sw-api/fixtures/deep-resume.json"),
        ),
        (
            B,
            199,
            2,
            include_str!("../../../sw-api/fixtures/play-gap.json"),
        ),
    ] {
        let mut w = socket(&s, &auth, id, base);
        prime(&mut w, base, target);
        let mut left = target + 1;
        let mut next = 4;
        while left > 0 {
            let n = left.min(64);
            let final_grant = n == left;
            action(
                &mut w,
                next,
                json!({"op":"credit","for_request":3,"pictures":n+if final_grant{extra as u64}else{0}}),
            );
            assert_eq!(ws_json(&mut w)["type"], "accepted");
            if next == 4 {
                record(&mut w);
            }
            for _ in 0..n - u64::from(final_grant) {
                record(&mut w);
            }
            left -= n;
            next += 1;
        }
        let mut fixture: Vec<Value> = serde_json::from_str(file).unwrap();
        fn offset(v: &mut Value, n: u64) {
            if let Some(o) = v.as_object_mut() {
                for (k, v) in o {
                    if matches!(k.as_str(), "request" | "for_request")
                        && v.as_u64().is_some_and(|r| r >= 4)
                    {
                        *v = (v.as_u64().unwrap() + n).into();
                    } else {
                        offset(v, n);
                    }
                }
            }
        }
        for step in &mut fixture {
            offset(step, next - 4);
        }
        replay(&mut w, &serde_json::to_string(&fixture).unwrap(), base);
    }
    // An export starting inside a picture (75 ms is inside the one at 50 ms) starts at the key at 0 and holds every
    // picture to the end, each complete.
    let path = format!(
        "/v0/cameras/{A}/export?stream=main&start_us={}&end_us={}",
        base + 75_000,
        base + 1_000_000
    );
    let r = s.request("GET", &path, &[("Authorization", &auth)], None);
    assert_eq!(r.status, 200);
    assert_eq!(r.header("Content-Type"), Some("video/mp4"));
    assert_eq!(
        r.header("Content-Length")
            .unwrap()
            .parse::<usize>()
            .unwrap(),
        r.bytes.len()
    );
    let start: i64 = r.header("X-Start-Us").unwrap().parse().unwrap();
    let end: i64 = r.header("X-End-Us").unwrap().parse().unwrap();
    assert_eq!((start, end), (base, base + 1_000_000));
    let (timescale, samples) = super::review2::fragments(&r.bytes);
    assert_eq!(samples.len(), 20);
    assert!(
        samples
            .iter()
            .all(|s| u64::from(s.1) == u64::from(timescale) / 20)
    );
    for (n, (_, _, bytes)) in samples.iter().enumerate() {
        assert_eq!(bytes.as_slice(), &[0, 0, 0, 2, 0x65, 1], "picture {n}");
    }
}
#[test]
fn raced_omission_replays_lane_reuse() {
    let mut s = Service::new();
    let (_, auth) = s.owner();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("rtsp://{}/fixture", listener.local_addr().unwrap());
    let mut a = create(&s, &auth, A, Some(&endpoint));
    create(&s, &auth, B, Some(&endpoint));
    let set: Value =
        serde_json::from_str(include_str!("../../../sw-api/fixtures/subscription.json")).unwrap();
    let mut w = media_socket(&s, &auth, "live", &set, INSTANCE);
    ws_json(&mut w);
    // Camera A's stream goes away (disabling it would close the lane with `disabled` instead).
    a["endpoints"] = json!({"main": null, "sub": null});
    assert_eq!(
        s.request(
            "PUT",
            &format!("/v0/cameras/{A}"),
            &[("Authorization", &auth), ("If-Match", "\"1\"")],
            Some(&a)
        )
        .status,
        200
    );
    replay(
        &mut w,
        include_str!("../../../sw-api/fixtures/lane-reuse.json"),
        0,
    );
}
