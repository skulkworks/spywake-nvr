//! Video settings plans against the camera simulator: preview, read and apply.
use super::api::{Reply, Service};
use super::review1::{admin_device, camera, set_clock};
use super::setup::{Fakecam, credential, requests};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const CAM: &str = "c0000000-0000-4000-8000-0000000000a1";
const PAIR: &str = "c0000000-0000-4000-8000-0000000000a2";

/// A service with the simulator configured as camera `CAM` with its right pair, recording it when `enabled`.
fn configured(cam: &Fakecam, enabled: bool, password: &str) -> (Service, String) {
    configured_with(cam, enabled, password, &[])
}

/// As `configured`, with extra environment for the service.
fn configured_with(
    cam: &Fakecam,
    enabled: bool,
    password: &str,
    env: &[(&str, &str)],
) -> (Service, String) {
    configured_at(cam, enabled, password, env, "/onvif/device_service")
}

/// As `configured_with`, with the management address's path given (`/` for an owner's bare `http://camera`).
fn configured_at(
    cam: &Fakecam,
    enabled: bool,
    password: &str,
    env: &[(&str, &str)],
    management_path: &str,
) -> (Service, String) {
    let hold = save_hold(cam);
    let mut all = vec![
        ("SW_TEST_PLAN_WINDOW_MS", "1500"),
        ("SW_TEST_PLAN_SAVE_HOLD", hold.to_str().unwrap()),
    ];
    all.extend_from_slice(env);
    let mut s = Service::with_env(&all);
    let (_, owner) = s.owner();
    credential(&s, &owner, PAIR, "fixture", password);
    let stream = |subtype: u8| {
        format!(
            "rtsp://127.0.0.1:{}/cam/realmonitor?channel=1&subtype={subtype}",
            cam.rtsp
        )
    };
    let mut value = camera("Plan");
    value["enabled"] = json!(enabled);
    value["credential_id"] = json!(PAIR);
    value["management"] = json!({
        "url": format!("http://127.0.0.1:{}{management_path}", cam.http),
        "driver": "dahua",
    });
    value["endpoints"] = json!({"main":stream(0),"sub":stream(1)});
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{CAM}"),
        &[("Authorization", owner.as_str()), ("If-None-Match", "*")],
        Some(&value),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    (s, owner)
}

fn preview(s: &mut Service, owner: &str, version: u64, settings: Value) -> Reply {
    let key = s.key();
    preview_with(s, owner, &key, version, settings)
}

fn preview_with(s: &Service, owner: &str, key: &str, version: u64, settings: Value) -> Reply {
    s.request(
        "POST",
        "/v0/video-plans",
        &[("Authorization", owner), ("Idempotency-Key", key)],
        Some(&json!({
            "targets": [{"camera_id": CAM, "version": version}],
            "stream": "main",
            "settings": settings,
        })),
    )
}

/// A new idempotency key, apart from the service's own sequence.
fn fresh() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("22222222-0000-4000-8000-{n:012x}")
}

fn apply(s: &Service, owner: &str, plan: &str, key: &str) -> Reply {
    s.request(
        "POST",
        &format!("/v0/video-plans/{plan}/apply"),
        &[("Authorization", owner), ("Idempotency-Key", key)],
        None,
    )
}

fn text_preview(s: &Service, auth: &str, key: &str, version: u64) -> Reply {
    s.request(
        "POST",
        "/v0/video-plans",
        &[("Authorization", auth), ("Idempotency-Key", key)],
        Some(&json!({
            "targets": [{"camera_id": CAM, "version": version}],
            "stream": "main",
            "scope": "camera_text",
            "settings": [{"key": "osd_clock", "value": false}, {"key": "osd_title", "value": false}],
        })),
    )
}

#[test]
fn camera_text_plan_reviews_both_streams_and_writes_their_channel_once() {
    let cam = Fakecam::start(&["--clock-only"]);
    let (s, owner) = configured_with(
        &cam,
        true,
        "fixture-secret",
        &[
            ("SW_TEST_ANALYSIS", "1"),
            ("SW_TEST_HEALTH_REPUBLISH_MS", "500"),
        ],
    );
    super::analysis::wait(30, "fixture clock masked", || {
        s.log()
            .lines()
            .any(|line| line.starts_with(&format!("camera {CAM}: the motion mask leaves out ")))
            .then_some(())
    });
    let key = fresh();
    let preview = text_preview(&s, &owner, &key, 1);
    assert_eq!(preview.status, 201, "{}", preview.json);
    assert_eq!(text_preview(&s, &owner, &key, 1).json, preview.json);
    let channels = preview.json["value"]["outcomes"][0]["channels"]
        .as_array()
        .unwrap();
    assert_eq!(channels.len(), 1);
    assert_eq!(channels[0]["streams"], json!(["main", "sub"]));
    assert_eq!(channels[0]["fields"][0]["supported"], true);
    assert_eq!(channels[0]["fields"][1]["supported"], false);
    let writes = || requests(&cam, "write");
    assert_eq!(writes(), 0);
    let plan = preview.json["id"].as_str().unwrap();
    let apply_key = fresh();
    assert_eq!(apply(&s, &owner, plan, &apply_key).status, 202);
    let done = finished(&s, &owner, plan);
    assert_eq!(
        done["value"]["outcomes"][0]["channels"][0]["state"], "verified",
        "{done}"
    );
    assert_eq!(apply(&s, &owner, plan, &apply_key).json, done);
    assert_eq!(writes(), 1);
    assert_eq!(done["value"]["outcomes"][0]["own_save"]["result"], "saved");
    super::analysis::wait(30, "freed motion cells", || {
        s.log()
            .contains(&format!("camera {CAM}: the motion mask leaves out 0 cells"))
            .then_some(())
    });
    let off = text_preview(&s, &owner, &fresh(), 2);
    assert_eq!(
        off.json["value"]["outcomes"][0]["state"], "verified",
        "{}",
        off.json
    );
    assert_eq!(
        apply(&s, &owner, off.json["id"].as_str().unwrap(), &fresh()).status,
        409
    );
    assert_eq!(writes(), 1);
}

