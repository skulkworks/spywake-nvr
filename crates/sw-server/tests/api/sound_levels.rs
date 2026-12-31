//! A camera's own sound settings (`/v0/cameras/{id}/sound-levels`) against the camera simulator, which answers as the
//! owner's cameras do: volumes of 100, noise reduction on at 50, and 400 for a speaker it hasn't got.
use super::api::{Reply, Service};
use super::review1::{camera, restricted_key};
use super::setup::{Fakecam, credential, requests};
use serde_json::{Value, json};

const PAIR: &str = "c0000000-0000-4000-8000-0000000000e1";
const CAM: &str = "c0000000-0000-4000-8000-0000000000e2";

fn service(cam: &Fakecam) -> (Service, String) {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    credential(&s, &owner, PAIR, "fixture", "fixture-secret");
    let mut value = camera("Sound");
    value["enabled"] = json!(false);
    value["credential_id"] = json!(PAIR);
    value["management"] = json!({
        "url": format!("http://127.0.0.1:{}/onvif/device_service", cam.http),
        "driver": "dahua",
    });
    value["endpoints"] = json!({
        "main": format!("rtsp://127.0.0.1:{}/cam/realmonitor?channel=1&subtype=0", cam.rtsp),
    });
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{CAM}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&value),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    (s, owner)
}

fn ask(s: &Service, auth: &str, change: Option<Value>) -> Reply {
    s.request(
        if change.is_some() { "PUT" } else { "GET" },
        &format!("/v0/cameras/{CAM}/sound-levels"),
        &[("Authorization", auth)],
        change.as_ref(),
    )
}

/// What the camera was told to change, in order.
fn written(cam: &Fakecam) -> Vec<String> {
    std::fs::read_to_string(cam.events())
        .unwrap()
        .lines()
        .filter_map(|l| Some(l.strip_prefix("sound-write ")?.to_owned()))
        .collect()
}

#[test]
fn sound_levels_are_read_from_the_camera_and_changed_on_it() {
    let cam = Fakecam::start(&["--speaker-volume"]);
    let (mut s, owner) = service(&cam);
    let r = ask(&s, &owner, None);
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(
        r.json,
        json!({"microphone": 100, "noise_reduction": 50, "speaker": 100})
    );
    for change in [
        json!({"noise_reduction": 15}),
        json!({"noise_reduction": 0}),
        json!({"noise_reduction": 30}),
        json!({"microphone": 60}),
        json!({"speaker": 40}),
    ] {
        let r = ask(&s, &owner, Some(change.clone()));
        assert_eq!((r.status, &r.json), (200, &change));
    }
    assert_eq!(
        written(&cam),
        [
            "AudioInDenoise[0].level=15",
            "AudioInDenoise[0].enable=false",
            "AudioInDenoise[0].enable=true",
            "AudioInDenoise[0].level=30",
            "AudioInputVolume[0]=60",
            "AudioOutputVolume[0]=40",
        ]
    );
    // One setting at a time, up to 100, and only for an admin.
    for wrong in [
        json!({}),
        json!({"microphone": 1, "speaker": 1}),
        json!({"speaker": 101}),
    ] {
        assert_eq!(ask(&s, &owner, Some(wrong)).status, 422);
    }
    let key = restricted_key(&mut s, &owner);
    assert_eq!(ask(&s, &key, None).status, 403);
    assert_eq!(ask(&s, &key, Some(json!({"speaker": 1}))).status, 403);
    assert_eq!(written(&cam).len(), 6);
}

