//! Analysis inside the server, against the test hook (`SW_TEST_ANALYSIS`): two fake models, a detector that
//! reports the boxes `<data>/test-analysis.json` scripts at each picture time, and a decoder that paints them, over
//! fakecam's real streams (synthetic video on loopback, no media or external daemon).
use super::Service;
use super::review1::{events, media_path, media_record, next_text, timeout};
use super::setup::{Fakecam, credential, requests};
use serde_json::{Value, json};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use sw_wire::{Payload, TrackOp};

pub(super) const CAMERA_A: &str = "00000000-0000-4000-8000-0000000000a1";
pub(super) const CAMERA_B: &str = "00000000-0000-4000-8000-0000000000b2";
pub(super) const SEC: i64 = 1_000_000;

pub(super) fn now_us() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_micros() as i64
}

/// A server with the analysis hook on.
pub(super) fn analysed() -> (Service, String) {
    let mut s = Service::with_env(&[("SW_TEST_ANALYSIS", "1")]);
    let (_, owner) = s.owner();
    (s, owner)
}

/// Replaces a versioned resource: reads its version, then writes `body` with `If-Match`.
pub(super) fn put_versioned(s: &Service, owner: &str, path: &str, body: &Value) {
    let current = s.request("GET", path, &[("Authorization", owner)], None);
    assert_eq!(current.status, 200, "{path}: {}", current.json);
    let tag = current.header("ETag").unwrap().to_owned();
    let r = s.request(
        "PUT",
        path,
        &[("Authorization", owner), ("If-Match", &tag)],
        Some(body),
    );
    assert_eq!(r.status, 200, "{path}: {}", r.json);
}

const LOGIN: &str = "c0000000-0000-4000-8000-0000000000f1";

/// Adds `cam` as `id`, its main stream recording incidents with a 2 s pre-roll and 3 s post-roll.
pub(super) fn add_camera(s: &Service, owner: &str, cam: &Fakecam, n: u16, id: &str) {
    let main = json!([{"key":"mode","value":"incidents"},{"key":"pre_roll_us","value":2*SEC},{"key":"post_roll_us","value":3*SEC}]);
    add_camera_with(s, owner, cam, n, id, main, json!([]));
}

/// Adds `cam` as `id` with these main and sub stream settings.
pub(super) fn add_camera_with(
    s: &Service,
    owner: &str,
    cam: &Fakecam,
    n: u16,
    id: &str,
    main: Value,
    sub: Value,
) {
    if s.request(
        "GET",
        &format!("/v0/credentials/{LOGIN}"),
        &[("Authorization", owner)],
        None,
    )
    .status
        == 404
    {
        credential(s, owner, LOGIN, "fixture", "fixture-secret");
    }
    let stream = |subtype: u8| {
        format!(
            "rtsp://127.0.0.1:{}/cam/realmonitor?channel=1&subtype={subtype}",
            cam.rtsp
        )
    };
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{id}"),
        &[("Authorization", owner), ("If-None-Match", "*")],
        Some(&json!({"name":format!("Camera {n}"),"enabled":true,"credential_id":LOGIN,"endpoints":{"main":stream(0),"sub":stream(1)},"settings":{"main":main,"sub":sub}})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
}

/// Scripts objects: `(from_us, to_us, from box, to box)`, boxes as `[x, y, w, h]`.
pub(super) fn script(s: &Service, objects: &[(i64, i64, [f32; 4], [f32; 4])]) {
    let entries: Vec<Value> = objects
        .iter()
        .map(|(from_us, to_us, from, to)| json!({"from_us":from_us,"to_us":to_us,"from":from,"to":to}))
        .collect();
    let path = s.dir.path().join("test-analysis.json");
    let part = s.dir.path().join("test-analysis.part");
    std::fs::write(&part, Value::Array(entries).to_string()).unwrap();
    std::fs::rename(part, path).unwrap();
}

/// A walk across the picture from `from_us` to `to_us`.
pub(super) fn walk(from_us: i64, to_us: i64) -> (i64, i64, [f32; 4], [f32; 4]) {
    (from_us, to_us, [0.1, 0.4, 0.1, 0.25], [0.7, 0.4, 0.1, 0.25])
}

/// Waits up to `seconds` for `f` to give a value.
pub(super) fn wait<T>(seconds: u64, what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

pub(super) fn get(s: &Service, owner: &str, path: &str) -> Value {
    let r = s.request("GET", path, &[("Authorization", owner)], None);
    assert_eq!(r.status, 200, "{path}: {}", r.json);
    r.json
}

/// The camera's published analysis health state.
pub(super) fn analysis_state(s: &Service, owner: &str, camera: &str) -> Option<String> {
    let r = s.request(
        "GET",
        &format!("/v0/cameras/{camera}/health"),
        &[("Authorization", owner)],
        None,
    );
    (r.status == 200)
        .then(|| {
            r.json["value"]["analysis"]["state"]
                .as_str()
                .map(str::to_owned)
        })
        .flatten()
}

/// The mirror's active entries of `kind` (`track` or `incident`): id and data.
pub(crate) fn active(s: &Service, owner: &str, kind: &str) -> Vec<(String, Value)> {
    let snapshot = get(s, owner, "/v0/snapshot?limit=200");
    snapshot["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["resource"]["kind"] == kind)
        .map(|e| {
            (
                e["id"].as_str().unwrap().to_owned(),
                e["resource"]["data"].clone(),
            )
        })
        .collect()
}

pub(super) fn incidents(s: &Service, owner: &str, camera: &str) -> Vec<Value> {
    get(s, owner, &format!("/v0/incidents?cameras={camera}"))["items"]
        .as_array()
        .unwrap()
        .clone()
}

fn track(s: &Service, owner: &str, id: &str) -> Value {
    get(s, owner, &format!("/v0/tracks/{id}"))
}

/// The main stream's recorded intervals from `from_us` on.
pub(super) fn coverage(s: &Service, owner: &str, camera: &str, from_us: i64) -> Vec<(i64, i64)> {
    stream_coverage(s, owner, camera, "main", from_us)
}

/// The stream's (`main` or `sub`) recorded intervals from `from_us` on.
pub(super) fn stream_coverage(
    s: &Service,
    owner: &str,
    camera: &str,
    stream: &str,
    from_us: i64,
) -> Vec<(i64, i64)> {
    let path = format!(
        "/v0/cameras/{camera}/coverage?stream={stream}&start_us={from_us}&end_us={}",
        now_us() + 60 * SEC
    );
    get(s, owner, &path)["items"]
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
}

#[test]
fn incident_recording_store_mirror_lanes_and_health_follow_scripted_tracks() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = analysed();
    let started = now_us();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    // Health: analysis appears, and reaches `running` once pictures are analysed.
    wait(40, "analysis running", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });
    // A live lane on the analysed (sub) stream asking for tracks.
    let set = json!({"request":1,"lanes":[{"lane":1,"camera_id":CAMERA_A,"stream":"sub","source":{"kind":"live"},"tracks":true,"codecs":["avc","hevc"]}]});
    let instance = s.key();
    let mut w = s.socket(&media_path(&instance, "live", &set), &owner, "sw.media.v0");
    timeout(&w, 10);
    assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");

    let t0 = now_us() + SEC;
    let t1 = t0 + 6 * SEC;
    script(&s, &[walk(t0, t1)]);
    // The lane gets Tracks records for the walk.
    let mut measured = 0;
    while measured < 10 {
        let record = media_record(&mut w);
        if let Payload::Tracks { entries, .. } = record.payload {
            measured += entries
                .iter()
                .filter(|t| matches!(t.op, TrackOp::Measured(_)))
                .count();
        }
        assert!(now_us() < t1 + 10 * SEC, "too few tracks on the lane");
    }
    drop(w);
    // While it lasts: an active track and incident in the mirror, both open in the store.
    let (track_id, _) = wait(20, "an active track", || active(&s, &owner, "track").pop());
    let live = stored_live(&s, &owner, &track_id);
    assert!(live["end_reason"].is_null(), "{live}");
    let (incident_id, open) = wait(20, "an active incident", || {
        active(&s, &owner, "incident").pop()
    });
    assert_eq!(open["camera_id"], CAMERA_A);
    assert!(open["end_us"].is_null());
    // The mirror can be ahead of the writer's batch, so the list
    // is waited for: it shows the incident open once the batch commits.
    wait(10, "the open incident in the list", || {
        incidents(&s, &owner, CAMERA_A)
            .iter()
            .any(|i| i["id"] == incident_id.as_str() && i["end_us"].is_null())
            .then_some(())
    });
    // After it: the track and incident end in the store and leave the mirror.
    let ended = wait(30, "the incident's end", || {
        incidents(&s, &owner, CAMERA_A)
            .into_iter()
            .find(|i| i["id"] == incident_id.as_str() && !i["end_us"].is_null())
    });
    let incident = &ended;
    let (start_us, end_us) = (
        incident["start_us"].as_i64().unwrap(),
        incident["end_us"].as_i64().unwrap(),
    );
    let activity = incident["activity_start_us"].as_i64().unwrap();
    assert_eq!(activity - start_us, 2 * SEC, "the pre-roll");
    assert_eq!(
        end_us - incident["activity_end_us"].as_i64().unwrap(),
        3 * SEC,
        "the post-roll"
    );
    let detail = track(&s, &owner, &track_id);
    assert!(!detail["end_us"].is_null(), "{detail}");
    assert!(
        incident["track_ids"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t == track_id.as_str())
    );
    wait(10, "the mirror to empty", || {
        (active(&s, &owner, "track").is_empty() && active(&s, &owner, "incident").is_empty())
            .then_some(())
    });
    // Incident-mode recording: one recorded interval, from the pre-roll (back to a key, 2 s apart) to the
    // post-roll, and nothing outside it.
    let intervals = wait(20, "the recording to close", || {
        let c = coverage(&s, &owner, CAMERA_A, started);
        (c.last().is_some_and(|(_, end)| *end >= end_us - SEC) && now_us() > end_us + 5 * SEC)
            .then_some(c)
    });
    assert_eq!(intervals.len(), 1, "{intervals:?}");
    let (rec_start, rec_end) = intervals[0];
    assert!(
        rec_start <= start_us + SEC && rec_start >= start_us - 3 * SEC,
        "recording starts at {rec_start}, the incident at {start_us}"
    );
    assert!(
        rec_end >= end_us - SEC && rec_end <= end_us + 4 * SEC,
        "recording ends at {rec_end}, the incident at {end_us}"
    );

    // Analysis turned off for the camera: its published state becomes `paused` at the next health sample.
    put_versioned(
        &s,
        &owner,
        &format!("/v0/cameras/{CAMERA_A}/analysis"),
        &json!({"enabled": false}),
    );
    wait(5, "the paused state", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("paused")).then_some(())
    });
    // A camera whose analysis is off at start is left out of the runtime (no analysis health), and joins it once
    // turned on.
    s.restart(true);
    wait(10, "health without analysis", || {
        let r = s.request(
            "GET",
            &format!("/v0/cameras/{CAMERA_A}/health"),
            &[("Authorization", &owner)],
            None,
        );
        (r.status == 200 && r.json["value"]["analysis"].is_null()).then_some(())
    });
    put_versioned(
        &s,
        &owner,
        &format!("/v0/cameras/{CAMERA_A}/analysis"),
        &json!({"enabled": true}),
    );
    wait(40, "analysis running again", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });
}

/// Deletes a versioned resource: reads its version, then deletes with `If-Match`.
pub(super) fn delete_versioned(s: &Service, owner: &str, path: &str) {
    let current = s.request("GET", path, &[("Authorization", owner)], None);
    assert_eq!(current.status, 200, "{path}: {}", current.json);
    let tag = current.header("ETag").unwrap().to_owned();
    let r = s.request(
        "DELETE",
        path,
        &[("Authorization", owner), ("If-Match", &tag)],
        None,
    );
    assert!(
        r.status == 200 || r.status == 204,
        "{path}: {} {}",
        r.status,
        r.json
    );
}

/// Remove `camera` by its own action, `POST /v0/cameras/{id}/remove` with its current ETag (
/// DELETE no longer removes a camera). Returns the receipt.
pub(super) fn remove_versioned(s: &Service, owner: &str, camera: &str) -> Value {
    let path = format!("/v0/cameras/{camera}");
    let current = s.request("GET", &path, &[("Authorization", owner)], None);
    assert_eq!(current.status, 200, "{path}: {}", current.json);
    let tag = current.header("ETag").unwrap().to_owned();
    let key = uuid::Uuid::new_v4().to_string();
    let r = s.request(
        "POST",
        &format!("{path}/remove"),
        &[
            ("Authorization", owner),
            ("If-Match", &tag),
            ("Idempotency-Key", &key),
        ],
        None,
    );
    assert_eq!(r.status, 200, "{path}/remove: {}", r.json);
    r.json
}

/// A slow walk from now on, lasting `seconds`: one track that stays live for the whole time, moving far enough
/// (half its width) within a few seconds to count as moved.
pub(super) fn long_walk(seconds: i64) -> (i64, i64, [f32; 4], [f32; 4]) {
    let from = now_us();
    (
        from,
        from + seconds * SEC,
        [0.05, 0.4, 0.1, 0.25],
        [0.8, 0.4, 0.1, 0.25],
    )
}

/// The one active track of `camera` in the mirror, once there is one.
pub(super) fn active_track(s: &Service, owner: &str, camera: &str) -> (String, Value) {
    wait(40, "an active track", || {
        active(s, owner, "track")
            .into_iter()
            .find(|(_, t)| t["camera_id"] == camera)
    })
}