#[test]
fn camera_text_plan_is_admin_only_and_onvif_is_read_only() {
    let cam = Fakecam::start(&["--onvif-only", "--stream-query", "alias=advertised"]);
    let (mut s, owner) = configured(&cam, false, "fixture-secret");
    let view_id = fresh();
    let viewer = s.request("PUT", &format!("/v0/users/{view_id}"), &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Viewer", "role":"viewer", "grants":[{"camera_id":CAM,"live":true,"playback":false}]})));
    assert_eq!(viewer.status, 201, "{}", viewer.json);
    let viewer = super::review1::device_for(&mut s, &owner, &view_id);
    let preview = text_preview(&s, &owner, &fresh(), 1);
    assert_eq!(preview.status, 201, "{}", preview.json);
    assert_eq!(preview.json["value"]["outcomes"][0]["state"], "unsupported");
    let plan = preview.json["id"].as_str().unwrap();
    assert_eq!(text_preview(&s, &viewer, &fresh(), 1).status, 403);
    assert_eq!(apply(&s, &viewer, plan, &fresh()).status, 403);
    assert_eq!(apply(&s, &owner, plan, &fresh()).status, 422);
    assert_eq!(requests(&cam, "write"), 0);
}

#[test]
fn camera_text_plan_requires_fresh_review_and_reports_restoration() {
    let cam = Fakecam::start(&["--fault", "stop"]);
    let (s, owner) = configured(&cam, false, "fixture-secret");
    let first = text_preview(&s, &owner, &fresh(), 1);
    assert_eq!(first.status, 201, "{}", first.json);
    let path = format!("/v0/cameras/{CAM}");
    let mut value = s
        .request("GET", &path, &[("Authorization", &owner)], None)
        .json["value"]
        .clone();
    value.as_object_mut().unwrap().remove("state");
    value["name"] = json!("New name");
    assert_eq!(
        s.request(
            "PUT",
            &path,
            &[("Authorization", &owner), ("If-Match", "\"1\"")],
            Some(&value)
        )
        .status,
        200
    );
    let stale = apply(&s, &owner, first.json["id"].as_str().unwrap(), &fresh());
    assert_eq!(stale.json["code"], "stale_plan");
    assert_eq!(requests(&cam, "write"), 0);
    let next = text_preview(&s, &owner, &fresh(), 2);
    let plan = next.json["id"].as_str().unwrap();
    assert_eq!(apply(&s, &owner, plan, &fresh()).status, 202);
    let done = finished(&s, &owner, plan);
    assert_eq!(
        done["value"]["outcomes"][0]["channels"][0]["state"], "restored",
        "{done}"
    );
    assert!(done["value"]["outcomes"][0]["own_save"].is_null());
    assert_eq!(requests(&cam, "write"), 2);
    let restored = text_preview(&s, &owner, &fresh(), 2);
    let fields = restored.json["value"]["outcomes"][0]["channels"][0]["fields"]
        .as_array()
        .unwrap();
    assert!(fields.iter().all(|field| field["current"]["value"] == true));
}

#[test]
fn camera_text_plan_with_a_read_only_title_leaves_it_on() {
    let cam = Fakecam::start(&["--read-only-title"]);
    let (s, owner) = configured(&cam, false, "fixture-secret");
    let preview = text_preview(&s, &owner, &fresh(), 1);
    let fields = &preview.json["value"]["outcomes"][0]["channels"][0]["fields"];
    assert_eq!(fields[1]["current"]["value"], true);
    assert_eq!(fields[1]["supported"], false);
    let plan = preview.json["id"].as_str().unwrap();
    assert_eq!(apply(&s, &owner, plan, &fresh()).status, 202);
    let done = finished(&s, &owner, plan);
    assert_eq!(
        done["value"]["outcomes"][0]["channels"][0]["state"], "verified",
        "{done}"
    );
    let events = std::fs::read_to_string(cam.events()).unwrap();
    assert!(!events.contains("widget-write VideoWidget[0].ChannelTitle."));
}

#[test]
fn camera_text_plan_with_a_malformed_switch_requires_retry() {
    let cam = Fakecam::start(&["--malformed-title"]);
    let (s, owner) = configured(&cam, false, "fixture-secret");
    let preview = text_preview(&s, &owner, &fresh(), 1);
    assert_eq!(
        preview.json["value"]["outcomes"][0]["state"], "failed",
        "{}",
        preview.json
    );
    let plan = preview.json["id"].as_str().unwrap();
    assert_eq!(apply(&s, &owner, plan, &fresh()).status, 409);
    assert_eq!(requests(&cam, "write"), 0);
}

#[test]
fn camera_text_plan_rejects_a_side_effect_and_restores_only_exact_switches() {
    let cam = Fakecam::start(&["--fault", "side-effect"]);
    let (s, owner) = configured(&cam, false, "fixture-secret");
    let preview = text_preview(&s, &owner, &fresh(), 1);
    let plan = preview.json["id"].as_str().unwrap();
    assert_eq!(apply(&s, &owner, plan, &fresh()).status, 202);
    let done = finished(&s, &owner, plan);
    assert_eq!(
        done["value"]["outcomes"][0]["channels"][0]["state"], "rollback_failed",
        "{done}"
    );
    assert!(done["value"]["outcomes"][0]["own_save"].is_null());
    assert_eq!(requests(&cam, "write"), 2);
    let events = std::fs::read_to_string(cam.events()).unwrap();
    for kind in ["TimeTitle", "ChannelTitle"] {
        assert!(
            events
                .lines()
                .any(|line| line == format!("widget-write VideoWidget[0].{kind}.EncodeBlend=1"))
        );
    }
}

#[test]
fn camera_text_plan_rechecks_state_inside_the_setter() {
    let cam = Fakecam::start(&["--fault", "widget-race"]);
    let (s, owner) = configured(&cam, false, "fixture-secret");
    let preview = text_preview(&s, &owner, &fresh(), 1);
    let plan = preview.json["id"].as_str().unwrap();
    assert_eq!(apply(&s, &owner, plan, &fresh()).status, 202);
    let done = finished(&s, &owner, plan);
    assert_eq!(
        done["value"]["outcomes"][0]["channels"][0]["state"], "stale",
        "{done}"
    );
    assert_eq!(requests(&cam, "write"), 0);
}

#[test]
fn camera_text_plan_rechecks_binding_inside_the_setter() {
    let hold = tempfile::NamedTempFile::new().unwrap();
    let cam = Fakecam::start(&["--hold-widget-read", hold.path().to_str().unwrap()]);
    let (s, owner) = configured(&cam, false, "fixture-secret");
    let preview = text_preview(&s, &owner, &fresh(), 1);
    let plan = preview.json["id"].as_str().unwrap();
    assert_eq!(apply(&s, &owner, plan, &fresh()).status, 202);
    super::analysis::wait(20, "setter reading widget", || {
        std::fs::read_to_string(cam.events())
            .ok()?
            .contains("widget-held")
            .then_some(())
    });
    let path = format!("/v0/cameras/{CAM}");
    let mut value = s
        .request("GET", &path, &[("Authorization", &owner)], None)
        .json["value"]
        .clone();
    value.as_object_mut().unwrap().remove("state");
    value["management"]["url"] = json!(format!("http://127.0.0.1:{}/different", cam.http));
    assert_eq!(
        s.request(
            "PUT",
            &path,
            &[("Authorization", &owner), ("If-Match", "\"1\"")],
            Some(&value)
        )
        .status,
        200
    );
    drop(hold);
    let done = finished(&s, &owner, plan);
    assert_eq!(
        done["value"]["outcomes"][0]["channels"][0]["state"], "stale",
        "{done}"
    );
    assert_eq!(requests(&cam, "write"), 0);
}

/// Poll a plan until its apply ends.
fn finished(s: &Service, owner: &str, plan: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let r = s.request(
            "GET",
            &format!("/v0/video-plans/{plan}"),
            &[("Authorization", owner)],
            None,
        );
        assert_eq!(r.status, 200, "{}", r.json);
        if matches!(
            r.json["value"]["state"].as_str(),
            Some("complete" | "failed")
        ) {
            return r.json;
        }
        assert!(
            Instant::now() < deadline,
            "the apply never ended: {}",
            r.json
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn warnings(outcome: &Value) -> Vec<String> {
    outcome["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w.as_str().unwrap().to_owned())
        .collect()
}

fn bitrate(bps: u64) -> Value {
    json!([{"key":"bitrate_bps","value":bps}])
}

#[test]
fn a_preview_changes_nothing_and_an_apply_writes_verifies_and_is_applied_once() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = configured(&cam, false, "fixture-secret");
    let r = preview(&mut s, &owner, 1, bitrate(2_048_000));
    assert_eq!(r.status, 201, "{}", r.json);
    let plan = r.json["id"].as_str().unwrap().to_owned();
    let value = &r.json["value"];
    assert_eq!(value["state"], "pending", "{}", r.json);
    let outcome = &value["outcomes"][0];
    assert_eq!(outcome["state"], "ready", "{}", r.json);
    assert_eq!(
        outcome["fields"][0],
        json!({"requested":{"key":"bitrate_bps","value":2048000},"current":{"key":"bitrate_bps","value":1024000},"supported":true}),
        "{}",
        r.json
    );
    assert!(!warnings(outcome).contains(&"camera_restarts_stream".into()));
    assert_eq!(
        requests(&cam, "write"),
        0,
        "the preview wrote to the camera"
    );
    // Reading it back changes nothing either.
    let read = s.request(
        "GET",
        &format!("/v0/video-plans/{plan}"),
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(read.json, r.json);
    // Apply: one write, verified by reading back and sampling the stream.
    let key = s.key();
    let r = apply(&s, &owner, &plan, &key);
    assert_eq!(r.status, 202, "{}", r.json);
    assert_eq!(r.json["value"]["state"], "running", "{}", r.json);
    let done = finished(&s, &owner, &plan);
    let outcome = &done["value"]["outcomes"][0];
    assert_eq!(done["value"]["state"], "complete", "{done}");
    assert_eq!(outcome["state"], "verified", "{done}");
    let w = warnings(outcome);
    assert!(w.contains(&"written:bitrate_bps".into()), "{done}");
    assert!(
        !w.iter()
            .any(|w| w.starts_with("unverified:") || w.starts_with("refused:")),
        "{done}"
    );
    assert!(outcome["probe"]["bitrate_bps"].is_u64(), "{done}");
    assert_eq!(requests(&cam, "write"), 1);
    // A replay returns the result without touching the camera; another key finds the plan consumed.
    let sent = cam.logins();
    let r = apply(&s, &owner, &plan, &key);
    assert_eq!(r.status, 202, "{}", r.json);
    assert_eq!(r.json["value"], done["value"]);
    let r = apply(&s, &owner, &plan, &fresh());
    assert_eq!(r.status, 409, "{}", r.json);
    assert_eq!(r.json["code"], "plan_consumed");
    assert_eq!(
        cam.logins(),
        sent,
        "a replay or a consumed plan reached the camera"
    );
    assert_eq!(requests(&cam, "write"), 1);
    // The camera now holds the new value, and the server saved it as the camera's own (version 2).
    let r = preview(&mut s, &owner, 2, bitrate(2_048_000));
    assert_eq!(
        r.json["value"]["outcomes"][0]["fields"][0]["current"]["value"], 2048000,
        "{}",
        r.json
    );
}

/// A Dahua-family camera set up as an owner does: a bare management address, and stream addresses the camera
/// itself advertises with `unicast=true&proto=Onvif` added. The preview reads it like any other.
#[test]
fn a_bare_management_address_and_dahua_stream_query_preview_as_ready() {
    let cam = Fakecam::start(&["--stream-query", "unicast=true&proto=Onvif"]);
    let (mut s, owner) = configured_at(&cam, false, "fixture-secret", &[], "/");
    let r = preview(&mut s, &owner, 1, bitrate(2_048_000));
    assert_eq!(r.status, 201, "{}", r.json);
    let outcome = &r.json["value"]["outcomes"][0];
    assert_eq!(outcome["state"], "ready", "{}", r.json);
    assert_eq!(
        outcome["fields"][0]["current"],
        json!({"key":"bitrate_bps","value":1024000}),
        "{}",
        r.json
    );
    assert_eq!(
        requests(&cam, "write"),
        0,
        "the preview wrote to the camera"
    );
}

#[test]
fn a_plan_whose_camera_changed_since_its_preview_is_refused_before_any_camera_request() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = configured(&cam, false, "fixture-secret");
    let r = preview(&mut s, &owner, 1, bitrate(2_048_000));
    let plan = r.json["id"].as_str().unwrap().to_owned();
    // A preview against a version that is not current is a stale edit.
    assert_eq!(preview(&mut s, &owner, 2, bitrate(2_048_000)).status, 412);
    let current = s.request(
        "GET",
        &format!("/v0/cameras/{CAM}"),
        &[("Authorization", &owner)],
        None,
    );
    let mut value = current.json["value"].clone();
    // The camera's state is read, not written (PUT /cameras/{id} is closed for v0).
    value.as_object_mut().unwrap().remove("state");
    value["name"] = json!("Renamed");
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{CAM}"),
        &[("Authorization", &owner), ("If-Match", "\"1\"")],
        Some(&value),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    let sent = cam.logins();
    let r = apply(&s, &owner, &plan, &fresh());
    assert_eq!(r.status, 409, "{}", r.json);
    assert_eq!(r.json["code"], "stale_plan");
    assert_eq!(cam.logins(), sent);
    assert_eq!(requests(&cam, "write"), 0);
}

#[test]
fn an_unsupported_value_previews_as_unsupported_and_its_apply_is_refused_before_any_write() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = configured(&cam, false, "fixture-secret");
    let r = preview(&mut s, &owner, 1, json!([{"key":"fps","value":60.0}]));
    assert_eq!(r.status, 201, "{}", r.json);
    let outcome = &r.json["value"]["outcomes"][0];
    assert_eq!(outcome["state"], "unsupported", "{}", r.json);
    assert_eq!(outcome["fields"][0]["supported"], false);
    let plan = r.json["id"].as_str().unwrap();
    let r = apply(&s, &owner, plan, &fresh());
    assert_eq!(r.status, 422, "{}", r.json);
    assert_eq!(r.json["code"], "unsupported_feature");
    assert_eq!(requests(&cam, "write"), 0);
    // A plan names a value for each camera setting it lists, and only camera settings.
    for settings in [
        json!([]),
        json!([{"key":"fps","value":null}]),
        json!([{"key":"width","value":1280}]),
        json!([{"key":"max_bytes","value":1}]),
        json!([{"key":"fps","value":10.0},{"key":"fps","value":12.0}]),
    ] {
        let r = preview(&mut s, &owner, 1, settings.clone());
        assert_eq!(r.status, 422, "{settings}: {}", r.json);
    }
    // A new picture size makes the camera restart its own streams, and the preview says so.
    let r = preview(
        &mut s,
        &owner,
        1,
        json!([{"key":"width","value":1280},{"key":"height","value":720}]),
    );
    assert!(
        warnings(&r.json["value"]["outcomes"][0]).contains(&"camera_restarts_stream".into()),
        "{}",
        r.json
    );
}

#[test]
fn a_write_whose_outcome_is_unknown_is_reported_and_never_followed_by_another_write() {
    // The simulator applies the first write and drops the connection before it answers.
    let cam = Fakecam::start(&["--fault", "drop-write"]);
    let (mut s, owner) = configured(&cam, false, "fixture-secret");
    let r = preview(&mut s, &owner, 1, bitrate(2_048_000));
    let plan = r.json["id"].as_str().unwrap().to_owned();
    assert_eq!(apply(&s, &owner, &plan, &fresh()).status, 202);
    let done = finished(&s, &owner, &plan);
    let outcome = &done["value"]["outcomes"][0];
    assert_eq!(done["value"]["state"], "failed", "{done}");
    assert_eq!(outcome["state"], "rollback_failed", "{done}");
    let w = warnings(outcome);
    assert!(w.contains(&"write_outcome_unknown".into()), "{done}");
    assert!(w.contains(&"unverified:bitrate_bps".into()), "{done}");
    assert!(!w.iter().any(|w| w.starts_with("written:")), "{done}");
    assert_eq!(
        requests(&cam, "write"),
        1,
        "a write followed one whose outcome was unknown"
    );
}

#[test]
fn an_expired_plan_answers_gone_and_touches_nothing() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = configured(&cam, false, "fixture-secret");
    let r = preview(&mut s, &owner, 1, bitrate(2_048_000));
    let plan = r.json["id"].as_str().unwrap().to_owned();
    set_clock(&s, "301000000".into());
    let sent = cam.logins();
    let r = apply(&s, &owner, &plan, &fresh());
    assert_eq!(r.status, 410, "{}", r.json);
    assert_eq!(cam.logins(), sent);
    assert_eq!(requests(&cam, "write"), 0);
}

/// Wait until the recorder runs the camera, and return its main stream's reconnect count.
fn recording(s: &Service, owner: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let r = s.request(
            "GET",
            &format!("/v0/cameras/{CAM}/health"),
            &[("Authorization", owner)],
            None,
        );
        if r.status == 200 && r.json["value"]["streams"]["main"]["state"] == "live" {
            return r.json["value"]["streams"]["main"]["reconnects"].clone();
        }
        assert!(
            Instant::now() < deadline,
            "the camera never recorded: {}",
            r.json
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[test]
fn an_apply_on_a_recording_camera_leaves_its_recording_running() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = configured(&cam, true, "fixture-secret");
    let before = recording(&s, &owner);
    let r = preview(&mut s, &owner, 1, bitrate(2_048_000));
    let plan = r.json["id"].as_str().unwrap().to_owned();
    assert_eq!(
        r.json["value"]["outcomes"][0]["state"], "ready",
        "{}",
        r.json
    );
    assert_eq!(apply(&s, &owner, &plan, &fresh()).status, 202);
    let done = finished(&s, &owner, &plan);
    assert_eq!(done["value"]["outcomes"][0]["state"], "verified", "{done}");
    assert_eq!(recording(&s, &owner), before, "the recording reconnected");
}

#[test]
fn a_recording_camera_with_a_counted_refusal_gets_no_plan_login() {
    // The configured pair is wrong: the recorder's handshake is refused and counted, which closes the gate.
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = configured(&cam, true, "not-the-password");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !std::fs::read_to_string(cam_events(&cam))
        .unwrap_or_default()
        .lines()
        .any(|l| l.starts_with("rtsp"))
    {
        assert!(
            Instant::now() < deadline,
            "the recorder never tried the camera"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_millis(500));
    let sent = cam.logins();
    let r = preview(&mut s, &owner, 1, bitrate(2_048_000));
    assert_eq!(r.status, 201, "{}", r.json);
    let outcome = &r.json["value"]["outcomes"][0];
    assert_eq!(outcome["state"], "failed", "{}", r.json);
    assert_eq!(warnings(outcome), ["login_suspended"], "{}", r.json);
    assert_eq!(cam.logins(), sent, "a plan logged in past a closed gate");
}

fn cam_events(cam: &Fakecam) -> std::path::PathBuf {
    cam.events()
}

#[test]
fn a_replay_during_a_slow_preview_waits_for_its_reads_and_never_sees_an_empty_plan() {
    let cam = Fakecam::start(&[]);
    let (s, owner) = configured_with(
        &cam,
        false,
        "fixture-secret",
        &[("SW_TEST_PLAN_PREVIEW_MS", "1500")],
    );
    let key = fresh();
    let s = std::sync::Arc::new(s);
    let first = {
        let (s, owner, key) = (s.clone(), owner.clone(), key.clone());
        std::thread::spawn(move || preview_with(&s, &owner, &key, 1, bitrate(2_048_000)))
    };
    std::thread::sleep(Duration::from_millis(400));
    let replay = preview_with(&s, &owner, &key, 1, bitrate(2_048_000));
    let first = first.join().unwrap();
    assert_eq!(first.status, 201, "{}", first.json);
    assert_eq!(replay.status, 201, "{}", replay.json);
    assert_eq!(replay.json["id"], first.json["id"]);
    assert_eq!(
        replay.json["value"]["outcomes"][0]["state"], "ready",
        "{}",
        replay.json
    );
}

#[test]
fn a_preview_that_fails_on_a_busy_vault_releases_its_key_and_a_retry_with_it_reads_the_cameras() {
    let cam = Fakecam::start(&[]);
    // A preview holds the camera vault for 1.5 s; another one waits for it only 0.5 s.
    let (s, owner) = configured_with(
        &cam,
        false,
        "fixture-secret",
        &[
            ("SW_TEST_PLAN_PREVIEW_MS", "1500"),
            ("SW_TEST_ADD_WAIT_MS", "500"),
        ],
    );
    let s = std::sync::Arc::new(s);
    let holder = {
        let (s, owner) = (s.clone(), owner.clone());
        std::thread::spawn(move || preview_with(&s, &owner, &fresh(), 1, bitrate(2_048_000)))
    };
    std::thread::sleep(Duration::from_millis(300));
    let key = fresh();
    let busy = preview_with(&s, &owner, &key, 1, bitrate(2_048_000));
    assert_eq!(busy.status, 429, "{}", busy.json);
    assert_eq!(holder.join().unwrap().status, 201);
    let retry = preview_with(&s, &owner, &key, 1, bitrate(2_048_000));
    assert_eq!(retry.status, 201, "{}", retry.json);
    assert_eq!(
        retry.json["value"]["outcomes"][0]["state"], "ready",
        "{}",
        retry.json
    );
}

/// The writer fails a preview's settle twice, then takes it. The plan is kept and its key's answer stored, so the
/// same key replays the plan without reading the camera again.
#[test]
fn a_preview_whose_settle_fails_twice_keeps_its_plan_and_its_key_replays_it() {
    let cam = Fakecam::start(&[]);
    let (s, owner) = configured(&cam, false, "fixture-secret");
    let failing = s.dir.path().join("fixture-settle-fail");
    std::fs::write(&failing, "2").unwrap();
    let key = fresh();
    let r = preview_with(&s, &owner, &key, 1, bitrate(2_048_000));
    assert_eq!(r.status, 201, "{}", r.json);
    assert!(!failing.exists(), "the settle was not tried twice");
    let logins = cam.logins();
    let replay = preview_with(&s, &owner, &key, 1, bitrate(2_048_000));
    assert_eq!((replay.status, &replay.json), (201, &r.json));
    assert_eq!(cam.logins(), logins, "the replay read the camera again");
}

/// A preview that keeps no plan (the camera vault can't be opened) releases its key even though the writer fails
/// the release twice, so once the vault opens the same key reads the camera.
#[test]
fn a_preview_that_keeps_no_plan_releases_its_key_after_its_release_fails_twice() {
    let cam = Fakecam::start(&[]);
    let (s, owner) = configured(&cam, false, "fixture-secret");
    let vault = s.dir.path().join("camera-vault");
    std::fs::write(&vault, b"not a directory").unwrap();
    let failing = s.dir.path().join("fixture-settle-fail");
    std::fs::write(&failing, "2").unwrap();
    let key = fresh();
    let r = preview_with(&s, &owner, &key, 1, bitrate(2_048_000));
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (503, Some("unavailable")),
        "{}",
        r.json
    );
    assert!(!failing.exists(), "the release was not tried twice");
    std::fs::remove_file(&vault).unwrap();
    let retry = preview_with(&s, &owner, &key, 1, bitrate(2_048_000));
    assert_eq!(retry.status, 201, "{}", retry.json);
    assert_eq!(
        retry.json["value"]["outcomes"][0]["state"], "ready",
        "{}",
        retry.json
    );
}

/// A preview whose answer the storage limits refuse keeps no plan and answers the refusal, with its key released,
/// as a retention preview does: the same key is refused the same way, not answered conflict, and once there is room it
/// previews.
#[test]
fn a_preview_whose_answer_cant_be_kept_answers_the_refusal_and_frees_its_key() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = configured(&cam, false, "fixture-secret");
    // An outcome kept first, so the owner's principal has one to be found by.
    let r = preview(&mut s, &owner, 1, bitrate(2_048_000));
    assert_eq!(r.status, 201, "{}", r.json);
    s.stop();
    let config = s.dir.path().join("config.db");
    super::retention::fill_outcomes(&config);
    s.restart(true);
    let key = fresh();
    for _ in 0..2 {
        let r = preview_with(&s, &owner, &key, 1, bitrate(2_048_000));
        assert_eq!(
            (r.status, r.json["code"].as_str()),
            (429, Some("rate_limited")),
            "{}",
            r.json
        );
        // The refused plan is gone in the running server, not only after a restart.
        assert_plan_gone(&s, &owner);
    }
    s.stop();
    let db = rusqlite::Connection::open(&config).unwrap();
    db.execute("DELETE FROM control_receipts WHERE key='fill'", [])
        .unwrap();
    drop(db);
    s.restart(true);
    let r = preview_with(&s, &owner, &key, 1, bitrate(2_048_000));
    assert_eq!(r.status, 201, "{}", r.json);
    let again = preview_with(&s, &owner, &key, 1, bitrate(2_048_000));
    assert_eq!(again.json, r.json);
}

/// The newest plan the server kept (test builds write its ID to `fixture-plan-created`) is gone: a GET of it answers
/// 404 or 410.
fn assert_plan_gone(s: &Service, owner: &str) {
    let id = std::fs::read_to_string(s.dir.path().join("fixture-plan-created")).unwrap();
    let r = s.request(
        "GET",
        &format!("/v0/video-plans/{id}"),
        &[("Authorization", owner)],
        None,
    );
    assert!(
        matches!(r.status, 404 | 410),
        "the refused plan {id} is still kept: {} {}",
        r.status,
        r.json
    );
}

/// Wait until the settle hook's count in `failing` has gone down from `from`: a settle has been tried and failed.
fn settle_tried(failing: &std::path::Path, from: u32) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while std::fs::read_to_string(failing)
        .ok()
        .and_then(|t| t.trim().parse::<u32>().ok())
        .is_none_or(|left| left >= from)
    {
        assert!(Instant::now() < deadline, "no settle was tried");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A preview whose settle is held until its plan has expired never answers with that plan. The
/// server clock moves past the plan's five minutes while the writer fails the settle; once the writer takes it, the
/// plan is dropped and the key released, the preview answers 503, and the same key then previews again.
#[test]
fn a_preview_whose_settle_outlasts_its_plan_answers_unavailable_and_frees_its_key() {
    let cam = Fakecam::start(&[]);
    let (s, owner) = configured(&cam, false, "fixture-secret");
    let failing = s.dir.path().join("fixture-settle-fail");
    let held = 1_000_000u32;
    std::fs::write(&failing, held.to_string()).unwrap();
    let key = fresh();
    let s = std::sync::Arc::new(s);
    let first = {
        let (s, owner, key) = (s.clone(), owner.clone(), key.clone());
        std::thread::spawn(move || preview_with(&s, &owner, &key, 1, bitrate(2_048_000)))
    };
    settle_tried(&failing, held);
    set_clock(&s, "600000000".into());
    std::fs::remove_file(&failing).unwrap();
    let r = first.join().unwrap();
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (503, Some("unavailable")),
        "{}",
        r.json
    );
    assert_plan_gone(&s, &owner);
    set_clock(&s, "0".into());
    let retry = preview_with(&s, &owner, &key, 1, bitrate(2_048_000));
    assert_eq!(retry.status, 201, "{}", retry.json);
    assert_eq!(
        retry.json["value"]["outcomes"][0]["state"], "ready",
        "{}",
        retry.json
    );
}

/// Wait until the server is held at the test point `hold` names: it writes `<hold>.held` while it waits there.
pub fn held(hold: &std::path::Path) {
    let marker = hold.with_extension("held");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !marker.exists() {
        assert!(
            Instant::now() < deadline,
            "never held at {}",
            hold.display()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Let the server go from the test point `hold` names, and wait until it has left it.
pub fn let_go(hold: &std::path::Path) {
    std::fs::remove_file(hold).unwrap();
    let marker = hold.with_extension("held");
    let deadline = Instant::now() + Duration::from_secs(20);
    while marker.exists() {
        assert!(Instant::now() < deadline, "never left {}", hold.display());
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// How many receipts the server holds for the idempotency key `key`.
pub fn receipts(s: &Service, key: &str) -> i64 {
    let db = rusqlite::Connection::open(s.dir.path().join("config.db")).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    db.query_row(
        "SELECT count(*) FROM control_receipts WHERE key=?",
        [key],
        |r| r.get(0),
    )
    .unwrap()
}

/// The plan expires while its settle's transaction waits for SQLite's write lock. The settle is held
/// right before its transaction opens (`fixture-transaction-hold-a-video-plan-preview`), with the plan still in time.
/// The test takes config.db's write lock on a connection of its own, lets the settle go (its transaction now waits on
/// that lock), moves the server clock ten minutes on (past the plan's five) and releases the lock. Inside the
/// transaction the plan has expired: the preview answers 503, the plan is gone, no receipt is left for the key, and the
/// same key previews again.
#[test]
fn a_preview_whose_plan_expires_while_its_settle_waits_for_the_write_lock_answers_unavailable() {
    let cam = Fakecam::start(&[]);
    let (s, owner) = configured(&cam, false, "fixture-secret");
    let hold = s
        .dir
        .path()
        .join("fixture-transaction-hold-a-video-plan-preview");
    std::fs::write(&hold, []).unwrap();
    let key = fresh();
    let s = std::sync::Arc::new(s);
    let first = {
        let (s, owner, key) = (s.clone(), owner.clone(), key.clone());
        std::thread::spawn(move || preview_with(&s, &owner, &key, 1, bitrate(2_048_000)))
    };
    held(&hold);
    let lock = rusqlite::Connection::open(s.dir.path().join("config.db")).unwrap();
    lock.busy_timeout(Duration::from_secs(5)).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    let_go(&hold);
    set_clock(&s, "600000000".into());
    lock.execute_batch("COMMIT").unwrap();
    drop(lock);
    let r = first.join().unwrap();
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (503, Some("unavailable")),
        "{}",
        r.json
    );
    assert_plan_gone(&s, &owner);
    assert_eq!(receipts(&s, &key), 0, "the key is still reserved");
    set_clock(&s, "0".into());
    let retry = preview_with(&s, &owner, &key, 1, bitrate(2_048_000));
    assert_eq!(retry.status, 201, "{}", retry.json);
}

/// The plan expires after its answer was kept, before the response is sent. The preview is held
/// just after its settle stored the answer (`fixture-answer-hold-a-video-plan-preview`; the key's receipt is there),
/// and the server clock moves ten minutes on. Checked again before the response, the plan has expired: the stored
/// answer goes with the key, the preview answers 503, the plan is gone, and the same key previews again.
#[test]
fn a_preview_whose_plan_expires_after_its_answer_was_kept_answers_unavailable() {
    let cam = Fakecam::start(&[]);
    let (s, owner) = configured(&cam, false, "fixture-secret");
    let hold = s
        .dir
        .path()
        .join("fixture-answer-hold-a-video-plan-preview");
    std::fs::write(&hold, []).unwrap();
    let key = fresh();
    let s = std::sync::Arc::new(s);
    let first = {
        let (s, owner, key) = (s.clone(), owner.clone(), key.clone());
        std::thread::spawn(move || preview_with(&s, &owner, &key, 1, bitrate(2_048_000)))
    };
    held(&hold);
    assert_eq!(receipts(&s, &key), 1, "the answer was not kept");
    set_clock(&s, "600000000".into());
    let_go(&hold);
    let r = first.join().unwrap();
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (503, Some("unavailable")),
        "{}",
        r.json
    );
    assert_plan_gone(&s, &owner);
    assert_eq!(receipts(&s, &key), 0, "the key is still reserved");
    set_clock(&s, "0".into());
    let retry = preview_with(&s, &owner, &key, 1, bitrate(2_048_000));
    assert_eq!(retry.status, 201, "{}", retry.json);
}

#[test]
fn a_plan_whose_every_target_failed_its_preview_cannot_be_applied() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = configured(&cam, false, "not-the-password");
    let r = preview(&mut s, &owner, 1, bitrate(2_048_000));
    assert_eq!(r.status, 201, "{}", r.json);
    assert_eq!(
        r.json["value"]["outcomes"][0]["state"], "failed",
        "{}",
        r.json
    );
    let plan = r.json["id"].as_str().unwrap().to_owned();
    let r = apply(&s, &owner, &plan, &fresh());
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (409, Some("conflict")),
        "{}",
        r.json
    );
    assert_eq!(requests(&cam, "write"), 0);
}

/// The account may log in and read but not write: the apply's refused write is counted against the camera's stored
/// login budget, so the next preview sends nothing to it.
fn a_refused_write_stops_the_next_preview(enabled: bool) {
    let cam = Fakecam::start(&["--fault", "refuse-write"]);
    let (mut s, owner) = configured(&cam, enabled, "fixture-secret");
    if enabled {
        recording(&s, &owner);
    }
    let r = preview(&mut s, &owner, 1, bitrate(2_048_000));
    assert_eq!(
        r.json["value"]["outcomes"][0]["state"], "ready",
        "{}",
        r.json
    );
    let plan = r.json["id"].as_str().unwrap().to_owned();
    assert_eq!(apply(&s, &owner, &plan, &fresh()).status, 202);
    let done = finished(&s, &owner, &plan);
    let outcome = &done["value"]["outcomes"][0];
    assert_eq!(outcome["state"], "failed", "{done}");
    assert!(
        warnings(outcome).contains(&"refused:bitrate_bps".into()),
        "{done}"
    );
    let sent = cam.logins();
    let r = preview(&mut s, &owner, 1, bitrate(2_048_000));
    assert_eq!(r.status, 201, "{}", r.json);
    let outcome = &r.json["value"]["outcomes"][0];
    assert_eq!(outcome["state"], "failed", "{}", r.json);
    assert_eq!(warnings(outcome), ["login_suspended"], "{}", r.json);
    assert_eq!(
        cam.logins(),
        sent,
        "a preview logged in after a refused write"
    );
}

#[test]
fn a_refused_write_on_a_recording_camera_stops_the_next_preview_from_logging_in() {
    a_refused_write_stops_the_next_preview(true);
}

#[test]
fn a_refused_write_on_a_disabled_camera_stops_the_next_preview_from_logging_in() {
    a_refused_write_stops_the_next_preview(false);
}

#[test]
fn an_onvif_write_refused_after_its_encoder_part_was_accepted_reports_the_camera_changed() {
    // The account may change the encoder but not the clock: SetVideoEncoderConfiguration is accepted, SetNTP refused.
    let cam = Fakecam::start(&["--onvif-only", "--fault", "refuse-ntp"]);
    let (mut s, owner) = configured(&cam, false, "fixture-secret");
    let r = preview(
        &mut s,
        &owner,
        1,
        json!([{"key":"bitrate_bps","value":2048000},{"key":"time_server","value":"ntp.example"}]),
    );
    assert_eq!(
        r.json["value"]["outcomes"][0]["state"], "ready",
        "{}",
        r.json
    );
    let plan = r.json["id"].as_str().unwrap().to_owned();
    assert_eq!(apply(&s, &owner, &plan, &fresh()).status, 202);
    let done = finished(&s, &owner, &plan);
    let outcome = &done["value"]["outcomes"][0];
    assert_eq!(outcome["state"], "rollback_failed", "{done}");
    let w = warnings(outcome);
    assert!(w.contains(&"written:bitrate_bps".into()), "{done}");
    assert!(w.contains(&"refused:time_server".into()), "{done}");
    assert!(!w.contains(&"refused:bitrate_bps".into()), "{done}");
    // One encoder change and one clock change were sent with the login, nothing more.
    let sent = std::fs::read_to_string(cam.events()).unwrap();
    let count = |line: &str| sent.lines().filter(|l| *l == line).count();
    assert_eq!(count("SetVideoEncoderConfiguration-digest"), 1, "{sent}");
    assert_eq!(count("SetNTP-digest"), 1, "{sent}");
}

/// A preview with the right pair, then a second preview that holds the camera vault for its reads, and an apply of
/// the first accepted while it waits for the vault. Returns the plan and the second preview's thread.
fn queued_apply(
    s: &std::sync::Arc<Service>,
    caller: &str,
) -> (String, std::thread::JoinHandle<Reply>) {
    let r = preview_with(s, caller, &fresh(), 1, bitrate(2_048_000));
    assert_eq!(
        r.json["value"]["outcomes"][0]["state"], "ready",
        "{}",
        r.json
    );
    let plan = r.json["id"].as_str().unwrap().to_owned();
    let busy = {
        let (s, caller) = (s.clone(), caller.to_owned());
        std::thread::spawn(move || preview_with(&s, &caller, &fresh(), 1, bitrate(2_048_000)))
    };
    std::thread::sleep(Duration::from_millis(400));
    let r = apply(s, caller, &plan, &fresh());
    assert_eq!(r.status, 202, "{}", r.json);
    (plan, busy)
}

#[test]
fn an_accepted_apply_runs_even_if_its_caller_signs_out_while_it_waits() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = configured_with(
        &cam,
        false,
        "fixture-secret",
        &[("SW_TEST_PLAN_PREVIEW_MS", "1500")],
    );
    // A second admin device makes the plan, so it can sign out while the owner keeps watching.
    let caller = admin_device(&mut s, &owner);
    let s = std::sync::Arc::new(s);
    let (plan, busy) = queued_apply(&s, &caller);
    // Authorization was decided at acceptance: the caller signs out before the apply gets the vault.
    let r = s.request("POST", "/v0/logout", &[("Authorization", &caller)], None);
    assert_eq!(r.status, 204, "{}", r.json);
    assert_eq!(
        s.request("GET", "/v0/session", &[("Authorization", &caller)], None)
            .status,
        401
    );
    assert_eq!(busy.join().unwrap().status, 201);
    let done = finished(&s, &owner, &plan);
    assert_eq!(done["value"]["state"], "complete", "{done}");
    assert_eq!(done["value"]["outcomes"][0]["state"], "verified", "{done}");
    assert_eq!(requests(&cam, "write"), 1);
}

#[test]
fn an_edit_to_the_camera_after_an_apply_was_accepted_makes_it_stale_with_nothing_written() {
    let cam = Fakecam::start(&[]);
    let (s, owner) = configured_with(
        &cam,
        false,
        "fixture-secret",
        &[("SW_TEST_PLAN_PREVIEW_MS", "1500")],
    );
    let s = std::sync::Arc::new(s);
    let (plan, busy) = queued_apply(&s, &owner);
    // The camera is edited while the accepted apply waits for the vault.
    let current = s.request(
        "GET",
        &format!("/v0/cameras/{CAM}"),
        &[("Authorization", &owner)],
        None,
    );
    let mut value = current.json["value"].clone();
    // The camera's state is read, not written (PUT /cameras/{id} is closed for v0).
    value.as_object_mut().unwrap().remove("state");
    value["name"] = json!("Renamed while queued");
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{CAM}"),
        &[("Authorization", &owner), ("If-Match", "\"1\"")],
        Some(&value),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(busy.join().unwrap().status, 201);
    let done = finished(&s, &owner, &plan);
    let outcome = &done["value"]["outcomes"][0];
    assert_eq!(outcome["state"], "stale", "{done}");
    assert!(
        warnings(outcome).contains(&"camera_settings_changed".into()),
        "{done}"
    );
    assert_eq!(requests(&cam, "write"), 0);
}

#[test]
fn a_preview_on_a_camera_that_never_asks_for_a_login_records_no_success_for_its_pair() {
    // ONVIF answers without asking; the stored pair is one the simulator would refuse if it were ever asked.
    let cam = Fakecam::start(&["--onvif-only", "--anonymous-onvif"]);
    let (mut s, owner) = configured(&cam, false, "not-the-password");
    let current = s.request(
        "GET",
        &format!("/v0/cameras/{CAM}"),
        &[("Authorization", &owner)],
        None,
    );
    let mut value = current.json["value"].clone();
    // The camera's state is read, not written (PUT /cameras/{id} is closed for v0).
    value.as_object_mut().unwrap().remove("state");
    value["management"]["driver"] = json!("onvif");
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{CAM}"),
        &[("Authorization", &owner), ("If-Match", "\"1\"")],
        Some(&value),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    let r = preview(&mut s, &owner, 2, bitrate(2_048_000));
    assert_eq!(r.status, 201, "{}", r.json);
    assert_eq!(
        r.json["value"]["outcomes"][0]["state"], "ready",
        "{}",
        r.json
    );
    // Nothing carried the pair, so nothing was refused and nothing proved it.
    assert!(cam.logins().is_empty(), "{:?}", cam.logins());
    let catalog: Value = serde_json::from_slice(
        &std::fs::read(s.dir.path().join("camera-vault/catalog.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(catalog["entries"][PAIR]["success"], 0, "{catalog}");
    // The camera's gate counted nothing.
    let db = rusqlite::Connection::open(s.dir.path().join("config.db")).unwrap();
    let state: Option<String> = db
        .query_row("SELECT state FROM camera_auth WHERE camera=?", [CAM], |r| {
            r.get(0)
        })
        .ok();
    if let Some(state) = state {
        let state: Value = serde_json::from_str(&state).unwrap();
        assert_eq!(state["failures"], 0, "{state}");
    }
}

#[test]
fn a_camera_edited_back_to_a_suspended_login_gets_that_logins_gate_never_the_one_before() {
    // Login B is suspended by a refused write, which only the camera's gate records (the vault does not).
    let cam = Fakecam::start(&["--fault", "refuse-write"]);
    let (mut s, owner) = configured(&cam, false, "fixture-secret");
    let r = preview(&mut s, &owner, 1, bitrate(2_048_000));
    let plan = r.json["id"].as_str().unwrap().to_owned();
    assert_eq!(apply(&s, &owner, &plan, &fresh()).status, 202);
    let done = finished(&s, &owner, &plan);
    assert_eq!(done["value"]["outcomes"][0]["state"], "failed", "{done}");
    // The camera moves to login A, a second saved pair with nothing counted, and the engine publishes A's gate.
    const OTHER: &str = "c0000000-0000-4000-8000-0000000000a3";
    credential(&s, &owner, OTHER, "fixture", "fixture-secret");
    let edit = |s: &Service, credential: &str, version: u64| {
        let current = s.request(
            "GET",
            &format!("/v0/cameras/{CAM}"),
            &[("Authorization", &owner)],
            None,
        );
        let mut value = current.json["value"].clone();
        // The camera's state is read, not written (PUT /cameras/{id} is closed for v0).
        value.as_object_mut().unwrap().remove("state");
        value["credential_id"] = json!(credential);
        let r = s.request(
            "PUT",
            &format!("/v0/cameras/{CAM}"),
            &[
                ("Authorization", &owner),
                ("If-Match", &format!("\"{version}\"")),
            ],
            Some(&value),
        );
        assert_eq!(r.status, 200, "{}", r.json);
    };
    edit(&s, OTHER, 1);
    std::thread::sleep(Duration::from_millis(1000));
    // Back to B, and a preview at once: it gets B's suspended gate (or waits for it), never A's clean one.
    let sent = cam.logins();
    edit(&s, PAIR, 2);
    let r = preview(&mut s, &owner, 3, bitrate(2_048_000));
    assert_eq!(r.status, 201, "{}", r.json);
    let outcome = &r.json["value"]["outcomes"][0];
    assert_eq!(outcome["state"], "failed", "{}", r.json);
    assert_eq!(warnings(outcome), ["login_suspended"], "{}", r.json);
    assert_eq!(
        cam.logins(),
        sent,
        "a login was sent through the gate of the camera's earlier login"
    );
}

// --- The server saves the values it verified as the camera's own ------------------------------------------

/// The camera item as the owner reads it.
fn camera_item(s: &Service, owner: &str) -> Value {
    let r = s.request(
        "GET",
        &format!("/v0/cameras/{CAM}"),
        &[("Authorization", owner)],
        None,
    );
    assert_eq!(r.status, 200, "{}", r.json);
    r.json
}

/// Replace the camera at its current version with `edit` applied, as another device would.
fn edit_camera(s: &Service, owner: &str, edit: impl FnOnce(&mut Value)) -> Value {
    let item = camera_item(s, owner);
    let mut value = item["value"].clone();
    edit(&mut value);
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{CAM}"),
        &[
            ("Authorization", owner),
            ("If-Match", &format!("\"{}\"", item["version"])),
        ],
        Some(&value),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    r.json
}

/// The camera's own leaf `key` on `stream`, or null when it has none.
fn own(item: &Value, stream: &str, key: &str) -> Value {
    item["value"]["settings"][stream]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["key"] == key)
        .map(|l| l["value"].clone())
        .unwrap_or(Value::Null)
}

/// The test point where a finished apply waits before it saves verified values as the camera's own: a file of the
/// fake camera's own, so each service has its own.
fn save_hold(cam: &Fakecam) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("sw-plan-save-hold-{}", cam.http))
}

/// Preview `settings` at the camera's current version and apply the plan; with `hold`, the apply is held once it has
/// verified, before its save. Returns the plan's ID.
fn applied(s: &mut Service, cam: &Fakecam, owner: &str, settings: Value, hold: bool) -> String {
    let version = camera_item(s, owner)["version"].as_u64().unwrap();
    let r = preview(s, owner, version, settings);
    assert_eq!(
        r.json["value"]["outcomes"][0]["state"], "ready",
        "{}",
        r.json
    );
    let plan = r.json["id"].as_str().unwrap().to_owned();
    if hold {
        std::fs::write(save_hold(cam), []).unwrap();
    }
    assert_eq!(apply(s, owner, &plan, &fresh()).status, 202);
    if hold {
        held(&save_hold(cam));
    }
    plan
}

#[test]
fn a_verified_apply_is_saved_as_the_camera_s_own_values_with_nobody_watching() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = configured(&cam, false, "fixture-secret");
    let plan = applied(
        &mut s,
        &cam,
        &owner,
        json!([{"key":"bitrate_bps","value":2048000},{"key":"time_server","value":"ntp.example"}]),
        false,
    );
    // The page has gone: nothing asks for the plan. Only the camera is read until the save shows.
    let deadline = Instant::now() + Duration::from_secs(60);
    let item = loop {
        let item = camera_item(&s, &owner);
        if item["version"] != 1 {
            break item;
        }
        assert!(Instant::now() < deadline, "never saved: {item}");
        std::thread::sleep(Duration::from_millis(200));
    };
    assert_eq!(item["version"], 2, "{item}");
    assert_eq!(own(&item, "main", "bitrate_bps"), 2048000, "{item}");
    // The time server is the camera's, so it is saved on both streams; the bitrate only on the plan's.
    assert_eq!(own(&item, "main", "time_server"), "ntp.example", "{item}");
    assert_eq!(own(&item, "sub", "time_server"), "ntp.example", "{item}");
    assert_eq!(own(&item, "sub", "bitrate_bps"), Value::Null, "{item}");
    // `time_server_enabled`, which the plan added, is a camera change but no policy leaf.
    assert_eq!(own(&item, "main", "time_server_enabled"), Value::Null);
    let done = finished(&s, &owner, &plan);
    let outcome = &done["value"]["outcomes"][0];
    assert_eq!(outcome["state"], "verified", "{done}");
    assert_eq!(
        outcome["own_save"],
        json!({"result":"saved","version":2}),
        "{done}"
    );
}

