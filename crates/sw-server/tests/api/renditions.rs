//! A snapshot's main-stream rendition (`GET /v0/snapshots/{id}?width=` above 640, capability `snapshots.main`)
//! against the running binary: the snapshot comes from analysis of fakecam's sub stream (the analysis test hook), and
//! its rendition is decoded by the server's own decoder from fakecam's main stream (synthetic video on loopback, H.264
//! or H.265 at the size the test asks), from the packet ring or from the recorded segment. The pictures are never
//! looked at as pictures: only their sizes, types, headers and the server's note of what it decoded are checked.
use super::Service;
use super::analysis::{
    SEC, add_camera_with, analysis_state, coverage, get, incidents, now_us, script, wait, walk,
};
use super::setup::Fakecam;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const CAMERA: &str = "00000000-0000-4000-8000-0000000000a1";
/// fakecam's main stream sends a picture every 100 ms.
const MAIN_INTERVAL_US: i64 = SEC / 10;

/// A lossy WebP's size, from its `VP8 ` chunk's frame header (RFC 9649 section 2.5 and RFC 6386 section 9.1).
fn webp_size(bytes: &[u8]) -> (u16, u16) {
    assert!(
        bytes.starts_with(b"RIFF") && &bytes[8..16] == b"WEBPVP8 ",
        "not a lossy WebP"
    );
    let le = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]) & 0x3fff;
    (le(26), le(28))
}

/// The renditions the server made so far (`<data>/test-renditions`): snapshot, where the pictures came from (`ring` or
/// `segment`), the decoded picture's time and sequence, and the size made.
fn made(s: &Service) -> Vec<(String, String, i64, String)> {
    std::fs::read_to_string(s.dir.path().join("test-renditions"))
        .unwrap_or_default()
        .lines()
        .map(|line| {
            let f: Vec<&str> = line.split(' ').collect();
            (
                f[0].to_owned(),
                f[1].to_owned(),
                f[2].parse().unwrap(),
                f[4].to_owned(),
            )
        })
        .collect()
}

/// How the main stream records, and so how long its packet ring keeps pictures.
#[derive(Clone, Copy)]
enum Main {
    /// Incidents, the ring keeping their pre-roll and the 10 s a cue may be late: 12 s here.
    Incidents,
    /// Everything, the ring keeping only the newest group.
    Continuous,
    /// Nothing, the ring keeping only the newest group.
    Off,
}

/// A server with the analysis hook on (and `env`), and a camera on its own fakecam whose main stream is `size` in
/// `codec`, recording as `main` says.
fn started(
    env: &[(&str, &str)],
    size: &str,
    codec: &str,
    main: Main,
) -> (Service, String, Fakecam) {
    let mut vars = vec![("SW_TEST_ANALYSIS", "1")];
    vars.extend_from_slice(env);
    let mut s = Service::with_env(&vars);
    let (_, owner) = s.owner();
    let cam = Fakecam::start(&["--main-size", size, "--main-codec", codec]);
    // Timed stills (on by default every 30 s) decode frames too, which a held decode (`SW_TEST_FRAME_HOLD`) would stall.
    let main = match main {
        Main::Incidents => {
            json!([{"key":"mode","value":"incidents"},{"key":"pre_roll_us","value":2*SEC},{"key":"post_roll_us","value":2*SEC},{"key":"timed_stills","value":{"every_s":0}}])
        }
        Main::Continuous => {
            json!([{"key":"mode","value":"continuous"},{"key":"timed_stills","value":{"every_s":0}}])
        }
        Main::Off => {
            json!([{"key":"mode","value":"off"},{"key":"timed_stills","value":{"every_s":0}}])
        }
    };
    add_camera_with(&s, &owner, &cam, 1, CAMERA, main, json!([]));
    wait(40, "analysis running", || {
        (analysis_state(&s, &owner, CAMERA).as_deref() == Some("running")).then_some(())
    });
    (s, owner, cam)
}

/// A walker scripted from a second from now for 3 s: its incident's snapshot, once the incident has ended and the
/// snapshot can be read.
fn snapshot(s: &Service, owner: &str) -> Value {
    let t0 = now_us() + SEC;
    let before: Vec<Value> = incidents(s, owner, CAMERA);
    script(s, &[walk(t0, t0 + 3 * SEC)]);
    let incident = wait(40, "the object incident's end", || {
        incidents(s, owner, CAMERA).into_iter().find(|i| {
            i["kind"] == "object"
                && !i["end_us"].is_null()
                && !i["snapshot"].is_null()
                && !before.iter().any(|b| b["id"] == i["id"])
        })
    });
    // Readable once the image directory's probe has verified it (an ask at the snapshot's own width starts nothing).
    let id = incident["snapshot"]["id"].as_str().unwrap().to_owned();
    wait(30, "the snapshot readable", || {
        let r = s.request(
            "GET",
            &format!("/v0/snapshots/{id}?width=640"),
            &[("Authorization", owner)],
            None,
        );
        (r.status == 200).then_some(())
    });
    incident["snapshot"].clone()
}

