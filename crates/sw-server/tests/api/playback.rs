//! Recorded playback over the real TLS listener: key-only play, steps and seeks of each kind, scrub queueing, credit
//! limits, gaps, idle lanes, codec refusal and footage on more than one location. The archive is written directly as
//! fixture setup.
use super::review1::timeout;
use super::{Service, api::Ws, media_socket, ws_json};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use sw_media::{AccessUnit, Parameters, StreamKey, StreamKind, UnitSink};

const CAMERA: &str = "00000000-0000-4000-8000-0000000000c1";
const SECOND: &str = "11111111-0000-4000-8000-000000000031";
/// Every picture lasts 50 ms.
const FRAME: i64 = 50_000;
/// The lane's interval runs from the fixture's base for 40 s.
const SPAN: i64 = 40_000_000;

fn parameters() -> Arc<Parameters> {
    let init = include_bytes!("../../../sw-store/tests/synthetic-avc.init");
    let at = init.windows(4).rposition(|p| p == b"avc1").unwrap() - 4;
    let len = u32::from_be_bytes(init[at..at + 4].try_into().unwrap()) as usize;
    Arc::new(Parameters {
        codec: sw_media::Codec::H264,
        width: 640,
        height: 360,
        sample_entry: init[at..at + len].to_vec().into(),
    })
}

/// Write `pictures` (sequence, offset from `base`, key) for the camera's main stream into the archive at `root`,
/// indexed in `index`. A jump of more than a second starts a new run.
fn write(
    root: &std::path::Path,
    index: &std::path::Path,
    base: i64,
    pictures: &[(u64, i64, bool)],
) {
    write_stream(root, index, base, pictures, StreamKind::Main);
}
/// As `write`, for either stream of the camera.
fn write_stream(
    root: &std::path::Path,
    index: &std::path::Path,
    base: i64,
    pictures: &[(u64, i64, bool)],
    kind: StreamKind,
) {
    write_camera(root, index, base, pictures, kind, &[CAMERA]);
}
/// Opens the fixture archive, waiting for its writer lock if something still holds it. The lock is held by the open
/// file, and a file this process closed a moment ago can stay locked until a server another test thread is starting has
/// finished its `exec` (the child inherits every open file until then), a few milliseconds that a busy machine stretches.
/// Nothing else holds the lock in these tests, so a lock refused for ten seconds is a real fault and fails.
fn open_archive(root: &std::path::Path, index: &std::path::Path) -> sw_store::Archive {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        match sw_store::Archive::open(sw_store::Config {
            volume: Some(sw_store::initialize(root).unwrap()),
            root: root.to_owned(),
            index: index.to_owned(),
            segment_seconds: 60,
            quota_bytes: None,
            retention: Default::default(),
            removing: Default::default(),
        }) {
            Err(sw_store::Error::Io(e))
                if e.kind() == std::io::ErrorKind::WouldBlock
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            other => return other.unwrap(),
        }
    }
}
/// As `write_stream`, for the main or sub stream of each of `cameras`, through one open of the archive.
fn write_camera(
    root: &std::path::Path,
    index: &std::path::Path,
    base: i64,
    pictures: &[(u64, i64, bool)],
    kind: StreamKind,
    cameras: &[&str],
) {
    write_sized(root, index, base, pictures, kind, cameras, 1);
}
/// As `write_camera`, each picture carrying `payload` bytes after its NAL header.
pub(super) fn write_sized(
    root: &std::path::Path,
    index: &std::path::Path,
    base: i64,
    pictures: &[(u64, i64, bool)],
    kind: StreamKind,
    cameras: &[&str],
    payload: usize,
) {
    let mut archive = open_archive(root, index);
    let params = parameters();
    for camera in cameras {
        let key = StreamKey::new(camera, kind).unwrap();
        let w = archive.writer(&key, false).unwrap();
        for (i, &(sequence, at, key)) in pictures.iter().enumerate() {
            if i > 0 && pictures[i - 1].1 + 1_000_000 < at {
                w.discontinuity().unwrap();
            }
            w.push(AccessUnit {
                parameters: params.clone(),
                key,
                wall_us: base + at,
                arrival_us: base + at,
                sequence,
                camera_tick: at * 9 / 100,
                nominal_ticks: 4500,
                data: {
                    let mut data = ((payload + 1) as u32).to_be_bytes().to_vec();
                    data.push(if key { 0x65 } else { 0x41 });
                    data.resize(data.len() + payload, 1);
                    data.into()
                },
            })
            .unwrap();
        }
        drop(w);
        archive.close_writer(&key).unwrap();
    }
    archive.shutdown().unwrap();
}

/// The fixture camera: enabled with no endpoints, so nothing is ingested and its footage plays (a Disabled camera's
/// video is refused).
fn camera(s: &Service, owner: &str) {
    let v = json!({"name":"Fixture","enabled":true,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}});
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{CAMERA}"),
        &[("Authorization", owner), ("If-None-Match", "*")],
        Some(&v),
    );
    assert_eq!(r.status, 201, "{}", r.json);
}

/// The fixture's two runs. The first holds sequences 0 to 299 from 0 s to 15 s with keys at 0, 150 and 290, so a
/// picture late in the 150 group costs more than the 128-picture decode budget. The second holds sequences 300 to 399
/// from 25 s to 30 s with a key every 25 pictures. The lane's interval ends at 40 s.
pub(super) fn timeline() -> Vec<(u64, i64, bool)> {
    let mut pictures: Vec<_> = (0..300u64)
        .map(|n| (n, n as i64 * FRAME, matches!(n, 0 | 150 | 290)))
        .collect();
    pictures.extend((300..400u64).map(|n| (n, 25_000_000 + (n as i64 - 300) * FRAME, n % 25 == 0)));
    pictures
}
fn at(sequence: u64) -> i64 {
    if sequence < 300 {
        sequence as i64 * FRAME
    } else {
        25_000_000 + (sequence as i64 - 300) * FRAME
    }
}

/// A service holding the fixture on its default location. Returns the base time.
fn seeded(env: &[(&str, &str)]) -> (Service, String, i64) {
    let mut s = Service::with_env(env);
    let (_, owner) = s.owner();
    camera(&s, &owner);
    s.stop();
    let base = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        * 1_000_000
        - 120_000_000;
    let root = s.dir.path().join("footage");
    let index = s.dir.path().join("index.db");
    write(&root, &index, base, &timeline());
    s.restart(true);
    (s, owner, base)
}

/// An archive socket with lane 1 bound to `start..end` of the camera's main stream, accepting `codecs`.
fn lane(s: &mut Service, owner: &str, start: i64, end: i64, codecs: Value) -> Ws {
    let set = json!({"request":1,"lanes":[{"lane":1,"camera_id":CAMERA,"stream":"main","source":{"kind":"recorded","range":{"start_us":start,"end_us":end}},"tracks":false,"codecs":codecs}]});
    let instance = s.key();
    let mut w = media_socket(s, owner, "archive", &set, &instance);
    timeout(&w, 10);
    assert_eq!(ws_json(&mut w)["type"], "accepted");
    w
}
fn command(w: &mut Ws, request: u64, action: Value) {
    let v = json!({"type":"playback","lane":1,"request":request,"action":action});
    w.send(tungstenite::Message::text(v.to_string())).unwrap();
}
fn credit(w: &mut Ws, request: u64, for_request: u64, pictures: u64) {
    command(
        w,
        request,
        json!({"op":"credit","for_request":for_request,"pictures":pictures}),
    );
}

/// One message from the server: a text reply, or a picture's sequence, presentation time and whether it is a
/// configured reset. Timing records are skipped.
#[derive(Debug, PartialEq)]
enum Got {
    Text(Value),
    Picture {
        sequence: u64,
        pts_us: i64,
        reset: bool,
    },
}
fn next(w: &mut Ws) -> Got {
    loop {
        match w.read().unwrap() {
            tungstenite::Message::Text(t) => return Got::Text(serde_json::from_str(&t).unwrap()),
            tungstenite::Message::Binary(b) => match sw_wire::Record::decode(b).unwrap().payload {
                sw_wire::Payload::Picture(p) => {
                    return Got::Picture {
                        sequence: p.sequence,
                        pts_us: p.pts_us,
                        reset: p.reset && p.key && !p.config.is_empty(),
                    };
                }
                sw_wire::Payload::Timing { .. } => {}
                other => panic!("unexpected record {other:?}"),
            },
            tungstenite::Message::Ping(_) | tungstenite::Message::Pong(_) => {}
            other => panic!("unexpected message {other:?}"),
        }
    }
}
fn reply(w: &mut Ws) -> Value {
    match next(w) {
        Got::Text(v) => v,
        other => panic!("expected a reply, got {other:?}"),
    }
}
/// The sequences of the next `n` pictures, which must follow without any reply between them.
fn pictures(w: &mut Ws, n: usize) -> Vec<u64> {
    (0..n)
        .map(|_| match next(w) {
            Got::Picture { sequence, .. } => sequence,
            other => panic!("expected a picture, got {other:?}"),
        })
        .collect()
}
fn positioned(v: &Value) -> (String, i64, u64, u64) {
    assert_eq!(v["type"], "positioned", "{v}");
    (
        v["precision"].as_str().unwrap().to_owned(),
        v["target_us"].as_i64().unwrap(),
        v["sequence"].as_u64().unwrap(),
        v["preroll_pictures"].as_u64().unwrap(),
    )
}
fn gap(v: &Value, base: i64) -> (i64, i64) {
    assert_eq!(v["type"], "gap", "{v}");
    (
        v["start_us"].as_i64().unwrap() - base,
        v["end_us"].as_i64().unwrap() - base,
    )
}
fn rejected(v: &Value, request: u64) -> String {
    assert_eq!(v["type"], "rejected", "{v}");
    assert_eq!(v["request"], request, "{v}");
    v["error"]["code"].as_str().unwrap().to_owned()
}
/// Nothing arrives on `w` for a second.
fn quiet(w: &mut Ws) {
    timeout(w, 1);
    match w.read() {
        Err(tungstenite::Error::Io(e))
            if matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) => {}
        other => panic!("expected nothing, got {other:?}"),
    }
    timeout(w, 10);
}

/// Key-only play above four times speed delivers only keys, each a configured reset, crossing the gap with a Gap reply,
/// and ends the lane at the interval's last key. An exact start or a sequence is refused above four times speed.
#[test]
fn key_only_fast_play_delivers_only_keys_and_refuses_an_exact_start() {
    let (mut s, owner, base) = seeded(&[]);
    let mut w = lane(&mut s, &owner, base, base + SPAN, json!(["avc"]));
    command(
        &mut w,
        2,
        json!({"op":"play","at_us":base + 1_000_000,"rate_quarters":32,"exact_start":true}),
    );
    assert_eq!(rejected(&reply(&mut w), 2), "invalid_value");
    command(
        &mut w,
        3,
        json!({"op":"play","at_us":base + 1_000_000,"rate_quarters":20,"sequence":20}),
    );
    assert_eq!(rejected(&reply(&mut w), 3), "invalid_value");
    command(
        &mut w,
        4,
        json!({"op":"play","at_us":base + 1_000_000,"rate_quarters":32}),
    );
    let (precision, target, sequence, preroll) = positioned(&reply(&mut w));
    assert_eq!(
        (precision.as_str(), target - base, sequence, preroll),
        ("nearest_key", at(150), 150, 0)
    );
    credit(&mut w, 5, 4, 64);
    assert_eq!(reply(&mut w)["type"], "accepted");
    let mut keys = vec![];
    let mut gaps = vec![];
    loop {
        match next(&mut w) {
            Got::Picture {
                sequence, reset, ..
            } => {
                assert!(reset, "picture {sequence} is not a configured reset");
                keys.push(sequence);
            }
            Got::Text(v) if v["type"] == "gap" => gaps.push((gap(&v, base), keys.len())),
            Got::Text(v) => {
                assert_eq!(v, json!({"type":"closed","lane":1,"reason":"ended"}));
                break;
            }
        }
    }
    assert_eq!(keys, vec![150, 290, 300, 325, 350, 375]);
    assert_eq!(gaps, vec![((15_000_000, 25_000_000), 2)]);
}

/// Steps of each kind: forward and backward by one picture with its pre-roll, across the gap, and the fall back to a
/// key when the exact picture would cost more than the decode budget, in either direction. A step from a picture that
/// is not there, or before the first, is refused.
#[test]
fn steps_of_each_kind() {
    let (mut s, owner, base) = seeded(&[]);
    let mut w = lane(&mut s, &owner, base, base + SPAN, json!(["avc"]));
    let counter = std::cell::Cell::new(1u64);
    let request = || {
        counter.set(counter.get() + 1);
        counter.get()
    };
    let step = |w: &mut Ws, from: u64, forward: bool| {
        let request = request();
        let direction = if forward { "forward" } else { "backward" };
        command(
            w,
            request,
            json!({"op":"step","from_us":base + at(from),"sequence":from,"direction":direction}),
        );
        request
    };
    // Forward from 10 to 11: the twelve pictures from the key, the last being the target, then the lane pauses.
    let r = step(&mut w, 10, true);
    let (precision, target, sequence, preroll) = positioned(&reply(&mut w));
    assert_eq!(
        (precision.as_str(), target - base, sequence, preroll),
        ("exact", at(11), 11, 11)
    );
    credit(&mut w, request(), r, 20);
    assert_eq!(reply(&mut w)["type"], "accepted");
    assert_eq!(pictures(&mut w, 12), (0..12).collect::<Vec<_>>());
    quiet(&mut w);
    let late = request();
    credit(&mut w, late, r, 1);
    assert_eq!(rejected(&reply(&mut w), late), "conflict");
    // Backward from 11 to 10.
    let r = step(&mut w, 11, false);
    assert_eq!(
        positioned(&reply(&mut w)),
        ("exact".into(), base + at(10), 10, 10)
    );
    credit(&mut w, request(), r, 11);
    assert_eq!(reply(&mut w)["type"], "accepted");
    assert_eq!(pictures(&mut w, 11), (0..11).collect::<Vec<_>>());
    // Forward across the gap from the first run's last picture to the second run's key.
    let r = step(&mut w, 299, true);
    assert_eq!(
        positioned(&reply(&mut w)),
        ("exact".into(), base + at(300), 300, 0)
    );
    assert_eq!(gap(&reply(&mut w), base), (15_000_000, 25_000_000));
    credit(&mut w, request(), r, 1);
    assert_eq!(reply(&mut w)["type"], "accepted");
    assert_eq!(pictures(&mut w, 1), vec![300]);
    // Backward across the gap.
    let r = step(&mut w, 300, false);
    assert_eq!(
        positioned(&reply(&mut w)),
        ("exact".into(), base + at(299), 299, 9)
    );
    assert_eq!(gap(&reply(&mut w), base), (15_000_000, 25_000_000));
    credit(&mut w, request(), r, 10);
    assert_eq!(reply(&mut w)["type"], "accepted");
    assert_eq!(pictures(&mut w, 10), (290..300).collect::<Vec<_>>());
    // Forward from 280: 281 would need 132 pictures, so the step lands on the next key.
    let r = step(&mut w, 280, true);
    assert_eq!(
        positioned(&reply(&mut w)),
        ("decode_limit".into(), base + at(290), 290, 0)
    );
    credit(&mut w, request(), r, 1);
    assert_eq!(reply(&mut w)["type"], "accepted");
    assert_eq!(pictures(&mut w, 1), vec![290]);
    // Backward from 290: 289 would need 140 pictures, so the step lands on the previous key.
    step(&mut w, 290, false);
    assert_eq!(
        positioned(&reply(&mut w)),
        ("decode_limit".into(), base + at(150), 150, 0)
    );
    // A step back from the first picture, and a step from a picture that is not there.
    let r = step(&mut w, 0, false);
    assert_eq!(rejected(&reply(&mut w), r), "range_end");
    let r = request();
    command(
        &mut w,
        r,
        json!({"op":"step","from_us":base + at(10),"sequence":11,"direction":"forward"}),
    );
    assert_eq!(rejected(&reply(&mut w), r), "range_gap");
}