#[test]
fn a_rename_while_an_apply_runs_is_no_conflict_for_its_save() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = configured(&cam, false, "fixture-secret");
    let plan = applied(&mut s, &cam, &owner, bitrate(2_048_000), true);
    edit_camera(&s, &owner, |v| v["name"] = json!("Renamed"));
    let_go(&save_hold(&cam));
    let done = finished(&s, &owner, &plan);
    assert_eq!(
        done["value"]["outcomes"][0]["own_save"],
        json!({"result":"saved","version":3}),
        "{done}"
    );
    let item = camera_item(&s, &owner);
    assert_eq!(item["value"]["name"], "Renamed");
    assert_eq!(own(&item, "main", "bitrate_bps"), 2048000, "{item}");
}

#[test]
fn an_own_value_changed_while_an_apply_runs_is_never_saved_over() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = configured(&cam, false, "fixture-secret");
    let plan = applied(&mut s, &cam, &owner, bitrate(2_048_000), true);
    // Another device sets Main's bitrate limit while the camera is being changed.
    edit_camera(&s, &owner, |v| {
        v["settings"]["main"] = json!([{"key":"bitrate_bps","value":3072000}])
    });
    let_go(&save_hold(&cam));
    let done = finished(&s, &owner, &plan);
    let outcome = &done["value"]["outcomes"][0];
    assert_eq!(outcome["state"], "verified", "{done}");
    assert_eq!(
        outcome["own_save"],
        json!({"result":"changed_since","leaves":[{"stream":"main","key":"bitrate_bps"}]}),
        "{done}"
    );
    let item = camera_item(&s, &owner);
    assert_eq!(item["version"], 2, "{item}");
    assert_eq!(own(&item, "main", "bitrate_bps"), 3072000, "{item}");
}