fn ask(s: &Service, owner: &str, id: &str, query: &str) -> super::api::Reply {
    let r = s.request(
        "GET",
        &format!("/v0/snapshots/{id}{query}"),
        &[("Authorization", owner)],
        None,
    );
    assert_eq!(r.status, 200, "{}", r.json);
    r
}

/// Asks for the rendition until it is served, at most `seconds`.
fn served(s: &Service, owner: &str, id: &str, seconds: u64) -> super::api::Reply {
    wait(seconds, "the main-stream rendition", || {
        let r = ask(s, owner, id, "?width=1920");
        (r.header("X-Snapshot-Rendition") == Some("main")).then_some(r)
    })
}

/// The rendition of `snapshot` was made once, from `from` (when it matters), at the main picture nearest the snapshot's
/// own time by the server's time for each stream (within half a main interval of it, with a little slack for the
/// server's slewing of each stream onto its timeline), `size` in size; and the snapshot now lists its width. This
/// checks the server's times only, not that the two pictures were captured together: each stream's time is anchored to
/// when its pictures arrive.
fn check_made_nearest_by_server_time(
    s: &Service,
    owner: &str,
    snapshot: &Value,
    from: Option<&str>,
    size: (u16, u16),
) {
    let id = snapshot["id"].as_str().unwrap();
    let at_us = snapshot["at_us"].as_i64().unwrap();
    let made = made(s);
    let lines: Vec<_> = made.iter().filter(|m| m.0 == id).collect();
    assert_eq!(lines.len(), 1, "{made:?}");
    let (_, origin, picture_us, made_size) = lines[0];
    if let Some(from) = from {
        assert_eq!(origin, from, "{made:?}");
    }
    assert!(
        (picture_us - at_us).abs() <= MAIN_INTERVAL_US / 2 + 10_000,
        "the picture at {picture_us} for a snapshot at {at_us}"
    );
    assert_eq!(*made_size, format!("{}x{}", size.0, size.1));
    let listed = wait(10, "the snapshot listing the rendition's width", || {
        incidents(s, owner, CAMERA)
            .into_iter()
            .find(|i| i["snapshot"]["id"] == id)
            .filter(|i| i["snapshot"]["widths"] == json!([320, 640, size.0]))
    });
    assert_eq!(listed["snapshot"]["at_us"], snapshot["at_us"]);
}