/// Waits for live track `id` to be readable from the store (the writer stores it within its 500 ms batch), still
/// open; returns the stored record.
fn stored_live(s: &Service, owner: &str, id: &str) -> Value {
    wait(10, "the live track in the store", || {
        let r = s.request(
            "GET",
            &format!("/v0/tracks/{id}"),
            &[("Authorization", owner)],
            None,
        );
        (r.status == 200 && r.json["end_us"].is_null()).then_some(r.json)
    })
}

/// Waits for track `id` to end in the store and leave the mirror; returns its stored record.
fn ended_track(s: &Service, owner: &str, id: &str) -> Value {
    let stored = wait(30, "the track's end", || {
        let r = s.request(
            "GET",
            &format!("/v0/tracks/{id}"),
            &[("Authorization", owner)],
            None,
        );
        (r.status == 200 && !r.json["end_us"].is_null()).then_some(r.json)
    });
    wait(10, "the track to leave the mirror", || {
        active(s, owner, "track")
            .iter()
            .all(|(other, _)| other != id)
            .then_some(())
    });
    stored
}

/// A camera started with analysis on and a scripted object, until its track is live: the service, the owner and
/// the track's id and mirror entry.
pub(crate) fn tracking(cam: &Fakecam) -> (Service, String, String, Value) {
    let (s, owner) = analysed();
    add_camera(&s, &owner, cam, 1, CAMERA_A);
    wait(40, "analysis running", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });
    script(&s, &[long_walk(120)]);
    let (id, data) = active_track(&s, &owner, CAMERA_A);
    (s, owner, id, data)
}

#[test]
fn a_restart_clean_or_killed_closes_and_republishes_interrupted_tracks_and_incidents() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner, first, _) = tracking(&cam);
    for clean in [true, false] {
        let id = if clean {
            first.clone()
        } else {
            // A new track on the restarted server, under its own run.
            script(&s, &[long_walk(120)]);
            active_track(&s, &owner, CAMERA_A).0
        };
        // The open incident in the mirror and in the store (the mirror can be ahead of the store for a moment).
        let (open, _) = wait(20, "an active incident", || {
            active(&s, &owner, "incident").pop()
        });
        wait(20, "the open incident in the store", || {
            incidents(&s, &owner, CAMERA_A)
                .iter()
                .any(|i| i["id"] == open.as_str() && i["end_us"].is_null())
                .then_some(())
        });
        s.restart(clean);
        let stored = ended_track(&s, &owner, &id);
        assert_eq!(
            stored["end_reason"], "server_restart",
            "clean {clean}: {stored}"
        );
        assert!(stored["last_us"].as_i64().unwrap() <= stored["end_us"].as_i64().unwrap());
        let incident = wait(20, "the incident's end", || {
            incidents(&s, &owner, CAMERA_A)
                .into_iter()
                .find(|i| i["id"] == open.as_str() && !i["end_us"].is_null())
        });
        assert!(
            active(&s, &owner, "incident")
                .iter()
                .all(|(other, _)| *other != open),
            "clean {clean}: {incident}"
        );
    }
}

#[test]
fn a_settings_change_mid_track_ends_it_settings_changed() {
    let cam = Fakecam::start(&[]);
    let (s, owner, id, _) = tracking(&cam);
    put_versioned(
        &s,
        &owner,
        &format!("/v0/cameras/{CAMERA_A}/analysis"),
        &json!({"duplicate_iou": 0.8}),
    );
    let stored = ended_track(&s, &owner, &id);
    assert_eq!(stored["end_reason"], "settings_changed", "{stored}");
    // The object is still there: a new track follows under the new settings, on the same run.
    let (next, data) = active_track(&s, &owner, CAMERA_A);
    assert_ne!(next, id);
    assert_eq!(data["analysis_run_id"], stored["analysis_run_id"]);
}

#[test]
fn a_camera_added_and_removed_leaves_another_cameras_track_alone() {
    let cam = Fakecam::start(&[]);
    let other = Fakecam::start(&[]);
    let (s, owner, id, _) = tracking(&cam);
    add_camera(&s, &owner, &other, 2, CAMERA_B);
    // The second camera is analysed too: its own track for the same scripted object.
    wait(40, "the second camera's track", || {
        active(&s, &owner, "track")
            .into_iter()
            .find(|(_, t)| t["camera_id"] == CAMERA_B)
    });
    remove_versioned(&s, &owner, CAMERA_B);
    wait(20, "the second camera's tracks to end", || {
        active(&s, &owner, "track")
            .iter()
            .all(|(_, t)| t["camera_id"] != CAMERA_B)
            .then_some(())
    });
    // Throughout, the first camera's track is the same live track.
    std::thread::sleep(Duration::from_secs(3));
    let still = active(&s, &owner, "track");
    assert!(
        still
            .iter()
            .any(|(t, data)| *t == id && data["end_us"].is_null()),
        "{still:?}"
    );
}

#[test]
fn a_model_change_keeps_old_tracks_on_the_old_run_and_new_ones_on_a_new_run() {
    let cam = Fakecam::start(&[]);
    let (s, owner, id, before) = tracking(&cam);
    let mut settings = get(&s, &owner, "/v0/analysis")["value"].clone();
    assert_eq!(
        settings["models"].as_array().unwrap().len(),
        2,
        "{settings}"
    );
    assert_eq!(before["model_version"], "fake@1");
    settings["detector"]["model"] = json!("fake@2");
    // The model list is the server's to write.
    settings.as_object_mut().unwrap().remove("models");
    put_versioned(&s, &owner, "/v0/analysis", &settings);
    let stored = ended_track(&s, &owner, &id);
    assert_eq!(
        stored["analysis_run_id"], before["analysis_run_id"],
        "{stored}"
    );
    assert_eq!(stored["model_version"], "fake@1");
    let (next, data) = active_track(&s, &owner, CAMERA_A);
    assert_ne!(next, id);
    assert_eq!(data["model_version"], "fake@2", "{data}");
    assert_ne!(data["analysis_run_id"], before["analysis_run_id"]);
    wait(10, "health to name the new model", || {
        let h = get(&s, &owner, &format!("/v0/cameras/{CAMERA_A}/health"));
        (h["value"]["analysis"]["model"] == "fake@2").then_some(())
    });
}

/// The Mac's own time zone as the server finds it: its IANA name, or `Etc/UTC` when it has none.
fn system_zone() -> String {
    jiff::tz::TimeZone::system()
        .iana_name()
        .unwrap_or("Etc/UTC")
        .to_owned()
}

#[test]
fn the_server_reports_the_systems_time_zone_and_a_test_one_only_through_the_hook() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    assert_eq!(get(&s, &owner, "/v0/info")["timezone"], system_zone());
    // A fixed zone for a test, through the hook; the old setting is not read.
    let zone = if system_zone() == "Pacific/Chatham" {
        "Asia/Kathmandu"
    } else {
        "Pacific/Chatham"
    };
    let mut s = Service::with_env(&[("SW_TEST_TIMEZONE", zone)]);
    let (_, owner) = s.owner();
    assert_eq!(get(&s, &owner, "/v0/info")["timezone"], zone);
    let mut s = Service::with_env(&[("SW_TIMEZONE", zone)]);
    let (_, owner) = s.owner();
    assert_eq!(get(&s, &owner, "/v0/info")["timezone"], system_zone());
}

#[test]
fn an_invalid_test_time_zone_fails_the_start_and_names_the_hook() {
    let binary = std::path::Path::new(env!("CARGO_BIN_EXE_spywake"));
    super::api::require_hooks(binary);
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let stderr = dir.path().join("stderr");
    let mut child = std::process::Command::new(binary)
        .arg("--data-dir")
        .arg(dir.path())
        .args(["run", "--listen", "127.0.0.1:0"])
        .env("SW_TEST_TIMEZONE", "Not/AZone")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::fs::File::create(&stderr).unwrap())
        .spawn()
        .unwrap();
    // A server that ignores the hook starts and keeps running: stop it rather than wait forever.
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if Instant::now() > deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            break None;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let err = std::fs::read_to_string(&stderr).unwrap();
    let status =
        status.unwrap_or_else(|| panic!("the server started with an invalid test zone: {err}"));
    assert!(!status.success());
    assert!(
        err.contains("SW_TEST_TIMEZONE") && err.contains("Not/AZone"),
        "{err}"
    );
}

#[test]
fn with_no_model_the_server_runs_as_before_and_the_analysis_reads_answer_empty() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let info: sw_api::Info = serde_json::from_value(get(&s, &owner, "/v0/info")).unwrap();
    assert!(
        !info.capabilities.iter().any(|c| c == "analysis.v1"),
        "{info:?}"
    );
    let settings = get(&s, &owner, "/v0/analysis");
    assert_eq!(settings["value"]["models"], json!([]), "{settings}");
    assert_eq!(get(&s, &owner, "/v0/incidents")["items"], json!([]));
    assert!(
        s.log().lines().all(|l| !l.contains("analysis runs")),
        "{}",
        s.log()
    );
}

/// The track and incident upserts of one events-socket message: `(kind, id, data)` for each.
fn analysis_changes(message: &tungstenite::Message) -> Vec<(String, String, Value)> {
    let tungstenite::Message::Text(text) = message else {
        return vec![];
    };
    let event: Value = serde_json::from_str(text.as_str()).unwrap();
    event["changes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let entry = &c["entry"];
            let kind = entry["resource"]["kind"].as_str()?;
            (kind == "track" || kind == "incident").then(|| {
                (
                    kind.to_owned(),
                    entry["id"].as_str().unwrap_or_default().to_owned(),
                    entry["resource"]["data"].clone(),
                )
            })
        })
        .collect()
}

#[test]
fn event_sockets_get_tracks_and_incidents_as_they_happen_and_their_ends_after_a_restart() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = analysed();
    // Nothing recorded, so no footage edge wakes the socket: only analysis can.
    let off = json!([{"key":"mode","value":"off"}]);
    add_camera_with(&s, &owner, &cam, 1, CAMERA_A, off.clone(), off);
    wait(40, "analysis running", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });
    std::thread::sleep(Duration::from_secs(3));
    let (snap, path) = events(&s, &owner);
    let mut w = s.socket(&path, &owner, "sw.events.v0");
    script(&s, &[long_walk(120)]);
    // Once the track and the incident are in the mirror (read over HTTP, which wakes no socket), the open socket
    // gets them within 2 s.
    wait(40, "an active track and incident", || {
        (!active(&s, &owner, "track").is_empty() && !active(&s, &owner, "incident").is_empty())
            .then_some(())
    });
    timeout(&w, 2);
    let (mut track, mut incident) = (None, None);
    let mut revision = u64::from(snap.revision);
    while track.is_none() || incident.is_none() {
        let message = w
            .read()
            .expect("no event within 2 s while a track and an incident were in the mirror");
        if let tungstenite::Message::Text(text) = &message {
            let v: Value = serde_json::from_str(text.as_str()).unwrap();
            revision = v["revision"].as_u64().unwrap_or(revision);
        }
        for (kind, id, _) in analysis_changes(&message) {
            match kind.as_str() {
                "track" => track = track.or(Some(id)),
                _ => incident = incident.or(Some(id)),
            }
        }
    }
    drop(w);
    let (track, incident) = (track.unwrap(), incident.unwrap());
    // Killed with both open: a socket resuming where this one stopped gets their ends.
    s.restart(false);
    let resumed = format!(
        "/v0/events?generation={}&after={revision}",
        snap.generation.as_str()
    );
    let mut w = s.socket(&resumed, &owner, "sw.events.v0");
    timeout(&w, 3);
    let (mut track_end, mut incident_end) = (false, false);
    while !(track_end && incident_end) {
        let message = w.read().expect("no end within 3 s after the restart");
        for (kind, id, data) in analysis_changes(&message) {
            if kind == "track" && id == track && data["end_reason"] == "server_restart" {
                track_end = true;
            }
            if kind == "incident" && id == incident && !data["end_us"].is_null() {
                incident_end = true;
            }
        }
    }
}

#[test]
fn a_model_change_held_up_by_a_busy_store_does_not_delay_a_recording_change() {
    let cam = Fakecam::start(&[]);
    let other = Fakecam::start(&[]);
    // A live track, so the writer always has something to write.
    let (s, owner, _, _) = tracking(&cam);
    // The analysis store held busy: the writer keeps its batches and backs off, and the new model's run, queued
    // behind them, cannot start until this lock goes.
    let store = rusqlite::Connection::open(s.dir.path().join("analysis.sqlite")).unwrap();
    store.busy_timeout(Duration::from_secs(5)).unwrap();
    store.execute_batch("BEGIN EXCLUSIVE").unwrap();
    std::thread::sleep(Duration::from_secs(2));
    let mut settings = get(&s, &owner, "/v0/analysis")["value"].clone();
    settings.as_object_mut().unwrap().remove("models");
    settings["detector"]["model"] = json!("fake@2");
    put_versioned(&s, &owner, "/v0/analysis", &settings);
    std::thread::sleep(Duration::from_secs(1));
    // A recording change at the same time: a second camera, which the server starts at once.
    let added = Instant::now();
    add_camera(&s, &owner, &other, 2, CAMERA_B);
    wait(20, "the second camera's health", || {
        let r = s.request(
            "GET",
            &format!("/v0/cameras/{CAMERA_B}/health"),
            &[("Authorization", &owner)],
            None,
        );
        (r.status == 200).then_some(())
    });
    let took = added.elapsed();
    assert!(
        took < Duration::from_millis(3500),
        "the second camera took {took:?} to start"
    );
    // The model change fails while the store stays busy; the same pass still adds the second camera to analysis
    // (not a minute later, at the retry).
    wait(30, "the second camera analysed", || {
        analysis_state(&s, &owner, CAMERA_B).map(|_| ())
    });
    assert!(
        s.log().contains("did not start the new run in time"),
        "{}",
        s.log()
    );
    store.execute_batch("ROLLBACK").unwrap();
}