/// Seeks of each kind: inside coverage, into a gap (nearest edge, the earlier one on a tie), past the decode budget,
/// past the last picture, and outside the interval.
#[test]
fn seeks_of_each_kind() {
    let (mut s, owner, base) = seeded(&[]);
    let mut w = lane(&mut s, &owner, base, base + SPAN, json!(["avc"]));
    let counter = std::cell::Cell::new(1u64);
    let request = || {
        counter.set(counter.get() + 1);
        counter.get()
    };
    let seek = |w: &mut Ws, offset: i64| {
        let request = request();
        command(w, request, json!({"op":"seek","at_us":base + offset}));
        request
    };
    // Inside coverage: the picture showing at 1.01 s, after its 20 pictures of pre-roll.
    let r = seek(&mut w, 1_010_000);
    assert_eq!(
        positioned(&reply(&mut w)),
        ("exact".into(), base + at(20), 20, 20)
    );
    credit(&mut w, request(), r, 21);
    assert_eq!(reply(&mut w)["type"], "accepted");
    assert_eq!(pictures(&mut w, 21), (0..21).collect::<Vec<_>>());
    quiet(&mut w);
    // Into the gap at 23 s: the second run's first picture is nearer.
    seek(&mut w, 23_000_000);
    assert_eq!(
        positioned(&reply(&mut w)),
        ("gap_edge".into(), base + at(300), 300, 0)
    );
    assert_eq!(gap(&reply(&mut w), base), (15_000_000, 25_000_000));
    // Exactly between the edges: the earlier one.
    let middle = (at(299) + at(300)) / 2;
    seek(&mut w, middle);
    assert_eq!(
        positioned(&reply(&mut w)),
        ("gap_edge".into(), base + at(299), 299, 9)
    );
    assert_eq!(gap(&reply(&mut w), base), (15_000_000, 25_000_000));
    // At 14 s the picture would need 131 pictures: the nearest key instead.
    let r = seek(&mut w, 14_000_000);
    assert_eq!(
        positioned(&reply(&mut w)),
        ("decode_limit".into(), base + at(290), 290, 0)
    );
    credit(&mut w, request(), r, 1);
    assert_eq!(reply(&mut w)["type"], "accepted");
    assert_eq!(pictures(&mut w, 1), vec![290]);
    // Past the last picture: the last picture, as a gap edge.
    seek(&mut w, 35_000_000);
    assert_eq!(
        positioned(&reply(&mut w)),
        ("gap_edge".into(), base + at(399), 399, 24)
    );
    assert_eq!(gap(&reply(&mut w), base), (30_000_000, SPAN));
    // Outside the interval.
    let r = seek(&mut w, SPAN + 1_000_000);
    assert_eq!(rejected(&reply(&mut w), r), "range_end");
}

/// A scrub shows the nearest key without credit. While one is being delivered, the next waits, a later one replaces
/// it (superseded), and the waiting one runs once the first is shown; a Pause or a Subscribe that drops the lane
/// cancels a waiting scrub. A scrub into a gap lands on the nearest picture and waits for credit for its pre-roll.
#[test]
fn scrubs_queue_one_behind_the_one_shown_and_a_later_one_supersedes() {
    let (mut s, owner, base) = seeded(&[]);
    let stall = s.dir.path().join("fixture-footage-stall");
    let mut w = lane(&mut s, &owner, base, base + SPAN, json!(["avc"]));
    command(&mut w, 2, json!({"op":"scrub","at_us":base + 1_010_000}));
    assert_eq!(
        positioned(&reply(&mut w)),
        ("nearest_key".into(), base, 0, 0)
    );
    assert_eq!(pictures(&mut w, 1), vec![0]);
    quiet(&mut w);
    // While the footage threads are held, a scrub and two more arrive: the first is positioned once the threads answer,
    // the second waits behind it and is replaced by the third.
    let held = |w: &mut Ws, commands: &[(u64, Value)]| {
        std::fs::write(&stall, b"").unwrap();
        for (request, action) in commands {
            command(w, *request, action.clone());
        }
        std::thread::sleep(Duration::from_millis(300));
        std::fs::remove_file(&stall).unwrap();
    };
    held(
        &mut w,
        &[
            (3, json!({"op":"scrub","at_us":base + 7_400_000})),
            (4, json!({"op":"scrub","at_us":base + 26_000_000})),
            (5, json!({"op":"scrub","at_us":base + 27_300_000})),
        ],
    );
    assert_eq!(
        positioned(&reply(&mut w)),
        ("nearest_key".into(), base + at(150), 150, 0)
    );
    assert_eq!(rejected(&reply(&mut w), 4), "superseded");
    // The first is shown, then the waiting one runs.
    assert_eq!(pictures(&mut w, 1), vec![150]);
    assert_eq!(
        positioned(&reply(&mut w)),
        ("nearest_key".into(), base + at(350), 350, 0)
    );
    assert_eq!(pictures(&mut w, 1), vec![350]);
    quiet(&mut w);
    // A Pause cancels a waiting scrub, and the positioned one is not shown.
    held(
        &mut w,
        &[
            (6, json!({"op":"scrub","at_us":base + 1_000_000})),
            (7, json!({"op":"scrub","at_us":base + 2_000_000})),
            (8, json!({"op":"pause"})),
        ],
    );
    assert_eq!(
        positioned(&reply(&mut w)),
        ("nearest_key".into(), base, 0, 0)
    );
    assert_eq!(rejected(&reply(&mut w), 7), "superseded");
    assert_eq!(reply(&mut w), json!({"type":"accepted","request":8}));
    quiet(&mut w);
    // A Subscribe that drops the lane cancels a waiting scrub.
    held(
        &mut w,
        &[
            (9, json!({"op":"scrub","at_us":base + 1_000_000})),
            (10, json!({"op":"scrub","at_us":base + 2_000_000})),
        ],
    );
    w.send(tungstenite::Message::text(
        json!({"type":"subscribe","request":11,"lanes":[]}).to_string(),
    ))
    .unwrap();
    assert_eq!(
        positioned(&reply(&mut w)),
        ("nearest_key".into(), base, 0, 0)
    );
    let mut replies = vec![];
    while replies.len() < 2 {
        if let Got::Text(v) = next(&mut w) {
            replies.push(v);
        }
    }
    assert_eq!(rejected(&replies[0], 10), "superseded");
    assert_eq!(replies[1], json!({"type":"accepted","request":11}));
    // A scrub into the gap near the first run's end lands on its last picture and waits for pre-roll credit.
    let mut w = lane(&mut s, &owner, base, base + SPAN, json!(["avc"]));
    command(&mut w, 2, json!({"op":"scrub","at_us":base + 17_000_000}));
    assert_eq!(
        positioned(&reply(&mut w)),
        ("gap_edge".into(), base + at(299), 299, 9)
    );
    assert_eq!(gap(&reply(&mut w), base), (15_000_000, 25_000_000));
    assert_eq!(pictures(&mut w, 1), vec![290]);
    quiet(&mut w);
    credit(&mut w, 3, 2, 9);
    assert_eq!(reply(&mut w)["type"], "accepted");
    assert_eq!(pictures(&mut w, 9), (291..300).collect::<Vec<_>>());
    quiet(&mut w);
}

/// A seek held on the footage threads while the camera is disabled, or disabled and made Active
/// again before the seek's read returns, sends nothing of its result: the seek is rejected with `camera_disabled`, then
/// the lane closes with `disabled`. The hold is confirmed before the change.
#[test]
fn a_seek_held_on_the_footage_threads_across_a_disable_sends_nothing_of_its_result() {
    for enabled_again in [false, true] {
        let (mut s, owner, base) = seeded(&[]);
        let stall = s.dir.path().join("fixture-footage-stall");
        let stalled = s.dir.path().join("fixture-footage-stalled");
        let mut w = lane(&mut s, &owner, base, base + SPAN, json!(["avc"]));
        std::fs::write(&stall, b"").unwrap();
        command(&mut w, 2, json!({"op":"seek","at_us":base + 1_010_000}));
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !stalled.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "the seek never reached the footage threads"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let state = |to: &str| super::states::set_state(&s, &owner, CAMERA, to).status;
        assert_eq!(state("disabled"), 200);
        if enabled_again {
            assert_eq!(state("active"), 200);
        }
        std::fs::remove_file(&stall).unwrap();
        assert_eq!(
            rejected(&reply(&mut w), 2),
            "camera_disabled",
            "enabled again: {enabled_again}"
        );
        assert_eq!(
            reply(&mut w),
            json!({"type":"closed","lane":1,"reason":"disabled"}),
            "enabled again: {enabled_again}"
        );
    }
}

/// A delivery held between two records of one batch, while the camera is disabled, sends nothing
/// after the record before the hold: once let go, the lane's next message is its Closed with `disabled`, and nothing
/// follows. The hold is confirmed, and the record before it received, before the change.
#[test]
fn a_delivery_held_between_two_records_of_a_batch_sends_nothing_more_after_a_disable() {
    let (mut s, owner, base) = seeded(&[]);
    let hold = s.dir.path().join("fixture-media-hold");
    let held = s.dir.path().join("fixture-media-held");
    let mut w = lane(&mut s, &owner, base, base + SPAN, json!(["avc"]));
    command(
        &mut w,
        2,
        json!({"op":"play","at_us":base,"rate_quarters":4}),
    );
    positioned(&reply(&mut w));
    std::fs::write(&hold, b"").unwrap();
    credit(&mut w, 3, 2, 8);
    assert_eq!(reply(&mut w)["type"], "accepted");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !held.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "the delivery never reached its hold"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(pictures(&mut w, 1), vec![0], "the record before the hold");
    assert_eq!(
        super::states::set_state(&s, &owner, CAMERA, "disabled").status,
        200
    );
    std::fs::remove_file(&hold).unwrap();
    assert_eq!(
        reply(&mut w),
        json!({"type":"closed","lane":1,"reason":"disabled"})
    );
    quiet(&mut w);
}

