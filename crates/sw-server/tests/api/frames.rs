//! Preview frames: each camera's recent frame (`GET /v0/cameras/{id}/frame`, capability `cameras.frame`) against the
//! running binary, on fakecam's streams (synthetic video on loopback) decoded by the server's own decoder. The frames
//! are never looked at as pictures: only their sizes, types and headers are checked.
use super::Service;
use super::analysis::{CAMERA_A, CAMERA_B, add_camera_with, now_us, wait};
use super::review1::device_for;
use super::setup::Fakecam;
use super::states::set_state;
use serde_json::{Value, json};
use std::time::Duration;

/// fakecam's sub stream is 320×240: a frame keeps its width and takes the 16:9 default display aspect.
const FRAME_SIZE: (u16, u16) = (320, 180);

fn frame(s: &Service, auth: &str, camera: &str) -> super::api::Reply {
    s.request(
        "GET",
        &format!("/v0/cameras/{camera}/frame"),
        &[("Authorization", auth)],
        None,
    )
}

/// The frames the server has made so far (`<data>/test-frame-decodes`, one line each).
fn decodes(s: &Service) -> usize {
    std::fs::read_to_string(s.dir.path().join("test-frame-decodes"))
        .map_or(0, |text| text.lines().count())
}

/// A lossy WebP's size, from its `VP8 ` chunk's frame header (RFC 9649 section 2.5 and RFC 6386 section 9.1).
fn webp_size(bytes: &[u8]) -> (u16, u16) {
    assert_eq!(&bytes[0..4], b"RIFF");
    assert_eq!(&bytes[8..12], b"WEBP");
    assert_eq!(&bytes[12..16], b"VP8 ", "a simple lossy WebP");
    assert_eq!(
        &bytes[23..26],
        [0x9d, 0x01, 0x2a],
        "a key frame's start code"
    );
    let side = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]) & 0x3fff;
    (side(26), side(28))
}

/// A camera on its own fakecam, recording nothing.
fn camera(s: &Service, owner: &str, n: u16, id: &str) -> Fakecam {
    let cam = Fakecam::start(&[]);
    add_camera_with(s, owner, &cam, n, id, json!([]), json!([]));
    cam
}

/// Waits for the camera's frame, at most `seconds`.
fn served(s: &Service, auth: &str, camera: &str, seconds: u64) -> super::api::Reply {
    wait(seconds, "the camera's frame", || {
        let r = frame(s, auth, camera);
        (r.status == 200).then_some(r)
    })
}

fn health_state(s: &Service, owner: &str, camera: &str, stream: &str) -> Option<String> {
    let r = s.request(
        "GET",
        &format!("/v0/cameras/{camera}/health"),
        &[("Authorization", owner)],
        None,
    );
    r.json["value"]["streams"][stream]["state"]
        .as_str()
        .map(str::to_owned)
}

fn code(r: &super::api::Reply) -> &str {
    r.json["code"].as_str().unwrap_or("")
}