/// The display aspects the hook's decoders for `camera` were built with, in order.
fn decoders(s: &Service, camera: &str) -> Vec<String> {
    std::fs::read_to_string(s.dir.path().join("test-analysis-decoders"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.strip_prefix(camera)?.strip_prefix(' ').map(str::to_owned))
        .collect()
}

#[test]
fn a_display_aspect_change_rebuilds_the_cameras_decoder_with_it() {
    let cam = Fakecam::start(&[]);
    let (s, owner) = analysed();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    wait(40, "analysis running", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });
    assert_eq!(
        decoders(&s, CAMERA_A).last().map(String::as_str),
        Some("none")
    );
    put_versioned(
        &s,
        &owner,
        &format!("/v0/cameras/{CAMERA_A}/analysis"),
        &json!({"display_aspect": "4:3"}),
    );
    wait(20, "a decoder built for 4:3", || {
        (decoders(&s, CAMERA_A).last().map(String::as_str) == Some("1.3333")).then_some(())
    });
    wait(40, "analysis running again", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });
}

/// Creates a zone or mask (`kind` is `zones` or `masks`).
fn create(s: &Service, owner: &str, kind: &str, id: &str, body: &Value) {
    let r = s.request(
        "PUT",
        &format!("/v0/{kind}/{id}"),
        &[("Authorization", owner), ("If-None-Match", "*")],
        Some(body),
    );
    assert_eq!(r.status, 201, "{kind}: {}", r.json);
}

/// A rectangle as a polygon of `{x, y}` points.
fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Value {
    json!([{"x":x0,"y":y0},{"x":x1,"y":y0},{"x":x1,"y":y1},{"x":x0,"y":y1}])
}

/// Asserts that `id` is still the camera's open track, a moment after a change.
pub(super) fn still_live(s: &Service, owner: &str, id: &str, after: &str) -> Value {
    std::thread::sleep(Duration::from_secs(2));
    let (now, data) = active_track(s, owner, CAMERA_A);
    assert_eq!(now, id, "the track was replaced after {after}");
    assert!(data["end_us"].is_null(), "after {after}: {data}");
    data
}

#[test]
fn zone_mask_and_roll_edits_on_a_sub_analysed_camera_keep_its_live_track() {
    let cam = Fakecam::start(&[]);
    let (s, owner, id, _) = tracking(&cam);
    // A zone over the whole picture: the live track enters it, with no rebuild.
    create(
        &s,
        &owner,
        "zones",
        "00000000-0000-4000-8000-00000000c001",
        &json!({"camera_id":CAMERA_A,"name":"Everywhere","polygon":rect(0.0,0.0,1.0,1.0),"classes":[1]}),
    );
    let zone = wait(10, "the track in the zone", || {
        let (now, data) = active_track(&s, &owner, CAMERA_A);
        (now == id && !data["zone_ids"].as_array().unwrap().is_empty()).then_some(data)
    });
    assert_eq!(
        zone["zone_ids"],
        json!(["00000000-0000-4000-8000-00000000c001"])
    );
    // A motion mask away from the walk.
    create(
        &s,
        &owner,
        "masks",
        "00000000-0000-4000-8000-00000000c002",
        &json!({"camera_id":CAMERA_A,"name":"Corner","polygon":rect(0.0,0.85,0.2,1.0),"applies_to":"motion"}),
    );
    still_live(&s, &owner, &id, "a mask edit");
    // The main stream's pre-roll and post-roll (the incident's rolls; the sub stream is the one analysed).
    let path = format!("/v0/cameras/{CAMERA_A}");
    let mut camera = get(&s, &owner, &path)["value"].clone();
    // The camera's state is read, not written (PUT /cameras/{id} is closed for v0).
    camera.as_object_mut().unwrap().remove("state");
    camera["settings"]["main"] = json!([{"key":"mode","value":"incidents"},{"key":"pre_roll_us","value":4*SEC},{"key":"post_roll_us","value":5*SEC}]);
    put_versioned(&s, &owner, &path, &camera);
    still_live(&s, &owner, &id, "a pre-roll and post-roll edit");
    assert!(track(&s, &owner, &id)["end_us"].is_null());
}

/// A stills cadence change and turning stills off go to the running step in place, so the live track and its open
/// incident carry on.
#[test]
fn a_stills_cadence_change_and_stills_off_keep_the_live_track_and_its_incident() {
    let cam = Fakecam::start(&[]);
    let (s, owner, id, _) = tracking(&cam);
    let (incident, _) = wait(20, "an active incident", || {
        active(&s, &owner, "incident").pop()
    });
    let path = format!("/v0/cameras/{CAMERA_A}/analysis");
    let put = |body: Value| {
        let current = s.request("GET", &path, &[("Authorization", &owner)], None);
        assert_eq!(current.status, 200, "{}", current.json);
        let tag = current.header("ETag").unwrap().to_owned();
        let r = s.request(
            "PUT",
            &format!("{path}?fields=preview"),
            &[("Authorization", &owner), ("If-Match", &tag)],
            Some(&body),
        );
        assert_eq!(r.status, 200, "{}", r.json);
    };
    let still_open = |after: &str| {
        still_live(&s, &owner, &id, after);
        assert!(
            active(&s, &owner, "incident")
                .iter()
                .any(|(i, _)| *i == incident),
            "the incident ended after {after}"
        );
    };
    put(json!({"preview_every_us": 60_000_000}));
    still_open("a stills cadence change");
    put(json!({"preview": false}));
    still_open("stills off");
    assert!(track(&s, &owner, &id)["end_us"].is_null());
}