#[test]
fn a_moved_address_while_an_apply_runs_saves_nothing() {
    for (what, edit) in [
        ("management", ["management", "url"]),
        ("stream", ["endpoints", "sub"]),
    ] {
        let cam = Fakecam::start(&[]);
        let (mut s, owner) = configured(&cam, false, "fixture-secret");
        let plan = applied(&mut s, &cam, &owner, bitrate(2_048_000), true);
        edit_camera(&s, &owner, |v| {
            let at = &mut v[edit[0]][edit[1]];
            *at = json!(at.as_str().unwrap().replace("127.0.0.1", "127.0.0.2"));
        });
        let_go(&save_hold(&cam));
        let done = finished(&s, &owner, &plan);
        assert_eq!(
            done["value"]["outcomes"][0]["own_save"],
            json!({"result":"address_changed"}),
            "{what}: {done}"
        );
        let item = camera_item(&s, &owner);
        assert_eq!(item["version"], 2, "{what}: {item}");
        assert_eq!(
            own(&item, "main", "bitrate_bps"),
            Value::Null,
            "{what}: {item}"
        );
    }
}

/// A save the writer can't take in time says not_saved with the writer's code, and nothing is saved.
#[test]
fn a_save_the_writer_cannot_take_says_not_saved_with_its_code() {
    let cam = Fakecam::start(&[]);
    // The hold file does not exist until the test makes it, so the server starts and sets up as usual.
    let scratch = tempfile::tempdir().unwrap();
    let writer = scratch.path().join("writer");
    let (mut s, owner) = configured_with(
        &cam,
        false,
        "fixture-secret",
        &[("SW_TEST_WRITER_HOLD", writer.to_str().unwrap())],
    );
    let plan = applied(&mut s, &cam, &owner, bitrate(2_048_000), true);
    let item = camera_item(&s, &owner);
    let mut renamed = item["value"].clone();
    renamed["name"] = json!("Held");
    std::thread::scope(|scope| {
        // A rename takes the writer and keeps it past the save's wait for it.
        std::fs::write(&writer, b"").unwrap();
        let holder = scope.spawn(|| {
            s.request_within(
                60,
                "PUT",
                &format!("/v0/cameras/{CAM}"),
                &[("Authorization", &owner), ("If-Match", "\"1\"")],
                Some(&renamed),
            )
        });
        std::thread::sleep(Duration::from_millis(500));
        let_go(&save_hold(&cam));
        let done = finished(&s, &owner, &plan);
        let outcome = &done["value"]["outcomes"][0];
        assert_eq!(outcome["state"], "verified", "{done}");
        assert_eq!(
            outcome["own_save"],
            json!({"result":"not_saved","code":"rate_limited"}),
            "{done}"
        );
        std::fs::remove_file(&writer).unwrap();
        assert_eq!(holder.join().unwrap().status, 200);
    });
    let item = camera_item(&s, &owner);
    assert_eq!(item["value"]["name"], "Held", "{item}");
    assert_eq!(own(&item, "main", "bitrate_bps"), Value::Null, "{item}");
}