#[test]
fn a_frame_comes_from_the_sub_stream_only_when_asked_and_once_per_key_picture() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let info = s.request("GET", "/v0/info", &[("Authorization", &owner)], None);
    let capabilities = info.json["capabilities"].as_array().unwrap();
    assert!(
        capabilities.contains(&json!("cameras.frame")),
        "{capabilities:?}"
    );
    let _cam = camera(&s, &owner, 1, CAMERA_A);
    // The sub stream runs, and nobody has asked: nothing is decoded.
    wait(30, "the sub stream live", || {
        (health_state(&s, &owner, CAMERA_A, "sub").as_deref() == Some("live")).then_some(())
    });
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(decodes(&s), 0, "a frame was made before anyone asked");

    let first = served(&s, &owner, CAMERA_A, 20);
    let asked_us = now_us();
    assert_eq!(first.header("Content-Type"), Some("image/webp"));
    assert_eq!(
        first.header("Content-Length"),
        Some(first.bytes.len().to_string().as_str())
    );
    assert_eq!(webp_size(&first.bytes), FRAME_SIZE);
    // Never stored by an HTTP cache: every read is checked.
    assert_eq!(first.header("Cache-Control"), Some("no-store"));
    // A key picture of the last few seconds: fakecam sends one every half second.
    let at_us: i64 = first.header("X-Frame-Us").unwrap().parse().unwrap();
    assert!(
        (asked_us - 5_000_000..=asked_us).contains(&at_us),
        "frame at {at_us}, asked at {asked_us}"
    );
    assert_eq!(decodes(&s), 1);

    // Asked again and again: each key picture is decoded once, and every answer for one key picture is the same
    // frame. A query is ignored (the web app adds one so the browser asks again).
    let mut answers = vec![first];
    for n in 0..6 {
        let path = if n % 2 == 0 {
            format!("/v0/cameras/{CAMERA_A}/frame")
        } else {
            format!("/v0/cameras/{CAMERA_A}/frame?look={n}")
        };
        let r = s.request("GET", &path, &[("Authorization", &owner)], None);
        assert_eq!(r.status, 200, "{}", r.json);
        answers.push(r);
    }
    let mut by_key: std::collections::BTreeMap<String, Vec<u8>> = Default::default();
    for answer in &answers {
        let key = answer.header("X-Frame-Us").unwrap().to_owned();
        let bytes = by_key.entry(key).or_insert_with(|| answer.bytes.clone());
        assert_eq!(*bytes, answer.bytes, "one key picture, one frame");
    }
    let made = std::fs::read_to_string(s.dir.path().join("test-frame-decodes")).unwrap();
    let sequences: std::collections::BTreeSet<&str> = made.lines().collect();
    assert_eq!(
        sequences.len(),
        made.lines().count(),
        "a key picture decoded twice: {made}"
    );
    assert_eq!(made.lines().count(), by_key.len(), "{made}");

    // Later, a newer key picture: a newer frame.
    std::thread::sleep(Duration::from_millis(1_200));
    let third = frame(&s, &owner, CAMERA_A);
    assert_eq!(third.status, 200, "{}", third.json);
    let later: i64 = third.header("X-Frame-Us").unwrap().parse().unwrap();
    assert!(later > at_us, "{later} after {at_us}");
}

#[test]
fn a_camera_with_only_a_main_stream_has_its_frame_from_that() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let cam = Fakecam::start(&[]);
    add_camera_with(&s, &owner, &cam, 1, CAMERA_A, json!([]), json!([]));
    // The camera's sub stream taken away: its main stream (640×480) gives the frame, 640 wide at 16:9.
    let path = format!("/v0/cameras/{CAMERA_A}");
    let current = s.request("GET", &path, &[("Authorization", &owner)], None);
    let mut value = current.json["value"].clone();
    value["endpoints"]["sub"] = Value::Null;
    value.as_object_mut().unwrap().remove("state");
    let tag = current.header("ETag").unwrap().to_owned();
    let r = s.request(
        "PUT",
        &path,
        &[("Authorization", &owner), ("If-Match", &tag)],
        Some(&value),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    let main = wait(30, "a frame from the main stream", || {
        let r = frame(&s, &owner, CAMERA_A);
        (r.status == 200 && webp_size(&r.bytes) == (640, 360)).then_some(r)
    });
    assert_eq!(main.header("Content-Type"), Some("image/webp"));
}

#[test]
fn a_disabled_or_stopped_camera_has_no_frame() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let cam = camera(&s, &owner, 1, CAMERA_A);
    served(&s, &owner, CAMERA_A, 30);

    let r = set_state(&s, &owner, CAMERA_A, "disabled");
    assert_eq!(r.status, 200, "{}", r.json);
    let refused = frame(&s, &owner, CAMERA_A);
    assert_eq!((refused.status, code(&refused)), (409, "camera_disabled"));
    assert_eq!(refused.header("Cache-Control"), Some("no-store"));
    let r = set_state(&s, &owner, CAMERA_A, "active");
    assert_eq!(r.status, 200, "{}", r.json);
    served(&s, &owner, CAMERA_A, 30);

    // The camera stops sending: once its last picture is more than a few seconds old there is no frame, never the
    // last one it sent.
    drop(cam);
    let none = wait(20, "no frame from the stopped camera", || {
        let r = frame(&s, &owner, CAMERA_A);
        (r.status != 200).then_some(r)
    });
    assert_eq!(
        (none.status, code(&none)),
        (409, "no_frame"),
        "{}",
        none.json
    );
    assert!(none.bytes.iter().take(4).ne(b"RIFF"));
    std::thread::sleep(Duration::from_secs(4));
    let still = frame(&s, &owner, CAMERA_A);
    assert_eq!((still.status, code(&still)), (409, "no_frame"));
}