#[test]
fn a_source_switch_moves_analysis_between_streams_and_separate_views_mark_the_other_unaligned() {
    let cam = Fakecam::start(&[]);
    let (s, owner, id, _) = tracking(&cam);
    let analysis = format!("/v0/cameras/{CAMERA_A}/analysis");
    let health = format!("/v0/cameras/{CAMERA_A}/health");
    let warned = |stream: &str| {
        get(&s, &owner, &health)["value"]["streams"][stream]["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w == "overlays_unaligned")
    };
    assert!(!warned("main") && !warned("sub"));
    // To the main stream: the camera is analysed again from there (a remove and an add), so its track ends and the
    // object is tracked anew.
    put_versioned(&s, &owner, &analysis, &json!({"source": "main"}));
    let ended = ended_track(&s, &owner, &id);
    assert!(!ended["end_reason"].is_null(), "{ended}");
    let (on_main, _) = active_track(&s, &owner, CAMERA_A);
    assert_ne!(on_main, id);
    // Separate views: boxes measured on main do not fit sub, which says so.
    put_versioned(
        &s,
        &owner,
        &analysis,
        &json!({"source": "main", "overlay_view": "separate"}),
    );
    wait(10, "overlays_unaligned on sub", || {
        (warned("sub") && !warned("main")).then_some(())
    });
    // And back to sub, with the same views again: the warning goes, and the object is tracked on sub.
    put_versioned(&s, &owner, &analysis, &json!({"source": "sub"}));
    ended_track(&s, &owner, &on_main);
    let (on_sub, _) = active_track(&s, &owner, CAMERA_A);
    assert_ne!(on_sub, on_main);
    wait(10, "no overlays_unaligned", || {
        (!warned("sub") && !warned("main")).then_some(())
    });
}

/// The address of the stream analysed is taken away while the server runs: the camera is analysed on the one it has left,
/// and goes back once the address is there again.
#[test]
fn an_address_taken_away_moves_analysis_to_the_stream_left() {
    let cam = Fakecam::start(&[]);
    let (s, owner, on_sub, _) = tracking(&cam);
    let path = format!("/v0/cameras/{CAMERA_A}");
    let mut camera = get(&s, &owner, &path)["value"].clone();
    camera.as_object_mut().unwrap().remove("state");
    let mut without = camera.clone();
    without["endpoints"]["sub"] = Value::Null;
    put_versioned(&s, &owner, &path, &without);
    ended_track(&s, &owner, &on_sub);
    let (on_main, _) = active_track(&s, &owner, CAMERA_A);
    assert_ne!(on_main, on_sub);
    put_versioned(&s, &owner, &path, &camera);
    ended_track(&s, &owner, &on_main);
    active_track(&s, &owner, CAMERA_A);
}

/// A camera with no address left is not analysed until it has one again, and `overlays_unaligned` is never said of a stream
/// the camera does not have.
#[test]
fn a_camera_with_no_stream_is_not_analysed_and_a_missing_stream_is_not_unaligned() {
    let cam = Fakecam::start(&[]);
    let (s, owner, first, _) = tracking(&cam);
    let path = format!("/v0/cameras/{CAMERA_A}");
    let health = || get(&s, &owner, &format!("{path}/health"))["value"].clone();
    let warned = |stream: &str| {
        health()["streams"][stream]["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w == "overlays_unaligned")
    };
    let mut camera = get(&s, &owner, &path)["value"].clone();
    camera.as_object_mut().unwrap().remove("state");
    let with = |main: bool, sub: bool| {
        let mut some = camera.clone();
        for (stream, kept) in [("main", main), ("sub", sub)] {
            if !kept {
                some["endpoints"][stream] = Value::Null;
            }
        }
        put_versioned(&s, &owner, &path, &some);
    };
    put_versioned(
        &s,
        &owner,
        &format!("{path}/analysis"),
        &json!({"overlay_view": "separate"}),
    );
    wait(10, "overlays_unaligned on main", || {
        warned("main").then_some(())
    });
    with(true, false);
    ended_track(&s, &owner, &first);
    let (on_main, _) = active_track(&s, &owner, CAMERA_A);
    wait(10, "no sub stream, and nothing said of its boxes", || {
        (!warned("sub") && !warned("main")).then_some(())
    });
    std::thread::sleep(Duration::from_secs(2));
    assert!(!warned("sub") && !warned("main"), "{}", health());
    with(false, false);
    ended_track(&s, &owner, &on_main);
    wait(10, "analysis stopped", || {
        health()["analysis"].is_null().then_some(())
    });
    std::thread::sleep(Duration::from_secs(2));
    let now = health();
    assert!(now["analysis"].is_null(), "{now}");
    assert!(!warned("sub") && !warned("main"), "{now}");
    with(false, true);
    active_track(&s, &owner, CAMERA_A);
}

/// One message on a media socket: a control reply, or a decoded record.
enum Media {
    Text(Value),
    Record(sw_wire::Record),
}
fn media(w: &mut super::api::Ws) -> Media {
    loop {
        match w.read().unwrap() {
            tungstenite::Message::Text(t) => return Media::Text(serde_json::from_str(&t).unwrap()),
            tungstenite::Message::Binary(b) => {
                return Media::Record(sw_wire::Record::decode(b).unwrap());
            }
            _ => continue,
        }
    }
}
fn playback(w: &mut super::api::Ws, lane: u16, request: u64, action: Value) {
    let v = json!({"type":"playback","lane":lane,"request":request,"action":action});
    w.send(tungstenite::Message::text(v.to_string())).unwrap();
}

/// What one lane of an archive socket received in an epoch: its Timing period, the newest picture time, its
/// measured `(time, track)` pairs, its ends, and the first Tracks record's measured pairs.
#[derive(Default, Debug)]
struct Epoch {
    period: Option<u32>,
    first_pts: Option<i64>,
    newest_pts: Option<i64>,
    pictures: u64,
    measured: Vec<(i64, uuid::Uuid)>,
    ends: Vec<(i64, uuid::Uuid)>,
    first_tracks: Option<Vec<(i64, uuid::Uuid)>>,
}

/// Keeps the per-epoch account of `record` for its lane, checking that every Tracks record belongs to the lane's
/// current epoch, follows a picture at or after its time, and keeps times in order within the epoch.
fn account(lanes: &mut std::collections::BTreeMap<(u16, u32), Epoch>, record: sw_wire::Record) {
    let current = lanes
        .keys()
        .filter(|(l, _)| *l == record.lane)
        .map(|(_, e)| *e)
        .max();
    assert!(
        current.is_none_or(|e| e <= record.epoch),
        "epoch {} after {current:?} on lane {}",
        record.epoch,
        record.lane
    );
    let epoch = lanes.entry((record.lane, record.epoch)).or_default();
    match record.payload {
        Payload::Sound(_) => panic!("sound on a lane that did not ask"),
        Payload::Timing {
            detector_period_us, ..
        } => {
            assert!(epoch.pictures == 0, "a Timing after the epoch's pictures");
            epoch.period = Some(detector_period_us);
        }
        Payload::Picture(p) => {
            epoch.pictures += 1;
            epoch.first_pts.get_or_insert(p.pts_us);
            epoch.newest_pts = Some(epoch.newest_pts.map_or(p.pts_us, |n| n.max(p.pts_us)));
        }
        Payload::Tracks { sample_us, entries } => {
            let newest = epoch
                .newest_pts
                .expect("Tracks before any picture of the epoch");
            assert!(
                sample_us <= newest,
                "Tracks at {sample_us} ahead of the picture at {newest}"
            );
            let last = epoch
                .measured
                .iter()
                .chain(&epoch.ends)
                .map(|(t, _)| *t)
                .max();
            assert!(
                last.is_none_or(|l| l <= sample_us),
                "Tracks at {sample_us} after {last:?}"
            );
            let mut measured = vec![];
            for t in entries {
                let id = uuid::Uuid::from_bytes(t.id);
                match t.op {
                    TrackOp::Measured(_) => measured.push((sample_us, id)),
                    TrackOp::End => epoch.ends.push((sample_us, id)),
                    other => panic!("unexpected op {other:?}"),
                }
            }
            epoch.first_tracks.get_or_insert(measured.clone());
            epoch.measured.extend(measured);
        }
    }
}

/// A recorded lane asking for tracks over the footage of a scripted walk's incident gets every stored sample the sidecar
/// lists, once, in time order behind the pictures, and the track's end one detector period after its stored end; a lane
/// on the same footage that did not ask gets no Tracks. A seek mid-play starts a fresh epoch seeded with the track's last
/// sample before the key it lands on, followed by the samples up to the picture shown.
#[test]
fn a_recorded_lane_with_tracks_replays_the_stored_samples_and_seeds_a_seek() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = analysed();
    let started = now_us();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    wait(40, "analysis running", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });
    let t0 = now_us() + SEC;
    script(&s, &[walk(t0, t0 + 6 * SEC)]);
    let incident = wait(40, "the incident's end", || {
        incidents(&s, &owner, CAMERA_A)
            .into_iter()
            .find(|i| !i["end_us"].is_null())
    });
    let end_us = incident["end_us"].as_i64().unwrap();
    let intervals = wait(20, "the recording to close", || {
        let c = coverage(&s, &owner, CAMERA_A, started);
        (c.last().is_some_and(|(_, end)| *end >= end_us - SEC) && now_us() > end_us + 5 * SEC)
            .then_some(c)
    });
    assert_eq!(intervals.len(), 1, "{intervals:?}");
    let (rec_start, rec_end) = intervals[0];

    // The sidecar: every stored sample of the camera's live tracks over the recording, and each track's end.
    let sidecar = get(
        &s,
        &owner,
        &format!("/v0/cameras/{CAMERA_A}/tracks?start_us={rec_start}&end_us={rec_end}"),
    );
    let mut stored: Vec<(i64, uuid::Uuid)> = vec![];
    let mut stored_ends: Vec<(i64, uuid::Uuid)> = vec![];
    for t in sidecar["tracks"].as_array().unwrap() {
        let id = uuid::Uuid::parse_str(t["id"].as_str().unwrap()).unwrap();
        for sample in t["samples"].as_array().unwrap() {
            let at = sample[0].as_i64().unwrap();
            if at < rec_end {
                stored.push((at, id));
            }
        }
        if let Some(end) = t["end_us"].as_i64() {
            stored_ends.push((end, id));
        }
    }
    stored.sort();
    assert!(stored.len() >= 10, "too few stored samples: {sidecar}");
    assert_eq!(stored_ends.len(), 1, "{sidecar}");

    // Lane 1 asks for tracks, lane 2 does not; both play the whole recording.
    let lane = |n: u16, tracks: bool| json!({"lane":n,"camera_id":CAMERA_A,"stream":"main","source":{"kind":"recorded","range":{"start_us":rec_start,"end_us":rec_end}},"tracks":tracks,"codecs":["avc","hevc"]});
    let set = json!({"request":1,"lanes":[lane(1, true), lane(2, false)]});
    let instance = s.key();
    let mut w = s.socket(
        &media_path(&instance, "archive", &set),
        &owner,
        "sw.media.v0",
    );
    timeout(&w, 10);
    assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");
    let mut request = 1u64;
    let mut plays = [0u64; 3];
    let mut owed = [0u64; 3];
    for n in [1u16, 2] {
        request += 1;
        playback(
            &mut w,
            n,
            request,
            json!({"op":"play","at_us":rec_start,"rate_quarters":4}),
        );
        plays[usize::from(n)] = request;
    }
    let mut lanes = std::collections::BTreeMap::new();
    let mut ended = [false; 3];
    while !(ended[1] && ended[2]) {
        match media(&mut w) {
            Media::Text(v) => match v["type"].as_str().unwrap() {
                "positioned" => {
                    let n = v["lane"].as_u64().unwrap() as usize;
                    request += 1;
                    playback(
                        &mut w,
                        n as u16,
                        request,
                        json!({"op":"credit","for_request":plays[n],"pictures":64}),
                    );
                    owed[n] = 64;
                }
                "accepted" => {}
                "closed" => {
                    assert_eq!(v["reason"], "ended", "{v}");
                    ended[v["lane"].as_u64().unwrap() as usize] = true;
                }
                other => panic!("unexpected reply {other}: {v}"),
            },
            Media::Record(r) => {
                let n = usize::from(r.lane);
                if matches!(r.payload, Payload::Picture(_)) {
                    owed[n] -= 1;
                    if owed[n] == 32 {
                        request += 1;
                        playback(
                            &mut w,
                            r.lane,
                            request,
                            json!({"op":"credit","for_request":plays[n],"pictures":32}),
                        );
                        owed[n] += 32;
                    }
                }
                account(&mut lanes, r);
            }
        }
    }
    // Lane 2: pictures, never a Tracks record.
    assert!(
        lanes
            .iter()
            .filter(|((l, _), _)| *l == 2)
            .all(|(_, e)| e.measured.is_empty() && e.ends.is_empty())
    );
    assert!(lanes.iter().any(|((l, _), e)| *l == 2 && e.pictures > 0));
    // Lane 1: one epoch from the recording's first key, with the live cadence, and no track alive there to seed.
    let mine: Vec<&Epoch> = lanes
        .iter()
        .filter(|((l, _), _)| *l == 1)
        .map(|(_, e)| e)
        .collect();
    assert_eq!(mine.len(), 1, "{mine:?}");
    let epoch = mine[0];
    assert_eq!(epoch.period, Some(100_000));
    let newest = epoch.newest_pts.unwrap();
    // Every stored sample up to the newest picture, each once, and nothing else.
    let expected: Vec<_> = stored
        .iter()
        .copied()
        .filter(|(t, _)| *t <= newest)
        .collect();
    let mut got = epoch.measured.clone();
    got.sort();
    assert_eq!(got, expected);
    // The end one detector period after the stored end.
    let (end, id) = stored_ends[0];
    assert!(
        end + 100_000 < newest,
        "the recording ends at {newest}, the track at {end}"
    );
    assert_eq!(epoch.ends, vec![(end + 100_000, id)]);

    drop(w);

    // On a new socket, play from the start for a while, then seek into the walk: a new epoch whose first Tracks record
    // holds the track's last sample before the key landed on, then the samples from the key to the picture shown.
    let set = json!({"request":1,"lanes":[lane(1, true)]});
    let instance = s.key();
    let mut w = s.socket(
        &media_path(&instance, "archive", &set),
        &owner,
        "sw.media.v0",
    );
    timeout(&w, 10);
    assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");
    let mut lanes = std::collections::BTreeMap::new();
    playback(
        &mut w,
        1,
        2,
        json!({"op":"play","at_us":rec_start,"rate_quarters":4}),
    );
    let mut shown = 0;
    while shown < 20 {
        match media(&mut w) {
            Media::Text(v) if v["type"] == "positioned" => {
                playback(
                    &mut w,
                    1,
                    3,
                    json!({"op":"credit","for_request":2,"pictures":20}),
                );
            }
            Media::Text(v) => assert_eq!(v["type"], "accepted", "{v}"),
            Media::Record(r) => {
                shown += u32::from(matches!(r.payload, Payload::Picture(_)));
                account(&mut lanes, r);
            }
        }
    }
    let target = stored[stored.len() / 2].0;
    playback(&mut w, 1, 4, json!({"op":"seek","at_us":target}));
    let before = *lanes.keys().map(|(_, e)| e).max().unwrap();
    let fresh = |lanes: &std::collections::BTreeMap<(u16, u32), Epoch>| {
        lanes
            .iter()
            .find(|((_, e), _)| *e > before)
            .map(|(_, e)| (e.pictures, e.first_pts, e.newest_pts, e.measured.clone()))
    };
    let mut shows = None;
    loop {
        match media(&mut w) {
            Media::Text(v) if v["type"] == "positioned" => {
                let preroll = v["preroll_pictures"].as_u64().unwrap();
                shows = Some(preroll + 1);
                playback(
                    &mut w,
                    1,
                    5,
                    json!({"op":"credit","for_request":4,"pictures":preroll + 1}),
                );
            }
            Media::Text(v) => assert_eq!(v["type"], "accepted", "{v}"),
            Media::Record(r) => account(&mut lanes, r),
        }
        // Done once the picture is shown and every sample due up to it has followed.
        if let Some((pictures, Some(key), Some(newest), measured)) = fresh(&lanes)
            && shows == Some(pictures)
        {
            let due = stored
                .iter()
                .filter(|(t, _)| *t >= key && *t <= newest)
                .count()
                + 1;
            if measured.len() >= due {
                break;
            }
        }
    }
    let epoch = lanes
        .iter()
        .find(|((_, e), _)| *e > before)
        .map(|(_, e)| e)
        .unwrap();
    assert_eq!(epoch.period, Some(100_000));
    let key = epoch.first_pts.unwrap();
    let seed = stored.iter().copied().rfind(|(t, _)| *t < key).unwrap();
    assert_eq!(
        epoch.first_tracks.as_deref().unwrap().first(),
        Some(&seed),
        "{epoch:?}"
    );
    let newest = epoch.newest_pts.unwrap();
    let expected: Vec<_> = std::iter::once(seed)
        .chain(
            stored
                .iter()
                .copied()
                .filter(|(t, _)| *t >= key && *t <= newest),
        )
        .collect();
    let mut got = epoch.measured.clone();
    got.sort();
    assert_eq!(got, expected);
    assert!(epoch.ends.is_empty(), "{epoch:?}");
}

fn has_analysis_capability(s: &Service, owner: &str) -> bool {
    let info: sw_api::Info = serde_json::from_value(get(s, owner, "/v0/info")).unwrap();
    info.capabilities.iter().any(|c| c == "analysis.v1")
}