/// A camera removed while its apply runs has nothing to save to: not_saved, `not_found`.
#[test]
fn a_save_for_a_camera_removed_meanwhile_says_not_saved() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = configured(&cam, false, "fixture-secret");
    let plan = applied(&mut s, &cam, &owner, bitrate(2_048_000), true);
    let key = fresh();
    let r = s.request(
        "POST",
        &format!("/v0/cameras/{CAM}/remove"),
        &[
            ("Authorization", &owner),
            ("If-Match", "\"1\""),
            ("Idempotency-Key", &key),
        ],
        None,
    );
    assert_eq!(r.status, 200, "{}", r.json);
    let_go(&save_hold(&cam));
    let done = finished(&s, &owner, &plan);
    assert_eq!(
        done["value"]["outcomes"][0]["own_save"],
        json!({"result":"not_saved","code":"not_found"}),
        "{done}"
    );
}

/// Undone, Not sent and Not known save nothing, and their outcomes carry no save.
#[test]
fn an_apply_that_does_not_verify_saves_nothing() {
    for (fault, state) in [
        ("stop", "restored"),
        ("drop-write", "rollback_failed"),
        ("refuse-write", "failed"),
    ] {
        let cam = Fakecam::start(&["--fault", fault]);
        let (mut s, owner) = configured(&cam, false, "fixture-secret");
        let plan = applied(&mut s, &cam, &owner, bitrate(2_048_000), false);
        let done = finished(&s, &owner, &plan);
        let outcome = &done["value"]["outcomes"][0];
        assert_eq!(outcome["state"], state, "{fault}: {done}");
        assert!(outcome.get("own_save").is_none(), "{fault}: {done}");
        let item = camera_item(&s, &owner);
        assert_eq!(item["version"], 1, "{fault}: {item}");
    }
}