/// A rendition from the ring (an incident-mode stream's, which still holds the snapshot's moment) of a main stream
/// `size` in `codec`, served at `expected`, revalidated with a byte-derived ETag, and kept: asked again, it is not
/// made again.
fn made_from_the_ring(size: &str, codec: &str, expected: (u16, u16)) {
    let (s, owner, _cam) = started(&[], size, codec, Main::Incidents);
    let info = get(&s, &owner, "/v0/info");
    assert!(
        info["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("snapshots.main")),
        "{info}"
    );
    let snapshot = snapshot(&s, &owner);
    let id = snapshot["id"].as_str().unwrap();
    assert_eq!(snapshot["widths"], json!([320, 640]));
    let r = served(&s, &owner, id, 20);
    assert_eq!(r.header("Content-Type"), Some("image/webp"));
    assert_eq!(r.header("Cache-Control"), Some("private, no-cache"));
    let etag = r.header("ETag").unwrap();
    let prefix = format!("\"{id}.{}.", expected.0);
    assert!(
        etag.starts_with(&prefix) && etag.ends_with('"') && etag.len() == prefix.len() + 17,
        "unexpected byte-derived ETag: {etag}"
    );
    assert_eq!(webp_size(&r.bytes), expected);
    check_made_nearest_by_server_time(&s, &owner, &snapshot, Some("ring"), expected);
    // Kept with the snapshot: the same picture again, not made again, and the snapshot's own widths as they were.
    let again = ask(&s, &owner, id, "?width=4000");
    assert_eq!(again.bytes, r.bytes);
    assert_eq!(made(&s).len(), 1);
    let own = ask(&s, &owner, id, "?width=640");
    assert_eq!(webp_size(&own.bytes), (640, 360));
    assert_eq!(own.header("X-Snapshot-Rendition"), None);
    let small = ask(&s, &owner, id, "?width=200");
    assert_eq!(webp_size(&small.bytes), (320, 180));
}

#[test]
fn an_h264_rendition_is_made_from_the_ring_on_the_first_ask_at_1920() {
    made_from_the_ring("1920x1080", "H264", (1920, 1080));
}

#[test]
fn an_hevc_rendition_is_made_from_the_ring_and_a_smaller_main_stream_is_never_enlarged() {
    made_from_the_ring("1280x720", "H265", (1280, 720));
}

/// A rendition from the recorded segment of a main stream in `codec`, recorded continuously: its ring, one group long,
/// has moved on past the snapshot's moment by the time it is asked for.
fn made_from_the_segment(codec: &str) {
    let (s, owner, _cam) = started(&[], "1920x1080", codec, Main::Continuous);
    let snapshot = snapshot(&s, &owner);
    let id = snapshot["id"].as_str().unwrap();
    let at_us = snapshot["at_us"].as_i64().unwrap();
    wait(20, "the snapshot's moment recorded", || {
        coverage(&s, &owner, CAMERA, at_us - 5 * SEC)
            .iter()
            .any(|(from, to)| *from <= at_us && at_us < *to)
            .then_some(())
    });
    // Past the ring's reach: a group (fakecam sends a key every half second).
    while now_us() < at_us + 2 * SEC {
        std::thread::sleep(Duration::from_millis(100));
    }
    let r = served(&s, &owner, id, 20);
    assert_eq!(webp_size(&r.bytes), (1920, 1080));
    check_made_nearest_by_server_time(&s, &owner, &snapshot, Some("segment"), (1920, 1080));
}

#[test]
fn an_h264_rendition_is_made_from_the_recorded_segment() {
    made_from_the_segment("H264");
}

#[test]
fn an_hevc_rendition_is_made_from_the_recorded_segment() {
    made_from_the_segment("H265");
}

#[test]
fn a_main_stream_no_wider_than_the_snapshot_gives_no_rendition_and_stores_nothing() {
    let (s, owner, _cam) = started(&[], "640x480", "H264", Main::Incidents);
    let snapshot = snapshot(&s, &owner);
    let id = snapshot["id"].as_str().unwrap();
    let r = wait(20, "the answer that there is none", || {
        let r = ask(&s, &owner, id, "?width=1920");
        (r.header("X-Snapshot-Rendition") == Some("none")).then_some(r)
    });
    assert_eq!(webp_size(&r.bytes), (640, 360));
    assert_eq!(r.header("Cache-Control"), Some("private, no-cache"));
    let etag = r.header("ETag").unwrap();
    let prefix = format!("\"{id}.640.");
    assert!(
        etag.starts_with(&prefix) && etag.ends_with('"') && etag.len() == prefix.len() + 17,
        "unexpected byte-derived ETag: {etag}"
    );
    // Decoded once (at 640×360, never enlarged), and nothing stored.
    let made = made(&s);
    assert_eq!(made.len(), 1, "{made:?}");
    assert_eq!(made[0].3, "640x360");
    let listed = incidents(&s, &owner, CAMERA)
        .into_iter()
        .find(|i| i["snapshot"]["id"] == id)
        .unwrap();
    assert_eq!(listed["snapshot"]["widths"], json!([320, 640]));
}

#[test]
fn with_the_footage_gone_the_answer_is_the_snapshot_saying_so() {
    // The main stream records nothing and its ring keeps one group: soon after the incident its moment is nowhere.
    let (s, owner, _cam) = started(&[], "1920x1080", "H264", Main::Off);
    let snapshot = snapshot(&s, &owner);
    let id = snapshot["id"].as_str().unwrap();
    let at_us = snapshot["at_us"].as_i64().unwrap();
    while now_us() < at_us + 2 * SEC {
        std::thread::sleep(Duration::from_millis(100));
    }
    let r = wait(20, "the answer that the footage is gone", || {
        let r = ask(&s, &owner, id, "?width=1920");
        (r.header("X-Snapshot-Rendition") == Some("footage_gone")).then_some(r)
    });
    assert_eq!(webp_size(&r.bytes), (640, 360));
    assert_eq!(r.header("Cache-Control"), Some("private, no-cache"));
    assert!(made(&s).is_empty());
}

#[test]
fn a_rendition_that_takes_long_answers_the_snapshot_at_once_and_is_served_once_made() {
    // Each decode waits for the test (`SW_TEST_FRAME_HOLD`).
    let (s, owner, _cam) = started(
        &[("SW_TEST_FRAME_HOLD", "1")],
        "1920x1080",
        "H264",
        Main::Incidents,
    );
    let first = snapshot(&s, &owner);
    let second = snapshot(&s, &owner);
    let (first_id, second_id) = (
        first["id"].as_str().unwrap(),
        second["id"].as_str().unwrap(),
    );
    let (held, release) = (
        s.dir.path().join("test-frame-held"),
        s.dir.path().join("test-frame-release"),
    );
    // The first ask starts the rendition and waits a short while for it, then answers the snapshot's own width.
    let asked = Instant::now();
    let r = ask(&s, &owner, first_id, "?width=1920");
    assert!(
        asked.elapsed() >= Duration::from_secs(2),
        "{:?}",
        asked.elapsed()
    );
    assert_eq!(r.header("X-Snapshot-Rendition"), Some("pending"));
    assert_eq!(r.header("Cache-Control"), Some("private, no-cache"));
    assert_eq!(webp_size(&r.bytes), (640, 360));
    wait(20, "the decode held", || held.exists().then_some(()));
    // While it is being made, another snapshot's ask answers at once, and it is made afterwards.
    let asked = Instant::now();
    let busy = ask(&s, &owner, second_id, "?width=1920");
    assert!(
        asked.elapsed() < Duration::from_secs(1),
        "{:?}",
        asked.elapsed()
    );
    assert_eq!(busy.header("X-Snapshot-Rendition"), Some("pending"));
    assert_eq!(webp_size(&busy.bytes), (640, 360));
    std::fs::write(&release, b"").unwrap();
    wait(20, "the second decode held", || {
        (held.exists() && !release.exists()).then_some(())
    });
    std::fs::write(&release, b"").unwrap();
    assert_eq!(
        webp_size(&served(&s, &owner, first_id, 20).bytes),
        (1920, 1080)
    );
    assert_eq!(
        webp_size(&served(&s, &owner, second_id, 20).bytes),
        (1920, 1080)
    );
    // From the ring or the segment, as long as the two incidents took.
    check_made_nearest_by_server_time(&s, &owner, &first, None, (1920, 1080));
    check_made_nearest_by_server_time(&s, &owner, &second, None, (1920, 1080));
}

/// Past its limit, a rendition held in its decode keeps its slot (the answer stays `pending`) until
/// the decode ends; then it stores nothing, and the answer says none can be made.
#[test]
fn a_rendition_past_its_time_limit_is_given_up_and_nothing_is_stored() {
    // Each decode waits for the test (`SW_TEST_FRAME_HOLD`), and a rendition is given 3 s in all.
    let (s, owner, _cam) = started(
        &[
            ("SW_TEST_FRAME_HOLD", "1"),
            ("SW_TEST_RENDITION_LIMIT_MS", "3000"),
        ],
        "1920x1080",
        "H264",
        Main::Incidents,
    );
    let snapshot = snapshot(&s, &owner);
    let id = snapshot["id"].as_str().unwrap();
    let (held, release) = (
        s.dir.path().join("test-frame-held"),
        s.dir.path().join("test-frame-release"),
    );
    let r = ask(&s, &owner, id, "?width=1920");
    assert_eq!(r.header("X-Snapshot-Rendition"), Some("pending"));
    wait(20, "the decode held", || held.exists().then_some(()));
    // Past the limit (3 s, long before the usual 20 s), with the decode still held: still being made, as the decode
    // has not ended.
    std::thread::sleep(Duration::from_secs(5));
    let held_on = ask(&s, &owner, id, "?width=1920");
    assert_eq!(held_on.header("X-Snapshot-Rendition"), Some("pending"));
    assert_eq!(webp_size(&held_on.bytes), (640, 360));
    // The held decode is let go and ends: past its limit, what it made is not stored, and the answer says none can be
    // made.
    std::fs::write(&release, b"").unwrap();
    wait(20, "the decode let go", || (!held.exists()).then_some(()));
    let given_up = wait(8, "the rendition given up", || {
        let r = ask(&s, &owner, id, "?width=1920");
        (r.header("X-Snapshot-Rendition") == Some("none")).then_some(r)
    });
    assert_eq!(webp_size(&given_up.bytes), (640, 360));
    assert_eq!(given_up.header("Cache-Control"), Some("private, no-cache"));
    assert!(made(&s).is_empty(), "{:?}", made(&s));
    let listed = incidents(&s, &owner, CAMERA)
        .into_iter()
        .find(|i| i["snapshot"]["id"] == id)
        .unwrap();
    assert_eq!(listed["snapshot"]["widths"], json!([320, 640]));
}

/// A rendition whose append is held in the production stills' hand past its 2 s wait keeps the
/// rendition slot until the append returns (B does not start decoding meanwhile), the HTTP ask stays bounded at 2 s,
/// and once the append returns A's outcome is what the append did (not `none`).
#[test]
fn a_rendition_held_in_the_stills_hand_past_two_seconds_keeps_its_slot_and_reports_its_outcome() {
    let stall_dir = tempfile::tempdir().unwrap();
    let stall = stall_dir.path().join("stall");
    let (s, owner, _cam) = started(
        &[("SW_TEST_IMAGES_WRITE_STALL", stall.to_str().unwrap())],
        "1920x1080",
        "H264",
        Main::Continuous,
    );
    let first = snapshot(&s, &owner);
    let second = snapshot(&s, &owner);
    let (first_id, second_id) = (
        first["id"].as_str().unwrap(),
        second["id"].as_str().unwrap(),
    );
    let (first_at, second_at) = (
        first["at_us"].as_i64().unwrap(),
        second["at_us"].as_i64().unwrap(),
    );
    wait(20, "both moments recorded", || {
        let ranges = coverage(&s, &owner, CAMERA, first_at - 5 * SEC);
        let has = |t: i64| ranges.iter().any(|(from, to)| *from <= t && t < *to);
        (has(first_at) && has(second_at)).then_some(())
    });
    // Stop live analysis so no preview writes compete for the stills' hand while we stall the rendition's append.
    assert_eq!(
        super::states::set_state(&s, &owner, CAMERA, "disabled").status,
        200
    );
    wait(20, "analysis stopped for the disabled camera", || {
        (analysis_state(&s, &owner, CAMERA).as_deref() != Some("running")).then_some(())
    });
    std::thread::sleep(Duration::from_millis(300));
    std::fs::write(&stall, b"").unwrap();

    // Ask for A on a thread so we can queue B while A is held in the stills' hand, before the 2 s waits expire.
    let (first_reply, entered_hand) = std::thread::scope(|scope| {
        let a = scope.spawn(|| {
            let asked_a = Instant::now();
            let reply = ask(&s, &owner, first_id, "?width=1920");
            (reply, asked_a.elapsed())
        });
        wait(15, "A decoded and entering the stills' hand", || {
            (made(&s).len() == 1).then_some(())
        });
        let entered_hand = Instant::now();
        let asked_b = Instant::now();
        let busy = ask(&s, &owner, second_id, "?width=1920");
        assert!(
            asked_b.elapsed() < Duration::from_secs(1),
            "B waited {:?}",
            asked_b.elapsed()
        );
        assert_eq!(busy.header("X-Snapshot-Rendition"), Some("pending"));
        (a.join().unwrap(), entered_hand)
    });
    // A's HTTP ask stayed bounded at its 2 s wait and answered pending.
    assert!(
        first_reply.1 >= Duration::from_secs(2) && first_reply.1 < Duration::from_secs(5),
        "A's HTTP ask took {:?}",
        first_reply.1
    );
    assert_eq!(
        first_reply.0.header("X-Snapshot-Rendition"),
        Some("pending")
    );
    // Hold A in the stills' hand well past the hand's 2 s IMAGE_WAIT (3 s from entering the hand): B must not have
    // started decoding and A must still be pending, never `none`.
    if let Some(remaining) = Duration::from_secs(3).checked_sub(entered_hand.elapsed()) {
        std::thread::sleep(remaining);
    }
    assert_eq!(
        made(&s).len(),
        1,
        "B started decoding while A was still in the stills' hand: {:?}",
        made(&s)
    );
    let still_pending = ask(&s, &owner, first_id, "?width=1920");
    assert_eq!(
        still_pending.header("X-Snapshot-Rendition"),
        Some("pending")
    );
    // Release the stills' hand: A finishes storing and answers `main` (not `none`), then B decodes and stores.
    std::fs::remove_file(&stall).unwrap();
    let a_done = served(&s, &owner, first_id, 20);
    assert_eq!(webp_size(&a_done.bytes), (1920, 1080));
    let b_done = served(&s, &owner, second_id, 20);
    assert_eq!(webp_size(&b_done.bytes), (1920, 1080));
    assert_eq!(made(&s).len(), 2, "{:?}", made(&s));
}