/// With a detector model installed and the store ready, `/info` immediately lists `analysis.v1` (before any worker
/// loads a model), every Analysis v1 route answers with its documented status and schema, and live and recorded lanes
/// opened with `tracks: true` (as the web client's live and archive engines send them) are accepted and deliver
/// pictures.
#[test]
fn analysis_v1_capability_advertises_routes_and_tracks_lanes() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = analysed();
    // Listed immediately once the store is ready and models are installed, before any camera or worker load.
    assert!(has_analysis_capability(&s, &owner));

    let started = now_us();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    wait(40, "analysis running", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });
    let info: sw_api::Info = serde_json::from_value(get(&s, &owner, "/v0/info")).unwrap();
    for cap in [
        "video.configure",
        "footage.mirror",
        "coverage.summary",
        "playback.follow",
        "export.skip_gaps",
        "camera.states",
        "analysis.v1",
    ] {
        assert!(
            info.capabilities.iter().any(|c| c == cap),
            "missing capability {cap} in {:?}",
            info.capabilities
        );
    }

    // Script a walk so incidents, tracks, snapshots, preview pictures, activity and recorded footage all exist.
    let t0 = now_us() + SEC;
    script(&s, &[walk(t0, t0 + 6 * SEC)]);
    let ended_incident = wait(40, "the incident's end", || {
        incidents(&s, &owner, CAMERA_A)
            .into_iter()
            .find(|i| !i["end_us"].is_null())
    });
    let incident_id = ended_incident["id"].as_str().unwrap().to_owned();
    let track_id = ended_incident["track_ids"][0].as_str().unwrap().to_owned();
    let end_us = ended_incident["end_us"].as_i64().unwrap();
    let intervals = wait(20, "the recording to close", || {
        let c = coverage(&s, &owner, CAMERA_A, started);
        (c.last().is_some_and(|(_, end)| *end >= end_us - SEC) && now_us() > end_us + 5 * SEC)
            .then_some(c)
    });
    let (rec_start, rec_end) = intervals[0];

    // 1. Zones: PUT (create), GET collection, GET item, DELETE.
    let zone_id = "00000000-0000-4000-8000-00000000a001";
    create(
        &s,
        &owner,
        "zones",
        zone_id,
        &json!({"camera_id":CAMERA_A,"name":"Driveway","polygon":rect(0.1,0.1,0.9,0.9),"classes":[1]}),
    );
    let zones_page: sw_api::Page<sw_api::Item<sw_api::Zone>> =
        serde_json::from_value(get(&s, &owner, &format!("/v0/zones?camera_id={CAMERA_A}")))
            .unwrap();
    assert_eq!(zones_page.items.len(), 1);
    let zone_item: sw_api::Item<sw_api::Zone> =
        serde_json::from_value(get(&s, &owner, &format!("/v0/zones/{zone_id}"))).unwrap();
    assert_eq!(zone_item.value.name, "Driveway");
    delete_versioned(&s, &owner, &format!("/v0/zones/{zone_id}"));

    // 2. Masks: PUT (create), GET collection, GET item, DELETE.
    let mask_id = "00000000-0000-4000-8000-00000000a002";
    create(
        &s,
        &owner,
        "masks",
        mask_id,
        &json!({"camera_id":CAMERA_A,"name":"Tree","polygon":rect(0.0,0.0,0.2,0.2),"applies_to":"motion"}),
    );
    let masks_page: sw_api::Page<sw_api::Item<sw_api::Mask>> =
        serde_json::from_value(get(&s, &owner, &format!("/v0/masks?camera_id={CAMERA_A}")))
            .unwrap();
    assert_eq!(masks_page.items.len(), 1);
    let mask_item: sw_api::Item<sw_api::Mask> =
        serde_json::from_value(get(&s, &owner, &format!("/v0/masks/{mask_id}"))).unwrap();
    assert_eq!(mask_item.value.name, "Tree");
    delete_versioned(&s, &owner, &format!("/v0/masks/{mask_id}"));

    // 3. Installation analysis settings: GET and PUT.
    let analysis_raw = get(&s, &owner, "/v0/analysis");
    let analysis_item: sw_api::Item<sw_api::AnalysisSettings> =
        serde_json::from_value(analysis_raw.clone()).unwrap();
    assert_eq!(analysis_item.value.models.len(), 2);
    let mut updated_analysis = analysis_raw["value"].clone();
    updated_analysis.as_object_mut().unwrap().remove("models");
    put_versioned(&s, &owner, "/v0/analysis", &updated_analysis);

    // 4. Camera analysis settings & effective values: GET, PUT, GET effective.
    let cam_analysis_path = format!("/v0/cameras/{CAMERA_A}/analysis");
    let _: sw_api::Item<sw_api::CameraAnalysis> =
        serde_json::from_value(get(&s, &owner, &cam_analysis_path)).unwrap();
    put_versioned(&s, &owner, &cam_analysis_path, &json!({}));
    let _: sw_api::EffectiveAnalysis =
        serde_json::from_value(get(&s, &owner, &format!("{cam_analysis_path}/effective"))).unwrap();

    // 5. Incidents: GET list and GET item.
    let incidents_page: sw_api::IncidentPage = serde_json::from_value(get(
        &s,
        &owner,
        &format!("/v0/incidents?cameras={CAMERA_A}"),
    ))
    .unwrap();
    assert!(
        incidents_page
            .items
            .iter()
            .any(|i| i.id.as_str() == incident_id)
    );
    let incident_item: sw_api::IncidentItem =
        serde_json::from_value(get(&s, &owner, &format!("/v0/incidents/{incident_id}"))).unwrap();
    assert_eq!(incident_item.id.as_str(), incident_id);

    // 6. Tracks: GET /tracks/{id}?samples=true and GET /cameras/{id}/tracks.
    let track_detail: sw_api::TrackDetail = serde_json::from_value(get(
        &s,
        &owner,
        &format!("/v0/tracks/{track_id}?samples=true"),
    ))
    .unwrap();
    assert!(!track_detail.samples.unwrap_or_default().is_empty());
    let cam_tracks: sw_api::CameraTracks = serde_json::from_value(get(
        &s,
        &owner,
        &format!("/v0/cameras/{CAMERA_A}/tracks?start_us={rec_start}&end_us={rec_end}"),
    ))
    .unwrap();
    assert!(!cam_tracks.tracks.is_empty());

    // 7. Snapshot image: GET /snapshots/{id}.
    let snap_id = wait(10, "incident snapshot", || {
        let item: sw_api::IncidentItem =
            serde_json::from_value(get(&s, &owner, &format!("/v0/incidents/{incident_id}")))
                .unwrap();
        item.incident
            .snapshot
            .map(|snap| snap.id.as_str().to_owned())
    });
    let snap = s.request(
        "GET",
        &format!("/v0/snapshots/{snap_id}"),
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(snap.status, 200);
    assert_eq!(snap.header("content-type"), Some("image/webp"));
    assert!(snap.bytes.starts_with(b"RIFF"));

    // 8. Preview pictures: GET /cameras/{id}/pictures and GET /cameras/{id}/picture.
    let pictures = wait(15, "stored preview picture", || {
        let p: sw_api::Pictures = serde_json::from_value(get(
            &s,
            &owner,
            &format!(
                "/v0/cameras/{CAMERA_A}/pictures?start_us={started}&end_us={}",
                now_us() + 10 * SEC
            ),
        ))
        .unwrap();
        (!p.times_us.is_empty()).then_some(p)
    });
    let pic_at = i64::from(pictures.times_us[0]);
    let pic = s.request(
        "GET",
        &format!("/v0/cameras/{CAMERA_A}/picture?at_us={pic_at}"),
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(pic.status, 200);
    assert_eq!(pic.header("content-type"), Some("image/webp"));
    assert_eq!(
        pic.header("x-picture-us"),
        Some(pic_at.to_string().as_str())
    );
    assert!(pic.bytes.starts_with(b"RIFF"));

    // 9. Activity buckets and local days: GET /activity and GET /activity/days.
    let activity_start = started - 60 * SEC;
    let activity_end = now_us() + 60 * SEC;
    let activity: sw_api::Activity = serde_json::from_value(get(
        &s,
        &owner,
        &format!(
            "/v0/activity?cameras={CAMERA_A}&start_us={activity_start}&end_us={activity_end}&resolution_us=60000000"
        ),
    ))
    .unwrap();
    assert_eq!(activity.cameras.len(), 1);
    let today = jiff::tz::TimeZone::get(&info.timezone)
        .unwrap()
        .to_datetime(jiff::Timestamp::from_microsecond(now_us()).unwrap())
        .date()
        .to_string();
    let days: sw_api::ActivityDays = serde_json::from_value(get(
        &s,
        &owner,
        &format!("/v0/activity/days?cameras={CAMERA_A}&from={today}&to={today}"),
    ))
    .unwrap();
    assert_eq!(days.days.len(), 1);

    // 10. Live lane with `tracks: true`, matching `web/src/lib/sw/live-engine.ts`.
    let live_set = json!({
        "request": 1,
        "lanes": [{
            "lane": 1,
            "camera_id": CAMERA_A,
            "stream": "sub",
            "source": {"kind": "live"},
            "codecs": ["avc", "hevc"],
            "tracks": true
        }]
    });
    let instance = s.key();
    let mut live_ws = s.socket(
        &media_path(&instance, "live", &live_set),
        &owner,
        "sw.media.v0",
    );
    timeout(&live_ws, 10);
    assert_eq!(next_text(&mut live_ws).unwrap()["type"], "accepted");
    let mut live_pictures = 0usize;
    while live_pictures < 2 {
        if matches!(media_record(&mut live_ws).payload, Payload::Picture(_)) {
            live_pictures += 1;
        }
    }
    drop(live_ws);

    // 11. Recorded lane with `tracks: true`, matching `web/src/lib/sw/archive-engine.ts`.
    let recorded_set = json!({
        "request": 1,
        "lanes": [{
            "lane": 1,
            "camera_id": CAMERA_A,
            "stream": "main",
            "codecs": ["avc", "hevc"],
            "source": {"kind": "recorded", "range": {"start_us": rec_start, "end_us": rec_end}},
            "tracks": true
        }]
    });
    let instance = s.key();
    let mut archive_ws = s.socket(
        &media_path(&instance, "archive", &recorded_set),
        &owner,
        "sw.media.v0",
    );
    timeout(&archive_ws, 10);
    assert_eq!(next_text(&mut archive_ws).unwrap()["type"], "accepted");
    playback(
        &mut archive_ws,
        1,
        2,
        json!({"op": "play", "at_us": rec_start, "rate_quarters": 4}),
    );
    let mut archive_pictures = 0usize;
    while archive_pictures < 2 {
        match media(&mut archive_ws) {
            Media::Text(v) if v["type"] == "positioned" => {
                playback(
                    &mut archive_ws,
                    1,
                    3,
                    json!({"op": "credit", "for_request": 2, "pictures": 8}),
                );
            }
            Media::Text(v) => assert_eq!(v["type"], "accepted", "{v}"),
            Media::Record(r) => {
                if matches!(r.payload, Payload::Picture(_)) {
                    archive_pictures += 1;
                }
            }
        }
    }
}

/// `analysis.v1` follows configuration (`store ready && !models.is_empty()`): listed before any load completes, kept
/// listed through a model change, a failed load (where camera health reports `failed`) and a missing chosen model;
/// absent with no model installed, where `tracks: true` is still accepted on live and recorded lanes with a zero
/// detector period and no Tracks records.
#[test]
fn analysis_v1_capability_follows_installed_models_and_tracks_accepted_without_it() {
    let cam = Fakecam::start(&[]);
    let (s, owner) = analysed();
    // Listed right away with no cameras and no wait for a detector worker.
    assert!(has_analysis_capability(&s, &owner));

    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    wait(40, "analysis running", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });
    assert!(has_analysis_capability(&s, &owner));

    // A model change keeps analysis.v1 listed throughout.
    let set_model = |s: &Service, owner: &str, model: &str| {
        let mut settings = get(s, owner, "/v0/analysis")["value"].clone();
        settings.as_object_mut().unwrap().remove("models");
        settings["detector"]["model"] = json!(model);
        put_versioned(s, owner, "/v0/analysis", &settings);
    };
    set_model(&s, &owner, "fake@2");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        assert!(
            has_analysis_capability(&s, &owner),
            "analysis.v1 dropped during a model change"
        );
        let h = get(&s, &owner, &format!("/v0/cameras/{CAMERA_A}/health"));
        if h["value"]["analysis"]["model"] == "fake@2" {
            break;
        }
        assert!(Instant::now() < deadline, "model did not switch to fake@2");
        std::thread::sleep(Duration::from_millis(50));
    }

    // A failed model load leaves analysis.v1 listed and reports `failed` in the camera's health.
    let fail_marker = s.dir.path().join("test-analysis-fail-load");
    std::fs::write(&fail_marker, "fake@1\n").unwrap();
    set_model(&s, &owner, "fake@1");
    wait(20, "failed detector state", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("failed")).then_some(())
    });
    assert!(has_analysis_capability(&s, &owner));

    // Starting with a model that fails to load still lists analysis.v1 and reports `failed` in health.
    let (s_fail, owner_fail) = analysed();
    std::fs::write(s_fail.dir.path().join("test-analysis-fail-load"), "").unwrap();
    assert!(has_analysis_capability(&s_fail, &owner_fail));
    add_camera(&s_fail, &owner_fail, &cam, 1, CAMERA_A);
    wait(30, "initial load failure", || {
        (analysis_state(&s_fail, &owner_fail, CAMERA_A).as_deref() == Some("failed")).then_some(())
    });
    assert!(has_analysis_capability(&s_fail, &owner_fail));

    // With no model installed, analysis.v1 is absent, yet `tracks: true` is accepted on live and recorded lanes
    // and delivers pictures with a zero detector period and no Tracks records.
    let (mut s_none, owner_none) = {
        let mut s = Service::new();
        let (_, owner) = s.owner();
        (s, owner)
    };
    assert!(!has_analysis_capability(&s_none, &owner_none));
    let started = now_us();
    let continuous = json!([{"key": "mode", "value": "continuous"}]);
    add_camera_with(
        &s_none,
        &owner_none,
        &cam,
        1,
        CAMERA_A,
        continuous.clone(),
        continuous,
    );
    let intervals = wait(20, "recorded coverage without a model", || {
        let c = coverage(&s_none, &owner_none, CAMERA_A, started);
        c.first()
            .is_some_and(|(a, b)| b - a >= 2 * SEC)
            .then_some(c)
    });
    let (rec_start, rec_end) = intervals[0];
    assert!(!has_analysis_capability(&s_none, &owner_none));

    let live_set = json!({
        "request": 1,
        "lanes": [{
            "lane": 1,
            "camera_id": CAMERA_A,
            "stream": "sub",
            "source": {"kind": "live"},
            "codecs": ["avc", "hevc"],
            "tracks": true
        }]
    });
    let instance = s_none.key();
    let mut live_ws = s_none.socket(
        &media_path(&instance, "live", &live_set),
        &owner_none,
        "sw.media.v0",
    );
    timeout(&live_ws, 10);
    assert_eq!(next_text(&mut live_ws).unwrap()["type"], "accepted");
    let mut live_pics = 0usize;
    let mut live_timing = None;
    while live_pics < 2 {
        match media_record(&mut live_ws).payload {
            Payload::Sound(_) => panic!("sound on a lane that did not ask"),
            Payload::Timing {
                detector_period_us, ..
            } => live_timing = Some(detector_period_us),
            Payload::Picture(_) => live_pics += 1,
            Payload::Tracks { .. } => {
                panic!("unexpected Tracks record on live lane without analysis.v1")
            }
        }
    }
    assert_eq!(live_timing, Some(0));
    drop(live_ws);

    let recorded_set = json!({
        "request": 1,
        "lanes": [{
            "lane": 1,
            "camera_id": CAMERA_A,
            "stream": "main",
            "codecs": ["avc", "hevc"],
            "source": {"kind": "recorded", "range": {"start_us": rec_start, "end_us": rec_end}},
            "tracks": true
        }]
    });
    let instance = s_none.key();
    let mut archive_ws = s_none.socket(
        &media_path(&instance, "archive", &recorded_set),
        &owner_none,
        "sw.media.v0",
    );
    timeout(&archive_ws, 10);
    assert_eq!(next_text(&mut archive_ws).unwrap()["type"], "accepted");
    playback(
        &mut archive_ws,
        1,
        2,
        json!({"op": "play", "at_us": rec_start, "rate_quarters": 4}),
    );
    let mut archive_pics = 0usize;
    let mut archive_timing = None;
    while archive_pics < 2 {
        match media(&mut archive_ws) {
            Media::Text(v) if v["type"] == "positioned" => {
                playback(
                    &mut archive_ws,
                    1,
                    3,
                    json!({"op": "credit", "for_request": 2, "pictures": 8}),
                );
            }
            Media::Text(v) => assert_eq!(v["type"], "accepted", "{v}"),
            Media::Record(r) => match r.payload {
                Payload::Sound(_) => panic!("sound on a lane that did not ask"),
                Payload::Timing {
                    detector_period_us, ..
                } => archive_timing = Some(detector_period_us),
                Payload::Picture(_) => archive_pics += 1,
                Payload::Tracks { .. } => {
                    panic!("unexpected Tracks record on recorded lane without analysis.v1")
                }
            },
        }
    }
    assert_eq!(archive_timing, Some(0));

    // Without analysis.still listed, a lane that asks for operation 6 is refused with unsupported_feature, on the
    // first subscription (422 on the upgrade) and on a replacement.
    let info: sw_api::Info = serde_json::from_value(get(&s_none, &owner_none, "/v0/info")).unwrap();
    assert!(!info.capabilities.iter().any(|c| c == "analysis.still"));
    let mut still_set = recorded_set.clone();
    still_set["lanes"][0]["still"] = json!(true);
    let refused = s_none.try_socket(
        &media_path(&instance, "archive", &still_set),
        &owner_none,
        "sw.media.v0",
    );
    assert_eq!(refused.err(), Some(422));
    let mut replacement = still_set.clone();
    replacement["type"] = json!("subscribe");
    replacement["request"] = json!(9);
    replacement["lanes"][0]["lane"] = json!(2);
    archive_ws
        .send(tungstenite::Message::text(replacement.to_string()))
        .unwrap();
    let rejected = loop {
        if let Media::Text(v) = media(&mut archive_ws)
            && v["type"] == "rejected"
        {
            break v;
        }
    };
    assert_eq!(rejected["request"], 9, "{rejected}");
    assert_eq!(
        rejected["error"]["code"], "unsupported_feature",
        "{rejected}"
    );
}