/// The retry gap: a recheck that fails as a busy database would leaves it owed. The socket's
/// recheck of a disable fails once (a test seam, confirmed by its marker) and waits 4 s to try again; credit given
/// meanwhile delivers nothing: the delivery's own check sees the recheck still owed, reads again, and the lane closes
/// with `disabled` before any picture.
#[test]
fn a_recheck_that_failed_holds_every_picture_back_until_one_succeeds() {
    let (mut s, owner, base) = seeded(&[("SW_TEST_RECHECK_RETRY_MS", "4000")]);
    let fail = s.dir.path().join("fixture-recheck-fail");
    let failed = s.dir.path().join("fixture-recheck-failed");
    let mut w = lane(&mut s, &owner, base, base + SPAN, json!(["avc"]));
    command(
        &mut w,
        2,
        json!({"op":"play","at_us":base,"rate_quarters":4}),
    );
    positioned(&reply(&mut w));
    std::fs::write(&fail, b"").unwrap();
    assert_eq!(
        super::states::set_state(&s, &owner, CAMERA, "disabled").status,
        200
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !failed.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "the socket's recheck never failed"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    credit(&mut w, 3, 2, 4);
    assert_eq!(reply(&mut w)["type"], "accepted");
    assert_eq!(
        reply(&mut w),
        json!({"type":"closed","lane":1,"reason":"disabled"})
    );
    quiet(&mut w);
}

/// Credit is refused when it is zero, above 256, would leave the lane owing more than 64 pictures, names another
/// command, or comes after a Pause or after a one-shot command finished.
#[test]
fn credit_limits() {
    let (mut s, owner, base) = seeded(&[]);
    let mut w = lane(&mut s, &owner, base, base + SPAN, json!(["avc"]));
    command(
        &mut w,
        2,
        json!({"op":"play","at_us":base,"rate_quarters":4}),
    );
    positioned(&reply(&mut w));
    for (request, pictures) in [(3, 0), (4, 257)] {
        credit(&mut w, request, 2, pictures);
        assert_eq!(rejected(&reply(&mut w), request), "invalid_value");
    }
    // A lane owes at most 64 pictures, and credit names the command that positioned it.
    credit(&mut w, 5, 2, 65);
    assert_eq!(rejected(&reply(&mut w), 5), "invalid_value");
    credit(&mut w, 6, 1, 1);
    assert_eq!(rejected(&reply(&mut w), 6), "conflict");
    credit(&mut w, 7, 2, 40);
    assert_eq!(reply(&mut w)["type"], "accepted");
    assert_eq!(pictures(&mut w, 40), (0..40).collect::<Vec<_>>());
    // After a Pause.
    command(&mut w, 8, json!({"op":"pause"}));
    assert_eq!(reply(&mut w)["type"], "accepted");
    credit(&mut w, 9, 2, 1);
    assert_eq!(rejected(&reply(&mut w), 9), "conflict");
    // After a seek has shown its target.
    command(&mut w, 10, json!({"op":"seek","at_us":base + 100_000}));
    assert_eq!(positioned(&reply(&mut w)).3, 2);
    credit(&mut w, 11, 10, 3);
    assert_eq!(reply(&mut w)["type"], "accepted");
    assert_eq!(pictures(&mut w, 3), vec![0, 1, 2]);
    credit(&mut w, 12, 10, 1);
    assert_eq!(rejected(&reply(&mut w), 12), "conflict");
}

/// Play from inside a gap starts at the next picture with a Gap reply; a binding with no footage is refused with
/// range_gap; play to the interval's end closes the lane as ended; a live lane refuses playback commands as
/// invalid_value, and a lane that is not open as not_found.
#[test]
fn play_into_a_gap_an_empty_binding_the_end_and_a_live_lane() {
    let (mut s, owner, base) = seeded(&[]);
    let mut w = lane(&mut s, &owner, base, base + SPAN, json!(["avc"]));
    command(
        &mut w,
        2,
        json!({"op":"play","at_us":base + 20_000_000,"rate_quarters":4}),
    );
    assert_eq!(
        positioned(&reply(&mut w)),
        ("exact".into(), base + at(300), 300, 0)
    );
    assert_eq!(gap(&reply(&mut w), base), (15_000_000, 25_000_000));
    credit(&mut w, 3, 2, 3);
    assert_eq!(reply(&mut w)["type"], "accepted");
    assert_eq!(pictures(&mut w, 3), vec![300, 301, 302]);
    // To the end: the last pictures, then the lane closes.
    command(
        &mut w,
        4,
        json!({"op":"play","at_us":base + at(380),"rate_quarters":4}),
    );
    // Play starts with the pre-roll from the key at 375.
    assert_eq!(
        positioned(&reply(&mut w)),
        ("exact".into(), base + at(380), 380, 5)
    );
    credit(&mut w, 5, 4, 64);
    assert_eq!(reply(&mut w)["type"], "accepted");
    assert_eq!(pictures(&mut w, 25), (375..400).collect::<Vec<_>>());
    assert_eq!(
        reply(&mut w),
        json!({"type":"closed","lane":1,"reason":"ended"})
    );
    // A binding that holds no footage.
    let mut w = lane(
        &mut s,
        &owner,
        base + 31_000_000,
        base + 39_000_000,
        json!(["avc"]),
    );
    command(
        &mut w,
        2,
        json!({"op":"play","at_us":base + 32_000_000,"rate_quarters":4}),
    );
    assert_eq!(rejected(&reply(&mut w), 2), "range_gap");
    // A live lane of a camera whose endpoint accepts connections, and a lane number that is not open.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("rtsp://{}/fixture", listener.local_addr().unwrap());
    let live_camera = "00000000-0000-4000-8000-0000000000c2";
    let v = json!({"name":"Live","enabled":true,"endpoints":{"main":endpoint,"sub":endpoint},"settings":{"main":[],"sub":[]}});
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{live_camera}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&v),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let set = json!({"request":1,"lanes":[{"lane":1,"camera_id":live_camera,"stream":"main","source":{"kind":"live"},"tracks":false,"codecs":["avc","hevc"]}]});
    let instance = s.key();
    let mut live = media_socket(&s, &owner, "live", &set, &instance);
    timeout(&live, 10);
    assert_eq!(ws_json(&mut live)["type"], "accepted");
    command(
        &mut live,
        2,
        json!({"op":"play","at_us":base,"rate_quarters":4}),
    );
    assert_eq!(rejected(&reply(&mut live), 2), "invalid_value");
    let v = json!({"type":"playback","lane":2,"request":3,"action":{"op":"pause"}});
    live.send(tungstenite::Message::text(v.to_string()))
        .unwrap();
    assert_eq!(rejected(&reply(&mut live), 3), "not_found");
    drop(listener);
}

/// An archive lane left without progress closes as idle, and the socket closes once its last lane has.
#[test]
fn an_archive_lane_without_progress_closes_as_idle_and_then_the_socket() {
    let (mut s, owner, base) = seeded(&[("SW_TEST_LANE_IDLE_MS", "1500")]);
    let mut w = lane(&mut s, &owner, base, base + SPAN, json!(["avc"]));
    command(
        &mut w,
        2,
        json!({"op":"play","at_us":base,"rate_quarters":4}),
    );
    positioned(&reply(&mut w));
    let started = std::time::Instant::now();
    assert_eq!(
        reply(&mut w),
        json!({"type":"closed","lane":1,"reason":"idle"})
    );
    assert!(started.elapsed() >= Duration::from_millis(1400));
    match w.read() {
        Ok(tungstenite::Message::Close(Some(frame))) => assert_eq!(u16::from(frame.code), 1000),
        other => panic!("expected the socket to close, got {other:?}"),
    }
}

/// A lane that does not accept the recorded codec refuses the command with unsupported_feature and closes as
/// unsupported.
#[test]
fn a_lane_without_the_recorded_codec_is_refused_and_closed() {
    let (mut s, owner, base) = seeded(&[]);
    let mut w = lane(&mut s, &owner, base, base + SPAN, json!(["hevc"]));
    command(
        &mut w,
        2,
        json!({"op":"play","at_us":base,"rate_quarters":4}),
    );
    assert_eq!(rejected(&reply(&mut w), 2), "unsupported_feature");
    assert_eq!(
        reply(&mut w),
        json!({"type":"closed","lane":1,"reason":"unsupported"})
    );
}

/// Footage split across two locations plays straight through from one to the other, appears as one coverage, and
/// exports from either.
#[test]
fn footage_on_two_locations_plays_through_and_appears_as_one_coverage() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    camera(&s, &owner);
    let second = s.dir.path().join("second");
    std::fs::create_dir(&second).unwrap();
    let r = s.request(
        "PUT",
        &format!("/v0/storage/{SECOND}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Second disk","directory":second.canonicalize().unwrap(),"purpose":"footage","reserve_bytes":1024})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    s.stop();
    let base = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        * 1_000_000
        - 120_000_000;
    // The first run on the default location, the second on the new one.
    let all = timeline();
    write(
        &s.dir.path().join("footage"),
        &s.dir.path().join("index.db"),
        base,
        &all[..300],
    );
    write(
        &second.canonicalize().unwrap(),
        &s.dir.path().join(format!("archive-{SECOND}.db")),
        base,
        &all[300..],
    );
    s.restart(true);
    let h = [("Authorization", owner.as_str())];
    let coverage = s.request(
        "GET",
        &format!(
            "/v0/cameras/{CAMERA}/coverage?stream=main&start_us={base}&end_us={}",
            base + SPAN
        ),
        &h,
        None,
    );
    assert_eq!(coverage.status, 200, "{}", coverage.json);
    let ranges: Vec<_> = coverage.json["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            (
                v["start_us"].as_i64().unwrap() - base,
                v["end_us"].as_i64().unwrap() - base,
            )
        })
        .collect();
    assert_eq!(ranges, vec![(0, 15_000_000), (25_000_000, 30_000_000)]);
    // Play from the first location's last group straight into the second's.
    let mut w = lane(&mut s, &owner, base, base + SPAN, json!(["avc"]));
    command(
        &mut w,
        2,
        json!({"op":"play","at_us":base + at(290),"rate_quarters":4}),
    );
    assert_eq!(
        positioned(&reply(&mut w)),
        ("exact".into(), base + at(290), 290, 0)
    );
    credit(&mut w, 3, 2, 20);
    assert_eq!(reply(&mut w)["type"], "accepted");
    assert_eq!(pictures(&mut w, 10), (290..300).collect::<Vec<_>>());
    assert_eq!(gap(&reply(&mut w), base), (15_000_000, 25_000_000));
    assert_eq!(pictures(&mut w, 10), (300..310).collect::<Vec<_>>());
    // Each location's footage exports.
    for (start, end) in [(at(10), at(30)), (at(310), at(330))] {
        let r = s.request(
            "GET",
            &format!(
                "/v0/cameras/{CAMERA}/export?stream=main&start_us={}&end_us={}",
                base + start,
                base + end
            ),
            &h,
            None,
        );
        assert_eq!(r.status, 200, "{}", r.json);
        assert_eq!(r.header("Content-Type"), Some("video/mp4"));
    }
}

/// While the session waits on the drive, commands queue: 32 may wait, and the 33rd closes the socket with 1008 though
/// the burst stays well inside the 64-command budget.
#[test]
fn thirty_two_commands_may_queue_behind_a_busy_lane_and_the_thirty_third_closes_the_socket() {
    let (mut s, owner, base) = seeded(&[]);
    let stall = s.dir.path().join("fixture-footage-stall");
    for (queued, survives) in [(32u64, true), (33, false)] {
        let mut w = lane(&mut s, &owner, base, base + SPAN, json!(["avc"]));
        std::fs::write(&stall, b"").unwrap();
        command(&mut w, 2, json!({"op":"seek","at_us":base + 1_000_000}));
        // The session takes the seek and waits on the held drive.
        std::thread::sleep(Duration::from_millis(300));
        for request in 3..3 + queued {
            let v = json!({"type":"playback","lane":1,"request":request,"action":{"op":"pause"}});
            w.write(tungstenite::Message::text(v.to_string())).unwrap();
        }
        w.flush().unwrap();
        std::thread::sleep(Duration::from_millis(300));
        std::fs::remove_file(&stall).unwrap();
        if survives {
            assert_eq!(positioned(&reply(&mut w)).2, 20);
            for request in 3..3 + queued {
                assert_eq!(reply(&mut w), json!({"type":"accepted","request":request}));
            }
        } else {
            let closed = loop {
                match w.read() {
                    Ok(tungstenite::Message::Close(frame)) => {
                        break frame.map(|f| u16::from(f.code));
                    }
                    Ok(_) => {}
                    Err(e) => panic!("socket ended without a close frame: {e}"),
                }
            };
            assert_eq!(closed, Some(1008));
        }
    }
}

#[test]
fn a_subscribe_sent_while_another_is_still_pending_is_rejected_as_a_conflict() {
    let (mut s, owner, base) = seeded(&[]);
    let stall = s.dir.path().join("fixture-footage-stall");
    let mut w = lane(&mut s, &owner, base, base + SPAN, json!(["avc"]));
    let same = json!([{"lane":1,"camera_id":CAMERA,"stream":"main","source":{"kind":"recorded","range":{"start_us":base,"end_us":base + SPAN}},"tracks":false,"codecs":["avc"]}]);
    let subscribe = |w: &mut Ws, request: u64| {
        let v = json!({"type":"subscribe","request":request,"lanes":same});
        w.send(tungstenite::Message::text(v.to_string())).unwrap();
    };
    // The session takes a seek and waits on the held drive, so the first Subscribe stays pending behind it.
    std::fs::write(&stall, b"").unwrap();
    command(&mut w, 2, json!({"op":"seek","at_us":base + 1_000_000}));
    std::thread::sleep(Duration::from_millis(300));
    subscribe(&mut w, 3);
    subscribe(&mut w, 4);
    std::thread::sleep(Duration::from_millis(300));
    std::fs::remove_file(&stall).unwrap();
    assert_eq!(positioned(&reply(&mut w)).2, 20);
    let first = reply(&mut w);
    assert_eq!(
        (first["type"].as_str(), first["request"].as_u64()),
        (Some("accepted"), Some(3)),
        "{first}"
    );
    assert_eq!(rejected(&reply(&mut w), 4), "conflict");
    // Once the first has resolved, the next one is taken.
    subscribe(&mut w, 5);
    let next = reply(&mut w);
    assert_eq!(
        (next["type"].as_str(), next["request"].as_u64()),
        (Some("accepted"), Some(5)),
        "{next}"
    );
}

/// An exact-start play from the start of a binding that begins inside a GOP sends the decode prerequisites from before
/// the binding's start on credit. Credit that runs out inside them (a few pictures, exactly one short of the target,
/// exactly reaching it) leaves the lane open; more credit delivers the rest of them, the target and the pictures
/// after it, and the lane ends only after the binding's real last picture. A binding that starts on a key behaves the
/// same with no prerequisites.
#[test]
fn an_exact_start_inside_a_gop_survives_credit_that_runs_out_in_the_preroll() {
    let (mut s, owner, base) = seeded(&[]);
    // Pictures 150 to 169: the key at 150, a binding from 160 (inside the GOP, ten prerequisites) or from 150 (on
    // the key, none), and in both the binding's last picture is 169.
    let end = base + at(170);
    for (first, preroll) in [(160u64, 10u64), (150, 0)] {
        for granted in [5u64, 10, 11] {
            let what = format!("binding from {first}, {granted} pictures of credit");
            let mut w = lane(&mut s, &owner, base + at(first), end, json!(["avc"]));
            command(
                &mut w,
                2,
                json!({"op":"play","at_us":base + at(first),"rate_quarters":4,"exact_start":true}),
            );
            assert_eq!(
                positioned(&reply(&mut w)),
                ("exact".into(), base + at(first), first, preroll),
                "{what}"
            );
            credit(&mut w, 3, 2, granted);
            assert_eq!(reply(&mut w)["type"], "accepted", "{what}");
            assert_eq!(
                pictures(&mut w, granted as usize),
                (150..150 + granted).collect::<Vec<_>>(),
                "{what}"
            );
            // The lane is still open: the next credit is accepted, not preceded by a close.
            let rest = 170 - 150 - granted;
            credit(&mut w, 4, 2, rest);
            assert_eq!(
                reply(&mut w),
                json!({"type":"accepted","request":4}),
                "{what}"
            );
            assert_eq!(
                pictures(&mut w, rest as usize),
                (150 + granted..170).collect::<Vec<_>>(),
                "{what}"
            );
            assert_eq!(
                reply(&mut w),
                json!({"type":"closed","lane":1,"reason":"ended"}),
                "{what}"
            );
        }
    }
}

/// A binding is a copy of the footage recorded when it opened: a play that reaches its newest picture drains and
/// closes with ended, even when the binding's end lies in the future.
#[test]
fn a_play_that_reaches_the_newest_picture_of_a_binding_ending_in_the_future_ends() {
    let (mut s, owner, base) = seeded(&[]);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_micros() as i64;
    let end = now + 3_600_000_000;
    let mut w = lane(&mut s, &owner, base + at(375), end, json!(["avc"]));
    command(
        &mut w,
        2,
        json!({"op":"play","at_us":base + at(375),"rate_quarters":4}),
    );
    assert_eq!(
        positioned(&reply(&mut w)),
        ("exact".into(), base + at(375), 375, 0)
    );
    credit(&mut w, 3, 2, 64);
    assert_eq!(reply(&mut w)["type"], "accepted");
    assert_eq!(pictures(&mut w, 25), (375..400).collect::<Vec<_>>());
    assert_eq!(
        reply(&mut w),
        json!({"type":"closed","lane":1,"reason":"ended"})
    );
}