#[test]
fn a_frame_needs_the_live_grant_on_the_camera() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let _a = camera(&s, &owner, 1, CAMERA_A);
    let _b = camera(&s, &owner, 2, CAMERA_B);
    let user = "11111111-0000-4000-8000-0000000000f2";
    let grants = json!([
        {"camera_id": CAMERA_A, "live": true, "playback": false},
        {"camera_id": CAMERA_B, "live": false, "playback": true},
    ]);
    let r = s.request(
        "PUT",
        &format!("/v0/users/{user}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name": "Viewer", "role": "viewer", "grants": grants})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let viewer = device_for(&mut s, &owner, user);
    served(&s, &viewer, CAMERA_A, 30);
    // Playback alone, as for live video: the camera is concealed. An unknown camera answers the same.
    served(&s, &owner, CAMERA_B, 30);
    let hidden = frame(&s, &viewer, CAMERA_B);
    assert_eq!((hidden.status, code(&hidden)), (404, "not_found"));
    let unknown = frame(&s, &viewer, "00000000-0000-4000-8000-0000000000c3");
    assert_eq!((unknown.status, code(&unknown)), (404, "not_found"));
    let anonymous = s.request("GET", &format!("/v0/cameras/{CAMERA_A}/frame"), &[], None);
    assert_eq!(anonymous.status, 401);
}

/// Asks for the camera's frame while its decode is held (`SW_TEST_FRAME_HOLD`), does `meanwhile` once the decode has
/// started, then lets it go: the answer the request gets.
fn while_held(
    s: &Service,
    auth: &str,
    camera: &str,
    meanwhile: impl FnOnce(),
) -> super::api::Reply {
    let (held, release) = (
        s.dir.path().join("test-frame-held"),
        s.dir.path().join("test-frame-release"),
    );
    std::thread::scope(|scope| {
        let asked = scope.spawn(|| {
            s.request_within(
                30,
                "GET",
                &format!("/v0/cameras/{camera}/frame"),
                &[("Authorization", auth)],
                None,
            )
        });
        wait(20, "the decode held", || held.exists().then_some(()));
        meanwhile();
        std::fs::write(&release, b"").unwrap();
        asked.join().unwrap()
    })
}

#[test]
fn a_request_that_waited_is_checked_again_before_it_answers() {
    // Decodes wait for the test; a request waits for them up to 30 s, past the stream's sending window.
    let mut s = Service::with_env(&[
        ("SW_TEST_FRAME_HOLD", "1"),
        ("SW_TEST_FRAME_WAIT_MS", "30000"),
    ]);
    let (_, owner) = s.owner();
    let cam = camera(&s, &owner, 1, CAMERA_A);
    wait(30, "the sub stream live", || {
        (health_state(&s, &owner, CAMERA_A, "sub").as_deref() == Some("live")).then_some(())
    });
    let user = "11111111-0000-4000-8000-0000000000f3";
    let grants = json!([{"camera_id": CAMERA_A, "live": true, "playback": false}]);
    let r = s.request(
        "PUT",
        &format!("/v0/users/{user}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name": "Viewer", "role": "viewer", "grants": grants})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let viewer = device_for(&mut s, &owner, user);

    // The viewer's live grant is withdrawn while their request waits: the camera is concealed from them.
    let withdrawn = while_held(&s, &viewer, CAMERA_A, || {
        let path = format!("/v0/users/{user}");
        let current = s.request("GET", &path, &[("Authorization", &owner)], None);
        let tag = current.header("ETag").unwrap().to_owned();
        let grants = json!([{"camera_id": CAMERA_A, "live": false, "playback": true}]);
        let r = s.request(
            "PUT",
            &path,
            &[("Authorization", &owner), ("If-Match", &tag)],
            Some(&json!({"name": "Viewer", "role": "viewer", "grants": grants})),
        );
        assert_eq!(r.status, 200, "{}", r.json);
    });
    assert_eq!(
        (withdrawn.status, code(&withdrawn)),
        (404, "not_found"),
        "{}",
        withdrawn.json
    );

    // Disabled and made active again while the request waits: nothing from before the change.
    std::thread::sleep(Duration::from_millis(700));
    let cycled = while_held(&s, &owner, CAMERA_A, || {
        assert_eq!(set_state(&s, &owner, CAMERA_A, "disabled").status, 200);
        assert_eq!(set_state(&s, &owner, CAMERA_A, "active").status, 200);
    });
    assert_eq!(
        (cycled.status, code(&cycled)),
        (409, "camera_disabled"),
        "{}",
        cycled.json
    );

    // The camera stops while the request waits, until its last picture is older than the sending window.
    wait(30, "the sub stream live again", || {
        (health_state(&s, &owner, CAMERA_A, "sub").as_deref() == Some("live")).then_some(())
    });
    std::thread::sleep(Duration::from_millis(700));
    let stopped = while_held(&s, &owner, CAMERA_A, || {
        drop(cam);
        std::thread::sleep(Duration::from_millis(6_000));
    });
    assert_eq!(
        (stopped.status, code(&stopped)),
        (409, "no_frame"),
        "{}",
        stopped.json
    );
    assert!(stopped.bytes.iter().take(4).ne(b"RIFF"));
}