/// A recorded lane that reached its binding's end and is draining its tracks accepts `credit` (replying `accepted`
/// without cutting off the drain) and `pause` (replying `accepted`, closing `ended` at the next poll with no Tracks
/// after the reply).
#[test]
fn a_draining_recorded_lane_accepts_credit_and_pause_while_draining_tracks() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = analysed();
    let continuous = json!([{"key": "mode", "value": "continuous"}]);
    add_camera_with(
        &s,
        &owner,
        &cam,
        1,
        CAMERA_A,
        continuous.clone(),
        continuous,
    );
    wait(40, "analysis running", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });
    let t0 = now_us() - SEC;
    script(&s, &[walk(t0, t0 + 60 * SEC)]);
    wait(20, "an active track", || {
        (!active(&s, &owner, "track").is_empty()).then_some(())
    });
    std::thread::sleep(Duration::from_secs(2));

    // Credit 1 per picture received, as ArchiveEngine does while presenting. Every credit is accepted,
    // no rejected arrives before closed(ended), and every stored sample up to the newest picture arrives.
    let bind_now = now_us();
    let range = json!({"start_us": bind_now - 2 * SEC, "end_us": bind_now + 5 * SEC});
    let set = json!({
        "request": 1,
        "lanes": [{
            "lane": 1,
            "camera_id": CAMERA_A,
            "stream": "sub",
            "source": {"kind": "recorded", "range": range},
            "codecs": ["avc", "hevc"],
            "tracks": true
        }]
    });
    let instance = s.key();
    let mut w = s.socket(
        &media_path(&instance, "archive", &set),
        &owner,
        "sw.media.v0",
    );
    timeout(&w, 10);
    assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");
    let mut request = 2u64;
    let play_req = request;
    playback(
        &mut w,
        1,
        play_req,
        json!({"op": "play", "at_us": bind_now - 2 * SEC, "rate_quarters": 4}),
    );

    let mut credits_sent = std::collections::BTreeSet::new();
    let mut credits_accepted = std::collections::BTreeSet::new();
    let mut first_pts: Option<i64> = None;
    let mut newest_pts: Option<i64> = None;
    let mut measured: Vec<(i64, uuid::Uuid)> = vec![];
    let mut tracks_after_last_pic = 0usize;
    loop {
        match media(&mut w) {
            Media::Text(v) => match v["type"].as_str().unwrap() {
                "positioned" => {
                    request += 1;
                    credits_sent.insert(request);
                    playback(
                        &mut w,
                        1,
                        request,
                        json!({"op": "credit", "for_request": play_req, "pictures": 16}),
                    );
                }
                "accepted" => {
                    credits_accepted.insert(v["request"].as_u64().unwrap());
                }
                "closed" => {
                    assert_eq!(v["reason"], "ended", "{v}");
                    break;
                }
                "rejected" => panic!("unexpected rejected while draining: {v}"),
                other => panic!("unexpected reply {other}: {v}"),
            },
            Media::Record(r) => match r.payload {
                Payload::Sound(_) => panic!("sound on a lane that did not ask"),
                Payload::Timing {
                    detector_period_us, ..
                } => assert_eq!(detector_period_us, 100_000),
                Payload::Picture(p) => {
                    first_pts.get_or_insert(p.pts_us);
                    newest_pts = Some(newest_pts.map_or(p.pts_us, |n| n.max(p.pts_us)));
                    tracks_after_last_pic = 0;
                    request += 1;
                    credits_sent.insert(request);
                    playback(
                        &mut w,
                        1,
                        request,
                        json!({"op": "credit", "for_request": play_req, "pictures": 1}),
                    );
                }
                Payload::Tracks { sample_us, entries } => {
                    tracks_after_last_pic += 1;
                    for entry in entries {
                        if matches!(entry.op, TrackOp::Measured(_)) {
                            measured.push((sample_us, uuid::Uuid::from_bytes(entry.id)));
                        }
                    }
                }
            },
        }
    }
    drop(w);
    assert_eq!(
        credits_accepted, credits_sent,
        "every credit while draining must be accepted"
    );
    assert!(
        tracks_after_last_pic > 0,
        "expected trailing Tracks records during the ended drain"
    );
    let (first_pts, newest_pts) = (first_pts.unwrap(), newest_pts.unwrap());
    // Wait until the samples up to newest_pts are stored, then compare with GET /cameras/{id}/tracks.
    let wait_until = newest_pts + 4 * SEC;
    if now_us() < wait_until {
        std::thread::sleep(Duration::from_micros((wait_until - now_us()) as u64));
    }
    let sidecar = get(
        &s,
        &owner,
        &format!(
            "/v0/cameras/{CAMERA_A}/tracks?start_us={first_pts}&end_us={}",
            newest_pts + 1
        ),
    );
    let mut expected: Vec<(i64, uuid::Uuid)> = vec![];
    for t in sidecar["tracks"].as_array().unwrap() {
        let id = uuid::Uuid::parse_str(t["id"].as_str().unwrap()).unwrap();
        for sample in t["samples"].as_array().unwrap() {
            let at = sample[0].as_i64().unwrap();
            if at >= first_pts && at <= newest_pts {
                expected.push((at, id));
            }
        }
    }
    expected.sort();
    assert!(!expected.is_empty(), "expected stored samples: {sidecar}");
    // Drop any seed sample older than first_pts before comparing [first_pts, newest_pts].
    let mut got: Vec<(i64, uuid::Uuid)> = measured
        .into_iter()
        .filter(|(at, _)| *at >= first_pts)
        .collect();
    got.sort();
    assert_eq!(got, expected);

    // Pause after the last picture while draining gets accepted, then closed(ended), with no Tracks after
    // the accepted reply.
    let bind_now = now_us();
    let range = json!({"start_us": bind_now - 2 * SEC, "end_us": bind_now + 5 * SEC});
    let set = json!({
        "request": 1,
        "lanes": [{
            "lane": 1,
            "camera_id": CAMERA_A,
            "stream": "sub",
            "source": {"kind": "recorded", "range": range},
            "codecs": ["avc", "hevc"],
            "tracks": true
        }]
    });
    let instance = s.key();
    let mut w = s.socket(
        &media_path(&instance, "archive", &set),
        &owner,
        "sw.media.v0",
    );
    timeout(&w, 10);
    assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");
    playback(
        &mut w,
        1,
        2,
        json!({"op": "play", "at_us": bind_now - 2 * SEC, "rate_quarters": 4}),
    );
    let mut pics = 0usize;
    loop {
        match media(&mut w) {
            Media::Text(v) if v["type"] == "positioned" => {
                playback(
                    &mut w,
                    1,
                    3,
                    json!({"op": "credit", "for_request": 2, "pictures": 64}),
                );
            }
            Media::Text(v) if v["type"] == "accepted" => {}
            Media::Text(v) => panic!("unexpected reply before pause: {v}"),
            Media::Record(r) => {
                if matches!(r.payload, Payload::Picture(_)) {
                    pics += 1;
                    // Once pictures start arriving, use a short read timeout to spot the end of the picture burst
                    // while the server is still sitting in the ~3 s settle drain.
                    if pics >= 5 {
                        w.get_ref()
                            .sock
                            .set_read_timeout(Some(Duration::from_millis(300)))
                            .unwrap();
                        break;
                    }
                }
            }
        }
    }
    // Drain the rest of the picture burst until 300 ms of quiet (server now waiting in b.ending).
    loop {
        match w.read() {
            Ok(tungstenite::Message::Binary(_)) => {}
            Ok(tungstenite::Message::Text(t)) => {
                let v: Value = serde_json::from_str(&t).unwrap();
                panic!("lane closed or replied before pause: {v}");
            }
            Ok(_) => {}
            Err(tungstenite::Error::Io(e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                break;
            }
            Err(e) => panic!("unexpected read error: {e}"),
        }
    }
    timeout(&w, 10);
    playback(&mut w, 1, 4, json!({"op": "pause"}));
    let mut pause_accepted = false;
    loop {
        match media(&mut w) {
            Media::Text(v) if v["type"] == "accepted" && v["request"] == 4 => {
                pause_accepted = true;
            }
            Media::Text(v) if v["type"] == "closed" => {
                assert!(pause_accepted, "closed arrived before pause accepted: {v}");
                assert_eq!(v["reason"], "ended", "{v}");
                break;
            }
            Media::Text(v) => panic!("unexpected reply after pause: {v}"),
            Media::Record(r) => {
                assert!(
                    !pause_accepted || !matches!(r.payload, Payload::Tracks { .. }),
                    "Tracks record arrived after pause accepted"
                );
            }
        }
    }
}

/// A lossy WebP's width and height from its `VP8 ` frame header (libwebp writes no `VP8X` for a picture without alpha).
fn webp_size(bytes: &[u8]) -> (u16, u16) {
    assert!(
        bytes.starts_with(b"RIFF") && &bytes[8..16] == b"WEBPVP8 ",
        "not a lossy WebP"
    );
    let le = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]) & 0x3fff;
    (le(26), le(28))
}