/// Two applies close together. The first has written and verified its value and is held before its save; a second plan
/// is previewed then (the camera reads the first's value, the configuration is still at the version before the save)
/// and applied. It waits for the first's save, finds the camera's configuration changed, and writes nothing. Without
/// the wait it would write the camera while the first's save was still to come, and that save, landing after, would
/// leave the camera's own values older than what the camera last verified.
#[test]
fn two_overlapping_applies_end_with_the_values_the_camera_last_verified() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = configured(&cam, false, "fixture-secret");
    let first = applied(&mut s, &cam, &owner, bitrate(2_048_000), true);
    assert_eq!(requests(&cam, "write"), 1);
    let second = preview(&mut s, &owner, 1, bitrate(3_072_000));
    assert_eq!(
        second.json["value"]["outcomes"][0]["fields"][0]["current"]["value"], 2048000,
        "{}",
        second.json
    );
    let second = second.json["id"].as_str().unwrap().to_owned();
    assert_eq!(apply(&s, &owner, &second, &fresh()).status, 202);
    // The second is accepted but sends nothing to the camera until the first has saved.
    std::thread::sleep(Duration::from_millis(3000));
    assert_eq!(requests(&cam, "write"), 1);
    let_go(&save_hold(&cam));
    let one = finished(&s, &owner, &first);
    let two = finished(&s, &owner, &second);
    assert_eq!(
        one["value"]["outcomes"][0]["own_save"],
        json!({"result":"saved","version":2}),
        "{one}"
    );
    assert_eq!(two["value"]["outcomes"][0]["state"], "stale", "{two}");
    assert!(
        two["value"]["outcomes"][0].get("own_save").is_none(),
        "{two}"
    );
    assert_eq!(requests(&cam, "write"), 1);
    let item = camera_item(&s, &owner);
    assert_eq!(own(&item, "main", "bitrate_bps"), 2048000, "{item}");
    // Back to back: a plan previewed after the first save applies, and its save follows it.
    let third = applied(&mut s, &cam, &owner, bitrate(3_072_000), false);
    let three = finished(&s, &owner, &third);
    assert_eq!(
        three["value"]["outcomes"][0]["own_save"],
        json!({"result":"saved","version":3}),
        "{three}"
    );
    assert_eq!(
        own(&camera_item(&s, &owner), "main", "bitrate_bps"),
        3072000
    );
}

/// An older page saves the applied values itself, against the version it previewed: the server has saved them already,
/// so its write is refused as a stale edit and changes nothing; the camera's own values are the applied ones.
#[test]
fn an_older_client_s_own_value_write_after_the_server_saved_is_a_stale_edit_that_changes_nothing() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = configured(&cam, false, "fixture-secret");
    let before = camera_item(&s, &owner);
    let plan = applied(&mut s, &cam, &owner, bitrate(2_048_000), false);
    finished(&s, &owner, &plan);
    let mut value = before["value"].clone();
    value["settings"]["main"] = json!([{"key":"bitrate_bps","value":2048000}]);
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{CAM}"),
        &[("Authorization", &owner), ("If-Match", "\"1\"")],
        Some(&value),
    );
    assert_eq!(r.status, 412, "{}", r.json);
    assert_eq!(r.json["code"], "stale_version", "{}", r.json);
    let item = camera_item(&s, &owner);
    assert_eq!(item["version"], 2, "{item}");
    assert_eq!(own(&item, "main", "bitrate_bps"), 2048000, "{item}");
}

/// A second camera on the same service, on its own fake camera, with the same login.
const CAM2: &str = "c0000000-0000-4000-8000-0000000000a3";

fn add_second_camera(s: &Service, owner: &str, cam: &Fakecam) {
    let stream = |subtype: u8| {
        format!(
            "rtsp://127.0.0.1:{}/cam/realmonitor?channel=1&subtype={subtype}",
            cam.rtsp
        )
    };
    let mut value = camera("Second");
    value["enabled"] = json!(false);
    value["credential_id"] = json!(PAIR);
    value["management"] = json!({
        "url": format!("http://127.0.0.1:{}/onvif/device_service", cam.http),
        "driver": "dahua",
    });
    value["endpoints"] = json!({"main":stream(0),"sub":stream(1)});
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{CAM2}"),
        &[("Authorization", owner), ("If-None-Match", "*")],
        Some(&value),
    );
    assert_eq!(r.status, 201, "{}", r.json);
}

fn camera_item_of(s: &Service, owner: &str, id: &str) -> Value {
    let r = s.request(
        "GET",
        &format!("/v0/cameras/{id}"),
        &[("Authorization", owner)],
        None,
    );
    assert_eq!(r.status, 200, "{}", r.json);
    r.json
}

/// The test point where one camera's verifying stream sample waits (`SW_TEST_PLAN_MEASURE_HOLD`): the prefix the
/// service is given, and the file of `camera` under it.
fn measure_hold(cam: &Fakecam, camera: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let prefix = std::env::temp_dir().join(format!("sw-plan-measure-hold-{}", cam.http));
    let file = std::path::PathBuf::from(format!("{}-{camera}", prefix.display()));
    (prefix, file)
}