/// The camera's 400 and 403 are about the setting. Counted as refusals of the login, as they once would have been, they
/// would stop the recorder from using it: the read after each still goes through.
#[test]
fn a_camera_that_refuses_a_sound_level_keeps_its_login_and_its_value() {
    let cam = Fakecam::start(&["--sound", "--fault", "refuse-write"]);
    let (s, owner) = service(&cam);
    let has = json!({"microphone": 100, "noise_reduction": 50});
    assert_eq!(ask(&s, &owner, None).json, has);
    for change in [json!({"speaker": 40}), json!({"microphone": 40})] {
        let r = ask(&s, &owner, Some(change));
        assert_eq!((r.status, &r.json["code"]), (409, &json!("camera_refused")));
        let r = ask(&s, &owner, None);
        assert_eq!((r.status, &r.json), (200, &has));
    }
    drop(cam);
    let r = ask(&s, &owner, Some(json!({"microphone": 40})));
    assert_eq!(
        (r.status, &r.json["code"]),
        (409, &json!("camera_unavailable"))
    );
}

/// How many times the server signed in to the camera: each time it reads what the encoder can do.
fn sign_ins(cam: &Fakecam) -> usize {
    let events = std::fs::read_to_string(cam.events()).unwrap();
    events.lines().filter(|l| l.starts_with("caps-")).count()
}

/// Whoever listens tries one value after another: the server stays signed in, and the second answer comes at once. A
/// camera that then refuses the login is asked once and no more, as anywhere else.
#[test]
fn a_second_change_needs_no_second_sign_in_and_a_refused_login_is_sent_once() {
    let dir = tempfile::tempdir().unwrap();
    let forgotten = dir.path().join("forgotten");
    let cam = Fakecam::start(&[
        "--speaker-volume",
        "--forget-login",
        forgotten.to_str().unwrap(),
    ]);
    let (s, owner) = service(&cam);
    let timed = |change: Option<Value>| {
        let from = std::time::Instant::now();
        let r = ask(&s, &owner, change);
        eprintln!("answered {} after {:?}", r.status, from.elapsed());
        r
    };
    assert_eq!(timed(None).status, 200);
    let once = sign_ins(&cam);
    for value in [40, 60, 80] {
        let change = json!({"microphone": value});
        assert_eq!(timed(Some(change.clone())).json, change);
    }
    assert_eq!(timed(None).json["microphone"], 80);
    assert_eq!(sign_ins(&cam), once);
    std::fs::write(&forgotten, "").unwrap();
    for _ in 0..3 {
        let r = timed(Some(json!({"microphone": 20})));
        assert_eq!(
            (r.status, &r.json["code"]),
            (409, &json!("camera_unavailable"))
        );
    }
    assert_eq!(requests(&cam, "login"), 1);
    assert_eq!(sign_ins(&cam), once);
}

/// Somebody leaves the page while the camera is being asked, signing in for the first time or in the session kept from
/// before: what the camera says of the login still counts, so the next change goes through.
#[test]
fn a_request_given_up_in_the_middle_never_counts_against_the_login() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let hold = dir.path().join("hold");
    let cam = Fakecam::start(&["--speaker-volume", "--hold-sound", hold.to_str().unwrap()]);
    let (s, owner) = service(&cam);
    let held = || {
        let events = std::fs::read_to_string(cam.events()).unwrap_or_default();
        events.lines().filter(|l| *l == "sound-held").count()
    };
    let changes = [("GET", ""), ("PUT", r#"{"microphone":40}"#)];
    for (n, (method, body)) in changes.into_iter().enumerate() {
        std::fs::write(&hold, "").unwrap();
        let mut request = s.tls();
        write!(
            request,
            "{method} /v0/cameras/{CAM}/sound-levels HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {owner}\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        request.flush().unwrap();
        super::analysis::wait(20, "the camera being asked", || (held() > n).then_some(()));
        drop(request);
        // The server drops the request as it sees the connection end, while the camera still hasn't answered.
        std::thread::sleep(std::time::Duration::from_millis(500));
        std::fs::remove_file(&hold).unwrap();
        let change = json!({"microphone": 60 + n});
        let r = ask(&s, &owner, Some(change.clone()));
        assert_eq!((r.status, &r.json), (200, &change));
    }
    // The change given up was still made, before the one after it.
    assert_eq!(
        written(&cam),
        [60, 40, 61].map(|v| format!("AudioInputVolume[0]={v}"))
    );
}