/// An object incident's snapshot names its subject crop, which `GET /snapshots/{id}?crop=subject` serves at the
/// size it advertises with the immutable caching; a motion incident (a box below the tracker's confidence floor,
/// painted so motion sees it) has no snapshot and so no crop.
#[test]
fn an_object_snapshot_serves_its_subject_crop_and_a_motion_incident_has_its_own() {
    let cam = Fakecam::start(&[]);
    let (s, owner) = analysed();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    wait(40, "analysis running", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });
    // A 64×90 walker: padded and grown to 16:9, its crop is 240×136 of the 640×360 picture.
    let t0 = now_us() + SEC;
    script(&s, &[walk(t0, t0 + 5 * SEC)]);
    let incident = wait(40, "the object incident's end", || {
        incidents(&s, &owner, CAMERA_A)
            .into_iter()
            .find(|i| i["kind"] == "object" && !i["end_us"].is_null() && !i["snapshot"].is_null())
    });
    let snapshot = &incident["snapshot"];
    let snap_id = snapshot["id"].as_str().unwrap().to_owned();
    let subject = &snapshot["subject"];
    assert!(subject.is_object(), "no subject crop: {incident}");
    let region = |k: &str| subject["region"][k].as_f64().unwrap();
    let (rx, ry, rw, rh) = (region("x"), region("y"), region("width"), region("height"));
    assert!(
        rx >= 0.0 && ry >= 0.0 && rx + rw <= 1.0 + 1e-6 && ry + rh <= 1.0 + 1e-6,
        "{subject}"
    );
    // The walker's box size is fixed, so the region is close to 240×136 (the tracker may smooth the box a little).
    let (pw, ph) = ((rw * 640.0).round() as u16, (rh * 360.0).round() as u16);
    assert!((214..=280).contains(&pw), "{subject}");
    assert!(
        (i32::from(pw) * 9 - i32::from(ph) * 16).abs() <= 32,
        "not 16:9: {subject}"
    );
    assert_eq!(subject["widths"], json!([pw.min(320)]));
    // The incident by id says the same.
    assert_eq!(
        get(
            &s,
            &owner,
            &format!("/v0/incidents/{}", incident["id"].as_str().unwrap())
        )["snapshot"]["subject"],
        *subject
    );

    let path = format!("/v0/snapshots/{snap_id}?crop=subject");
    let crop = s.request("GET", &path, &[("Authorization", &owner)], None);
    assert_eq!(crop.status, 200);
    assert_eq!(crop.header("content-type"), Some("image/webp"));
    assert_eq!(
        crop.header("cache-control"),
        Some("private, max-age=31536000, immutable")
    );
    let etag = format!("\"{snap_id}.subject.{pw}\"");
    assert_eq!(crop.header("etag"), Some(etag.as_str()));
    assert_eq!(webp_size(&crop.bytes), (pw, ph));
    let again = s.request(
        "GET",
        &path,
        &[("Authorization", &owner), ("If-None-Match", &etag)],
        None,
    );
    assert_eq!(again.status, 304);
    assert!(again.bytes.is_empty());
    // The whole picture is still there at both widths.
    let whole = s.request(
        "GET",
        &format!("/v0/snapshots/{snap_id}?width=200"),
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(whole.status, 200);
    assert_eq!(webp_size(&whole.bytes), (320, 180));

    // A painted box the tracker ignores (confidence under its 0.15 floor): motion only, after the object incident.
    let t1 = now_us() + SEC;
    let entries = json!([{"from_us":t1,"to_us":t1 + 4 * SEC,"from":[0.2, 0.5, 0.15, 0.3],"to":[0.6, 0.5, 0.15, 0.3],"confidence":0.05}]);
    let part = s.dir.path().join("test-analysis.part");
    std::fs::write(&part, entries.to_string()).unwrap();
    std::fs::rename(part, s.dir.path().join("test-analysis.json")).unwrap();
    let motion = wait(40, "a motion incident", || {
        get(
            &s,
            &owner,
            &format!("/v0/incidents?cameras={CAMERA_A}&kinds=motion"),
        )["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["start_us"].as_i64().unwrap() >= t1 - 3 * SEC)
            .cloned()
    });
    assert_eq!(motion["kind"], "motion");
    // Its snapshot is framed by the motion, and the detector looked: it recognised nothing.
    assert!(motion["snapshot"]["subject"].is_object(), "{motion}");
    assert_eq!(motion["detector_ran"], json!(true), "{motion}");
}

/// The camera's health analysis: state and model.
fn analysis_health(s: &Service, owner: &str, camera: &str) -> (Option<String>, Value) {
    let h = get(s, owner, &format!("/v0/cameras/{camera}/health"));
    (
        h["value"]["analysis"]["state"].as_str().map(str::to_owned),
        h["value"]["analysis"]["model"].clone(),
    )
}

/// The newest ended motion incident of the camera that started after `from_us`.
fn motion_after(s: &Service, owner: &str, camera: &str, from_us: i64) -> Option<Value> {
    get(
        s,
        owner,
        &format!("/v0/incidents?cameras={camera}&kinds=motion"),
    )["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["activity_start_us"].as_i64().unwrap() >= from_us && !i["end_us"].is_null())
        .cloned()
}

/// With the detector down (a model that fails to load), the camera is `failed` and its motion is still published:
/// a motion incident with its snapshot, marked `detector_ran: false`, that records nothing on a camera in incident
/// mode. A model change then brings the detector back.
#[test]
fn with_the_detector_down_motion_is_published_with_a_snapshot_and_marked() {
    let cam = Fakecam::start(&[]);
    let (s, owner) = analysed();
    std::fs::write(s.dir.path().join("test-analysis-fail-load"), "").unwrap();
    let started = now_us();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    wait(40, "the failed detector", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("failed")).then_some(())
    });
    assert_eq!(analysis_health(&s, &owner, CAMERA_A).1, Value::Null);
    // A walker, painted by the decoder: with no detector, it is plain motion.
    let t0 = now_us() + SEC;
    script(&s, &[walk(t0, t0 + 5 * SEC)]);
    let motion = wait(60, "a motion incident", || {
        motion_after(&s, &owner, CAMERA_A, t0 - SEC)
    });
    assert_eq!(motion["detector_ran"], json!(false), "{motion}");
    assert!(motion["track_ids"].as_array().unwrap().is_empty());
    let snapshot = motion["snapshot"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("no snapshot: {motion}"));
    assert!(motion["snapshot"]["subject"].is_object(), "{motion}");
    let image = s.request(
        "GET",
        &format!("/v0/snapshots/{snapshot}"),
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(image.status, 200);
    assert_eq!(image.header("content-type"), Some("image/webp"));
    let by_id = get(
        &s,
        &owner,
        &format!("/v0/incidents/{}", motion["id"].as_str().unwrap()),
    );
    assert_eq!(by_id["detector_ran"], json!(false));
    assert!(
        incidents(&s, &owner, CAMERA_A)
            .iter()
            .all(|i| i["kind"] == "motion"),
        "nothing recognised"
    );
    // Plain motion on a camera in incident mode recorded nothing.
    assert_eq!(coverage(&s, &owner, CAMERA_A, started), vec![]);
    assert_eq!(
        analysis_health(&s, &owner, CAMERA_A).0.as_deref(),
        Some("failed")
    );

    // Another model chosen: the detector loads (the camera's decoder kept going all along) and the camera runs.
    let mut settings = get(&s, &owner, "/v0/analysis")["value"].clone();
    settings.as_object_mut().unwrap().remove("models");
    settings["detector"]["model"] = json!("fake@2");
    std::fs::remove_file(s.dir.path().join("test-analysis-fail-load")).unwrap();
    put_versioned(&s, &owner, "/v0/analysis", &settings);
    wait(40, "the detector back", || {
        (analysis_health(&s, &owner, CAMERA_A) == (Some("running".to_owned()), json!("fake@2")))
            .then_some(())
    });
}

/// A camera Hidden before anything happens is analysed as an active one: its walk becomes a track
/// and an incident, published in the mirror and stored.
#[test]
fn a_hidden_camera_is_analysed_as_an_active_one() {
    let cam = Fakecam::start(&[]);
    let (s, owner) = analysed();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    assert_eq!(
        super::states::set_state(&s, &owner, CAMERA_A, "hidden").status,
        200
    );
    wait(40, "analysis running", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });
    script(&s, &[long_walk(120)]);
    let (id, _) = active_track(&s, &owner, CAMERA_A);
    let (open, _) = wait(20, "an active incident", || {
        active(&s, &owner, "incident").pop()
    });
    wait(20, "the incident in the store", || {
        incidents(&s, &owner, CAMERA_A)
            .iter()
            .any(|i| i["id"] == open.as_str())
            .then_some(())
    });
    assert_eq!(track(&s, &owner, &id)["id"], id.as_str());
}

/// Disabling a camera stops its analysis. Its live track ends `settings_changed` and its
/// open incident closes after the state change, as terminal changes; its incidents, tracks,
/// snapshots and coverage keep answering; its health has both streams disabled and analysis null. Made Hidden instead,
/// nothing of its analysis changes.
#[test]
fn disabling_a_camera_ends_its_track_and_incident_later_and_its_events_still_answer() {
    let cam = Fakecam::start(&[]);
    let (s, owner, id, _) = tracking(&cam);
    // Hidden: the track carries on.
    assert_eq!(
        super::states::set_state(&s, &owner, CAMERA_A, "hidden").status,
        200
    );
    std::thread::sleep(Duration::from_secs(2));
    assert!(
        active(&s, &owner, "track")
            .iter()
            .any(|(other, _)| *other == id)
    );
    assert_eq!(
        analysis_state(&s, &owner, CAMERA_A).as_deref(),
        Some("running")
    );
    let (open, _) = wait(20, "an active incident", || {
        active(&s, &owner, "incident").pop()
    });
    wait(20, "the open incident in the store", || {
        incidents(&s, &owner, CAMERA_A)
            .iter()
            .any(|i| i["id"] == open.as_str() && i["end_us"].is_null())
            .then_some(())
    });
    // Its snapshot is stored before the camera is disabled, so the snapshot read below always runs.
    wait(20, "the open incident's snapshot", || {
        let item = get(&s, &owner, &format!("/v0/incidents/{open}"));
        item["snapshot"]["id"].is_string().then_some(())
    });
    let started = now_us();
    assert_eq!(
        super::states::set_state(&s, &owner, CAMERA_A, "disabled").status,
        200
    );
    let stored = ended_track(&s, &owner, &id);
    assert_eq!(stored["end_reason"], "settings_changed", "{stored}");
    let incident = wait(30, "the incident's end", || {
        incidents(&s, &owner, CAMERA_A)
            .into_iter()
            .find(|i| i["id"] == open.as_str() && !i["end_us"].is_null())
    });
    wait(10, "the incident to leave the mirror", || {
        active(&s, &owner, "incident")
            .iter()
            .all(|(other, _)| *other != open)
            .then_some(())
    });
    // Its events, tracks, snapshot and coverage still answer.
    assert_eq!(track(&s, &owner, &id)["id"], id.as_str());
    let item = get(&s, &owner, &format!("/v0/incidents/{open}"));
    assert_eq!(item["id"], open.as_str(), "{incident}");
    // The snapshot it ended with (a better picture may have replaced the first while it was open).
    let snapshot = item["snapshot"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{item}"));
    let r = s.request(
        "GET",
        &format!("/v0/snapshots/{snapshot}"),
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(r.status, 200, "{}", r.json);
    assert!(
        r.header("Content-Type")
            .is_some_and(|t| t.starts_with("image/")),
        "{:?}",
        r.header("Content-Type")
    );
    assert!(!coverage(&s, &owner, CAMERA_A, started - 600 * SEC).is_empty());
    let health = wait(20, "the disabled health", || {
        let r = s.request(
            "GET",
            &format!("/v0/cameras/{CAMERA_A}/health"),
            &[("Authorization", &owner)],
            None,
        );
        (r.json["value"]["streams"]["main"]["state"] == "disabled"
            && r.json["value"]["analysis"].is_null())
        .then_some(r.json)
    });
    assert_eq!(
        health["value"]["streams"]["sub"]["state"], "disabled",
        "{health}"
    );
}

/// The stream settings of incident mode with a 2 s pre-roll and 3 s post-roll.
pub(super) fn incident_settings() -> Value {
    json!([{"key":"mode","value":"incidents"},{"key":"pre_roll_us","value":2*SEC},{"key":"post_roll_us","value":3*SEC}])
}

/// The newest ended incident of the camera whose activity started at or after `from_us`, once there is one.
pub(super) fn ended_after(s: &Service, owner: &str, camera: &str, from_us: i64) -> Value {
    wait(60, "an ended incident", || {
        incidents(s, owner, camera)
            .into_iter()
            .find(|i| !i["end_us"].is_null() && i["activity_start_us"].as_i64().unwrap() >= from_us)
    })
}

/// A camera with both streams in incident mode records an incident's whole range, `start_us` to `end_us`, on
/// both streams (at least the advertised range), and nothing outside it; the sub stream's coverage and export
/// answer for that range.
#[test]
fn j27_both_incident_mode_streams_record_an_incidents_range() {
    let cam = Fakecam::start(&[]);
    let (s, owner) = analysed();
    let started = now_us();
    add_camera_with(
        &s,
        &owner,
        &cam,
        1,
        CAMERA_A,
        incident_settings(),
        incident_settings(),
    );
    wait(40, "analysis running", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });
    let t0 = now_us() + SEC;
    script(&s, &[walk(t0, t0 + 6 * SEC)]);
    let incident = ended_after(&s, &owner, CAMERA_A, t0 - SEC);
    let (start_us, end_us) = (
        incident["start_us"].as_i64().unwrap(),
        incident["end_us"].as_i64().unwrap(),
    );
    wait(20, "both recordings to close", || {
        (now_us() > end_us + 5 * SEC).then_some(())
    });
    for stream in ["main", "sub"] {
        let intervals = stream_coverage(&s, &owner, CAMERA_A, stream, started);
        assert_eq!(intervals.len(), 1, "{stream}: {intervals:?}");
        let (rec_start, rec_end) = intervals[0];
        assert!(
            rec_start <= start_us && rec_start >= start_us - 3 * SEC,
            "{stream}: recording starts at {rec_start}, the incident at {start_us}"
        );
        // Up to the last picture at or before the window end: within a picture of it.
        assert!(
            rec_end >= end_us - SEC / 4 && rec_end <= end_us + 4 * SEC,
            "{stream}: recording ends at {rec_end}, the incident at {end_us}"
        );
    }
    // The sub stream's footage of the incident exports, from its key at or before the incident's start.
    let r = s.request(
        "GET",
        &format!("/v0/cameras/{CAMERA_A}/export?stream=sub&start_us={start_us}&end_us={end_us}"),
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(r.status, 200, "{}", r.json);
    let exported = |h: &str| r.header(h).unwrap().parse::<i64>().unwrap();
    assert!(exported("X-Start-Us") <= start_us);
    assert!(exported("X-End-Us") >= end_us - SEC / 4);
    assert!(!r.bytes.is_empty());
}

/// The sub stream's mode changed from continuous to incidents while an incident is open, on a camera analysed
/// on its main stream (so the change leaves analysis and the incident alone). The sub stream's new recording takes
/// the open incident at once and stops after it, as the main stream's does; the main stream's recording, which took
/// the incident from its start, goes on unbroken through the change.
#[test]
fn j27_a_sub_stream_mode_change_during_an_open_incident_records_the_rest_of_it() {
    let cam = Fakecam::start(&[]);
    let (s, owner) = analysed();
    add_camera_with(
        &s,
        &owner,
        &cam,
        1,
        CAMERA_A,
        incident_settings(),
        json!([{"key":"mode","value":"continuous"}]),
    );
    put_versioned(
        &s,
        &owner,
        &format!("/v0/cameras/{CAMERA_A}/analysis"),
        &json!({"source": "main"}),
    );
    wait(40, "analysis running", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });
    let started = now_us();
    let t0 = now_us() + SEC;
    let t1 = t0 + 20 * SEC;
    script(&s, &[walk(t0, t1)]);
    let (incident_id, _) = wait(30, "an active incident", || {
        active(&s, &owner, "incident").pop()
    });
    // The sub stream to incident mode while the incident is open.
    let path = format!("/v0/cameras/{CAMERA_A}");
    let mut camera = get(&s, &owner, &path)["value"].clone();
    camera["settings"]["sub"] = incident_settings();
    put_versioned(&s, &owner, &path, &camera);
    let changed = now_us();
    assert!(changed < t1 - 10 * SEC, "the change came too late to test");
    let ended = wait(60, "the incident's end", || {
        incidents(&s, &owner, CAMERA_A)
            .into_iter()
            .find(|i| i["id"] == incident_id.as_str() && !i["end_us"].is_null())
    });
    let (start_us, end_us) = (
        ended["start_us"].as_i64().unwrap(),
        ended["end_us"].as_i64().unwrap(),
    );
    assert!(start_us < changed, "the incident was open at the change");
    wait(20, "the recordings to close", || {
        (now_us() > end_us + 8 * SEC).then_some(())
    });
    // Main: one recording, the incident's range.
    let main = coverage(&s, &owner, CAMERA_A, started - 30 * SEC);
    assert_eq!(main.len(), 1, "main: {main:?}");
    assert!(
        main[0].0 <= start_us && main[0].1 >= end_us - SEC / 4 && main[0].1 <= end_us + 4 * SEC,
        "main {main:?}, the incident {start_us} to {end_us}"
    );
    // Sub: the continuous recording up to the change, going on as the incident's (a recording edit keeps the lane and
    // the recording carries on; before, a new lane's recording started soon after the change) to the incident's end,
    // and nothing after.
    let sub = stream_coverage(&s, &owner, CAMERA_A, "sub", changed);
    let (last_start, last_end) = *sub.last().unwrap_or_else(|| panic!("sub: nothing"));
    assert!(
        last_start <= changed + 6 * SEC,
        "sub {sub:?}: the incident recorded from soon after the change at {changed}"
    );
    assert!(
        last_end >= end_us - SEC / 4 && last_end <= end_us + 4 * SEC,
        "sub {sub:?}: recording ends at the incident's end, {end_us}"
    );
}

/// The stream's reconnect count and state, from the camera's health.
pub(super) fn stream_health(
    s: &Service,
    owner: &str,
    camera: &str,
    stream: &str,
) -> (Value, Value) {
    let h = get(s, owner, &format!("/v0/cameras/{camera}/health"));
    let st = &h["value"]["streams"][stream];
    (st["reconnects"].clone(), st["state"].clone())
}

/// On a camera analysed on its sub stream, both streams in incident mode, the main stream's
/// pre-roll raised from 2 s to 25 s. Both lanes are kept (no new camera session: a roll edit builds no lane
/// again, and before edits applied in place, only the main stream's was; analysis untouched) and the sub stream's ring
/// takes the new reach in place, so once it has filled, the sub stream records an incident from its advertised start,
/// 25 s before the activity, where its own 1 s pre-roll would have kept 12 s.
#[test]
fn j27_a_main_pre_roll_increase_reaches_the_sub_streams_ring_in_place() {
    let cam = Fakecam::start(&[]);
    let (s, owner) = analysed();
    add_camera_with(
        &s,
        &owner,
        &cam,
        1,
        CAMERA_A,
        incident_settings(),
        json!([{"key":"mode","value":"incidents"},{"key":"pre_roll_us","value":SEC},{"key":"post_roll_us","value":3*SEC}]),
    );
    wait(40, "analysis running", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });
    wait(20, "both streams live", || {
        (stream_health(&s, &owner, CAMERA_A, "main").1 == "live"
            && stream_health(&s, &owner, CAMERA_A, "sub").1 == "live")
            .then_some(())
    });
    // The camera sessions so far (each lane's RTSP PLAY), two lanes' worth: what one lane's build costs.
    let plays = || requests(&cam, "rtsp-PLAY");
    let built = plays();
    assert!(built >= 2 && built % 2 == 0, "{built} plays for two lanes");
    let path = format!("/v0/cameras/{CAMERA_A}");
    let mut camera = get(&s, &owner, &path)["value"].clone();
    camera["settings"]["main"] = json!([{"key":"mode","value":"incidents"},{"key":"pre_roll_us","value":25*SEC},{"key":"post_roll_us","value":3*SEC}]);
    put_versioned(&s, &owner, &path, &camera);
    // The rings fill: 25 s of pre-roll and a few seconds for the cue to come.
    std::thread::sleep(Duration::from_secs(32));
    let t0 = now_us();
    script(&s, &[walk(t0, t0 + 5 * SEC)]);
    let incident = ended_after(&s, &owner, CAMERA_A, t0 - SEC);
    let (start_us, end_us) = (
        incident["start_us"].as_i64().unwrap(),
        incident["end_us"].as_i64().unwrap(),
    );
    assert_eq!(
        incident["activity_start_us"].as_i64().unwrap() - start_us,
        25 * SEC,
        "the new pre-roll"
    );
    wait(20, "the recordings to close", || {
        (now_us() > end_us + 5 * SEC).then_some(())
    });
    for stream in ["main", "sub"] {
        let intervals = stream_coverage(&s, &owner, CAMERA_A, stream, start_us - 10 * SEC);
        let covering = intervals
            .iter()
            .find(|(a, b)| *a <= start_us && *b >= end_us - SEC / 4);
        assert!(
            covering.is_some(),
            "{stream} {intervals:?}: the incident {start_us} to {end_us}"
        );
    }
    assert_eq!(plays(), built, "both sessions kept");
}