/// A target that has verified is saved, and says so, while a later target of the same plan is
/// still being verified; it never waits for the rest of its plan.
#[test]
fn each_target_of_a_plan_is_saved_as_its_camera_s_own_as_soon_as_it_verifies() {
    let a = Fakecam::start(&[]);
    let b = Fakecam::start(&[]);
    let (prefix, hold) = measure_hold(&a, CAM2);
    let (s, owner) = configured_with(
        &a,
        false,
        "fixture-secret",
        &[("SW_TEST_PLAN_MEASURE_HOLD", prefix.to_str().unwrap())],
    );
    add_second_camera(&s, &owner, &b);
    let r = s.request(
        "POST",
        "/v0/video-plans",
        &[("Authorization", &owner), ("Idempotency-Key", &fresh())],
        Some(&json!({
            "targets": [{"camera_id": CAM, "version": 1}, {"camera_id": CAM2, "version": 1}],
            "stream": "main",
            "settings": bitrate(2_048_000),
        })),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let plan = r.json["id"].as_str().unwrap().to_owned();
    std::fs::write(&hold, []).unwrap();
    assert_eq!(apply(&s, &owner, &plan, &fresh()).status, 202);
    held(&hold);
    // The second camera is held in its verification; the first one's save is already done and published.
    let deadline = Instant::now() + Duration::from_secs(20);
    let read = loop {
        let r = s.request(
            "GET",
            &format!("/v0/video-plans/{plan}"),
            &[("Authorization", &owner)],
            None,
        );
        if r.json["value"]["outcomes"][0]["own_save"].is_object() || Instant::now() > deadline {
            break r.json;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    // Read while the second camera is still held: the save is committed before it is published.
    let first = camera_item_of(&s, &owner, CAM);
    let _ = std::fs::remove_file(&hold);
    let outcomes = &read["value"]["outcomes"];
    assert_eq!(outcomes[0]["state"], "verified", "{read}");
    assert_eq!(
        outcomes[0]["own_save"],
        json!({"result":"saved","version":2}),
        "{read}"
    );
    assert_eq!(outcomes[1]["state"], "applying", "{read}");
    assert!(outcomes[1].get("own_save").is_none(), "{read}");
    assert_eq!(first["version"], 2, "{first}");
    assert_eq!(own(&first, "main", "bitrate_bps"), 2048000, "{first}");
    let done = finished(&s, &owner, &plan);
    assert_eq!(
        done["value"]["outcomes"][1]["own_save"],
        json!({"result":"saved","version":2}),
        "{done}"
    );
}

/// POST /video-plans/{plan}/save-own for `CAM`, against the camera version `version` the client reviewed.
fn save_own_reviewed(s: &Service, auth: &str, plan: &str, key: &str, version: u64) -> Reply {
    s.request(
        "POST",
        &format!("/v0/video-plans/{plan}/save-own"),
        &[
            ("Authorization", auth),
            ("Idempotency-Key", key),
            ("If-Match", &format!("\"{version}\"")),
        ],
        Some(&json!({"camera_id": CAM})),
    )
}

/// A plan that verified `settings` while `elsewhere` changed the camera's own values: its save asked for a review
/// (`changed_since`). Returns the plan's ID.
fn changed_since_by(
    s: &mut Service,
    cam: &Fakecam,
    owner: &str,
    settings: Value,
    elsewhere: impl FnOnce(&mut Value),
) -> String {
    let plan = applied(s, cam, owner, settings, true);
    edit_camera(s, owner, elsewhere);
    std::fs::remove_file(save_hold(cam)).unwrap();
    let done = finished(s, owner, &plan);
    assert_eq!(
        done["value"]["outcomes"][0]["own_save"]["result"], "changed_since",
        "{done}"
    );
    plan
}

/// [`changed_since_by`] an own bitrate limit of 5 Mbit/s on the main stream.
fn changed_since(s: &mut Service, cam: &Fakecam, owner: &str, settings: Value) -> String {
    changed_since_by(s, cam, owner, settings, |v| {
        v["settings"]["main"] = json!([{"key":"bitrate_bps","value":5000000}]);
    })
}

/// The reviewed save writes the plan's own applied values against the version the person
/// reviewed, records it on the target, and replays with its key.
#[test]
fn a_reviewed_save_writes_the_plan_s_applied_values_on_the_version_reviewed() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = configured(&cam, false, "fixture-secret");
    let plan = changed_since(&mut s, &cam, &owner, bitrate(2_048_000));
    let reviewed = camera_item(&s, &owner);
    let version = reviewed["version"].as_u64().unwrap();
    // A version that moved since the review is 412, and changes nothing.
    let stale = save_own_reviewed(&s, &owner, &plan, &fresh(), version - 1);
    assert_eq!(stale.status, 412, "{}", stale.json);
    assert_eq!(stale.json["code"], "stale_version", "{}", stale.json);
    let key = fresh();
    let r = save_own_reviewed(&s, &owner, &plan, &key, version);
    assert_eq!(r.status, 200, "{}", r.json);
    let saved = json!({"result":"saved","version":version + 1});
    assert_eq!(
        r.json["value"]["outcomes"][0]["own_save"], saved,
        "{}",
        r.json
    );
    let item = camera_item(&s, &owner);
    assert_eq!(item["version"], version + 1, "{item}");
    assert_eq!(own(&item, "main", "bitrate_bps"), 2048000, "{item}");
    // The same key replays; a new one finds nothing left to review.
    let again = save_own_reviewed(&s, &owner, &plan, &key, version);
    assert_eq!(again.status, 200, "{}", again.json);
    assert_eq!(again.json["value"]["outcomes"][0]["own_save"], saved);
    let other = save_own_reviewed(&s, &owner, &plan, &fresh(), version + 1);
    assert_eq!(other.status, 409, "{}", other.json);
    assert_eq!(other.json["code"], "conflict", "{}", other.json);
    assert_eq!(camera_item(&s, &owner)["version"], version + 1);
}

/// Only a target whose save asked for a review can be saved this way.
#[test]
fn a_reviewed_save_of_a_target_the_server_saved_itself_is_a_conflict() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = configured(&cam, false, "fixture-secret");
    let plan = applied(&mut s, &cam, &owner, bitrate(2_048_000), false);
    finished(&s, &owner, &plan);
    let r = save_own_reviewed(&s, &owner, &plan, &fresh(), 2);
    assert_eq!(r.status, 409, "{}", r.json);
    assert_eq!(r.json["code"], "conflict", "{}", r.json);
    assert_eq!(camera_item(&s, &owner)["version"], 2);
}

/// With two clients: A's plan verifies and asks for a review; B then applies and saves a newer value
/// on the same camera. A's reviewed save is refused, even on the version A has now read, and B's value stays.
#[test]
fn a_reviewed_save_after_a_newer_verified_apply_from_another_client_is_superseded() {
    let cam = Fakecam::start(&[]);
    let (mut s, a) = configured(&cam, false, "fixture-secret");
    let b = admin_device(&mut s, &a);
    let plan_a = changed_since(&mut s, &cam, &a, bitrate(2_048_000));
    let plan_b = applied(&mut s, &cam, &b, bitrate(3_072_000), false);
    let done = finished(&s, &b, &plan_b);
    assert_eq!(
        done["value"]["outcomes"][0]["own_save"]["result"], "saved",
        "{done}"
    );
    let now = camera_item(&s, &a);
    let r = save_own_reviewed(&s, &a, &plan_a, &fresh(), now["version"].as_u64().unwrap());
    assert_eq!(r.status, 409, "{}", r.json);
    assert_eq!(r.json["code"], "superseded", "{}", r.json);
    let item = camera_item(&s, &a);
    assert_eq!(item["version"], now["version"], "{item}");
    assert_eq!(own(&item, "main", "bitrate_bps"), 3072000, "{item}");
    let read = s.request(
        "GET",
        &format!("/v0/video-plans/{plan_a}"),
        &[("Authorization", &a)],
        None,
    );
    assert_eq!(
        read.json["value"]["outcomes"][0]["own_save"],
        json!({"result":"superseded"}),
        "{}",
        read.json
    );
}

/// Only Sub's address changed between A's verification and its reviewed save (of a time server,
/// which the save writes on both streams): refused, and nothing is written.
#[test]
fn a_reviewed_save_after_only_the_sub_address_changed_is_refused_as_a_stale_plan() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = configured(&cam, false, "fixture-secret");
    let plan = changed_since_by(
        &mut s,
        &cam,
        &owner,
        json!([{"key":"time_server","value":"ntp.example"}]),
        |v| {
            let other = json!([{"key":"time_server","value":"ntp.other"}]);
            v["settings"] = json!({"main": other, "sub": other});
        },
    );
    edit_camera(&s, &owner, |v| {
        let sub = v["endpoints"]["sub"]
            .as_str()
            .unwrap()
            .replace("subtype=1", "subtype=1&channel=1");
        v["endpoints"]["sub"] = json!(sub);
    });
    let now = camera_item(&s, &owner);
    let r = save_own_reviewed(
        &s,
        &owner,
        &plan,
        &fresh(),
        now["version"].as_u64().unwrap(),
    );
    assert_eq!(r.status, 409, "{}", r.json);
    assert_eq!(r.json["code"], "stale_plan", "{}", r.json);
    let item = camera_item(&s, &owner);
    assert_eq!(item["version"], now["version"], "{item}");
    assert_eq!(own(&item, "sub", "time_server"), "ntp.other", "{item}");
    let read = s.request(
        "GET",
        &format!("/v0/video-plans/{plan}"),
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(
        read.json["value"]["outcomes"][0]["own_save"],
        json!({"result":"address_changed"}),
        "{}",
        read.json
    );
}

/// A save the configuration check itself refuses (the planner took the values) says why in
/// `own_save`, with the check's own reason, field and words. No value the planner takes is refused by that check, so
/// the test makes the save write one own value it refuses (`SW_TEST_PLAN_SAVE_INVALID`): the refusal still comes from
/// the save's real check.
#[test]
fn a_save_the_configuration_check_refuses_says_not_saved_with_the_check_s_reason_and_field() {
    let cam = Fakecam::start(&[]);
    let scratch = tempfile::tempdir().unwrap();
    let invalid = scratch.path().join("invalid");
    let (mut s, owner) = configured_with(
        &cam,
        false,
        "fixture-secret",
        &[("SW_TEST_PLAN_SAVE_INVALID", invalid.to_str().unwrap())],
    );
    std::fs::write(&invalid, []).unwrap();
    let plan = applied(&mut s, &cam, &owner, bitrate(2_048_000), false);
    let done = finished(&s, &owner, &plan);
    let outcome = &done["value"]["outcomes"][0];
    assert_eq!(outcome["state"], "verified", "{done}");
    assert_eq!(
        outcome["own_save"],
        json!({
            "result": "not_saved",
            "code": "invalid_value",
            "reason": "setting_invalid",
            "field": "settings",
            "message": "One of its own video or recording settings is not valid.",
        }),
        "{done}"
    );
    let item = camera_item(&s, &owner);
    assert_eq!(item["version"], 1, "{item}");
}

/// Send a reviewed save on a raw connection and hang up once a write has the writer, as a client that goes away does.
fn save_own_and_hang_up(
    s: &Service,
    owner: &str,
    plan: &str,
    key: &str,
    version: u64,
    writer: &std::path::Path,
) {
    use std::io::Write;
    let body = json!({"camera_id": CAM}).to_string();
    let mut tls = s.tls();
    write!(
        tls,
        "POST /v0/video-plans/{plan}/save-own HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {owner}\r\nIdempotency-Key: {key}\r\nIf-Match: \"{version}\"\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    tls.flush().unwrap();
    held(writer);
    tls.conn.send_close_notify();
    let _ = tls.flush();
    let _ = tls.sock.shutdown(std::net::Shutdown::Both);
}

/// A reviewed save whose client goes away once its write has the writer still finishes: the
/// camera's own values, the target's `own_save` and the key's answer are all saved, and a retry with the key replays it.
#[test]
fn a_reviewed_save_whose_client_goes_away_still_finishes_and_its_key_replays_it() {
    let cam = Fakecam::start(&[]);
    // The hold file does not exist until the test makes it, so the server starts and sets up as usual.
    let scratch = tempfile::tempdir().unwrap();
    let writer = scratch.path().join("writer");
    let (mut s, owner) = configured_with(
        &cam,
        false,
        "fixture-secret",
        &[("SW_TEST_WRITER_HOLD", writer.to_str().unwrap())],
    );
    let plan = changed_since(&mut s, &cam, &owner, bitrate(2_048_000));
    let version = camera_item(&s, &owner)["version"].as_u64().unwrap();
    let key = fresh();
    std::fs::write(&writer, []).unwrap();
    save_own_and_hang_up(&s, &owner, &plan, &key, version, &writer);
    // Give the server time to see the hang-up while the write waits for the writer.
    std::thread::sleep(Duration::from_millis(500));
    // Not `let_go`: a write dropped with its request leaves the hold's marker behind.
    std::fs::remove_file(&writer).unwrap();
    let saved = json!({"result":"saved","version":version + 1});
    let deadline = Instant::now() + Duration::from_secs(10);
    let read = loop {
        let read = s.request(
            "GET",
            &format!("/v0/video-plans/{plan}"),
            &[("Authorization", &owner)],
            None,
        );
        if read.json["value"]["outcomes"][0]["own_save"] == saved || Instant::now() > deadline {
            break read;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(
        read.json["value"]["outcomes"][0]["own_save"], saved,
        "{}",
        read.json
    );
    let item = camera_item(&s, &owner);
    assert_eq!(item["version"], version + 1, "{item}");
    assert_eq!(own(&item, "main", "bitrate_bps"), 2048000, "{item}");
    let again = save_own_reviewed(&s, &owner, &plan, &key, version);
    assert_eq!(again.status, 200, "{}", again.json);
    assert_eq!(
        again.json["value"]["outcomes"][0]["own_save"], saved,
        "{}",
        again.json
    );
    assert_eq!(camera_item(&s, &owner)["version"], version + 1);
}

/// A reviewed save's key replays its first answer exactly, a refusal included: a 412 is the same
/// 412 after another client has saved the target since.
#[test]
fn a_reviewed_save_s_412_replays_as_the_same_412_after_another_client_saved_the_target() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = configured(&cam, false, "fixture-secret");
    let plan = changed_since(&mut s, &cam, &owner, bitrate(2_048_000));
    let version = camera_item(&s, &owner)["version"].as_u64().unwrap();
    let key = fresh();
    let stale = save_own_reviewed(&s, &owner, &plan, &key, version - 1);
    assert_eq!(stale.status, 412, "{}", stale.json);
    assert_eq!(stale.json["current_version"], version, "{}", stale.json);
    // Another client reviews and saves the target.
    let other = save_own_reviewed(&s, &owner, &plan, &fresh(), version);
    assert_eq!(other.status, 200, "{}", other.json);
    let again = save_own_reviewed(&s, &owner, &plan, &key, version - 1);
    assert_eq!(again.status, 412, "{}", again.json);
    assert_eq!(again.bytes, stale.bytes, "{}", again.json);
    assert_eq!(camera_item(&s, &owner)["version"], version + 1);
}

/// A reviewed save's success replays with the same body and ETag after a later target of its
/// plan has finished and changed the plan.
#[test]
fn a_reviewed_save_s_success_replays_the_same_body_and_etag_after_a_later_target_finished() {
    let a = Fakecam::start(&[]);
    let b = Fakecam::start(&[]);
    let (prefix, hold) = measure_hold(&a, CAM2);
    let (s, owner) = configured_with(
        &a,
        false,
        "fixture-secret",
        &[("SW_TEST_PLAN_MEASURE_HOLD", prefix.to_str().unwrap())],
    );
    add_second_camera(&s, &owner, &b);
    let r = s.request(
        "POST",
        "/v0/video-plans",
        &[("Authorization", &owner), ("Idempotency-Key", &fresh())],
        Some(&json!({
            "targets": [{"camera_id": CAM, "version": 1}, {"camera_id": CAM2, "version": 1}],
            "stream": "main",
            "settings": bitrate(2_048_000),
        })),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let plan = r.json["id"].as_str().unwrap().to_owned();
    // The first target's save waits while the person changes its own values elsewhere; the second target waits in
    // its verification.
    std::fs::write(save_hold(&a), []).unwrap();
    std::fs::write(&hold, []).unwrap();
    assert_eq!(apply(&s, &owner, &plan, &fresh()).status, 202);
    held(&save_hold(&a));
    edit_camera(&s, &owner, |v| {
        v["settings"]["main"] = json!([{"key":"bitrate_bps","value":5000000}]);
    });
    let_go(&save_hold(&a));
    held(&hold);
    let deadline = Instant::now() + Duration::from_secs(10);
    while s
        .request(
            "GET",
            &format!("/v0/video-plans/{plan}"),
            &[("Authorization", &owner)],
            None,
        )
        .json["value"]["outcomes"][0]["own_save"]["result"]
        != "changed_since"
    {
        assert!(
            Instant::now() < deadline,
            "the first target never asked for a review"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let version = camera_item(&s, &owner)["version"].as_u64().unwrap();
    let key = fresh();
    let first = save_own_reviewed(&s, &owner, &plan, &key, version);
    assert_eq!(first.status, 200, "{}", first.json);
    // The second target finishes, which changes the plan.
    let_go(&hold);
    let done = finished(&s, &owner, &plan);
    assert_eq!(done["value"]["outcomes"][1]["state"], "verified", "{done}");
    assert_ne!(done["version"], first.json["version"], "{done}");
    let again = save_own_reviewed(&s, &owner, &plan, &key, version);
    assert_eq!(again.status, 200, "{}", again.json);
    assert_eq!(again.bytes, first.bytes, "{}", again.json);
    assert_eq!(again.header("etag"), first.header("etag"));
    assert!(first.header("etag").is_some());
}

/// A reviewed save's key is bound to its request: the same key with another camera or another
/// If-Match version is 409 `idempotency_mismatch`, and runs nothing.
#[test]
fn a_reviewed_save_s_key_with_another_camera_or_version_is_an_idempotency_mismatch() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = configured(&cam, false, "fixture-secret");
    let plan = changed_since(&mut s, &cam, &owner, bitrate(2_048_000));
    let version = camera_item(&s, &owner)["version"].as_u64().unwrap();
    let key = fresh();
    let first = save_own_reviewed(&s, &owner, &plan, &key, version);
    assert_eq!(first.status, 200, "{}", first.json);
    let moved = save_own_reviewed(&s, &owner, &plan, &key, version + 1);
    assert_eq!(moved.status, 409, "{}", moved.json);
    assert_eq!(moved.json["code"], "idempotency_mismatch", "{}", moved.json);
    let other = s.request(
        "POST",
        &format!("/v0/video-plans/{plan}/save-own"),
        &[
            ("Authorization", &owner),
            ("Idempotency-Key", &key),
            ("If-Match", &format!("\"{version}\"")),
        ],
        Some(&json!({"camera_id": CAM2})),
    );
    assert_eq!(other.status, 409, "{}", other.json);
    assert_eq!(other.json["code"], "idempotency_mismatch", "{}", other.json);
    assert_eq!(camera_item(&s, &owner)["version"], version + 1);
}

/// Preview `settings` on the main stream of `camera` alone at its current version. Returns the plan's ID.
fn preview_on(s: &Service, owner: &str, camera: &str, settings: Value) -> String {
    let version = camera_item_of(s, owner, camera)["version"]
        .as_u64()
        .unwrap();
    let r = s.request(
        "POST",
        "/v0/video-plans",
        &[("Authorization", owner), ("Idempotency-Key", &fresh())],
        Some(&json!({
            "targets": [{"camera_id": camera, "version": version}],
            "stream": "main",
            "settings": settings,
        })),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    assert_eq!(
        r.json["value"]["outcomes"][0]["state"], "ready",
        "{}",
        r.json
    );
    r.json["id"].as_str().unwrap().to_owned()
}

/// Plans on cameras they don't share run at the same time. A's plan is held in A's
/// verification; B's plan, applied after it, verifies and is saved meanwhile.
#[test]
fn a_plan_on_another_camera_finishes_while_a_slow_camera_is_held() {
    let a = Fakecam::start(&[]);
    let b = Fakecam::start(&[]);
    let (prefix, hold) = measure_hold(&a, CAM);
    let (s, owner) = configured_with(
        &a,
        false,
        "fixture-secret",
        &[("SW_TEST_PLAN_MEASURE_HOLD", prefix.to_str().unwrap())],
    );
    add_second_camera(&s, &owner, &b);
    let plan_a = preview_on(&s, &owner, CAM, bitrate(2_048_000));
    let plan_b = preview_on(&s, &owner, CAM2, bitrate(3_072_000));
    std::fs::write(&hold, []).unwrap();
    assert_eq!(apply(&s, &owner, &plan_a, &fresh()).status, 202);
    held(&hold);
    assert_eq!(apply(&s, &owner, &plan_b, &fresh()).status, 202);
    let deadline = Instant::now() + Duration::from_secs(30);
    let done_b = loop {
        let r = s.request(
            "GET",
            &format!("/v0/video-plans/{plan_b}"),
            &[("Authorization", &owner)],
            None,
        );
        if matches!(
            r.json["value"]["state"].as_str(),
            Some("complete" | "failed")
        ) || Instant::now() > deadline
        {
            break r.json;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    // Still held: A's plan hasn't finished, B's has.
    let a_now = s.request(
        "GET",
        &format!("/v0/video-plans/{plan_a}"),
        &[("Authorization", &owner)],
        None,
    );
    let second = camera_item_of(&s, &owner, CAM2);
    let _ = std::fs::remove_file(&hold);
    assert_eq!(done_b["value"]["state"], "complete", "{done_b}");
    assert_eq!(
        done_b["value"]["outcomes"][0]["own_save"],
        json!({"result":"saved","version":2}),
        "{done_b}"
    );
    assert_eq!(
        a_now.json["value"]["outcomes"][0]["state"], "applying",
        "{}",
        a_now.json
    );
    assert_eq!(own(&second, "main", "bitrate_bps"), 3072000, "{second}");
    let done_a = finished(&s, &owner, &plan_a);
    assert_eq!(done_a["value"]["state"], "complete", "{done_a}");
}

/// A plan waiting for its camera's lane, behind another plan on that camera, reads the camera's
/// configuration once it has the lane. Its address changed during the wait: it ends stale and writes nothing. The
/// server leaves the own-value save to clients here, so the first plan doesn't change the camera's version itself.
#[test]
fn a_plan_whose_camera_moved_while_it_waited_for_the_lane_ends_stale_with_nothing_written() {
    let cam = Fakecam::start(&[]);
    let (prefix, hold) = measure_hold(&cam, CAM);
    let scratch = tempfile::tempdir().unwrap();
    let waiting = scratch.path().join("lane-wait");
    let (s, owner) = configured_with(
        &cam,
        false,
        "fixture-secret",
        &[
            ("SW_TEST_PLAN_MEASURE_HOLD", prefix.to_str().unwrap()),
            ("SW_TEST_PLAN_NO_OWN_SAVE", "1"),
            ("SW_TEST_PLAN_LANE_WAIT", waiting.to_str().unwrap()),
        ],
    );
    let first = preview_on(&s, &owner, CAM, bitrate(2_048_000));
    std::fs::write(&hold, []).unwrap();
    assert_eq!(apply(&s, &owner, &first, &fresh()).status, 202);
    held(&hold);
    assert_eq!(requests(&cam, "write"), 1);
    // The second plan reads the camera as the first one left it, and waits for the lane.
    let second = preview_on(&s, &owner, CAM, bitrate(2_048_000));
    assert_eq!(apply(&s, &owner, &second, &fresh()).status, 202);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !waiting.exists() {
        assert!(
            Instant::now() < deadline,
            "the second plan never waited for the lane"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    edit_camera(&s, &owner, |v| {
        let sub = v["endpoints"]["sub"]
            .as_str()
            .unwrap()
            .replace("subtype=1", "subtype=1&channel=1");
        v["endpoints"]["sub"] = json!(sub);
    });
    std::fs::remove_file(&hold).unwrap();
    assert_eq!(finished(&s, &owner, &first)["value"]["state"], "complete");
    let done = finished(&s, &owner, &second);
    let outcome = &done["value"]["outcomes"][0];
    assert_eq!(outcome["state"], "stale", "{done}");
    assert!(
        warnings(outcome).contains(&"camera_settings_changed".into()),
        "{done}"
    );
    assert_eq!(requests(&cam, "write"), 1);
}