#[test]
fn a_stream_whose_bus_was_replaced_while_the_request_waited_has_no_frame() {
    let mut s = Service::with_env(&[
        ("SW_TEST_FRAME_HOLD", "1"),
        ("SW_TEST_FRAME_WAIT_MS", "30000"),
    ]);
    let (_, owner) = s.owner();
    let _first = camera(&s, &owner, 1, CAMERA_A);
    wait(30, "the sub stream live", || {
        (health_state(&s, &owner, CAMERA_A, "sub").as_deref() == Some("live")).then_some(())
    });
    // While the request waits, the camera is moved to another fakecam: its streams start again on new packet buses,
    // with no change to its lifecycle, and the new sub stream is sending before the request is let go.
    let second = Fakecam::start(&[]);
    let replaced = while_held(&s, &owner, CAMERA_A, || {
        let path = format!("/v0/cameras/{CAMERA_A}");
        let current = s.request("GET", &path, &[("Authorization", &owner)], None);
        let mut value = current.json["value"].clone();
        let stream = |subtype: u8| {
            format!(
                "rtsp://127.0.0.1:{}/cam/realmonitor?channel=1&subtype={subtype}",
                second.rtsp
            )
        };
        value["endpoints"]["main"] = json!(stream(0));
        value["endpoints"]["sub"] = json!(stream(1));
        value.as_object_mut().unwrap().remove("state");
        let tag = current.header("ETag").unwrap().to_owned();
        let r = s.request(
            "PUT",
            &path,
            &[("Authorization", &owner), ("If-Match", &tag)],
            Some(&value),
        );
        assert_eq!(r.status, 200, "{}", r.json);
        wait(30, "the second fakecam asked for its sub stream", || {
            (super::setup::requests(&second, "rtsp-PLAY") > 0).then_some(())
        });
        std::thread::sleep(Duration::from_millis(1_500));
    });
    assert_eq!(
        (replaced.status, code(&replaced)),
        (409, "no_frame"),
        "{}",
        replaced.json
    );
    assert!(replaced.bytes.iter().take(4).ne(b"RIFF"));
}

#[test]
fn without_a_decoder_there_is_no_capability_and_no_frame() {
    let mut s = Service::with_env(&[("SW_TEST_NO_FRAMES", "1")]);
    let (_, owner) = s.owner();
    let info = s.request("GET", "/v0/info", &[("Authorization", &owner)], None);
    let capabilities: &Vec<Value> = info.json["capabilities"].as_array().unwrap();
    assert!(
        !capabilities.contains(&json!("cameras.frame")),
        "{capabilities:?}"
    );
    let _cam = camera(&s, &owner, 1, CAMERA_A);
    wait(30, "the sub stream live", || {
        (health_state(&s, &owner, CAMERA_A, "sub").as_deref() == Some("live")).then_some(())
    });
    let r = frame(&s, &owner, CAMERA_A);
    assert_eq!((r.status, code(&r)), (409, "no_frame"));
    assert_eq!(decodes(&s), 0);
}