/// On a camera analysed on its sub stream, the main stream in incident mode, the sub stream's mode
/// changed from continuous to incidents while an incident is open. The change keeps the analysed lane, so
/// analysis goes on and the incident stays open across it (before, the camera was added to analysis again and the
/// incident closed); the walker then leaves, and the main stream's recording ends with the incident (a quiet stretch
/// with no footage follows), and the next incident, after the quiet stretch, records wholly on
/// main: no stray `End` cuts it short.
#[test]
fn item2_a_mode_change_on_the_analysed_stream_keeps_the_incident_and_the_next_records_on_main() {
    let cam = Fakecam::start(&[]);
    let (s, owner) = analysed();
    add_camera_with(
        &s,
        &owner,
        &cam,
        1,
        CAMERA_A,
        incident_settings(),
        json!([{"key":"mode","value":"continuous"}]),
    );
    wait(40, "analysis running", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });
    let t0 = now_us() + SEC;
    script(&s, &[walk(t0, t0 + 30 * SEC)]);
    let (first_id, _) = wait(30, "an active incident", || {
        active(&s, &owner, "incident").pop()
    });
    let path = format!("/v0/cameras/{CAMERA_A}");
    let mut camera = get(&s, &owner, &path)["value"].clone();
    camera["settings"]["sub"] = incident_settings();
    put_versioned(&s, &owner, &path, &camera);
    std::thread::sleep(Duration::from_secs(3));
    assert!(
        active(&s, &owner, "incident")
            .iter()
            .any(|(id, _)| *id == first_id),
        "the incident stays open across the change"
    );
    script(&s, &[]);
    let first = wait(20, "the first incident's end", || {
        incidents(&s, &owner, CAMERA_A)
            .into_iter()
            .find(|i| i["id"] == first_id.as_str() && !i["end_us"].is_null())
    });
    let range = |i: &Value| {
        (
            i["start_us"].as_i64().unwrap(),
            i["end_us"].as_i64().unwrap(),
        )
    };
    let (a0, a1) = range(&first);
    // A quiet stretch: the next walk starts 15 s after the first incident's end.
    let wait_until = |at: i64| {
        let left = at - now_us();
        if left > 0 {
            std::thread::sleep(Duration::from_micros(left as u64));
        }
    };
    wait_until(a1 + 15 * SEC);
    let t2 = now_us();
    script(&s, &[walk(t2, t2 + 6 * SEC)]);
    let next = ended_after(&s, &owner, CAMERA_A, t2 - SEC);
    let (b0, b1) = range(&next);
    assert!(b0 > a1 + 10 * SEC, "the first {first}, the next {next}");
    assert_eq!(
        incidents(&s, &owner, CAMERA_A).len(),
        2,
        "only the two incidents"
    );
    wait_until(b1 + 5 * SEC);
    let main = coverage(&s, &owner, CAMERA_A, a0 - 10 * SEC);
    let covered = |from: i64, to: i64| {
        main.iter()
            .any(|(start, end)| *start <= from && *end >= to - SEC / 4)
    };
    assert!(
        covered(a0, a1),
        "main {main:?}: the first incident {a0} to {a1}"
    );
    assert!(
        covered(b0, b1),
        "main {main:?}: the next incident {b0} to {b1}"
    );
    // Main's first recording stopped: no footage in the quiet stretch, from the first's end and its post-roll to the
    // next's start.
    let (quiet_from, quiet_to) = (a1 + 4 * SEC, b0 - SEC);
    assert!(
        main.iter()
            .all(|(start, end)| *end <= quiet_from || *start >= quiet_to),
        "main {main:?}: footage between {quiet_from} and {quiet_to}"
    );
    // Main stopped after the next incident: nothing past its end and the post-roll.
    assert!(
        main.last().unwrap().1 <= b1 + 4 * SEC,
        "main {main:?}: still recording after {b1}"
    );
}

#[test]
fn left_object_and_object_removed_end_to_end() {
    let cam = Fakecam::start(&[]);
    let (s, owner) = analysed();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    wait(40, "analysis running", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });

    // Capability advertised when analysis is available.
    let info = get(&s, &owner, "/v0/info");
    assert!(
        info["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "incidents.left_objects"),
        "expected incidents.left_objects capability: {}",
        info["capabilities"]
    );

    // Create a watched zone (left_objects: true) without rebuilding the step.
    let zone_id = "00000000-0000-4000-8000-0000000000e1";
    let r = s.request(
        "PUT",
        &format!("/v0/zones/{zone_id}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({
            "camera_id": CAMERA_A,
            "name": "Porch",
            "polygon": [
                {"x": 0.1, "y": 0.1},
                {"x": 0.9, "y": 0.1},
                {"x": 0.9, "y": 0.9},
                {"x": 0.1, "y": 0.9}
            ],
            "classes": [],
            "left_objects": true
        })),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    assert_eq!(r.json["value"]["left_objects"], true);

    // Give the runtime a moment to apply the zone and prime the background reference.
    std::thread::sleep(Duration::from_secs(3));

    // Script a brief approach beside the parcel's spot, then an undetected static parcel
    // (confidence 0.0 -> painted on luma, filtered out by min_confidence).
    let t_appear = now_us();
    let entries = json!([
        {
            "from_us": t_appear,
            "to_us": t_appear + 2 * SEC,
            "from": [0.13, 0.30, 0.12, 0.16],
            "to": [0.13, 0.30, 0.12, 0.16],
            "confidence": 0.0,
            "class": 1
        },
        {
            "from_us": t_appear + 2 * SEC,
            "to_us": t_appear + 300 * SEC,
            "from": [0.25, 0.30, 0.12, 0.16],
            "to": [0.25, 0.30, 0.12, 0.16],
            "confidence": 0.0,
            "class": 1
        }
    ]);
    let path = s.dir.path().join("test-analysis.json");
    let part = s.dir.path().join("test-analysis.part");
    std::fs::write(&part, entries.to_string()).unwrap();
    std::fs::rename(&part, &path).unwrap();

    // Wait for left_object incident after the 30 s hold.
    let left_item = wait(50, "left_object incident", || {
        let list = get(
            &s,
            &owner,
            &format!("/v0/incidents?cameras={CAMERA_A}&kinds=left_object"),
        );
        list["items"].as_array().unwrap().first().cloned()
    });
    assert_eq!(left_item["kind"], "left_object");
    assert_eq!(left_item["zone_ids"], json!([zone_id]));
    assert_eq!(left_item["with_person"], false);
    assert!(
        left_item["detector_ran"].is_null(),
        "left_object detector_ran must be null: {left_item}"
    );
    assert!(left_item["region"]["width"].as_f64().unwrap() > 0.05);
    assert!(
        left_item["activity_end_us"].as_i64().unwrap()
            - left_item["activity_start_us"].as_i64().unwrap()
            >= 29 * SEC,
        "left_object should start at appearance, not hold end: {left_item}"
    );
    let snap_id = left_item["snapshot"]["id"]
        .as_str()
        .expect("left_object snapshot");
    let subject = s.request(
        "GET",
        &format!("/v0/snapshots/{snap_id}?crop=subject"),
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(subject.status, 200, "subject crop must exist");

    // Default GET /v0/incidents (no kinds) must omit left_object.
    let default_items = incidents(&s, &owner, CAMERA_A);
    assert!(
        default_items.iter().all(|i| i["kind"] != "left_object"),
        "default incidents must omit left_object: {default_items:?}"
    );

    // Restart cleanly while the parcel is still sitting in the zone: persisted watched-zone state
    // must restore so taking the parcel away emits object_removed and never left_object for the floor.
    let mut s = s;
    s.restart(true);
    wait(40, "analysis running after restart", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });
    std::thread::sleep(Duration::from_secs(3));

    // Approach beside the still-present parcel for 2 s, then remove the parcel.
    let t_pickup = now_us();
    let pickup_entries = json!([
        {
            "from_us": t_appear + 2 * SEC,
            "to_us": t_pickup + 2 * SEC,
            "from": [0.25, 0.30, 0.12, 0.16],
            "to": [0.25, 0.30, 0.12, 0.16],
            "confidence": 0.0,
            "class": 1
        },
        {
            "from_us": t_pickup,
            "to_us": t_pickup + 2 * SEC,
            "from": [0.13, 0.30, 0.12, 0.16],
            "to": [0.13, 0.30, 0.12, 0.16],
            "confidence": 0.0,
            "class": 1
        }
    ]);
    std::fs::write(&part, pickup_entries.to_string()).unwrap();
    std::fs::rename(&part, &path).unwrap();

    let removed_item = wait(55, "object_removed incident", || {
        let list = get(
            &s,
            &owner,
            &format!("/v0/incidents?cameras={CAMERA_A}&kinds=object_removed"),
        );
        list["items"].as_array().unwrap().first().cloned()
    });
    assert_eq!(removed_item["kind"], "object_removed");
    assert_eq!(removed_item["zone_ids"], json!([zone_id]));
    assert_eq!(removed_item["with_person"], false);
    assert!(
        removed_item["detector_ran"].is_null(),
        "object_removed detector_ran must be null: {removed_item}"
    );
    assert!(removed_item["region"]["width"].as_f64().unwrap() > 0.05);

    // No spurious second left_object incident for the revealed floor after restart.
    let left_after = get(
        &s,
        &owner,
        &format!("/v0/incidents?cameras={CAMERA_A}&kinds=left_object"),
    );
    assert_eq!(
        left_after["items"].as_array().unwrap().len(),
        1,
        "revealed floor after restart must not raise a second left_object: {left_after}"
    );
}
