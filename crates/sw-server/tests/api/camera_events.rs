//! End-to-end tests for camera-reported ONVIF events, health states,
//! single-attempt login safety, anonymous-only mode, strict probe sanitization, bounded topic
//! trees, single-task lifecycle, per-camera retry triggers, analysis restart isolation, malformed
//! & late hint rules, and recording isolation when the event service hangs.
use super::Service;
use super::analysis::{analysed, analysis_state, coverage, get, now_us, put_versioned, wait};
use super::api::command;
use super::setup::Fakecam;
use serde_json::{Value, json};
use std::time::Duration;

fn create_credential(s: &Service, owner: &str, name: &str) -> String {
    let id = uuid::Uuid::new_v4().hyphenated().to_string();
    let r = s.request(
        "PUT",
        &format!("/v0/credentials/{id}"),
        &[("Authorization", owner), ("If-None-Match", "*")],
        Some(&json!({
            "name": name,
            "username": "fixture",
            "password": "fixture-secret"
        })),
    );
    assert_eq!(r.status, 201, "create credential: {}", r.json);
    id
}

fn update_credential(s: &Service, owner: &str, cred_id: &str, username: &str, new_password: &str) {
    let cur = s.request(
        "GET",
        &format!("/v0/credentials/{cred_id}"),
        &[("Authorization", owner)],
        None,
    );
    assert_eq!(cur.status, 200, "get credential: {}", cur.json);
    let etag = format!("\"{}\"", cur.json["version"]);
    let name = cur.json["value"]["name"].as_str().unwrap().to_owned();
    let r = s.request(
        "PUT",
        &format!("/v0/credentials/{cred_id}"),
        &[("Authorization", owner), ("If-Match", &etag)],
        Some(&json!({
            "name": name,
            "username": username,
            "password": new_password
        })),
    );
    assert_eq!(r.status, 200, "update credential: {}", r.json);
}

fn create_camera_opt_cred(
    s: &Service,
    owner: &str,
    name: &str,
    cam: &Fakecam,
    cred_id: Option<&str>,
    camera_events: &str,
    main_settings: Value,
) -> (String, String) {
    let id = uuid::Uuid::new_v4().hyphenated().to_string();
    let mut body = json!({
        "name": name,
        "enabled": true,
        "camera_events": camera_events,
        "management": {
            "url": format!("http://127.0.0.1:{}/onvif/device_service", cam.http),
            "driver": "onvif"
        },
        "endpoints": {
            "main": format!("rtsp://127.0.0.1:{}/main", cam.rtsp),
            "sub": format!("rtsp://127.0.0.1:{}/sub", cam.rtsp)
        },
        "settings": {
            "main": main_settings,
            "sub": []
        }
    });
    if let Some(cid) = cred_id {
        body["credential_id"] = json!(cid);
    }
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{id}"),
        &[("Authorization", owner), ("If-None-Match", "*")],
        Some(&body),
    );
    assert_eq!(r.status, 201, "create camera: {}", r.json);
    let etag = format!("\"{}\"", r.json["version"]);
    (id, etag)
}

fn create_camera(
    s: &Service,
    owner: &str,
    name: &str,
    cam: &Fakecam,
    cred_id: &str,
    camera_events: &str,
    main_settings: Value,
) -> (String, String) {
    create_camera_opt_cred(
        s,
        owner,
        name,
        cam,
        Some(cred_id),
        camera_events,
        main_settings,
    )
}

fn set_camera_events(s: &Service, owner: &str, cam_id: &str, mode: &str) {
    let cur = s.request(
        "GET",
        &format!("/v0/cameras/{cam_id}"),
        &[("Authorization", owner)],
        None,
    );
    assert_eq!(cur.status, 200, "{}", cur.json);
    let etag = format!("\"{}\"", cur.json["version"]);
    let mut body = cur.json["value"].clone();
    body["camera_events"] = json!(mode);
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{cam_id}"),
        &[("Authorization", owner), ("If-Match", &etag)],
        Some(&body),
    );
    assert_eq!(r.status, 200, "set camera_events={mode}: {}", r.json);
    assert_eq!(r.json["value"]["camera_events"], json!(mode));
}

fn set_camera_management_url(s: &Service, owner: &str, cam_id: &str, new_cam: &Fakecam) {
    let cur = s.request(
        "GET",
        &format!("/v0/cameras/{cam_id}"),
        &[("Authorization", owner)],
        None,
    );
    assert_eq!(cur.status, 200, "{}", cur.json);
    let etag = format!("\"{}\"", cur.json["version"]);
    let mut body = cur.json["value"].clone();
    body["management"]["url"] = json!(format!(
        "http://127.0.0.1:{}/onvif/device_service",
        new_cam.http
    ));
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{cam_id}"),
        &[("Authorization", owner), ("If-Match", &etag)],
        Some(&body),
    );
    assert_eq!(r.status, 200, "replace management url: {}", r.json);
}

fn camera_events_health(s: &Service, owner: &str, cam_id: &str) -> Option<Value> {
    let r = s.request("GET", "/v0/status", &[("Authorization", owner)], None);
    if r.status != 200 {
        return None;
    }
    r.json["cameras"]
        .as_array()?
        .iter()
        .find(|c| c["id"] == cam_id)
        .and_then(|c| c["value"]["camera_events"].clone().into())
        .filter(|v: &Value| !v.is_null())
}