/// A camera with retained runs has a `footage` entry agreeing with its exact coverage, `/info`
/// advertises the kind, and a viewer sees the entry only with the playback grant (after a new snapshot).
#[test]
fn footage_entries_match_exact_coverage_and_follow_the_playback_grant() {
    let (mut s, owner, base) = seeded(&[]);
    let info = s.request("GET", "/v0/info", &[("Authorization", &owner)], None);
    assert!(
        info.json["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("footage.mirror"))
    );
    let footage = |s: &Service, auth: &str| -> Option<Value> {
        let snap = s.request(
            "GET",
            "/v0/snapshot?limit=200",
            &[("Authorization", auth)],
            None,
        );
        assert_eq!(snap.status, 200, "{}", snap.json);
        let items = snap.json["items"].as_array().unwrap().clone();
        assert!(
            items
                .iter()
                .any(|i| i["resource"]["kind"] == "catalog" && i["id"] == CAMERA)
        );
        items
            .into_iter()
            .find(|i| i["resource"]["kind"] == "footage")
            .map(|i| {
                assert_eq!(i["id"], CAMERA);
                i["resource"]["data"].clone()
            })
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let data = loop {
        if let Some(data) = footage(&s, &owner) {
            break data;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no footage entry published"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    let coverage = s.request(
        "GET",
        &format!(
            "/v0/cameras/{CAMERA}/coverage?stream=main&start_us={base}&end_us={}",
            base + SPAN
        ),
        &[("Authorization", &owner)],
        None,
    );
    let runs = coverage.json["items"].as_array().unwrap();
    assert_eq!(runs.len(), 2, "{}", coverage.json);
    assert_eq!(
        data,
        json!({"main":{"recording_since_us":null,"last_end_us":runs[1]["end_us"],"earliest_us":runs[0]["start_us"],"rewrites":0},"sub":null})
    );
    // A viewer key whose user holds only the live grant: catalog yes, footage no.
    let user = "11111111-0000-4000-8000-0000000000f1";
    let path = format!("/v0/users/{user}");
    let grant = |playback: bool| json!([{"camera_id":CAMERA,"live":true,"playback":playback}]);
    let r = s.request(
        "PUT",
        &path,
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Viewer","role":"viewer","grants":grant(false)})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let idem = s.key();
    let r = s.request(
        "POST",
        "/v0/keys",
        &[("Authorization", &owner), ("Idempotency-Key", &idem)],
        Some(&json!({"user_id":user,"name":"Viewer key","expires_us":null,"grants":grant(true)})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let key = format!("Bearer {}", r.json["token"].as_str().unwrap());
    assert_eq!(footage(&s, &key), None);
    // The playback grant added: the next snapshot holds the same entry.
    let current = s.request("GET", &path, &[("Authorization", &owner)], None);
    let r = s.request(
        "PUT",
        &path,
        &[
            ("Authorization", &owner),
            ("If-Match", &format!("\"{}\"", current.json["version"])),
        ],
        Some(&json!({"name":"Viewer","role":"viewer","grants":grant(true)})),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(footage(&s, &key), Some(data));
}

/// GET /coverage takes 16 cameras and refuses 17 with 422 `invalid_value`; and a camera whose runs are on
/// two storage locations (0 to 15 s on the default one, 25 to 30 s on a second) gets both, in order, with its earliest
/// picture from the first. (A retired camera's coverage was summarized here too while removed cameras stayed readable:
/// a removed camera now answers 404.)
#[test]
fn coverage_summary_takes_sixteen_cameras_and_covers_a_camera_on_two_locations() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    camera(&s, &owner);
    let others: Vec<String> = (0..16)
        .map(|n| format!("00000000-0000-4000-8000-0000000002{n:02x}"))
        .collect();
    for id in &others {
        let r = s.request(
            "PUT",
            &format!("/v0/cameras/{id}"),
            &[("Authorization", &owner), ("If-None-Match", "*")],
            Some(&json!({"name":"Other","enabled":true,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}})),
        );
        assert_eq!(r.status, 201, "{}", r.json);
    }
    let second = s.dir.path().join("second");
    std::fs::create_dir(&second).unwrap();
    let r = s.request(
        "PUT",
        &format!("/v0/storage/{SECOND}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Second disk","directory":second.canonicalize().unwrap(),"purpose":"footage","reserve_bytes":1024})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    s.stop();
    let base = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        * 1_000_000
        - 120_000_000;
    let all = timeline();
    write(
        &s.dir.path().join("footage"),
        &s.dir.path().join("index.db"),
        base,
        &all[..300],
    );
    write(
        &second.canonicalize().unwrap(),
        &s.dir.path().join(format!("archive-{SECOND}.db")),
        base,
        &all[300..],
    );
    s.restart(true);
    let h = [("Authorization", owner.as_str())];
    let end = base + SPAN;
    let summary = |cameras: &[&str]| {
        s.request(
            "GET",
            &format!(
                "/v0/coverage?cameras={}&start_us={base}&end_us={end}&resolution_us=1000000",
                cameras.join(",")
            ),
            &h,
            None,
        )
    };
    let mut seventeen: Vec<&str> = vec![CAMERA];
    seventeen.extend(others.iter().map(String::as_str));
    let r = summary(&seventeen);
    assert_eq!(r.status, 422, "{}", r.json);
    assert_eq!(r.json["code"], "invalid_value");
    let sixteen = &seventeen[..16];
    let r = summary(sixteen);
    assert_eq!(r.status, 200, "{}", r.json);
    let items = r.json["items"].as_array().unwrap();
    assert_eq!(items.len(), 32, "main and sub of each camera");
    for (i, item) in items.iter().enumerate() {
        assert_eq!(item["camera_id"], sixteen[i / 2]);
        assert_eq!(item["stream"], if i % 2 == 0 { "main" } else { "sub" });
    }
    let runs = |item: &Value| -> Vec<(i64, i64, i64)> {
        item["runs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["start_us"].as_i64().unwrap() - base,
                    r["end_us"].as_i64().unwrap() - base,
                    r["recorded_us"].as_i64().unwrap(),
                )
            })
            .collect()
    };
    // The camera's main stream, from both locations.
    assert_eq!(
        runs(&items[0]),
        [
            (0, 15_000_000, 15_000_000),
            (25_000_000, 30_000_000, 5_000_000)
        ]
    );
    assert_eq!(items[0]["earliest_us"], base);
    for item in &items[1..] {
        assert_eq!(runs(item), [], "{item}");
        assert_eq!(item["earliest_us"], Value::Null, "{item}");
    }
}

/// A device whose user has the live grant but not the playback grant gets no `footage` change on
/// `/events`, neither on catch-up from the start of the journal nor live, while an admin device gets both. The viewer
/// still gets the camera's catalog on catch-up and a rename live, so neither check passes on an empty stream.
#[test]
fn footage_on_events_follows_the_playback_grant_live_and_on_catch_up() {
    let (mut s, owner, base) = seeded(&[]);
    let h = [("Authorization", owner.as_str())];
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let snap = s.request("GET", "/v0/snapshot?limit=200", &h, None);
        if snap.json["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["resource"]["kind"] == "footage")
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no footage entry published"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let user = "11111111-0000-4000-8000-0000000000f2";
    let r = s.request(
        "PUT",
        &format!("/v0/users/{user}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Viewer","role":"viewer","grants":[{"camera_id":CAMERA,"live":true,"playback":false}]})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let viewer = super::review1::device_for(&mut s, &owner, user);
    // Each socket opens at the start of the journal and is read on its own thread.
    let open = |auth: &str| {
        let generation = s
            .request(
                "GET",
                "/v0/snapshot?limit=1",
                &[("Authorization", auth)],
                None,
            )
            .json["generation"]
            .as_str()
            .unwrap()
            .to_owned();
        let path = format!("/v0/events?generation={generation}&after=0");
        let mut w = s.socket(&path, auth, "sw.events.v0");
        let (sender, received) = std::sync::mpsc::channel::<Value>();
        std::thread::spawn(move || {
            super::review1::timeout(&w, 120);
            while let Ok(message) = w.read() {
                if let tungstenite::Message::Text(text) = message
                    && sender.send(serde_json::from_str(&text).unwrap()).is_err()
                {
                    break;
                }
            }
        });
        received
    };
    let admin = open(&owner);
    let seen = open(&viewer);
    let kinds = |events: &[Value]| -> Vec<String> {
        events
            .iter()
            .inspect(|e| assert_eq!(e["type"], "transaction", "{e}"))
            .flat_map(|e| e["changes"].as_array().unwrap().clone())
            .filter_map(|c| c["entry"]["resource"]["kind"].as_str().map(str::to_owned))
            .collect()
    };
    let quiet = |r: &std::sync::mpsc::Receiver<Value>| -> Vec<Value> {
        let mut out = vec![];
        while let Ok(event) = r.recv_timeout(Duration::from_secs(1)) {
            out.push(event);
        }
        out
    };
    // Catch-up.
    let caught_up = kinds(&quiet(&admin));
    assert!(caught_up.iter().any(|k| k == "footage"), "{caught_up:?}");
    let caught_up = kinds(&quiet(&seen));
    assert!(caught_up.iter().any(|k| k == "catalog"), "{caught_up:?}");
    assert!(!caught_up.iter().any(|k| k == "footage"), "{caught_up:?}");
    // Live: a new run indexed while both sockets are at the head moves last_end_us, which is published at once.
    let end = base + 55_000_000;
    let db = rusqlite::Connection::open(s.dir.path().join("index.db")).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    db.execute(
        "INSERT INTO segments(stream,path,wall,rtp,end_us,format_id,clean)
         SELECT stream,'extra.mp4',?1,0,?2,format_id,1 FROM segments ORDER BY wall DESC LIMIT 1",
        [base + 50_000_000, end],
    )
    .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let event = admin
            .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            .expect("the new run's footage change never reached the admin device");
        if event["changes"].as_array().unwrap().iter().any(|c| {
            c["entry"]["resource"]["kind"] == "footage"
                && c["entry"]["resource"]["data"]["main"]["last_end_us"] == end
        }) {
            break;
        }
    }
    // A rename after it: the viewer gets the rename, and nothing about footage before it.
    let item = s.request("GET", &format!("/v0/cameras/{CAMERA}"), &h, None);
    let mut value = item.json["value"].clone();
    // The camera's state is read, not written (PUT /cameras/{id} is closed for v0).
    value.as_object_mut().unwrap().remove("state");
    value["name"] = "Renamed".into();
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{CAMERA}"),
        &[
            ("Authorization", owner.as_str()),
            ("If-Match", &format!("\"{}\"", item.json["version"])),
        ],
        Some(&value),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    let mut live = vec![];
    loop {
        let event = seen
            .recv_timeout(Duration::from_secs(10))
            .expect("the rename never reached the viewer");
        let renamed = event["changes"].as_array().unwrap().iter().any(|c| {
            c["entry"]["resource"]["kind"] == "catalog"
                && c["entry"]["resource"]["data"]["name"] == "Renamed"
        });
        live.push(event);
        if renamed {
            break;
        }
    }
    let live = kinds(&live);
    assert!(!live.iter().any(|k| k == "footage"), "{live:?}");
}

/// With live recording, stopping and starting a simulated camera publishes its edges, each matching
/// the exact coverage of the same stream, in at most one footage transaction per stream edge.
#[test]
#[ignore = "starts the synthetic RTSP camera simulator"]
fn footage_publishes_recording_edges_that_match_exact_coverage() {
    let sim = super::api::Simulator::new(1);
    let mut s = Service::new();
    let (_, owner) = s.owner();
    super::review1::recording(&mut s, &sim);
    let h = [("Authorization", owner.as_str())];
    let id = s.request("GET", "/v0/cameras", &h, None).json["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let footage = |s: &Service| -> Value {
        let snap = s.request("GET", "/v0/snapshot?limit=200", &h, None);
        snap.json["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["resource"]["kind"] == "footage" && i["id"] == id.as_str())
            .map_or(Value::Null, |i| i["resource"]["data"].clone())
    };
    let wait = |s: &Service, what: &str, ready: &dyn Fn(&Value) -> bool| -> Value {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            let value = footage(s);
            if ready(&value) {
                return value;
            }
            assert!(std::time::Instant::now() < deadline, "{what}: {value}");
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    let recording = |v: &Value| {
        ["main", "sub"]
            .iter()
            .all(|k| v[k]["recording_since_us"].is_i64())
    };
    let stopped = |v: &Value| {
        ["main", "sub"]
            .iter()
            .all(|k| v[k]["recording_since_us"].is_null() && v[k]["last_end_us"].is_i64())
    };
    let coverage = |s: &Service, stream: &str| -> Vec<(i64, i64)> {
        let r = s.request(
            "GET",
            &format!(
                "/v0/cameras/{id}/coverage?stream={stream}&start_us=0&end_us=4000000000000000"
            ),
            &h,
            None,
        );
        r.json["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| {
                (
                    i["start_us"].as_i64().unwrap(),
                    i["end_us"].as_i64().unwrap(),
                )
            })
            .collect()
    };
    let enable = |s: &Service, enabled: bool| {
        let item = s.request("GET", &format!("/v0/cameras/{id}"), &h, None);
        let mut value = item.json["value"].clone();
        // The camera's state is read, not written (PUT /cameras/{id} is closed for v0).
        value.as_object_mut().unwrap().remove("state");
        value["enabled"] = enabled.into();
        let r = s.request(
            "PUT",
            &format!("/v0/cameras/{id}"),
            &[
                ("Authorization", owner.as_str()),
                ("If-Match", &format!("\"{}\"", item.json["version"])),
            ],
            Some(&value),
        );
        assert_eq!(r.status, 200, "{}", r.json);
    };
    let before = wait(&s, "recording", &recording);
    let (_, path) = super::review1::events(&s, &owner);
    let mut w = s.socket(&path, &owner, "sw.events.v0");
    // Read the event socket throughout, so its keepalive is answered while the test waits.
    let (sender, received) = std::sync::mpsc::channel::<Value>();
    std::thread::spawn(move || {
        super::review1::timeout(&w, 120);
        while let Ok(message) = w.read() {
            if let tungstenite::Message::Text(text) = message
                && sender.send(serde_json::from_str(&text).unwrap()).is_err()
            {
                break;
            }
        }
    });
    enable(&s, false);
    let after = wait(&s, "stopped", &stopped);
    for stream in ["main", "sub"] {
        let runs = coverage(&s, stream);
        assert_eq!(
            after[stream]["last_end_us"].as_i64(),
            runs.last().map(|r| r.1),
            "{stream}"
        );
        assert_eq!(after[stream]["earliest_us"], before[stream]["earliest_us"]);
    }
    enable(&s, true);
    let resumed = wait(&s, "resumed", &recording);
    for stream in ["main", "sub"] {
        let runs = coverage(&s, stream);
        assert!(runs.len() >= 2, "{stream}: {runs:?}");
        assert_eq!(
            resumed[stream]["recording_since_us"].as_i64(),
            runs.last().map(|r| r.0),
            "{stream}"
        );
        assert_eq!(
            resumed[stream]["last_end_us"], after[stream]["last_end_us"],
            "{stream}"
        );
    }
    // Four stream edges (two stops, two starts): one transaction each at most, fewer when both streams share a second.
    let mut transactions = 0;
    while let Ok(event) = received.recv_timeout(Duration::from_secs(2)) {
        if event["changes"].as_array().is_some_and(|c| {
            c.iter()
                .any(|c| c["entry"]["resource"]["kind"] == "footage")
        }) {
            transactions += 1;
        }
    }
    assert!(
        (2..=4).contains(&transactions),
        "{transactions} footage transactions"
    );
}

/// GET /coverage over the fixture's two runs (0 to 15 s and 25 to 30 s of the main stream).
#[test]
fn coverage_summary_joins_gaps_shorter_than_the_resolution_and_checks_its_query() {
    let (mut s, owner, base) = seeded(&[]);
    let h = [("Authorization", owner.as_str())];
    let info = s.request("GET", "/v0/info", &h, None);
    assert!(
        info.json["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("coverage.summary"))
    );
    assert_eq!(
        (
            &info.json["limits"]["coverage_max_cameras"],
            &info.json["limits"]["coverage_max_buckets"]
        ),
        (&json!(16), &json!(2048))
    );
    let end = base + SPAN;
    let summary = |s: &Service, auth: &str, query: &str| {
        s.request(
            "GET",
            &format!("/v0/coverage?{query}"),
            &[("Authorization", auth)],
            None,
        )
    };
    let run = |a: i64, b: i64, recorded: i64| json!({"start_us":base + a,"end_us":base + b,"recorded_us":recorded});
    let first_end = 300 * FRAME;
    let second = (25_000_000, 25_000_000 + 100 * FRAME);
    // At one second both runs stay apart and match exact coverage; sub has nothing.
    let r = summary(
        &s,
        &owner,
        &format!("cameras={CAMERA}&start_us={base}&end_us={end}&resolution_us=1000000"),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(
        r.json,
        json!({"start_us":base,"end_us":end,"resolution_us":1_000_000,"items":[
            {"camera_id":CAMERA,"stream":"main","earliest_us":base,"runs":[run(0, first_end, first_end), run(second.0, second.1, second.1 - second.0)]},
            {"camera_id":CAMERA,"stream":"sub","earliest_us":null,"runs":[]}
        ]})
    );
    let exact = s.request(
        "GET",
        &format!("/v0/cameras/{CAMERA}/coverage?stream=main&start_us={base}&end_us={end}"),
        &h,
        None,
    );
    let exact: Vec<(i64, i64)> = exact.json["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            (
                i["start_us"].as_i64().unwrap(),
                i["end_us"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        exact,
        [(base, base + first_end), (base + second.0, base + second.1)]
    );
    // A gap of exactly the resolution stays; one shorter closes, keeping exact edges and the recorded sum.
    let gap = second.0 - first_end;
    let main = |resolution: i64, window: (i64, i64)| {
        let r = summary(
            &s,
            &owner,
            &format!(
                "cameras={CAMERA}&streams=main&start_us={}&end_us={}&resolution_us={resolution}",
                base + window.0,
                base + window.1
            ),
        );
        assert_eq!(r.status, 200, "{}", r.json);
        assert_eq!(r.json["items"].as_array().unwrap().len(), 1);
        r.json["items"][0]["runs"].clone()
    };
    assert_eq!(main(gap, (0, SPAN)).as_array().unwrap().len(), 2);
    assert_eq!(
        main(gap + 1, (0, SPAN)),
        json!([run(0, second.1, first_end + second.1 - second.0)])
    );
    // Clipped to the interval.
    assert_eq!(
        main(1_000_000, (5_000_000, 26_000_000)),
        json!([
            run(5_000_000, first_end, first_end - 5_000_000),
            run(second.0, 26_000_000, 1_000_000)
        ])
    );
    // The query checks, after the camera check: reversed or empty, resolution too small, repeats, unknown streams.
    let unknown = "11111111-0000-4000-8000-0000000000ff";
    for (query, status) in [
        (
            format!("cameras={CAMERA}&start_us={end}&end_us={base}&resolution_us=1000000"),
            422,
        ),
        (
            format!("cameras={CAMERA}&start_us={base}&end_us={end}&resolution_us=999999"),
            422,
        ),
        (
            format!(
                "cameras={CAMERA}&start_us={base}&end_us={}&resolution_us=1000000",
                base + 2049 * 1_000_000
            ),
            422,
        ),
        (
            format!("cameras={CAMERA},{CAMERA}&start_us={base}&end_us={end}&resolution_us=1000000"),
            422,
        ),
        (
            format!(
                "cameras={CAMERA}&streams=main,main&start_us={base}&end_us={end}&resolution_us=1000000"
            ),
            422,
        ),
        (
            format!(
                "cameras={CAMERA}&streams=third&start_us={base}&end_us={end}&resolution_us=1000000"
            ),
            422,
        ),
        (
            format!(
                "cameras={CAMERA},{unknown}&start_us={base}&end_us={end}&resolution_us=1000000"
            ),
            404,
        ),
        (
            format!("cameras={unknown}&start_us={end}&end_us={base}&resolution_us=1"),
            404,
        ),
        (
            format!("cameras=gate&start_us={base}&end_us={end}&resolution_us=1000000"),
            400,
        ),
        (
            format!("cameras={CAMERA}&start_us={base}&end_us={end}"),
            400,
        ),
    ] {
        let r = summary(&s, &owner, &query);
        assert_eq!(r.status, status, "{query}: {}", r.json);
    }
    assert_eq!(
        s.request("GET", &format!("/v0/coverage?cameras={CAMERA}"), &[], None)
            .status,
        401
    );
    // 2,048 buckets exactly is allowed.
    let r = summary(
        &s,
        &owner,
        &format!(
            "cameras={CAMERA}&start_us={base}&end_us={}&resolution_us=1000000",
            base + 2048 * 1_000_000
        ),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    // A viewer key without the playback grant is told the camera does not exist.
    let user = "11111111-0000-4000-8000-0000000000f2";
    let grant = json!([{"camera_id":CAMERA,"live":true,"playback":false}]);
    assert_eq!(
        s.request(
            "PUT",
            &format!("/v0/users/{user}"),
            &[("Authorization", &owner), ("If-None-Match", "*")],
            Some(&json!({"name":"Viewer","role":"viewer","grants":grant}))
        )
        .status,
        201
    );
    let idem = s.key();
    let r = s.request(
        "POST",
        "/v0/keys",
        &[("Authorization", &owner), ("Idempotency-Key", &idem)],
        Some(&json!({"user_id":user,"name":"Viewer key","expires_us":null,"grants":grant})),
    );
    let key = format!("Bearer {}", r.json["token"].as_str().unwrap());
    assert_eq!(
        summary(
            &s,
            &key,
            &format!("cameras={CAMERA}&start_us={base}&end_us={end}&resolution_us=1000000")
        )
        .status,
        404
    );
}

/// A scrub preview lane on the sub stream beside a playing main lane of the same camera, on one archive
/// socket. Each lane answers its own commands with its own stream's pictures, and the sub lane's scrubs leave the main
/// lane's play unbroken.
#[test]
fn a_sub_stream_scrub_lane_beside_a_playing_main_lane_on_one_archive_socket() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    camera(&s, &owner);
    s.stop();
    let base = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        * 1_000_000
        - 120_000_000;
    let root = s.dir.path().join("footage");
    let index = s.dir.path().join("index.db");
    write(&root, &index, base, &timeline());
    // The sub stream: the same times, sequences from 10,000 and a key every ten pictures.
    let sub: Vec<_> = timeline()
        .into_iter()
        .map(|(n, at, _)| (10_000 + n, at, n % 10 == 0))
        .collect();
    write_stream(&root, &index, base, &sub, StreamKind::Sub);
    s.restart(true);
    let range = json!({"start_us":base,"end_us":base + SPAN});
    let set = json!({"request":1,"lanes":[
        {"lane":1,"camera_id":CAMERA,"stream":"main","source":{"kind":"recorded","range":range},"tracks":false,"codecs":["avc"]},
        {"lane":2,"camera_id":CAMERA,"stream":"sub","source":{"kind":"recorded","range":range},"tracks":false,"codecs":["avc"]}
    ]});
    let instance = s.key();
    let mut w = media_socket(&s, &owner, "archive", &set, &instance);
    timeout(&w, 10);
    assert_eq!(ws_json(&mut w)["type"], "accepted");
    let send = |w: &mut Ws, lane: u16, request: u64, action: Value| {
        let v = json!({"type":"playback","lane":lane,"request":request,"action":action});
        w.send(tungstenite::Message::text(v.to_string())).unwrap();
    };
    send(
        &mut w,
        1,
        2,
        json!({"op":"play","at_us":base,"rate_quarters":16}),
    );
    send(
        &mut w,
        1,
        3,
        json!({"op":"credit","for_request":2,"pictures":64}),
    );
    send(&mut w, 2, 4, json!({"op":"scrub","at_us":base + 7_400_000}));
    let mut lanes: [Vec<u64>; 2] = [vec![], vec![]];
    let mut replies = std::collections::BTreeMap::new();
    let mut second_sent = false;
    while lanes[0].len() < 64 || lanes[1].len() < 2 || replies.len() < 4 {
        match w.read().unwrap() {
            tungstenite::Message::Text(t) => {
                let v: Value = serde_json::from_str(&t).unwrap();
                replies.insert(v["request"].as_u64().unwrap(), v);
            }
            tungstenite::Message::Binary(b) => {
                let record = sw_wire::Record::decode(b).unwrap();
                if let sw_wire::Payload::Picture(p) = record.payload {
                    lanes[usize::from(record.lane) - 1].push(p.sequence);
                }
            }
            _ => {}
        }
        // The second scrub goes out while the main lane is still playing.
        if !second_sent && lanes[0].len() >= 16 {
            send(
                &mut w,
                2,
                5,
                json!({"op":"scrub","at_us":base + 26_000_000}),
            );
            second_sent = true;
        }
    }
    assert!(lanes[0].len() == 64 && lanes[1].len() == 2, "{lanes:?}");
    assert_eq!(lanes[0], (0..64).collect::<Vec<_>>());
    assert_eq!(lanes[1], [10_150, 10_320]);
    assert_eq!(positioned(&replies[&2]), ("exact".into(), base, 0, 0));
    assert_eq!(replies[&3]["type"], "accepted");
    assert_eq!(
        positioned(&replies[&4]),
        ("nearest_key".into(), base + at(150), 10_150, 0)
    );
    assert_eq!(
        positioned(&replies[&5]),
        ("nearest_key".into(), base + at(320), 10_320, 0)
    );
    quiet(&mut w);
}

fn now_us() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_micros() as i64
}
/// One message with the picture fields a following lane is checked on. Timing records are skipped.
#[derive(Debug)]
enum Seen {
    Text(Value),
    Picture {
        epoch: u32,
        sequence: u64,
        pts_us: i64,
        key: bool,
        reset: bool,
        live_edge: bool,
    },
}
fn seen(w: &mut Ws) -> Seen {
    loop {
        match w.read().unwrap() {
            tungstenite::Message::Text(t) => return Seen::Text(serde_json::from_str(&t).unwrap()),
            tungstenite::Message::Binary(b) => {
                let record = sw_wire::Record::decode(b).unwrap();
                match record.payload {
                    sw_wire::Payload::Picture(p) => {
                        return Seen::Picture {
                            epoch: record.epoch,
                            sequence: p.sequence,
                            pts_us: p.pts_us,
                            key: p.key,
                            reset: p.reset,
                            live_edge: p.live_edge,
                        };
                    }
                    sw_wire::Payload::Timing { .. } => {}
                    other => panic!("unexpected record {other:?}"),
                }
            }
            tungstenite::Message::Ping(_) | tungstenite::Message::Pong(_) => {}
            other => panic!("unexpected message {other:?}"),
        }
    }
}
fn following(camera: &str, start: i64, end: i64) -> Value {
    json!([{"lane":1,"camera_id":camera,"stream":"main","source":{"kind":"recorded","range":{"start_us":start,"end_us":end},"follow":true},"tracks":false,"codecs":["avc","hevc"]}])
}

/// On footage that is no longer being recorded: `/info` advertises `playback.follow`; `follow`
/// with an `end_us` already past is refused; a following play reaches the newest picture, marks only that one
/// `live_edge`, then waits without `Closed` and closes `idle` once the limit passes, since nothing is recording.
#[test]
fn a_following_binding_waits_at_the_newest_picture_and_idles_once_recording_has_stopped() {
    let (mut s, owner, base) = seeded(&[("SW_TEST_LANE_IDLE_MS", "3000")]);
    let info = s.request(
        "GET",
        "/v0/info",
        &[("Authorization", owner.as_str())],
        None,
    );
    assert!(
        info.json["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("playback.follow"))
    );
    let instance = s.key();
    let mut w = media_socket(
        &s,
        &owner,
        "archive",
        &json!({"request":1,"lanes":[]}),
        &instance,
    );
    timeout(&w, 10);
    assert_eq!(ws_json(&mut w)["type"], "accepted");
    let subscribe = |w: &mut Ws, request: u64, end: i64| {
        let v = json!({"type":"subscribe","request":request,"lanes":following(CAMERA, base + at(375), end)});
        w.send(tungstenite::Message::text(v.to_string())).unwrap();
    };
    subscribe(&mut w, 2, now_us() - 1_000_000);
    assert_eq!(rejected(&reply(&mut w), 2), "invalid_value");
    subscribe(&mut w, 3, now_us() + 3_600_000_000);
    assert_eq!(reply(&mut w)["type"], "accepted");
    command(
        &mut w,
        4,
        json!({"op":"play","at_us":base + at(375),"rate_quarters":16}),
    );
    assert_eq!(positioned(&reply(&mut w)).2, 375);
    credit(&mut w, 5, 4, 64);
    assert_eq!(reply(&mut w)["type"], "accepted");
    let mut edge = vec![];
    for sequence in 375..400 {
        match seen(&mut w) {
            Seen::Picture {
                sequence: got,
                live_edge,
                ..
            } => {
                assert_eq!(got, sequence);
                if live_edge {
                    edge.push(got);
                }
            }
            other => panic!("expected picture {sequence}, got {other:?}"),
        }
    }
    assert_eq!(edge, [399], "only the newest picture is at the live edge");
    // Waiting, not ended: the lane keeps its credit and sends nothing until the idle limit closes it.
    quiet(&mut w);
    let started = std::time::Instant::now();
    assert_eq!(
        reply(&mut w),
        json!({"type":"closed","lane":1,"reason":"idle"})
    );
    assert!(started.elapsed() < Duration::from_secs(5));
}

/// A following lane closes with `ended` once its `end_us` has passed, whether it is waiting at the newest
/// picture or still playing toward it, and in neither case waits on for the idle limit (20 s here). Waiting: the lane
/// reaches picture 399 and waits with credit left; `end_us`, three seconds after the subscribe, passes and the lane
/// closes `ended`.
/// Playing: a 1× play of the run from 25 s, with `end_us` a second after the subscribe and credit for 32 of its 100
/// pictures, is still under way when its end passes; given more credit it delivers the rest of the run, none of it with
/// `live_edge`, then closes `ended` at once.
#[test]
fn a_following_lane_closes_ended_when_its_end_passes_waiting_or_playing() {
    let (mut s, owner, base) = seeded(&[("SW_TEST_LANE_IDLE_MS", "20000")]);
    let mut open = |end: i64| {
        let set = json!({"request":1,"lanes":following(CAMERA, base + at(300), end)});
        let instance = s.key();
        let mut w = media_socket(&s, &owner, "archive", &set, &instance);
        timeout(&w, 10);
        assert_eq!(ws_json(&mut w)["type"], "accepted");
        w
    };
    let play = |w: &mut Ws, rate: u8| {
        command(
            w,
            2,
            json!({"op":"play","at_us":base + at(300),"rate_quarters":rate}),
        );
        assert_eq!(positioned(&reply(w)).2, 300);
        credit(w, 3, 2, 64);
        assert_eq!(reply(w)["type"], "accepted");
    };
    // Every picture of the run in order, with the credit topped up once the first 64 are spent, then the next reply
    // that is not a credit acceptance; and whether the last picture carried live_edge.
    let run = |w: &mut Ws| -> (bool, Value, std::time::Instant) {
        let mut edge = false;
        let mut sequence = 300;
        loop {
            match seen(w) {
                Seen::Picture {
                    sequence: got,
                    live_edge,
                    ..
                } => {
                    assert_eq!(got, sequence);
                    edge = live_edge;
                    sequence += 1;
                    // The 64 pictures of credit are spent at 364; 36 remain, and the play keeps 8 more.
                    if sequence == 364 {
                        credit(w, 4, 2, 44);
                    }
                }
                Seen::Text(v) if v["type"] == "accepted" => {}
                Seen::Text(v) => {
                    assert_eq!(sequence, 400, "{v}");
                    return (edge, v, std::time::Instant::now());
                }
            }
        }
    };
    // Waiting.
    let subscribed = std::time::Instant::now();
    let mut w = open(now_us() + 3_000_000);
    play(&mut w, 16);
    let (edge, closed, _) = run(&mut w);
    assert!(edge, "picture 399 was the newest while the end was ahead");
    assert_eq!(closed, json!({"type":"closed","lane":1,"reason":"ended"}));
    let waited = subscribed.elapsed();
    assert!(
        waited >= Duration::from_millis(2_900) && waited < Duration::from_secs(6),
        "closed after {waited:?}, not when the end passed"
    );
    // Playing: the play holds 32 pictures of credit, so it is still under way, waiting for credit, when its end passes.
    let end = now_us() + 1_000_000;
    let mut w = open(end);
    command(
        &mut w,
        2,
        json!({"op":"play","at_us":base + at(300),"rate_quarters":4}),
    );
    assert_eq!(positioned(&reply(&mut w)).2, 300);
    credit(&mut w, 3, 2, 32);
    assert_eq!(reply(&mut w)["type"], "accepted");
    for sequence in 300..332 {
        assert!(
            matches!(seen(&mut w), Seen::Picture { sequence: got, live_edge: false, .. } if got == sequence)
        );
    }
    while now_us() < end + 200_000 {
        std::thread::sleep(Duration::from_millis(50));
    }
    credit(&mut w, 4, 2, 64);
    let mut edge = vec![];
    let mut sequence = 332;
    let closed = loop {
        match seen(&mut w) {
            Seen::Picture {
                sequence: got,
                live_edge,
                ..
            } => {
                assert_eq!(got, sequence);
                if live_edge {
                    edge.push(got);
                }
                sequence += 1;
                // The 64 pictures of credit are spent at 396; four remain.
                if sequence == 396 {
                    credit(&mut w, 5, 2, 4);
                }
            }
            Seen::Text(v) if v["type"] == "accepted" => {}
            Seen::Text(v) => break v,
        }
    };
    let last = std::time::Instant::now();
    assert_eq!(sequence, 400, "the rest of the run was delivered");
    assert_eq!(
        edge,
        Vec::<u64>::new(),
        "the end had passed, so no picture is at the live edge"
    );
    assert_eq!(closed, json!({"type":"closed","lane":1,"reason":"ended"}));
    assert!(last.elapsed() < Duration::from_secs(2));
}

/// With the loopback camera simulator recording main streams with 12 s and 30 s between keys and the idle
/// limit at 4 s: a key-only following play at the edge waits about 12 s for the next key, three times the limit, and
/// stays open, because waiting at the newest picture while the stream records is progress. Once the camera stops, the
/// lane closes `idle`.
#[test]
#[ignore = "starts the synthetic RTSP camera simulator"]
fn a_following_lane_waiting_at_the_edge_of_a_recording_stream_does_not_close_idle() {
    let sim = super::api::Simulator::with(1, &["--skip-keyframes"]);
    let mut s = Service::with_env(&[("SW_TEST_LANE_IDLE_MS", "4000")]);
    let (_, owner) = s.owner();
    super::review1::recording(&mut s, &sim);
    let h = [("Authorization", owner.as_str())];
    let id = s.request("GET", "/v0/cameras", &h, None).json["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Recording has started: its first picture is a key.
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let start = loop {
        let r = s.request(
            "GET",
            &format!("/v0/cameras/{id}/coverage?stream=main&start_us=0&end_us=4000000000000000"),
            &h,
            None,
        );
        if let Some(first) = r.json["items"][0]["start_us"].as_i64() {
            break first;
        }
        assert!(std::time::Instant::now() < deadline, "{}", r.json);
        std::thread::sleep(Duration::from_millis(250));
    };
    let set = json!({"request":1,"lanes":following(&id, start, now_us() + 3_600_000_000)});
    let instance = s.key();
    let mut w = media_socket(&s, &owner, "archive", &set, &instance);
    timeout(&w, 40);
    assert_eq!(ws_json(&mut w)["type"], "accepted");
    command(
        &mut w,
        2,
        json!({"op":"play","at_us":start,"rate_quarters":32}),
    );
    assert_eq!(reply(&mut w)["type"], "positioned");
    credit(&mut w, 3, 2, 64);
    assert_eq!(reply(&mut w)["type"], "accepted");
    // Until two keys have arrived after the first: each wait at the edge is longer than the idle limit, and nothing
    // closes the lane.
    let mut keys = vec![];
    while keys.len() < 3 {
        match seen(&mut w) {
            Seen::Picture { key, pts_us, .. } => {
                assert!(key, "key-only play sent a picture that is not a key");
                keys.push((std::time::Instant::now(), pts_us));
            }
            Seen::Text(v) if v["type"] == "gap" => {}
            Seen::Text(v) => panic!("unexpected reply while waiting at the edge: {v}"),
        }
    }
    let longest = keys.windows(2).map(|k| k[1].0 - k[0].0).max().unwrap();
    assert!(
        longest > Duration::from_secs(8),
        "the wait between keys ({longest:?}) was not well past the 4 s idle limit"
    );
    // The camera stops: nothing records, and the lane closes idle.
    let item = s.request("GET", &format!("/v0/cameras/{id}"), &h, None);
    let mut value = item.json["value"].clone();
    // The camera's state is read, not written (PUT /cameras/{id} is closed for v0).
    value.as_object_mut().unwrap().remove("state");
    value["enabled"] = false.into();
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{id}"),
        &[
            ("Authorization", owner.as_str()),
            ("If-Match", &format!("\"{}\"", item.json["version"])),
        ],
        Some(&value),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    let stopped = std::time::Instant::now();
    loop {
        match seen(&mut w) {
            Seen::Picture { .. } => {}
            Seen::Text(v) => {
                assert_eq!(v, json!({"type":"closed","lane":1,"reason":"idle"}));
                break;
            }
        }
    }
    assert!(stopped.elapsed() < Duration::from_secs(15));
}

/// A live lane's picture, as the handover check needs it.
#[derive(Clone, Copy, Debug)]
struct LivePicture {
    epoch: u32,
    pts_us: i64,
    key: bool,
    reset: bool,
    config: bool,
}

/// The handover from a following binding to the live lane: the live pictures arrive in increasing time
/// order, every recorded edge picture has a live picture with the same `pts_us`, and the live picture at `handover`,
/// the first live key later than `shown` (the last recorded picture shown), starts a decode: it is a key, and its
/// epoch began with a reset key carrying the decoder configuration, so a decoder started at it has what it needs.
fn check_handover(live: &[LivePicture], at_edge: &[i64], shown: i64, handover: usize) {
    for pair in live.windows(2) {
        assert!(
            pair[0].pts_us < pair[1].pts_us,
            "live pictures out of time order: {pair:?}"
        );
    }
    for pts in at_edge {
        assert!(
            live.iter().any(|p| p.pts_us == *pts),
            "recorded edge picture {pts} has no live picture with the same pts_us"
        );
    }
    let key = live[handover];
    assert!(key.key && key.pts_us > shown);
    let begun = live[..=handover]
        .iter()
        .rposition(|p| p.epoch != key.epoch)
        .map_or(0, |i| i + 1);
    let first = live[begun];
    assert!(
        first.reset && first.key && first.config,
        "the handover key's epoch {} did not begin with a configured reset key: {first:?}",
        key.epoch
    );
}

/// The handover check accepts a live lane that joined at a reset key, and fails on each of the three things it checks:
/// pictures out of time order, a recorded edge picture with no live counterpart, and a handover key whose epoch did not
/// begin with a configured reset key.
#[test]
fn the_handover_check_fails_on_each_thing_it_checks() {
    let picture = |epoch, pts_us, key, reset| LivePicture {
        epoch,
        pts_us,
        key,
        reset,
        config: reset,
    };
    let good = vec![
        picture(1, 100, true, true),
        picture(1, 200, false, false),
        picture(1, 300, false, false),
        picture(1, 400, true, false),
    ];
    check_handover(&good, &[200, 300], 300, 3);
    let fails = |live: Vec<LivePicture>, at_edge: Vec<i64>| {
        std::panic::catch_unwind(move || check_handover(&live, &at_edge, 300, 3)).is_err()
    };
    let mut out_of_order = good.clone();
    out_of_order.swap(1, 2);
    assert!(fails(out_of_order, vec![200, 300]));
    assert!(fails(good.clone(), vec![200, 250]));
    let mut no_reset = good.clone();
    no_reset[0].reset = false;
    no_reset[0].config = false;
    assert!(fails(no_reset, vec![200, 300]));
    let mut new_epoch_without_reset = good;
    new_epoch_without_reset[2].epoch = 2;
    new_epoch_without_reset[3].epoch = 2;
    assert!(fails(new_epoch_without_reset, vec![200, 300]));
}

/// With the loopback camera simulator recording: a following binding opened ten seconds back
/// plays at 4× to the newest picture and keeps delivering each new picture with `live_edge`, never `Closed`. The live
/// lane's pictures arrive in increasing `pts_us`; every recorded edge picture has the live lane's picture of the same
/// `pts_us` (one clock); and the live lane's first key later than the last recorded picture shown is a key a decoder
/// can start from with what that lane already sent (the client's handover point). Stopping the camera makes the
/// lane wait; starting it again gives a `Gap` and a fresh epoch; stopping it again closes the lane `idle` after the
/// limit, since waiting while nothing records is not progress.
#[test]
#[ignore = "starts the synthetic RTSP camera simulator"]
fn a_following_binding_delivers_at_the_edge_and_resumes_after_a_gap_in_order_with_live() {
    let sim = super::api::Simulator::new(1);
    let mut s = Service::with_env(&[("SW_TEST_LANE_IDLE_MS", "20000")]);
    let (_, owner) = s.owner();
    super::review1::recording(&mut s, &sim);
    let h = [("Authorization", owner.as_str())];
    let id = s.request("GET", "/v0/cameras", &h, None).json["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let enable = |s: &Service, enabled: bool| {
        let item = s.request("GET", &format!("/v0/cameras/{id}"), &h, None);
        let mut value = item.json["value"].clone();
        // The camera's state is read, not written (PUT /cameras/{id} is closed for v0).
        value.as_object_mut().unwrap().remove("state");
        value["enabled"] = enabled.into();
        let r = s.request(
            "PUT",
            &format!("/v0/cameras/{id}"),
            &[
                ("Authorization", owner.as_str()),
                ("If-Match", &format!("\"{}\"", item.json["version"])),
            ],
            Some(&value),
        );
        assert_eq!(r.status, 200, "{}", r.json);
    };
    // Ten seconds of footage before the binding's start.
    let deadline = std::time::Instant::now() + Duration::from_secs(40);
    let start = loop {
        let r = s.request(
            "GET",
            &format!("/v0/cameras/{id}/coverage?stream=main&start_us=0&end_us=4000000000000000"),
            &h,
            None,
        );
        let first = r.json["items"][0]["start_us"].as_i64();
        if first.is_some_and(|f| f <= now_us() - 10_000_000) {
            break now_us() - 10_000_000;
        }
        assert!(std::time::Instant::now() < deadline, "{}", r.json);
        std::thread::sleep(Duration::from_millis(250));
    };
    // The live lane, read on its own thread: every picture, in arrival order.
    let live_set = json!({"request":1,"lanes":[{"lane":1,"camera_id":id,"stream":"main","source":{"kind":"live"},"tracks":false,"codecs":["avc","hevc"]}]});
    let live_instance = s.key();
    let mut live = media_socket(&s, &owner, "live", &live_set, &live_instance);
    timeout(&live, 10);
    assert_eq!(ws_json(&mut live)["type"], "accepted");
    let live_pictures = Arc::new(std::sync::Mutex::new(Vec::<LivePicture>::new()));
    let collected = live_pictures.clone();
    std::thread::spawn(move || {
        while let Ok(message) = live.read() {
            if let tungstenite::Message::Binary(b) = message
                && let Ok(record) = sw_wire::Record::decode(b)
                && let sw_wire::Payload::Picture(p) = record.payload
            {
                collected.lock().unwrap().push(LivePicture {
                    epoch: record.epoch,
                    pts_us: p.pts_us,
                    key: p.key,
                    reset: p.reset,
                    config: !p.config.is_empty(),
                });
            }
        }
    });
    let set = json!({"request":1,"lanes":following(&id, start, now_us() + 3_600_000_000)});
    let instance = s.key();
    let mut w = media_socket(&s, &owner, "archive", &set, &instance);
    timeout(&w, 10);
    assert_eq!(ws_json(&mut w)["type"], "accepted");
    command(
        &mut w,
        2,
        json!({"op":"play","at_us":start,"rate_quarters":16}),
    );
    assert_eq!(reply(&mut w)["type"], "positioned");
    credit(&mut w, 3, 2, 64);
    assert_eq!(reply(&mut w)["type"], "accepted");
    let mut request = 4;
    let mut since_credit = 0;
    // Reads the following lane, topping its credit up; returns the next reply that is not a credit acceptance.
    let mut step = |w: &mut Ws| -> Seen {
        loop {
            let got = seen(w);
            match &got {
                Seen::Picture { .. } => {
                    since_credit += 1;
                    if since_credit == 32 {
                        since_credit = 0;
                        credit(w, request, 2, 32);
                        request += 1;
                    }
                }
                Seen::Text(v) if v["type"] == "accepted" => continue,
                Seen::Text(_) => {}
            }
            return got;
        }
    };
    // Catch up, then twenty pictures in a row at the edge.
    let mut at_edge = vec![];
    let mut last_pts = i64::MIN;
    let mut epoch = 0;
    while at_edge.len() < 20 {
        match step(&mut w) {
            Seen::Picture {
                pts_us,
                live_edge,
                epoch: e,
                ..
            } => {
                assert!(pts_us > last_pts);
                last_pts = pts_us;
                epoch = e;
                if live_edge {
                    at_edge.push(pts_us);
                } else {
                    at_edge.clear();
                }
            }
            Seen::Text(v) => panic!("unexpected reply while catching up: {v}"),
        }
    }
    let shown = *at_edge.last().unwrap();
    // The live lane's next key comes with the camera's next GOP.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let live = live_pictures.lock().unwrap();
        if let Some(handover) = live.iter().position(|p| p.key && p.pts_us > shown) {
            check_handover(&live, &at_edge, shown, handover);
            break;
        }
        drop(live);
        assert!(
            std::time::Instant::now() < deadline,
            "no live key after the last recorded picture shown"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    // Recording stops: the lane waits (pictures already in flight may still arrive), then resumes with a Gap and a
    // fresh epoch.
    enable(&s, false);
    let stopped = std::time::Instant::now();
    timeout(&w, 3);
    loop {
        match w.read() {
            Err(tungstenite::Error::Io(e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                break;
            }
            Ok(tungstenite::Message::Binary(_)) => {
                assert!(
                    stopped.elapsed() < Duration::from_secs(2),
                    "pictures kept coming"
                );
            }
            Ok(tungstenite::Message::Ping(_) | tungstenite::Message::Pong(_)) => {}
            Ok(tungstenite::Message::Text(t)) => {
                let v: Value = serde_json::from_str(&t).unwrap();
                assert_eq!(v["type"], "accepted", "{v}");
            }
            other => panic!("unexpected {other:?}"),
        }
    }
    timeout(&w, 40);
    enable(&s, true);
    match step(&mut w) {
        Seen::Text(v) => assert_eq!(v["type"], "gap", "{v}"),
        other => panic!("expected a gap, got {other:?}"),
    }
    match step(&mut w) {
        Seen::Picture {
            epoch: e,
            reset,
            key,
            live_edge,
            ..
        } => {
            assert!(e > epoch, "fresh epoch");
            // Whether it is still the newest when read depends on how fast the next picture is recorded.
            assert!(
                reset && key,
                "reset {reset}, key {key}, live_edge {live_edge}"
            );
        }
        other => panic!("expected the resumed picture, got {other:?}"),
    }
    // Recording stops again: once the limit passes with nothing recorded, the lane closes idle.
    enable(&s, false);
    let stopped = std::time::Instant::now();
    loop {
        match step(&mut w) {
            Seen::Picture { .. } => assert!(stopped.elapsed() < Duration::from_secs(2)),
            Seen::Text(v) => {
                assert_eq!(v, json!({"type":"closed","lane":1,"reason":"idle"}));
                break;
            }
        }
    }
    assert!(
        stopped.elapsed() >= Duration::from_secs(19),
        "{:?}",
        stopped.elapsed()
    );
}

/// `gaps=skip` exports the fixture's two runs as one file with the 10 s gap and the trailing hole left
/// out and listed in `X-Gaps`, an exact `Content-Length` and wall-clock `X-Start-Us` and `X-End-Us`; a plain export of
/// the same range is refused; a range without gaps gives the same bytes either way; the duration limit counts the
/// pictures, so a span over the hour exports when its footage is shorter.
#[test]
fn an_export_with_gaps_skipped_lists_them_and_counts_only_the_pictures() {
    let (s, owner, base) = seeded(&[]);
    let h = [("Authorization", owner.as_str())];
    let info = s.request("GET", "/v0/info", &h, None);
    assert!(
        info.json["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("export.skip_gaps"))
    );
    let export = |start: i64, end: i64, gaps: &str| {
        s.request(
            "GET",
            &format!("/v0/cameras/{CAMERA}/export?stream=main&start_us={start}&end_us={end}{gaps}"),
            &h,
            None,
        )
    };
    let plain = export(base, base + SPAN, "");
    assert_eq!(plain.status, 409, "{}", plain.json);
    assert_eq!(plain.json["code"], "range_gap");
    let r = export(base, base + SPAN, "&gaps=skip");
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(
        r.header("Content-Length")
            .unwrap()
            .parse::<usize>()
            .unwrap(),
        r.bytes.len()
    );
    assert_eq!(r.header("X-Start-Us"), Some(base.to_string().as_str()));
    assert_eq!(
        r.header("X-End-Us"),
        Some((base + 30_000_000).to_string().as_str())
    );
    assert_eq!(
        r.header("X-Gaps").unwrap(),
        format!(
            "{}-{},{}-{}",
            base + 15_000_000,
            base + 25_000_000,
            base + 30_000_000,
            base + SPAN
        )
    );
    // Without a gap: the same bytes, and nothing listed.
    let plain = export(base + at(10), base + at(200), "");
    let skipped = export(base + at(10), base + at(200), "&gaps=skip");
    assert_eq!((plain.status, skipped.status), (200, 200));
    assert_eq!(plain.bytes, skipped.bytes);
    assert_eq!(plain.header("X-Gaps"), None);
    assert_eq!(skipped.header("X-Gaps"), Some(""));
    // Two hours of span, twenty seconds of pictures.
    let early = base - 7_200_000_000;
    assert_eq!(export(early, base + SPAN, "").status, 413);
    let r = export(early, base + SPAN, "&gaps=skip");
    assert_eq!(r.status, 200, "{}", r.json);
    assert!(
        r.header("X-Gaps")
            .unwrap()
            .starts_with(&format!("{early}-{base},"))
    );
    // The span still has a ceiling: a recorded binding's.
    let r = export(base - 8 * 86_400_000_000, base + SPAN, "&gaps=skip");
    assert_eq!(r.status, 413, "{}", r.json);
    let r = export(base, base + SPAN, "&gaps=all");
    assert_eq!(r.status, 400, "{}", r.json);
}

/// A gaps=skip export leaves out at most /info.limits.export_max_gaps gaps. One with 129 gaps is refused
/// with 413 too_large; one with 128 succeeds and its X-Gaps header stays under 8 KiB.
#[test]
fn an_export_with_more_gaps_than_the_limit_is_refused() {
    let mut s = Service::with_env(&[]);
    let (_, owner) = s.owner();
    camera(&s, &owner);
    s.stop();
    let base = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        * 1_000_000
        - 600_000_000;
    // 130 runs of two pictures, 1.5 s apart: 129 gaps.
    let run = |r: u64| r as i64 * 1_500_000;
    let pictures: Vec<_> = (0..130u64)
        .flat_map(|r| [(r * 2, run(r), true), (r * 2 + 1, run(r) + FRAME, false)])
        .collect();
    write(
        &s.dir.path().join("footage"),
        &s.dir.path().join("index.db"),
        base,
        &pictures,
    );
    s.restart(true);
    let h = [("Authorization", owner.as_str())];
    let info = s.request("GET", "/v0/info", &h, None);
    assert_eq!(info.json["limits"]["export_max_gaps"], 128);
    let export = |runs: u64| {
        let end = base + run(runs - 1) + 2 * FRAME;
        s.request(
            "GET",
            &format!(
                "/v0/cameras/{CAMERA}/export?stream=main&start_us={base}&end_us={end}&gaps=skip"
            ),
            &h,
            None,
        )
    };
    let r = export(130);
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (413, Some("too_large")),
        "{}",
        r.json
    );
    let r = export(129);
    assert_eq!(r.status, 200, "{}", r.json);
    let gaps = r.header("X-Gaps").unwrap();
    assert_eq!(gaps.split(',').count(), 128);
    assert!(gaps.len() < 8192, "{} bytes", gaps.len());
}

/// Gaps=skip is refused by the byte limit as a plain export is.
#[test]
fn an_export_with_gaps_skipped_is_refused_by_the_byte_limit() {
    let (s, owner, base) = seeded(&[("SW_TEST_EXPORT_MAX_BYTES", "4096")]);
    let h = [("Authorization", owner.as_str())];
    let export = |end: i64, gaps: &str| {
        s.request(
            "GET",
            &format!("/v0/cameras/{CAMERA}/export?stream=main&start_us={base}&end_us={end}{gaps}"),
            &h,
            None,
        )
    };
    let plain = export(base + at(200), "");
    assert_eq!(
        (plain.status, plain.json["code"].as_str()),
        (413, Some("too_large"))
    );
    let skipped = export(base + SPAN, "&gaps=skip");
    assert_eq!(
        (skipped.status, skipped.json["code"].as_str()),
        (413, Some("too_large")),
        "{}",
        skipped.json
    );
    // A short one under the limit still succeeds.
    assert_eq!(export(base + at(10), "&gaps=skip").status, 200);
}

/// GET /coverage over a day of a stream that recorded one second in every two (43,200 runs) joins them as
/// it reads, into one run holding half the day, well inside the footage job's limit.
#[test]
fn coverage_of_a_day_of_a_stream_that_flaps_every_two_seconds() {
    let mut s = Service::with_env(&[]);
    let (_, owner) = s.owner();
    camera(&s, &owner);
    s.stop();
    let day = 86_400_000_000i64;
    let base = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        * 1_000_000
        - 2 * day;
    let (root, index) = (s.dir.path().join("footage"), s.dir.path().join("index.db"));
    write(&root, &index, base, &[]);
    // Index rows only: the runs as the fold would store them, one per segment, and nothing left to fold.
    let db = rusqlite::Connection::open(&index).unwrap();
    db.execute_batch(&format!(
        "BEGIN;
         WITH RECURSIVE n(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM n WHERE i<43199)
         INSERT INTO segments(stream,path,wall,rtp,end_us,clean)
             SELECT '{CAMERA}/main',printf('{CAMERA}/main/flap/%d.mp4',i),{base}+i*2000000,0,{base}+i*2000000+1000000,1 FROM n;
         DELETE FROM runs;
         WITH RECURSIVE n(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM n WHERE i<43199)
         INSERT INTO runs SELECT '{CAMERA}/main',{base}+i*2000000,{base}+i*2000000+1000000,1000000,
             {base}+i*2000000,{base}+i*2000000,0 FROM n;
         UPDATE run_streams SET dirty_from=NULL;
         COMMIT;"
    ))
    .unwrap();
    drop(db);
    s.restart(true);
    let started = std::time::Instant::now();
    let r = s.request(
        "GET",
        &format!(
            "/v0/coverage?cameras={CAMERA}&streams=main&start_us={base}&end_us={}&resolution_us=60000000",
            base + day
        ),
        &[("Authorization", owner.as_str())],
        None,
    );
    let took = started.elapsed();
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(
        r.json["items"][0],
        json!({"camera_id":CAMERA,"stream":"main","earliest_us":base,"runs":[
            {"start_us":base,"end_us":base + day - 1_000_000,"recorded_us":43_200_000_000i64}
        ]})
    );
    eprintln!("coverage of 43,200 runs in {took:?}");
    assert!(took < Duration::from_secs(10), "{took:?}");
}

/// A recorded binding that asks for tracks is charged its footage plus the 1 MiB its tracks may hold: 26 such lanes fit
/// a connection's 28 MiB, a 27th is refused as rate_limited, and 32 lanes without tracks still fit.
#[test]
fn a_binding_with_tracks_is_charged_for_them_against_the_connections_budget() {
    let (mut s, owner, base) = seeded(&[]);
    let instance = s.key();
    let mut w = media_socket(
        &s,
        &owner,
        "archive",
        &json!({"request":1,"lanes":[]}),
        &instance,
    );
    timeout(&w, 10);
    assert_eq!(ws_json(&mut w)["type"], "accepted");
    let lanes = |n: u16, tracks: bool| {
        (1..=n)
            .map(|lane| json!({"lane":lane,"camera_id":CAMERA,"stream":"main","source":{"kind":"recorded","range":{"start_us":base,"end_us":base + SPAN}},"tracks":tracks,"codecs":["avc"]}))
            .collect::<Vec<_>>()
    };
    let subscribe = |w: &mut Ws, request: u64, lanes: Vec<Value>| {
        let v = json!({"type":"subscribe","request":request,"lanes":lanes});
        w.send(tungstenite::Message::text(v.to_string())).unwrap();
        reply(w)
    };
    assert_eq!(
        rejected(&subscribe(&mut w, 2, lanes(27, true)), 2),
        "rate_limited"
    );
    assert_eq!(subscribe(&mut w, 3, lanes(26, true))["type"], "accepted");
    assert_eq!(subscribe(&mut w, 4, vec![])["type"], "accepted");
    assert_eq!(subscribe(&mut w, 5, lanes(32, false))["type"], "accepted");
    drop(w);
    s.stop();
}

/// A recorded binding of `camera` on `lane` over `start..end`, following when `follow`.
fn binding(lane: u16, camera: &str, start: i64, end: i64, follow: bool) -> Value {
    let mut source = json!({"kind":"recorded","range":{"start_us":start,"end_us":end}});
    if follow {
        source["follow"] = json!(true);
    }
    json!({"lane":lane,"camera_id":camera,"stream":"main","source":source,"tracks":false,"codecs":["avc"]})
}
fn subscribe(w: &mut Ws, request: u64, lanes: &[Value]) {
    let v = json!({"type":"subscribe","request":request,"lanes":lanes});
    w.send(tungstenite::Message::text(v.to_string())).unwrap();
}
fn command_on(w: &mut Ws, lane: u16, request: u64, action: Value) {
    let v = json!({"type":"playback","lane":lane,"request":request,"action":action});
    w.send(tungstenite::Message::text(v.to_string())).unwrap();
}
/// The next text reply, skipping pictures.
fn next_reply(w: &mut Ws) -> Value {
    loop {
        if let Got::Text(v) = next(w) {
            return v;
        }
    }
}

/// Disabling a camera closes each of its lanes with `disabled` (a lane waiting
/// for credit, a lane with a scrub waiting behind one that waits for its pre-roll credit, whose waiting scrub is
/// rejected with `camera_disabled` first, and a following lane at the newest picture), while a lane of another camera on the same
/// socket carries on. A subscribe adding a binding of the disabled camera is `Rejected(camera_disabled)` and changes no
/// binding; a racing subscribe that still lists the closed identical bindings has them ignored while its new lane takes
/// effect; a later omission frees the lane numbers. A media upgrade naming the camera is HTTP 409. Back to Active, its
/// old footage plays again.
#[test]
fn disabling_a_camera_closes_its_paused_seeking_and_following_lanes_and_other_lanes_carry_on() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    camera(&s, &owner);
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{SECOND}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Other","enabled":true,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    s.stop();
    let base = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        * 1_000_000
        - 120_000_000;
    let root = s.dir.path().join("footage");
    let index = s.dir.path().join("index.db");
    write_camera(
        &root,
        &index,
        base,
        &timeline(),
        StreamKind::Main,
        &[CAMERA, SECOND],
    );
    s.restart(true);
    let far = now_us() + 3_600_000_000;
    let lanes = [
        binding(1, CAMERA, base, base + SPAN, false),
        binding(2, CAMERA, base, base + SPAN, false),
        binding(3, CAMERA, base + at(375), far, true),
        binding(4, SECOND, base, base + SPAN, false),
    ];
    let instance = s.key();
    let mut w = media_socket(
        &s,
        &owner,
        "archive",
        &json!({"request":1,"lanes":lanes}),
        &instance,
    );
    timeout(&w, 10);
    assert_eq!(ws_json(&mut w)["type"], "accepted");
    // Lane 1 positioned and waiting for credit.
    command_on(
        &mut w,
        1,
        2,
        json!({"op":"play","at_us":base,"rate_quarters":4}),
    );
    assert_eq!(positioned(&reply(&mut w)).2, 0);
    // Lane 3 follows to the newest picture and waits there.
    command_on(
        &mut w,
        3,
        3,
        json!({"op":"play","at_us":base + at(375),"rate_quarters":16}),
    );
    assert_eq!(positioned(&reply(&mut w)).2, 375);
    command_on(
        &mut w,
        3,
        4,
        json!({"op":"credit","for_request":3,"pictures":64}),
    );
    assert_eq!(reply(&mut w)["type"], "accepted");
    assert_eq!(pictures(&mut w, 25).last(), Some(&399));
    quiet(&mut w);
    // Lane 2: a scrub into the gap lands on the first run's last picture and waits for its pre-roll credit; a second
    // scrub waits behind it.
    command_on(
        &mut w,
        2,
        5,
        json!({"op":"scrub","at_us":base + 17_000_000}),
    );
    assert_eq!(positioned(&reply(&mut w)).0, "gap_edge");
    assert_eq!(gap(&reply(&mut w), base), (15_000_000, 25_000_000));
    assert_eq!(pictures(&mut w, 1), vec![290]);
    quiet(&mut w);
    command_on(
        &mut w,
        2,
        6,
        json!({"op":"scrub","at_us":base + 26_000_000}),
    );
    quiet(&mut w);
    let r = super::states::set_state(&s, &owner, CAMERA, "disabled");
    assert_eq!(r.status, 200, "{}", r.json);
    let mut closed = std::collections::BTreeMap::new();
    let mut waiting = None;
    while closed.len() < 3 {
        let v = next_reply(&mut w);
        match v["type"].as_str().unwrap() {
            "closed" => {
                closed.insert(v["lane"].as_u64().unwrap(), v["reason"].clone());
            }
            "rejected" => {
                assert!(
                    !closed.contains_key(&2),
                    "the waiting scrub is rejected before lane 2 closes: {v}"
                );
                waiting = Some(rejected(&v, 6));
            }
            other => panic!("unexpected {other}: {v}"),
        }
    }
    assert_eq!(waiting.as_deref(), Some("camera_disabled"));
    assert_eq!(
        closed,
        [1, 2, 3].map(|lane| (lane, json!("disabled"))).into()
    );
    // The other camera's lane carries on.
    command_on(
        &mut w,
        4,
        7,
        json!({"op":"play","at_us":base,"rate_quarters":4}),
    );
    assert_eq!(positioned(&next_reply(&mut w)).2, 0);
    command_on(
        &mut w,
        4,
        8,
        json!({"op":"credit","for_request":7,"pictures":2}),
    );
    assert_eq!(next_reply(&mut w)["type"], "accepted");
    assert_eq!(pictures(&mut w, 2), vec![0, 1]);
    // A new binding of the disabled camera rejects the whole set, and no binding changes: lane 4 still answers.
    subscribe(&mut w, 9, &[binding(5, CAMERA, base, base + SPAN, false)]);
    assert_eq!(rejected(&next_reply(&mut w), 9), "camera_disabled");
    command_on(&mut w, 4, 10, json!({"op":"pause"}));
    assert_eq!(next_reply(&mut w), json!({"type":"accepted","request":10}));
    // A racing subscribe still listing the closed identical bindings: they are ignored, and its new lane takes effect.
    let mut racing = lanes.to_vec();
    racing.push(binding(6, SECOND, base, base + SPAN, false));
    subscribe(&mut w, 11, &racing);
    assert_eq!(next_reply(&mut w), json!({"type":"accepted","request":11}));
    command_on(
        &mut w,
        6,
        12,
        json!({"op":"play","at_us":base,"rate_quarters":4}),
    );
    assert_eq!(positioned(&next_reply(&mut w)).2, 0);
    // Omitting the closed lanes frees their numbers for another camera's binding.
    subscribe(&mut w, 13, &[lanes[3].clone(), racing[4].clone()]);
    assert_eq!(next_reply(&mut w), json!({"type":"accepted","request":13}));
    subscribe(
        &mut w,
        14,
        &[
            lanes[3].clone(),
            racing[4].clone(),
            binding(1, SECOND, base, base + SPAN, false),
        ],
    );
    assert_eq!(next_reply(&mut w), json!({"type":"accepted","request":14}));
    // A media upgrade naming the disabled camera is refused before the upgrade.
    let instance = s.key();
    let set = json!({"request":1,"lanes":[binding(1, CAMERA, base, base + SPAN, false)]});
    assert_eq!(
        s.try_socket(
            &super::review1::media_path(&instance, "archive", &set),
            &owner,
            "sw.media.v0"
        )
        .err(),
        Some(409)
    );
    // Back to Active: its old footage plays again.
    let r = super::states::set_state(&s, &owner, CAMERA, "active");
    assert_eq!(r.status, 200, "{}", r.json);
    let mut again = lane(&mut s, &owner, base, base + SPAN, json!(["avc"]));
    command(
        &mut again,
        2,
        json!({"op":"play","at_us":base,"rate_quarters":4}),
    );
    assert_eq!(positioned(&reply(&mut again)).2, 0);
    credit(&mut again, 3, 2, 2);
    assert_eq!(reply(&mut again)["type"], "accepted");
    assert_eq!(pictures(&mut again, 2), vec![0, 1]);
}

/// A lane closed by a recheck is nothing to deliver, not a socket error. Two cameras play on one
/// archive socket, each with credit, and pictures large enough (256 KiB) that a batch stops at its byte limit with
/// credit left. A test seam holds lane 2 after the last record of a batch (confirmed by its marker), so lane 1 is next
/// in turn with credit; the first camera is disabled during the hold. Once it is released, lane 1 closes with
/// `disabled` and sends nothing more, lane 2 delivers the rest of its credit, and the socket stays open: more credit
/// on lane 2 is accepted and delivered.
#[test]
fn a_lane_closed_by_a_disable_while_it_had_credit_leaves_the_other_lane_and_the_socket_playing() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    camera(&s, &owner);
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{SECOND}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Other","enabled":true,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    s.stop();
    let base = now_us() - 120_000_000;
    let timeline: Vec<_> = (0..100u64)
        .map(|n| (n, n as i64 * FRAME, n % 25 == 0))
        .collect();
    write_sized(
        &s.dir.path().join("footage"),
        &s.dir.path().join("index.db"),
        base,
        &timeline,
        StreamKind::Main,
        &[CAMERA, SECOND],
        256 * 1024,
    );
    s.restart(true);
    let lanes = [
        binding(1, CAMERA, base, base + SPAN, false),
        binding(2, SECOND, base, base + SPAN, false),
    ];
    let instance = s.key();
    let mut w = media_socket(
        &s,
        &owner,
        "archive",
        &json!({"request":1,"lanes":lanes}),
        &instance,
    );
    timeout(&w, 10);
    assert_eq!(ws_json(&mut w)["type"], "accepted");
    for (lane, request) in [(1, 2), (2, 3)] {
        command_on(
            &mut w,
            lane,
            request,
            json!({"op":"play","at_us":base,"rate_quarters":4}),
        );
        assert_eq!(positioned(&reply(&mut w)).2, 0);
    }
    let hold = s.dir.path().join("fixture-media-after-hold");
    let held = s.dir.path().join("fixture-media-after-held");
    std::fs::write(&hold, b"2").unwrap();
    command_on(
        &mut w,
        1,
        4,
        json!({"op":"credit","for_request":2,"pictures":64}),
    );
    command_on(
        &mut w,
        2,
        5,
        json!({"op":"credit","for_request":3,"pictures":64}),
    );
    // Pictures are read as they come, so the server is never stopped by a full socket; counted by lane.
    let mut seen = ByLane::default();
    w.get_ref()
        .sock
        .set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !held.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "lane 2's delivery never reached its hold: {seen:?}"
        );
        seen.read(&mut w);
    }
    // Drain what was sent before the hold.
    while seen.read(&mut w) {}
    assert!(
        seen.first < 64 && seen.second > 0,
        "lane 1 had credit left when lane 2 was held: {seen:?}"
    );
    assert_eq!(
        super::states::set_state(&s, &owner, CAMERA, "disabled").status,
        200
    );
    std::fs::remove_file(&hold).unwrap();
    // Everything until lane 2 has all 64 pictures of its credit.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while seen.second < 64 {
        assert!(
            std::time::Instant::now() < deadline,
            "lane 2 never had all its credit: {seen:?}"
        );
        seen.read(&mut w);
    }
    timeout(&w, 10);
    let (closed, after_close, replies) = (seen.closed, seen.after_close, &seen.replies);
    assert!(closed, "lane 1 never closed: {replies:?}");
    assert_eq!(after_close, 0, "lane 1 pictures after its close");
    let accepted = replies.iter().filter(|v| v["type"] == "accepted").count();
    assert_eq!(accepted, 2, "{replies:?}");
    // The socket is still open: more credit on lane 2 is accepted and delivered.
    command_on(
        &mut w,
        2,
        6,
        json!({"op":"credit","for_request":3,"pictures":4}),
    );
    assert_eq!(reply(&mut w)["type"], "accepted");
    assert_eq!(pictures(&mut w, 4), vec![64, 65, 66, 67]);
    quiet(&mut w);
}

/// What an archive socket sent, counted by lane, for the test above.
#[derive(Debug, Default)]
struct ByLane {
    first: usize,
    second: usize,
    closed: bool,
    after_close: usize,
    replies: Vec<Value>,
}
impl ByLane {
    /// Read one message, if one comes within the socket's read timeout. Returns whether one came; a socket that ended
    /// fails the test.
    fn read(&mut self, w: &mut Ws) -> bool {
        let m = match w.read() {
            Ok(m) => m,
            Err(tungstenite::Error::Io(e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return false;
            }
            Err(e) => panic!("the socket ended ({self:?}): {e}"),
        };
        match m {
            tungstenite::Message::Text(t) => {
                let v: Value = serde_json::from_str(&t).unwrap();
                if v == json!({"type":"closed","lane":1,"reason":"disabled"}) {
                    self.closed = true;
                }
                self.replies.push(v);
            }
            tungstenite::Message::Binary(b) => {
                let record = sw_wire::Record::decode(b).unwrap();
                if matches!(record.payload, sw_wire::Payload::Picture(_)) {
                    match record.lane {
                        1 if self.closed => self.after_close += 1,
                        1 => self.first += 1,
                        _ => self.second += 1,
                    }
                }
            }
            tungstenite::Message::Close(c) => panic!("the socket closed ({self:?}): {c:?}"),
            _ => {}
        }
        true
    }
}