fn audit_lines(cam: &Fakecam) -> Vec<String> {
    std::fs::read_to_string(cam.events())
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn count_credentialed_event_calls(cam: &Fakecam) -> usize {
    audit_lines(cam)
        .iter()
        .filter(|l| {
            (l.starts_with("GetServiceCapabilities-")
                || l.starts_with("GetEventProperties-")
                || l.starts_with("CreatePullPointSubscription-")
                || l.starts_with("PullMessages-"))
                && (l.ends_with("-digest") || l.ends_with("-basic") || l.ends_with("-token"))
        })
        .count()
}

#[test]
fn camera_events_off_sends_zero_event_requests_to_fakecam() {
    let cam = Fakecam::start(&[]);
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let cred = create_credential(&s, &owner, "Front login");
    let (cam_id, _) = create_camera(&s, &owner, "Front", &cam, &cred, "off", json!([]));

    wait(15, "status reports camera_events off", || {
        camera_events_health(&s, &owner, &cam_id).filter(|h| h["state"] == "off")
    });
    std::thread::sleep(Duration::from_secs(2));
    let lines = audit_lines(&cam);
    assert!(
        !lines.iter().any(|l| {
            l.contains("Event")
                || l.contains("Pull")
                || l.contains("Unsubscribe")
                || l.contains("Renew")
        }),
        "off mode must not send any event requests, got: {lines:?}"
    );
}

#[test]
fn camera_events_incidents_lifecycle_clock_offset_and_unsubscribe() {
    let events_json = serde_json::to_string(&json!([
        {
            "at_ms": 200,
            "topic": "tns1:RuleEngine/MyRuleDetector/PeopleDetect",
            "operation": "Changed",
            "data": [{ "name": "State", "value": "true" }]
        },
        {
            "at_ms": 400,
            "topic": "tns1:Vendor/UnknownNoise",
            "operation": "Changed",
            "data": [{ "name": "State", "value": "true" }]
        },
        {
            "at_ms": 1200,
            "topic": "tns1:RuleEngine/MyRuleDetector/PeopleDetect",
            "operation": "Changed",
            "data": [{ "name": "State", "value": "false" }]
        }
    ]))
    .unwrap();
    let cam = Fakecam::start(&[
        "--clock-offset",
        "90",
        "--events-json",
        &events_json,
        "--events-termination-s",
        "6",
    ]);
    let mut s = Service::with_env(&[("SW_TEST_HEALTH_REPUBLISH_MS", "500")]);
    let (_, owner) = s.owner();
    let cred = create_credential(&s, &owner, "Front login");
    let (cam_id, _) = create_camera(&s, &owner, "Front", &cam, &cred, "incidents", json!([]));

    wait(20, "camera_events health ok", || {
        camera_events_health(&s, &owner, &cam_id).filter(|h| h["state"] == "ok")
    });

    // Wait for the person camera incident to appear in GET /v0/incidents?kinds=camera.
    let inc = wait(20, "camera incident stored", || {
        let r = s.request(
            "GET",
            "/v0/incidents?kinds=camera",
            &[("Authorization", &owner)],
            None,
        );
        if r.status != 200 {
            return None;
        }
        r.json["items"]
            .as_array()?
            .iter()
            .find(|i| i["camera_id"] == cam_id)
            .cloned()
    });
    assert_eq!(inc["kind"], "camera");
    assert_eq!(inc["camera_kind"], "person");
    assert_eq!(inc["topic"], "tns1:RuleEngine/MyRuleDetector/PeopleDetect");

    // Clock-offset check: Fakecam's UtcTime is +90s ahead of wall clock; corrected start_us
    // must be close to server wall clock (within 20 s), NOT +90 s in the future.
    let server_now = now_us();
    let start_us = inc["start_us"].as_i64().unwrap();
    assert!(
        (server_now - start_us).abs() < 20_000_000,
        "expected clock-offset corrected time near {server_now}, got {start_us} (diff={}s)",
        (start_us - server_now) / 1_000_000
    );

    // Default GET /v0/incidents must exclude camera incidents, and unmapped topic must not create one.
    let default_page = s.request("GET", "/v0/incidents", &[("Authorization", &owner)], None);
    assert_eq!(default_page.status, 200);
    assert!(
        !default_page.json["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["kind"] == "camera"),
        "default incidents must exclude camera kind: {}",
        default_page.json
    );
    let all_cam = s.request(
        "GET",
        "/v0/incidents?kinds=camera",
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(
        all_cam.json["items"].as_array().unwrap().len(),
        1,
        "unmapped topic must not create an incident: {}",
        all_cam.json
    );
    // With `incidents` (not `hint`), zero cadence hints are sent.
    let diag = command(s.dir.path())
        .args(["status", "--diagnostic"])
        .output()
        .unwrap();
    let diag_json: Value = serde_json::from_slice(&diag.stdout).unwrap();
    assert_eq!(
        diag_json["camera_events"][&cam_id]["hints"]
            .as_u64()
            .unwrap_or(0),
        0,
        "incidents mode must not deliver cadence hints: {diag_json}"
    );

    // Turning camera_events off lets the short pull return, sends Unsubscribe, and closes the open incident.
    set_camera_events(&s, &owner, &cam_id, "off");
    wait(15, "Unsubscribe on setting off", || {
        (audit_lines(&cam)
            .iter()
            .any(|l| l.starts_with("Unsubscribe"))
            && camera_events_health(&s, &owner, &cam_id).is_some_and(|h| h["state"] == "off"))
        .then_some(())
    });
    let closed_on_off = s.request(
        "GET",
        "/v0/incidents?kinds=camera",
        &[("Authorization", &owner)],
        None,
    );
    assert!(
        !closed_on_off.json["items"][0]["end_us"].is_null(),
        "setting off must close open camera incident at once: {}",
        closed_on_off.json
    );

    // Turning back on then stopping the server cancels the in-flight pull and sends Unsubscribe.
    let unsub_before_stop = audit_lines(&cam)
        .iter()
        .filter(|l| l.starts_with("Unsubscribe"))
        .count();
    set_camera_events(&s, &owner, &cam_id, "incidents");
    wait(15, "camera_events ok again", || {
        camera_events_health(&s, &owner, &cam_id).filter(|h| h["state"] == "ok")
    });
    s.stop();
    let unsub_after_stop = audit_lines(&cam)
        .iter()
        .filter(|l| l.starts_with("Unsubscribe"))
        .count();
    assert!(
        unsub_after_stop > unsub_before_stop,
        "server shutdown must send Unsubscribe"
    );
}

#[test]
fn camera_events_auth_failure_no_login_and_unclear_401_stop_without_blind_retry() {
    let refuse_cam = Fakecam::start(&["--events-auth-refuse"]);
    let no_chal_cam = Fakecam::start(&["--events-401-no-challenge"]);
    let changed_chal_cam = Fakecam::start(&["--events-401-changed-challenge"]);
    let no_login_cam = Fakecam::start(&[]);
    let mut s = Service::with_env(&[("SW_TEST_HEALTH_REPUBLISH_MS", "500")]);
    let (_, owner) = s.owner();
    let cred = create_credential(&s, &owner, "Shared login");

    let (refuse_id, _) = create_camera(
        &s,
        &owner,
        "RefuseCam",
        &refuse_cam,
        &cred,
        "incidents",
        json!([]),
    );
    let (no_chal_id, _) = create_camera(
        &s,
        &owner,
        "NoChalCam",
        &no_chal_cam,
        &cred,
        "incidents",
        json!([]),
    );
    let (changed_id, _) = create_camera(
        &s,
        &owner,
        "ChangedChalCam",
        &changed_chal_cam,
        &cred,
        "incidents",
        json!([]),
    );
    let (no_login_id, _) = create_camera_opt_cred(
        &s,
        &owner,
        "NoLoginCam",
        &no_login_cam,
        None,
        "incidents",
        json!([]),
    );

    wait(20, "all four stopped statuses", || {
        let a = camera_events_health(&s, &owner, &refuse_id)?;
        let b = camera_events_health(&s, &owner, &no_chal_id)?;
        let c = camera_events_health(&s, &owner, &changed_id)?;
        let d = camera_events_health(&s, &owner, &no_login_id)?;
        (a["state"] == "auth_failed"
            && a["error"] == "Camera events stopped: login refused"
            && b["state"] == "retrying"
            && b["error"] == "Camera events stopped: ambiguous login reply"
            && c["state"] == "retrying"
            && c["error"] == "Camera events stopped: ambiguous login reply"
            && d["state"] == "auth_failed"
            && d["error"] == "Camera events stopped: login needed")
            .then_some(())
    });

    std::thread::sleep(Duration::from_millis(2000));
    assert_eq!(count_credentialed_event_calls(&refuse_cam), 1);
    assert_eq!(count_credentialed_event_calls(&no_chal_cam), 1);
    assert_eq!(count_credentialed_event_calls(&changed_chal_cam), 1);
    let no_login_audit = audit_lines(&no_login_cam);
    assert!(
        !no_login_audit
            .iter()
            .any(|l| l.ends_with("-digest") || l.ends_with("-basic") || l.ends_with("-token")),
        "camera with no saved login must send zero credentialed requests: {no_login_audit:?}"
    );
}

#[test]
fn camera_events_observe_mode_counts_without_incidents_and_filters_sensitive_and_numeric_secrets() {
    // The probe is the worker's `observe` mode. Fakecam sends dotted IP,
    // decimal IP (Cam2130706433 and 2130706433 inside a declared mapped item!), hex IP (7f000001),
    // username ("fixture"), a numeric password ("847291" — also sent inside a declared mapped item!),
    // a numeric token ("492018" inside a declared mapped item!), a short alphanumeric token
    // ("SubRef7x"), subscription reference ("sub-1"), markup, and two unknown topics (one sharing
    // a prefix with a mapped topic). Check server stdout/stderr, `/local/status` diagnostics,
    // stored SQLite incident, API response, and control_journal.
    let short_token = "SubRef7x";
    let numeric_pass = "847291";
    let numeric_token = "492018";
    let events_json = serde_json::to_string(&json!([
        {
            "at_ms": 120,
            "topic": "tns1:RuleEngine/MyRuleDetector/PeopleDetect",
            "operation": "Changed",
            "data": [
                { "name": "State", "value": numeric_pass },
                { "name": "127.0.0.1", "value": "true" },
                { "name": "Cam2130706433", "value": "2130706433" },
                { "name": "7f000001", "value": "7f000001" },
                { "name": "fixture", "value": numeric_token },
                { "name": short_token, "value": "sub-1" },
                { "name": "RawMarkup", "value": "<script>alert(1)</script>" }
            ]
        },
        {
            "at_ms": 160,
            "topic": "tns1:RuleEngine/CellMotionDetector/Motion",
            "operation": "Changed",
            "data": [
                { "name": "IsMotion", "value": "2130706433" }
            ]
        },
        {
            "at_ms": 170,
            "topic": "tns1:RuleEngine/CellMotionDetector/Motion",
            "operation": "Changed",
            "data": [
                { "name": "IsMotion", "value": numeric_token }
            ]
        },
        {
            "at_ms": 180,
            "topic": "tns1:RuleEngine/MyRuleDetector/PeopleDetect",
            "operation": "Changed",
            "data": [{ "name": "State", "value": "true" }]
        },
        {
            "at_ms": 220,
            "topic": "127.0.0.1",
            "operation": "Changed",
            "data": [{ "name": "State", "value": "true" }]
        },
        {
            "at_ms": 260,
            "topic": "tns1:RuleEngine/Cam2130706433/Motion",
            "operation": "Changed",
            "data": [{ "name": "State", "value": "true" }]
        },
        {
            "at_ms": 300,
            "topic": "tns1:RuleEngine/7f000001/Motion",
            "operation": "Changed",
            "data": [{ "name": "State", "value": "true" }]
        },
        {
            "at_ms": 340,
            "topic": "tns1:RuleEngine/fixture/847291",
            "operation": "Changed",
            "data": [{ "name": "State", "value": numeric_pass }]
        },
        {
            "at_ms": 380,
            "topic": format!("tns1:RuleEngine/{short_token}/sub-1"),
            "operation": "Changed",
            "data": [{ "name": "State", "value": "http://127.0.0.1/onvif/pullpoint/sub-1" }]
        },
        {
            "at_ms": 420,
            "topic": "tns1:RuleEngine/MyRuleDetector/PeopleDetect/Extra",
            "operation": "Changed",
            "data": [{ "name": "State", "value": "true" }]
        },
        {
            "at_ms": 460,
            "topic": "tns1:RuleEngine/MyRuleDetector/PeopleDetect/Extra",
            "operation": "Changed",
            "data": [{ "name": "State", "value": "false" }]
        },
        {
            "at_ms": 500,
            "topic": "tns1:RuleEngine/UnknownSensor/Alarm",
            "operation": "Changed",
            "data": [{ "name": "State", "value": "true" }]
        },
        {
            "at_ms": 540,
            "topic": "<script>bad</script>",
            "operation": "Changed",
            "data": [{ "name": "State", "value": "true" }]
        }
    ]))
    .unwrap();
    let advertised_topics = format!(
        "tns1:RuleEngine/MyRuleDetector/PeopleDetect,tns1:RuleEngine/CellMotionDetector/Motion,tns1:RuleEngine/Cam2130706433/Motion,tns1:RuleEngine/fixture/P{numeric_pass},tns1:RuleEngine/{short_token}/Motion,tns1:RuleEngine/MyRuleDetector/PeopleDetect/Extra,tns1:RuleEngine/UnknownSensor/Alarm"
    );
    let cam = Fakecam::start_with_login(
        &[
            "--events-json",
            &events_json,
            "--events-topics",
            &advertised_topics,
        ],
        "fixture",
        numeric_pass,
    );
    let mut s = Service::with_env(&[("SW_TEST_HEALTH_REPUBLISH_MS", "500")]);
    let (_, owner) = s.owner();
    let cred = {
        let id = uuid::Uuid::new_v4().hyphenated().to_string();
        let r = s.request(
            "PUT",
            &format!("/v0/credentials/{id}"),
            &[("Authorization", &owner), ("If-None-Match", "*")],
            Some(&json!({
                "name": "Front Door login",
                "username": "fixture",
                "password": numeric_pass
            })),
        );
        assert_eq!(r.status, 201, "create credential: {}", r.json);
        id
    };
    let (cam_id, _) = create_camera(&s, &owner, "Front Door", &cam, &cred, "observe", json!([]));

    // Wait until observe mode has received all topics including the count=2 unknown topic.
    wait(
        15,
        "observe mode records topic_set and received counts in diagnostics",
        || {
            let diag = command(s.dir.path())
                .args(["status", "--diagnostic"])
                .output()
                .ok()?;
            let v: Value = serde_json::from_slice(&diag.stdout).ok()?;
            let ce = &v["camera_events"][&cam_id];
            let unmapped = ce["unmapped_topics"].as_object()?;
            let topics = ce["topics"].as_object()?;
            let has_two = unmapped.values().any(|v| v.as_u64() == Some(2));
            let has_one = unmapped.values().any(|v| v.as_u64() == Some(1));
            let has_people = topics
                .get("tns1:RuleEngine/MyRuleDetector/PeopleDetect")
                .and_then(|t| t["count"].as_u64())
                .is_some_and(|c| c >= 2);
            let has_motion = topics
                .get("tns1:RuleEngine/CellMotionDetector/Motion")
                .and_then(|t| t["count"].as_u64())
                .is_some_and(|c| c >= 2);
            (ce["offers_events"] == json!(true)
                && ce["mode"] == json!("observe")
                && has_two
                && has_one
                && has_people
                && has_motion)
                .then_some(())
        },
    );

    let forbidden_list = [
        "127.0.0.1",
        "Cam2130706433",
        "2130706433",
        "7f000001",
        "fixture",
        numeric_pass,
        numeric_token,
        short_token,
        "sub-1",
        "http://",
        "pullpoint",
        "<script>",
        "alert(1)",
        "<tt:",
        "<wsnt:",
        "PeopleDetect/Extra",
        "UnknownSensor",
    ];

    // Check observe diagnostics: fixed on/off/other counts only, no incidents, no hints, no leaks.
    let obs_diag = command(s.dir.path())
        .args(["status", "--diagnostic"])
        .output()
        .unwrap();
    let obs_diag_str = String::from_utf8_lossy(&obs_diag.stdout);
    let obs_v: Value = serde_json::from_slice(&obs_diag.stdout).unwrap();
    let ce = &obs_v["camera_events"][&cam_id];
    assert_eq!(ce["offers_events"], json!(true));
    assert_eq!(ce["mode"], json!("observe"));
    assert_eq!(ce["hints"], json!(0), "observe mode must send no hints");
    assert_eq!(
        ce["topic_set"]["tns1:RuleEngine/MyRuleDetector/PeopleDetect"],
        json!("person")
    );
    assert_eq!(
        ce["topics"]["tns1:RuleEngine/CellMotionDetector/Motion"]["items"]["IsMotion"],
        json!({ "on": 0, "off": 0, "other": 2 }),
        "numeric secrets in IsMotion must classify only as `other`: {ce}"
    );
    assert_eq!(
        ce["topics"]["tns1:RuleEngine/MyRuleDetector/PeopleDetect"]["items"]["State"],
        json!({ "on": 1, "off": 0, "other": 1 }),
        "numeric password and true in State must classify only as on/off/other: {ce}"
    );
    for forbidden in forbidden_list {
        assert!(
            !obs_diag_str.contains(forbidden),
            "observe diagnostics leaked `{forbidden}`:\n{obs_diag_str}"
        );
    }

    // Observe mode MUST create zero incidents in the API and zero in SQLite.
    let obs_api = s.request(
        "GET",
        "/v0/incidents?kinds=camera",
        &[("Authorization", &owner)],
        None,
    );
    assert!(
        obs_api.json["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["camera_id"] != cam_id),
        "observe mode must create no incidents: {}",
        obs_api.json
    );

    // Switch camera_events from observe to incidents and verify incidents open cleanly with
    // canonical labels and zero leaks across stdout/stderr, diagnostics, SQLite, API, and journal.
    set_camera_events(&s, &owner, &cam_id, "incidents");
    // Re-trigger via a fresh camera pointing to a second Fakecam run (or off -> incidents) so the
    // scripted events replay cleanly under `incidents`.
    set_camera_events(&s, &owner, &cam_id, "off");
    wait(10, "camera_events off before incidents replay", || {
        camera_events_health(&s, &owner, &cam_id)
            .filter(|h| h["state"] == "off")
            .map(|_| ())
    });
    let cam2 = Fakecam::start_with_login(
        &[
            "--events-json",
            &events_json,
            "--events-topics",
            &advertised_topics,
        ],
        "fixture",
        numeric_pass,
    );
    set_camera_management_url(&s, &owner, &cam_id, &cam2);
    set_camera_events(&s, &owner, &cam_id, "incidents");
    wait(
        15,
        "incident opened and unmapped count=2 aliases recorded in diagnostics",
        || {
            let diag = command(s.dir.path())
                .args(["status", "--diagnostic"])
                .output()
                .ok()?;
            let v: Value = serde_json::from_slice(&diag.stdout).ok()?;
            let unmapped = v["camera_events"][&cam_id]["unmapped_topics"].as_object()?;
            let has_two = unmapped.values().any(|v| v.as_u64() == Some(2));
            let has_one = unmapped.values().any(|v| v.as_u64() == Some(1));
            let r = s.request(
                "GET",
                "/v0/incidents?kinds=camera",
                &[("Authorization", &owner)],
                None,
            );
            let has_inc = r.json["items"]
                .as_array()?
                .iter()
                .any(|i| i["camera_id"] == cam_id);
            (has_two && has_one && has_inc).then_some(())
        },
    );

    // 1. Server diagnostics + server log (stdout/stderr)
    let diag = command(s.dir.path())
        .args(["status", "--diagnostic"])
        .output()
        .unwrap();
    let diag_str = String::from_utf8_lossy(&diag.stdout);
    let diag_v: Value = serde_json::from_slice(&diag.stdout).unwrap();
    let unmapped = diag_v["camera_events"][&cam_id]["unmapped_topics"]
        .as_object()
        .unwrap();
    assert!(
        unmapped.keys().all(|k| k.starts_with("topic-")),
        "unmapped_topics must use opaque aliases only: {unmapped:?}"
    );
    assert!(
        unmapped.values().any(|v| v.as_u64() == Some(2))
            && unmapped.values().any(|v| v.as_u64() == Some(1)),
        "distinct unknown topics must keep separate counts in diagnostics: {unmapped:?}"
    );
    let server_log = s.log();
    for forbidden in forbidden_list {
        assert!(
            !diag_str.contains(forbidden),
            "diagnostics leaked `{forbidden}`:\n{diag_str}"
        );
        assert!(
            !server_log.contains(forbidden),
            "server stdout/stderr log leaked `{forbidden}`:\n{server_log}"
        );
    }

    // 2. API response (/v0/incidents?kinds=camera)
    let api_res = s.request(
        "GET",
        "/v0/incidents?kinds=camera",
        &[("Authorization", &owner)],
        None,
    );
    let api_str = api_res.json.to_string();
    let api_inc = api_res.json["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["camera_id"] == cam_id)
        .expect("camera incident in API");
    assert_eq!(
        api_inc["topic"].as_str(),
        Some("tns1:RuleEngine/MyRuleDetector/PeopleDetect")
    );
    for forbidden in forbidden_list {
        assert!(
            !api_str.contains(forbidden),
            "API incidents leaked `{forbidden}`:\n{api_str}"
        );
    }

    // 3. Stored SQLite incident in analysis.sqlite
    let analysis_db = s.dir.path().join("analysis.sqlite");
    let aconn = rusqlite::Connection::open(&analysis_db).unwrap();
    let stored_topics: Vec<String> = {
        let mut stmt = aconn
            .prepare("SELECT topic FROM incidents WHERE camera = ?1 AND kind = 'camera'")
            .unwrap();
        stmt.query_map([&cam_id], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    };
    assert_eq!(
        stored_topics,
        vec!["tns1:RuleEngine/MyRuleDetector/PeopleDetect".to_owned()]
    );

    // 4. Control journal (incident entries)
    let cconn = rusqlite::Connection::open(s.dir.path().join("config.db")).unwrap();
    let mut jstmt = cconn
        .prepare("SELECT changes FROM control_journal ORDER BY revision ASC")
        .unwrap();
    let mut incident_journal_rows = Vec::new();
    for row in jstmt.query_map([], |r| r.get::<_, String>(0)).unwrap() {
        let text = row.unwrap();
        if text.contains("\"kind\":\"incident\"") {
            incident_journal_rows.push(text);
        }
    }
    assert!(
        !incident_journal_rows.is_empty(),
        "expected camera incident entries in control_journal"
    );
    let journal_text = incident_journal_rows.join("\n");
    assert!(journal_text.contains("tns1:RuleEngine/MyRuleDetector/PeopleDetect"));
    for forbidden in forbidden_list {
        assert!(
            !journal_text.contains(forbidden),
            "control_journal incident entries leaked `{forbidden}`:\n{journal_text}"
        );
    }
}

#[test]
fn camera_events_deep_and_wide_topic_trees_fail_bounded_while_recording_continues() {
    let deep_cam = Fakecam::start(&["--events-deep-topics", "24"]);
    let wide_cam = Fakecam::start(&["--events-wide-topics", "600"]);
    let mut s = Service::with_env(&[("SW_TEST_HEALTH_REPUBLISH_MS", "500")]);
    let (_, owner) = s.owner();
    let cred = create_credential(&s, &owner, "Tree login");

    let loc_dir = tempfile::tempdir().unwrap();
    let loc_real = loc_dir.path().canonicalize().unwrap();
    let loc_id = uuid::Uuid::new_v4().hyphenated().to_string();
    let r = s.request(
        "PUT",
        &format!("/v0/storage/{loc_id}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({
            "name": "Footage",
            "directory": loc_real.to_str().unwrap(),
            "purpose": "footage",
            "reserve_bytes": 0
        })),
    );
    assert_eq!(r.status, 201, "create storage: {}", r.json);

    let (deep_id, _) = create_camera(
        &s,
        &owner,
        "DeepCam",
        &deep_cam,
        &cred,
        "incidents",
        json!([
            { "key": "mode", "value": "continuous" },
            { "key": "location_id", "value": loc_id }
        ]),
    );
    let (wide_id, _) = create_camera(
        &s,
        &owner,
        "WideCam",
        &wide_cam,
        &cred,
        "incidents",
        json!([]),
    );

    wait(
        20,
        "deep and wide topic trees report not_supported/topics too large",
        || {
            let a = camera_events_health(&s, &owner, &deep_id)?;
            let b = camera_events_health(&s, &owner, &wide_id)?;
            (a["state"] == "not_supported"
                && a["error"] == "Camera events stopped: topics too large"
                && b["state"] == "not_supported"
                && b["error"] == "Camera events stopped: topics too large")
                .then_some(())
        },
    );

    let start = now_us() - 5_000_000;
    wait(
        20,
        "recording continues uninterrupted on deep-topic camera",
        || {
            let runs = coverage(&s, &owner, &deep_id, start);
            let total: i64 = runs.iter().map(|(a, b)| b - a).sum();
            (runs.len() == 1 && total >= 2_000_000).then_some(())
        },
    );
}

#[test]
fn camera_events_refusal_closes_open_incident_and_fail_pull_or_replace_keeps_one_live_sub() {
    // 1. Start then refusal after pull 1 -> incident closes at once!
    let start_only = serde_json::to_string(&json!([
        {
            "at_ms": 50,
            "topic": "tns1:RuleEngine/CellMotionDetector/Motion",
            "operation": "Changed",
            "data": [{ "name": "IsMotion", "value": "true" }]
        }
    ]))
    .unwrap();
    let refuse_after = Fakecam::start(&[
        "--events-json",
        &start_only,
        "--events-refuse-after-pull",
        "1",
    ]);
    // 2. Camera accepting create but failing every pull -> backoff grows, sub-live <= 1.
    let fail_pull = Fakecam::start(&["--events-fail-pull"]);
    // 3. Replacement while pull is in flight -> sub-live <= 1.
    let replace_a = Fakecam::start(&["--events-termination-s", "6"]);
    let replace_b = Fakecam::start(&["--events-termination-s", "6"]);

    let mut s = Service::with_env(&[("SW_TEST_HEALTH_REPUBLISH_MS", "500")]);
    let (_, owner) = s.owner();
    let cred = create_credential(&s, &owner, "Lifecycle login");

    let (refuse_id, _) = create_camera(
        &s,
        &owner,
        "RefuseAfterStart",
        &refuse_after,
        &cred,
        "incidents",
        json!([]),
    );
    let (fail_id, _) = create_camera(
        &s,
        &owner,
        "FailPullCam",
        &fail_pull,
        &cred,
        "incidents",
        json!([]),
    );
    let (rep_id, _) = create_camera(
        &s,
        &owner,
        "ReplaceCam",
        &replace_a,
        &cred,
        "incidents",
        json!([]),
    );

    // Wait for refuse_after to hit auth_failed AND have its opened incident closed at once.
    wait(20, "refusal closes open incident immediately", || {
        let h = camera_events_health(&s, &owner, &refuse_id)?;
        if h["state"] != "auth_failed" {
            return None;
        }
        let r = s.request(
            "GET",
            "/v0/incidents?kinds=camera",
            &[("Authorization", &owner)],
            None,
        );
        let inc = r.json["items"]
            .as_array()?
            .iter()
            .find(|i| i["camera_id"] == refuse_id)?;
        (!inc["end_us"].is_null()).then_some(())
    });

    // Wait for replace_a to be active in a pull, then replace its management URL with replace_b!
    wait(20, "replace_a subscribed and pulling", || {
        (camera_events_health(&s, &owner, &rep_id).is_some_and(|h| h["state"] == "ok")
            && audit_lines(&replace_a)
                .iter()
                .any(|l| l.starts_with("CreatePullPointSubscription-")))
        .then_some(())
    });
    set_camera_management_url(&s, &owner, &rep_id, &replace_b);
    wait(
        15,
        "replace_a unsubscribed and rep_id stopped after URL edit",
        || {
            (audit_lines(&replace_a)
                .iter()
                .any(|l| l.starts_with("Unsubscribe-"))
                && camera_events_health(&s, &owner, &rep_id).is_some_and(|h| {
                    h["error"].as_str() == Some("Camera events stopped: settings changed")
                }))
            .then_some(())
        },
    );
    std::thread::sleep(Duration::from_millis(600));
    assert!(
        !audit_lines(&replace_b)
            .iter()
            .any(|l| l.starts_with("CreatePullPointSubscription-")),
        "active URL edit must not automatically Create on the new endpoint"
    );
    // Cycling off -> on retries once against replace_b.
    set_camera_events(&s, &owner, &rep_id, "off");
    wait(15, "rep_id off", || {
        camera_events_health(&s, &owner, &rep_id).filter(|h| h["state"] == "off")
    });
    set_camera_events(&s, &owner, &rep_id, "incidents");
    wait(15, "replace_b subscribed after off -> on", || {
        audit_lines(&replace_b)
            .iter()
            .any(|l| l.starts_with("CreatePullPointSubscription-"))
            .then_some(())
    });
    for cam in [&replace_a, &replace_b] {
        let lines = audit_lines(cam);
        assert!(
            !lines
                .iter()
                .any(|l| l.starts_with("sub-live=") && l != "sub-live=0" && l != "sub-live=1"),
            "replacement must keep at most one live subscription: {lines:?}"
        );
    }

    // Verify fail_pull stops with "Camera events stopped: ..." after 1 Create and never retries.
    wait(15, "fail_pull stops after failed pull", || {
        let h = camera_events_health(&s, &owner, &fail_id)?;
        let fails = audit_lines(&fail_pull)
            .iter()
            .filter(|l| *l == "PullMessages-fail")
            .count();
        let stopped = h["error"]
            .as_str()
            .is_some_and(|e| e.starts_with("Camera events stopped: "));
        (stopped && fails == 1).then_some(())
    });
    std::thread::sleep(Duration::from_secs(2));
    let fp_lines = audit_lines(&fail_pull);
    assert!(
        !fp_lines
            .iter()
            .any(|l| l.starts_with("sub-live=") && l != "sub-live=0" && l != "sub-live=1"),
        "fail_pull must never accumulate >1 live subscription: {fp_lines:?}"
    );
    let creates = fp_lines
        .iter()
        .filter(|l| *l == "CreatePullPointSubscription-digest")
        .count();
    assert_eq!(
        creates, 1,
        "fail_pull must make only one Create and not retry automatically: {fp_lines:?}"
    );
}

#[test]
fn camera_events_retry_triggers_only_wake_the_affected_camera() {
    let auth_cam = Fakecam::start(&["--events-auth-refuse", "--also-user", "fixture2"]);
    let no_ev_cam = Fakecam::start(&["--events-deep-topics", "24", "--also-user", "fixture2"]);
    let mut s = Service::with_env(&[("SW_TEST_HEALTH_REPUBLISH_MS", "500")]);
    let (_, owner) = s.owner();
    let cred_a = create_credential(&s, &owner, "Cred A");
    let cred_b = create_credential(&s, &owner, "Cred B");

    let (auth_id, _) = create_camera(
        &s,
        &owner,
        "AuthCam",
        &auth_cam,
        &cred_a,
        "incidents",
        json!([]),
    );
    let (no_ev_id, _) = create_camera(
        &s,
        &owner,
        "NoEvCam",
        &no_ev_cam,
        &cred_b,
        "incidents",
        json!([]),
    );

    wait(20, "auth_failed and not_supported", || {
        (camera_events_health(&s, &owner, &auth_id).is_some_and(|h| h["state"] == "auth_failed")
            && camera_events_health(&s, &owner, &no_ev_id)
                .is_some_and(|h| h["state"] == "not_supported"))
        .then_some(())
    });

    let auth_calls_1 = count_credentialed_event_calls(&auth_cam);
    assert_eq!(auth_calls_1, 1);

    // 1. Editing Cred B leaves BOTH AuthCam and NoEvCam stopped (no automatic retry).
    let no_ev_ev_1 = audit_lines(&no_ev_cam)
        .iter()
        .filter(|l| l.starts_with("GetEventProperties-"))
        .count();
    update_credential(&s, &owner, &cred_b, "fixture2", "fixture-secret");
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(
        audit_lines(&no_ev_cam)
            .iter()
            .filter(|l| l.starts_with("GetEventProperties-"))
            .count(),
        no_ev_ev_1,
        "stopped camera must not auto-retry on credential edit"
    );
    assert_eq!(
        count_credentialed_event_calls(&auth_cam),
        auth_calls_1,
        "editing another camera's credential must leave auth_failed camera stopped"
    );

    // 2. Switching incidents -> hint leaves BOTH stopped.
    set_camera_events(&s, &owner, &auth_id, "hint");
    set_camera_events(&s, &owner, &no_ev_id, "hint");
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(
        audit_lines(&no_ev_cam)
            .iter()
            .filter(|l| l.starts_with("GetEventProperties-"))
            .count(),
        no_ev_ev_1,
        "switching incidents -> hint must leave stopped camera stopped"
    );
    assert_eq!(
        count_credentialed_event_calls(&auth_cam),
        auth_calls_1,
        "switching incidents -> hint must leave auth_failed camera stopped"
    );

    // 3. Turning AuthCam off -> on does NOT clear a counted refusal in the shared gate.
    set_camera_events(&s, &owner, &auth_id, "off");
    wait(15, "AuthCam off", || {
        camera_events_health(&s, &owner, &auth_id).filter(|h| h["state"] == "off")
    });
    set_camera_events(&s, &owner, &auth_id, "incidents");
    wait(
        15,
        "AuthCam returns to auth_failed without retrying",
        || camera_events_health(&s, &owner, &auth_id).filter(|h| h["state"] == "auth_failed"),
    );
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(
        count_credentialed_event_calls(&auth_cam),
        auth_calls_1,
        "off -> on must not clear a counted refusal in the shared gate"
    );

    // 4. Clearing the shared gate via Retry DOES start a new session (exactly 1 new attempt).
    let retry_out = command(s.dir.path())
        .args(["camera", "retry", &auth_id])
        .output()
        .unwrap();
    assert!(
        retry_out.status.success(),
        "camera retry failed: {}",
        String::from_utf8_lossy(&retry_out.stderr)
    );
    wait(15, "AuthCam retries after camera retry", || {
        (count_credentialed_event_calls(&auth_cam) == auth_calls_1 + 1
            && camera_events_health(&s, &owner, &auth_id)
                .is_some_and(|h| h["state"] == "auth_failed"))
        .then_some(())
    });

    // 5. Renaming Cred A or editing Cred A while stopped sends nothing until toggled off -> on.
    let cur = s.request(
        "GET",
        &format!("/v0/credentials/{cred_a}"),
        &[("Authorization", &owner)],
        None,
    );
    let etag = format!("\"{}\"", cur.json["version"]);
    let rename = s.request(
        "PUT",
        &format!("/v0/credentials/{cred_a}"),
        &[("Authorization", &owner), ("If-Match", &etag)],
        Some(&json!({
            "name": "Cred A Renamed",
            "username": "fixture"
        })),
    );
    assert_eq!(rename.status, 200, "rename credential: {}", rename.json);
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(
        count_credentialed_event_calls(&auth_cam),
        auth_calls_1 + 1,
        "renaming a saved login must keep the stopped camera stopped"
    );
    update_credential(&s, &owner, &cred_a, "fixture2", "fixture-secret");
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(
        count_credentialed_event_calls(&auth_cam),
        auth_calls_1 + 1,
        "editing a saved login on a stopped camera waits for off -> on"
    );
    set_camera_events(&s, &owner, &auth_id, "off");
    wait(15, "AuthCam off before retry", || {
        camera_events_health(&s, &owner, &auth_id).filter(|h| h["state"] == "off")
    });
    set_camera_events(&s, &owner, &auth_id, "incidents");
    wait(
        15,
        "AuthCam retries once after off -> on with new password",
        || {
            (count_credentialed_event_calls(&auth_cam) == auth_calls_1 + 2
                && camera_events_health(&s, &owner, &auth_id)
                    .is_some_and(|h| h["state"] == "auth_failed"))
            .then_some(())
        },
    );
}

#[test]
fn camera_events_open_incident_survives_analysis_restart_without_republishing_removed_id() {
    let start_only = serde_json::to_string(&json!([
        {
            "at_ms": 200,
            "topic": "tns1:RuleEngine/MyRuleDetector/PeopleDetect",
            "operation": "Changed",
            "data": [{ "name": "State", "value": "true" }]
        }
    ]))
    .unwrap();
    let cam = Fakecam::start(&["--events-json", &start_only, "--events-termination-s", "6"]);
    let (s, owner) = analysed();
    let cred = create_credential(&s, &owner, "AnalysisRestart login");
    let (cam_id, _) = create_camera(
        &s,
        &owner,
        "RestartCam",
        &cam,
        &cred,
        "incidents",
        json!([]),
    );

    wait(40, "analysis running on fake@1", || {
        (analysis_state(&s, &owner, &cam_id).as_deref() == Some("running")).then_some(())
    });

    // Wait for the camera incident to open (end_us == null).
    let inc_id = wait(20, "open camera incident", || {
        let r = s.request(
            "GET",
            "/v0/incidents?kinds=camera",
            &[("Authorization", &owner)],
            None,
        );
        let inc = r.json["items"]
            .as_array()?
            .iter()
            .find(|i| i["camera_id"] == cam_id && i["end_us"].is_null())?;
        inc["id"].as_str().map(str::to_owned)
    });

    // Stop and restart analysis by switching detector model from fake@1 -> fake@2.
    let mut settings = get(&s, &owner, "/v0/analysis")["value"].clone();
    settings.as_object_mut().unwrap().remove("models");
    settings["detector"]["model"] = json!("fake@2");
    put_versioned(&s, &owner, "/v0/analysis", &settings);

    wait(40, "analysis restarted on fake@2", || {
        let r = s.request("GET", "/v0/status", &[("Authorization", &owner)], None);
        let cam_entry = r.json["cameras"]
            .as_array()?
            .iter()
            .find(|c| c["id"] == cam_id)?;
        let analysis = &cam_entry["value"]["analysis"];
        (analysis["state"] == "running" && analysis["model"] == "fake@2").then_some(())
    });

    // The open camera incident MUST still be open!
    let after_restart = s.request(
        "GET",
        "/v0/incidents?kinds=camera",
        &[("Authorization", &owner)],
        None,
    );
    let still_open = after_restart.json["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == inc_id)
        .expect("camera incident still present");
    assert!(
        still_open["end_us"].is_null(),
        "open camera incident must survive analysis restart: {still_open}"
    );

    // Close it cleanly via setting off, then inspect control_journal: the ID must never be
    // re-published after its remove op!
    set_camera_events(&s, &owner, &cam_id, "off");
    wait(15, "camera incident closed on setting off", || {
        let r = s.request(
            "GET",
            "/v0/incidents?kinds=camera",
            &[("Authorization", &owner)],
            None,
        );
        let inc = r.json["items"]
            .as_array()?
            .iter()
            .find(|i| i["id"] == inc_id)?;
        (!inc["end_us"].is_null()).then_some(())
    });

    let conn = rusqlite::Connection::open(s.dir.path().join("config.db")).unwrap();
    let mut stmt = conn
        .prepare("SELECT changes FROM control_journal ORDER BY revision ASC")
        .unwrap();
    let mut removed_seen = false;
    let mut remove_count = 0usize;
    for row in stmt.query_map([], |r| r.get::<_, String>(0)).unwrap() {
        let changes: Vec<Value> = serde_json::from_str(&row.unwrap()).unwrap();
        for ch in changes {
            let is_upsert_for_id = ch["op"] == "upsert"
                && ch["entry"]["resource"]["kind"] == "incident"
                && ch["entry"]["id"] == inc_id;
            let is_remove_for_id =
                ch["op"] == "remove" && ch["kind"] == "incident" && ch["id"] == inc_id;
            assert!(
                !(removed_seen && is_upsert_for_id),
                "mirror journal must never re-publish a removed camera incident id"
            );
            if is_remove_for_id {
                removed_seen = true;
                remove_count += 1;
            }
        }
    }
    assert_eq!(remove_count, 1, "expected exactly one remove for {inc_id}");
}

#[test]
fn recording_keeps_every_frame_while_event_service_hangs() {
    let cam = Fakecam::start(&["--events-hang"]);
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let cred = create_credential(&s, &owner, "Hanging Cam login");

    // Create a continuous-recording footage location and camera with hanging event service.
    let loc_dir = tempfile::tempdir().unwrap();
    let loc_real = loc_dir.path().canonicalize().unwrap();
    let loc_id = uuid::Uuid::new_v4().hyphenated().to_string();
    let r = s.request(
        "PUT",
        &format!("/v0/storage/{loc_id}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({
            "name": "Footage",
            "directory": loc_real.to_str().unwrap(),
            "purpose": "footage",
            "reserve_bytes": 0
        })),
    );
    assert_eq!(r.status, 201, "create storage: {}", r.json);

    let (cam_id, _) = create_camera(
        &s,
        &owner,
        "HangCam",
        &cam,
        &cred,
        "incidents",
        json!([
            { "key": "mode", "value": "continuous" },
            { "key": "location_id", "value": loc_id }
        ]),
    );

    // Wait until continuous recording has captured at least 2.5 seconds of unbroken footage
    // while the event service hangs completely.
    let start = now_us() - 5_000_000;
    wait(25, "continuous footage recorded while events hang", || {
        let runs = coverage(&s, &owner, &cam_id, start);
        let total: i64 = runs.iter().map(|(a, b)| b - a).sum();
        (runs.len() == 1 && total >= 2_500_000).then_some(())
    });
}

#[test]
fn camera_events_hint_reaches_cadence_without_starting_recording() {
    let events_json = serde_json::to_string(&json!([
        {
            "at_ms": 400,
            "topic": "tns1:RuleEngine/MyRuleDetector/PeopleDetect",
            "operation": "Changed",
            "data": [{ "name": "State", "value": "true" }]
        },
        {
            "at_ms": 1200,
            "topic": "tns1:RuleEngine/MyRuleDetector/PeopleDetect",
            "operation": "Changed",
            "data": [{ "name": "State", "value": "false" }]
        }
    ]))
    .unwrap();
    let cam = Fakecam::start(&["--events-json", &events_json]);
    let (s, owner) = analysed();
    let cred = create_credential(&s, &owner, "Hint login");

    // Pick the footage location created by `analysed()`.
    let locs = s.request("GET", "/v0/storage", &[("Authorization", &owner)], None);
    let loc_id = locs.json["items"][0]["id"].as_str().unwrap().to_owned();

    // Camera records only on incidents (`mode = incidents`) and has `camera_events = hint`.
    let (cam_id, _) = create_camera(
        &s,
        &owner,
        "HintCam",
        &cam,
        &cred,
        "hint",
        json!([
            { "key": "mode", "value": "incidents" },
            { "key": "location_id", "value": loc_id }
        ]),
    );
    wait(40, "analysis running", || {
        (analysis_state(&s, &owner, &cam_id).as_deref() == Some("running")).then_some(())
    });

    let started = now_us();
    wait(20, "camera incident and hint delivered", || {
        let diag = command(s.dir.path())
            .args(["status", "--diagnostic"])
            .output()
            .ok()?;
        let v: Value = serde_json::from_slice(&diag.stdout).ok()?;
        let hints = v["camera_events"][&cam_id]["hints"].as_u64().unwrap_or(0);
        let r = s.request(
            "GET",
            "/v0/incidents?kinds=camera",
            &[("Authorization", &owner)],
            None,
        );
        let has_inc = r.json["items"]
            .as_array()
            .is_some_and(|items| items.iter().any(|i| i["camera_id"] == cam_id));
        (hints == 1 && has_inc).then_some(())
    });

    // Camera event hint must NOT start a recording by itself, and the End event did not add a 2nd hint.
    std::thread::sleep(Duration::from_secs(2));
    let diag = command(s.dir.path())
        .args(["status", "--diagnostic"])
        .output()
        .unwrap();
    let diag_v: Value = serde_json::from_slice(&diag.stdout).unwrap();
    assert_eq!(
        diag_v["camera_events"][&cam_id]["hints"].as_u64(),
        Some(1),
        "only Start (not End) should deliver a hint: {diag_v}"
    );
    assert_eq!(
        coverage(&s, &owner, &cam_id, started),
        vec![],
        "camera_events hint must never start recording by itself"
    );
}

#[test]
fn camera_events_malformed_end_and_late_hints_are_counted_and_not_applied() {
    // Send:
    // 1. Malformed property topic (missing IsMotion) -> malformed_events += 1, no incident, no hint.
    // 2. Mapped End only -> no hint (ends never hint).
    // 3. Skewed Start event (utc_time 1 hour behind) -> liveness and hints run on
    //    receive time, so the hint IS applied for 1 second from receipt!
    let hour_ago = (time::OffsetDateTime::now_utc() - time::Duration::hours(1))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let events_json = serde_json::to_string(&json!([
        {
            "at_ms": 100,
            "topic": "tns1:RuleEngine/CellMotionDetector/Motion",
            "operation": "Changed",
            "data": [{ "name": "OtherField", "value": "true" }]
        },
        {
            "at_ms": 200,
            "topic": "tns1:RuleEngine/MyRuleDetector/PeopleDetect",
            "operation": "Changed",
            "data": [{ "name": "State", "value": "false" }]
        },
        {
            "at_ms": 300,
            "topic": "tns1:RuleEngine/MyRuleDetector/PeopleDetect",
            "utc_time": hour_ago,
            "operation": "Changed",
            "data": [{ "name": "State", "value": "true" }]
        }
    ]))
    .unwrap();
    let cam = Fakecam::start(&["--events-json", &events_json]);
    let (s, owner) = analysed();
    let cred = create_credential(&s, &owner, "HintEdge login");
    let (cam_id, _) = create_camera(&s, &owner, "HintEdgeCam", &cam, &cred, "hint", json!([]));

    wait(40, "analysis running", || {
        (analysis_state(&s, &owner, &cam_id).as_deref() == Some("running")).then_some(())
    });

    wait(
        20,
        "malformed counted and receive-time hint applied",
        || {
            let diag = command(s.dir.path())
                .args(["status", "--diagnostic"])
                .output()
                .ok()?;
            let v: Value = serde_json::from_slice(&diag.stdout).ok()?;
            let ce = &v["camera_events"][&cam_id];
            let malformed = ce["malformed_events"].as_u64().unwrap_or(0);
            let hints = ce["hints"].as_u64().unwrap_or(0);
            (malformed >= 1 && hints >= 1).then_some(())
        },
    );

    let diag = command(s.dir.path())
        .args(["status", "--diagnostic"])
        .output()
        .unwrap();
    let v: Value = serde_json::from_slice(&diag.stdout).unwrap();
    let ce = &v["camera_events"][&cam_id];
    assert_eq!(
        ce["hints"].as_u64(),
        Some(1),
        "only the Start (not malformed or End) applies a receive-time hint: {ce}"
    );
    assert_eq!(ce["malformed_events"].as_u64(), Some(1), "{ce}");
}

#[test]
fn camera_events_malformed_pull_replies_stay_bounded_while_recording_continues() {
    let nested_cam = Fakecam::start(&["--events-pull-blob", "nested"]);
    let many_cam = Fakecam::start(&["--events-pull-blob", "many-notifications"]);
    let mut s = Service::with_env(&[("SW_TEST_HEALTH_REPUBLISH_MS", "500")]);
    let (_, owner) = s.owner();
    let cred = create_credential(&s, &owner, "MalformedBlob login");

    let loc_dir = tempfile::tempdir().unwrap();
    let loc_real = loc_dir.path().canonicalize().unwrap();
    let loc_id = uuid::Uuid::new_v4().hyphenated().to_string();
    let r = s.request(
        "PUT",
        &format!("/v0/storage/{loc_id}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({
            "name": "Footage",
            "directory": loc_real.to_str().unwrap(),
            "purpose": "footage",
            "reserve_bytes": 0
        })),
    );
    assert_eq!(r.status, 201, "create storage: {}", r.json);

    let (nested_id, _) = create_camera(
        &s,
        &owner,
        "NestedCam",
        &nested_cam,
        &cred,
        "incidents",
        json!([
            { "key": "mode", "value": "continuous" },
            { "key": "location_id", "value": loc_id }
        ]),
    );
    let (many_id, _) = create_camera(
        &s,
        &owner,
        "ManyCam",
        &many_cam,
        &cred,
        "incidents",
        json!([]),
    );

    wait(20, "malformed nested and capped replies counted", || {
        let diag = command(s.dir.path())
            .args(["status", "--diagnostic"])
            .output()
            .ok()?;
        let v: Value = serde_json::from_slice(&diag.stdout).ok()?;
        let nested_mal = v["camera_events"][&nested_id]["malformed_events"]
            .as_u64()
            .unwrap_or(0);
        let many_rep = v["camera_events"][&many_id]["malformed_replies"]
            .as_u64()
            .unwrap_or(0);
        let partial = v["camera_events"][&many_id]["partial_batches"]
            .as_u64()
            .unwrap_or(0);
        (nested_mal >= 1 && many_rep >= 1 && partial >= 1).then_some(())
    });

    // Continuous recording on the same server keeps advancing while malformed replies are handled.
    let start = now_us() - 5_000_000;
    wait(
        25,
        "continuous footage recorded during malformed pulls",
        || {
            let runs = coverage(&s, &owner, &nested_id, start);
            let total: i64 = runs.iter().map(|(a, b)| b - a).sum();
            (runs.len() == 1 && total >= 2_500_000).then_some(())
        },
    );
}
