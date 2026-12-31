//! Camera states against the running binary: the state route and its preconditions, the list filter, the
//! backup schemas, Hidden in the catalog and the mirror, and Disabled for live lanes, exports, coverage, health and
//! recording.
use super::Service;
use super::api::Simulator;
use super::review1::{
    CAMERA_A, CAMERA_B, events, footage_bytes, media_path, next_text, recording, seed_frames,
    still_writing, timeout,
};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// Set a camera's state with its current ETag, as an admin.
pub fn set_state(s: &Service, owner: &str, camera: &str, state: &str) -> super::api::Reply {
    let path = format!("/v0/cameras/{camera}");
    let current = s.request("GET", &path, &[("Authorization", owner)], None);
    assert_eq!(current.status, 200, "{}", current.json);
    let tag = current.header("ETag").unwrap().to_owned();
    s.request(
        "PUT",
        &format!("{path}/state"),
        &[("Authorization", owner), ("If-Match", &tag)],
        Some(&json!({"state": state})),
    )
}

/// A camera enabled with no endpoints: nothing is ingested, and its footage plays.
fn bare(s: &Service, owner: &str, id: &str, name: &str) {
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{id}"),
        &[("Authorization", owner), ("If-None-Match", "*")],
        Some(&json!({"name":name,"enabled":true,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
}

fn wait<T>(seconds: u64, what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[test]
fn put_state_answers_each_precondition_and_a_no_op_with_the_unchanged_version() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    bare(&s, &owner, CAMERA_A, "Camera A");
    let path = format!("/v0/cameras/{CAMERA_A}/state");
    let current = s.request(
        "GET",
        &format!("/v0/cameras/{CAMERA_A}"),
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(current.json["value"]["state"], "active");
    let version = current.json["version"].as_u64().unwrap();
    let tag = format!("\"{version}\"");
    let put = |headers: &[(&str, &str)], body: Value| {
        let mut all = vec![("Authorization", owner.as_str())];
        all.extend_from_slice(headers);
        s.request("PUT", &path, &all, Some(&body))
    };
    let hidden = json!({"state":"hidden"});
    let code = |r: &super::api::Reply| (r.status, r.json["code"].as_str().unwrap_or("").to_owned());
    // Missing, and If-None-Match alone: 428.
    assert_eq!(
        code(&put(&[], hidden.clone())),
        (428, "precondition_required".into())
    );
    assert_eq!(
        code(&put(&[("If-None-Match", "*")], hidden.clone())),
        (428, "precondition_required".into())
    );
    // Malformed, a list, a wildcard and both headers: 400.
    for headers in [
        vec![("If-Match", "1")],
        vec![("If-Match", "\"1\", \"2\"")],
        vec![("If-Match", "*")],
        vec![("If-Match", tag.as_str()), ("If-None-Match", "*")],
    ] {
        assert_eq!(
            code(&put(&headers, hidden.clone())),
            (400, "malformed".into()),
            "{headers:?}"
        );
    }
    // A weak validator and a stale version: 412.
    let weak = format!("W/{tag}");
    assert_eq!(
        code(&put(&[("If-Match", &weak)], hidden.clone())),
        (412, "stale_version".into())
    );
    let stale = format!("\"{}\"", version + 3);
    assert_eq!(
        code(&put(&[("If-Match", &stale)], hidden.clone())),
        (412, "stale_version".into())
    );
    // A camera no one has: 412 for the admin.
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{CAMERA_B}/state"),
        &[("Authorization", &owner), ("If-Match", "\"1\"")],
        Some(&hidden),
    );
    assert_eq!(code(&r), (412, "stale_version".into()));
    // An unknown state is 422; another field or no state is 400.
    assert_eq!(
        code(&put(&[("If-Match", &tag)], json!({"state":"retired"}))),
        (422, "invalid_value".into())
    );
    assert_eq!(
        code(&put(
            &[("If-Match", &tag)],
            json!({"state":"hidden","enabled":true})
        )),
        (400, "malformed".into())
    );
    // The current state changes nothing: 200, the same item, X-Resource-Version the unchanged version.
    let same = put(&[("If-Match", &tag)], json!({"state":"active"}));
    assert_eq!(same.status, 200, "{}", same.json);
    assert_eq!(
        same.header("X-Resource-Version"),
        Some(version.to_string().as_str())
    );
    assert_eq!(same.json, current.json);
    // A change: 200 with the next version, the catalog following.
    let changed = put(&[("If-Match", &tag)], hidden.clone());
    assert_eq!(changed.status, 200, "{}", changed.json);
    assert_eq!(
        changed.header("X-Resource-Version"),
        Some((version + 1).to_string().as_str())
    );
    assert_eq!(changed.json["value"]["state"], "hidden");
    assert_eq!(changed.json["value"]["enabled"], true);
    let catalog = s.request(
        "GET",
        "/v0/catalog?limit=10",
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(catalog.json["items"][0]["value"]["state"], "hidden");
    // An integration key with both grants on the camera may not change it.
    let session = s.request("GET", "/v0/session", &[("Authorization", &owner)], None);
    let idempotency = s.key();
    let r = s.request(
        "POST",
        "/v0/keys",
        &[("Authorization", &owner), ("Idempotency-Key", &idempotency)],
        Some(
            &json!({"user_id":session.json["user_id"],"name":"Camera A only","expires_us":null,
            "grants":[{"camera_id":CAMERA_A,"live":true,"playback":true}]}),
        ),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let key = format!("Bearer {}", r.json["token"].as_str().unwrap());
    let r = s.request(
        "PUT",
        &path,
        &[("Authorization", &key), ("If-Match", "\"2\"")],
        Some(&json!({"state":"active"})),
    );
    assert_eq!(r.status, 403, "{}", r.json);
}

#[test]
fn the_state_filter_lists_by_state_and_is_bound_into_the_cursor() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    bare(&s, &owner, CAMERA_A, "Camera A");
    bare(&s, &owner, CAMERA_B, "Camera B");
    let third = "cccccccc-0000-4000-8000-0000000000c3";
    bare(&s, &owner, third, "Camera C");
    assert_eq!(set_state(&s, &owner, CAMERA_A, "hidden").status, 200);
    assert_eq!(set_state(&s, &owner, CAMERA_B, "disabled").status, 200);
    let get = |path: &str| s.request("GET", path, &[("Authorization", owner.as_str())], None);
    let ids = |r: &super::api::Reply| -> Vec<String> {
        r.json["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["id"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(ids(&get("/v0/catalog?state=hidden")), [CAMERA_A]);
    assert_eq!(ids(&get("/v0/cameras?state=disabled")), [CAMERA_B]);
    assert_eq!(ids(&get("/v0/catalog")).len(), 3);
    let first = get("/v0/catalog?state=disabled,hidden,hidden&limit=1");
    assert_eq!(first.status, 200, "{}", first.json);
    let cursor = first.json["next_cursor"].as_str().unwrap().to_owned();
    let second = get(&format!(
        "/v0/catalog?state=hidden,disabled&limit=1&cursor={cursor}"
    ));
    assert_eq!(second.status, 200, "{}", second.json);
    let mut both = [ids(&first), ids(&second)].concat();
    both.sort();
    assert_eq!(both, [CAMERA_A, CAMERA_B]);
    for other in ["state=active&", ""] {
        let r = get(&format!("/v0/catalog?{other}limit=1&cursor={cursor}"));
        assert_eq!(
            (r.status, r.json["code"].clone()),
            (400, json!("invalid_cursor")),
            "{other}"
        );
    }
    let r = get("/v0/cameras?state=retired");
    assert_eq!(
        (r.status, r.json["code"].clone()),
        (422, json!("invalid_value"))
    );
}

#[test]
fn configuration_schema_1_carries_each_state_and_schema_0_stays_as_it_was() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    bare(&s, &owner, CAMERA_A, "Camera A");
    let get = |schema: &str| {
        let r = s.request(
            "GET",
            &format!("/v0/configuration{schema}"),
            &[("Authorization", owner.as_str())],
            None,
        );
        assert_eq!(r.status, 200, "{schema}");
        (
            r.header("ETag").unwrap().to_owned(),
            String::from_utf8(r.bytes).unwrap(),
        )
    };
    let (_, before) = get("");
    assert!(!before.contains("state"), "{before}");
    assert_eq!(set_state(&s, &owner, CAMERA_A, "hidden").status, 200);
    // Schema 0 is unchanged byte for byte by a state that enabled does not show.
    assert_eq!(get("").1, before);
    assert_eq!(get("?schema=0").1, before);
    let (_, schema1) = get("?schema=1");
    assert!(schema1.contains("schema_version = 1"), "{schema1}");
    assert!(schema1.contains("state = \"hidden\""), "{schema1}");
    // Schema 2 exists; a schema this server doesn't know is refused.
    let r = s.request(
        "GET",
        "/v0/configuration?schema=3",
        &[("Authorization", owner.as_str())],
        None,
    );
    assert_eq!(r.status, 422);
    let import = |text: &str| {
        let (tag, _) = get("");
        s.request_text(
            "PUT",
            "/v0/configuration",
            &[("Authorization", owner.as_str()), ("If-Match", &tag)],
            Some(("application/toml", text)),
        )
    };
    // A schema-0 import keeps Hidden; a schema-1 import sets each state.
    assert_eq!(import(&before).status, 200);
    let state = || {
        s.request(
            "GET",
            &format!("/v0/cameras/{CAMERA_A}"),
            &[("Authorization", owner.as_str())],
            None,
        )
        .json["value"]["state"]
            .clone()
    };
    assert_eq!(state(), "hidden");
    assert_eq!(set_state(&s, &owner, CAMERA_A, "active").status, 200);
    assert_eq!(import(&schema1).status, 200);
    assert_eq!(state(), "hidden");
    // A schema-1 entry whose state and enabled disagree: 400 malformed naming the camera in its field (never in the
    // prose), nothing changed.
    let bad = schema1.replace("state = \"hidden\"", "state = \"disabled\"");
    let r = import(&bad);
    assert_eq!(r.status, 400, "{}", r.json);
    assert_eq!(r.json["code"], "malformed");
    assert!(
        !r.json["message"].as_str().unwrap().contains(CAMERA_A),
        "{}",
        r.json
    );
    assert_eq!(r.json["field"], format!("cameras.{CAMERA_A}.state"));
    assert_eq!(state(), "hidden");
}

/// Hidden changes the catalog only: the catalog and camera upserts come in one mirror transaction, and recording and
/// playback carry on.
#[test]
fn hidden_is_carried_by_the_catalog_and_the_mirror_and_recording_and_playback_carry_on() {
    let sim = Simulator::new(1);
    let mut s = Service::new();
    let (_, owner) = s.owner();
    recording(&mut s, &sim);
    let cameras = s.request("GET", "/v0/cameras", &[("Authorization", &owner)], None);
    let id = cameras.json["items"][0]["id"].as_str().unwrap().to_owned();
    let (_, path) = events(&s, &owner);
    let mut w = s.socket(&path, &owner, "sw.events.v0");
    timeout(&w, 15);
    assert_eq!(set_state(&s, &owner, &id, "hidden").status, 200);
    let changes = loop {
        let message = w.read().unwrap();
        let Ok(text) = message.to_text() else {
            continue;
        };
        let event: Value = serde_json::from_str(text).unwrap();
        if event["type"] != "transaction" {
            continue;
        }
        let changes = event["changes"].as_array().unwrap().clone();
        if changes
            .iter()
            .any(|c| c["entry"]["resource"]["kind"] == "catalog" && c["entry"]["id"] == id.as_str())
        {
            break changes;
        }
    };
    let data = |kind: &str| {
        changes
            .iter()
            .find(|c| c["entry"]["resource"]["kind"] == kind)
            .map(|c| c["entry"]["resource"]["data"].clone())
            .unwrap_or_else(|| panic!("no {kind} in {changes:?}"))
    };
    assert_eq!(data("catalog")["state"], "hidden");
    assert_eq!(data("catalog")["enabled"], true);
    assert_eq!(data("camera")["state"], "hidden");
    // Recording carries on, and the footage plays and exports.
    still_writing(&s);
    let now = s
        .request("GET", "/v0/info", &[("Authorization", &owner)], None)
        .json["now_us"]
        .as_i64()
        .unwrap();
    let coverage = s.request(
        "GET",
        &format!(
            "/v0/cameras/{id}/coverage?stream=main&start_us={}&end_us={now}",
            now - 600_000_000
        ),
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(coverage.status, 200, "{}", coverage.json);
    let run = &coverage.json["items"][0];
    let (start, end) = (
        run["start_us"].as_i64().unwrap(),
        run["end_us"].as_i64().unwrap(),
    );
    let export = s.request(
        "GET",
        &format!(
            "/v0/cameras/{id}/export?stream=main&start_us={start}&end_us={}",
            end.min(start + 2_000_000)
        ),
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(export.status, 200, "{}", export.json);
}

/// A live lane of a camera that is disabled closes with `disabled`; another camera's live lane on the socket carries on.
#[test]
fn a_live_lane_closes_with_disabled_and_another_cameras_lane_carries_on() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    // RTSP endpoints that accept nothing: the cameras are enabled, no picture ever arrives.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("rtsp://{}/main", listener.local_addr().unwrap());
    for (id, name) in [(CAMERA_A, "Camera A"), (CAMERA_B, "Camera B")] {
        let r = s.request(
            "PUT",
            &format!("/v0/cameras/{id}"),
            &[("Authorization", &owner), ("If-None-Match", "*")],
            Some(&json!({"name":name,"enabled":true,"endpoints":{"main":endpoint,"sub":null},"settings":{"main":[],"sub":[]}})),
        );
        assert_eq!(r.status, 201, "{}", r.json);
    }
    let lane = |n: u16, camera: &str| json!({"lane":n,"camera_id":camera,"stream":"main","source":{"kind":"live"},"tracks":false,"codecs":["avc","hevc"]});
    let set = json!({"request":1,"lanes":[lane(1, CAMERA_A), lane(2, CAMERA_B)]});
    let instance = s.key();
    let mut w = s.socket(&media_path(&instance, "live", &set), &owner, "sw.media.v0");
    timeout(&w, 5);
    assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");
    assert_eq!(set_state(&s, &owner, CAMERA_A, "disabled").status, 200);
    assert_eq!(
        next_text(&mut w).unwrap(),
        json!({"type":"closed","lane":1,"reason":"disabled"})
    );
    // Lane 2 is still bound: a subscribe keeping it and omitting lane 1 is accepted, and nothing more closes.
    w.send(tungstenite::Message::text(
        json!({"type":"subscribe","request":2,"lanes":[lane(2, CAMERA_B)]}).to_string(),
    ))
    .unwrap();
    assert_eq!(
        next_text(&mut w).unwrap(),
        json!({"type":"accepted","request":2})
    );
    // A live upgrade naming the disabled camera is HTTP 409.
    let instance = s.key();
    let set = json!({"request":1,"lanes":[lane(1, CAMERA_A)]});
    assert_eq!(
        s.try_socket(&media_path(&instance, "live", &set), &owner, "sw.media.v0")
            .err(),
        Some(409)
    );
}

/// A camera's GET value PUT back as it is is accepted, and a `state` in a PUT changes the state with the
/// state route's effects: Hidden in the catalog with the lane carrying on, Disabled closing the lane and refusing an
/// upgrade, Active accepting one again. A disagreement with `enabled`, and `removed`, are 400 malformed naming `state`.
#[test]
fn a_state_change_through_put_has_the_state_routes_effects_and_a_read_writes_back() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("rtsp://{}/main", listener.local_addr().unwrap());
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{CAMERA_A}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Camera A","enabled":true,"endpoints":{"main":endpoint,"sub":null},"settings":{"main":[],"sub":[]}})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let path = format!("/v0/cameras/{CAMERA_A}");
    let instances = [s.key(), s.key(), s.key()];
    // PUT the camera's current GET value, changed by `edit`.
    let write_back = |edit: &dyn Fn(&mut Value)| {
        let current = s.request("GET", &path, &[("Authorization", &owner)], None);
        assert_eq!(current.status, 200, "{}", current.json);
        let tag = current.header("ETag").unwrap().to_owned();
        let mut value = current.json["value"].clone();
        edit(&mut value);
        s.request(
            "PUT",
            &path,
            &[("Authorization", &owner), ("If-Match", &tag)],
            Some(&value),
        )
    };
    let catalog_state = || {
        s.request("GET", "/v0/catalog", &[("Authorization", &owner)], None)
            .json["items"][0]["value"]["state"]
            .clone()
    };
    // Unchanged: accepted without advancing the version.
    let before = s.request("GET", &path, &[("Authorization", &owner)], None);
    let same = write_back(&|_| {});
    assert_eq!(same.status, 200, "{}", same.json);
    assert_eq!(same.json["value"], before.json["value"]);
    assert_eq!(same.json["version"], before.json["version"]);
    let lane = json!({"lane":1,"camera_id":CAMERA_A,"stream":"main","source":{"kind":"live"},"tracks":false,"codecs":["avc","hevc"]});
    let set = json!({"request":1,"lanes":[lane]});
    let instance = &instances[0];
    let mut w = s.socket(&media_path(instance, "live", &set), &owner, "sw.media.v0");
    timeout(&w, 5);
    assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");
    // Hidden through PUT: the catalog says so, and the lane carries on.
    let hidden = write_back(&|v| v["state"] = json!("hidden"));
    assert_eq!(hidden.status, 200, "{}", hidden.json);
    assert_eq!(catalog_state(), "hidden");
    // Refused, changing nothing: a disagreement, `removed`, and an unknown state.
    let version = s
        .request("GET", &path, &[("Authorization", &owner)], None)
        .json["version"]
        .clone();
    for (state, enabled) in [
        ("active", false),
        ("disabled", true),
        ("removed", true),
        ("paused", true),
    ] {
        let r = write_back(&|v| {
            v["state"] = json!(state);
            v["enabled"] = json!(enabled);
        });
        assert_eq!(
            (r.status, &r.json["code"], &r.json["field"]),
            (400, &json!("malformed"), &json!("state")),
            "{state}: {}",
            r.json
        );
    }
    assert_eq!(
        s.request("GET", &path, &[("Authorization", &owner)], None)
            .json["version"],
        version
    );
    // Disabled through PUT: the lane closes with `disabled`, as through the state route, and an upgrade is 409.
    let disabled = write_back(&|v| {
        v["state"] = json!("disabled");
        v["enabled"] = json!(false);
    });
    assert_eq!(disabled.status, 200, "{}", disabled.json);
    assert_eq!(
        next_text(&mut w).unwrap(),
        json!({"type":"closed","lane":1,"reason":"disabled"})
    );
    assert_eq!(catalog_state(), "disabled");
    let instance = &instances[1];
    assert_eq!(
        s.try_socket(&media_path(instance, "live", &set), &owner, "sw.media.v0")
            .err(),
        Some(409)
    );
    // Active through PUT: an upgrade is accepted again.
    let active = write_back(&|v| {
        v["state"] = json!("active");
        v["enabled"] = json!(true);
    });
    assert_eq!(active.status, 200, "{}", active.json);
    assert_eq!(catalog_state(), "active");
    let instance = &instances[2];
    assert!(
        s.try_socket(&media_path(instance, "live", &set), &owner, "sw.media.v0")
            .is_ok()
    );
}

/// A camera PUT may give `state` without `enabled`, which then follows it, or `enabled` without
/// `state`; with both they must agree (tested above); with neither it is 400 malformed, as before.
#[test]
fn a_camera_put_may_give_state_or_enabled_alone() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    bare(&s, &owner, CAMERA_A, "Camera A");
    let path = format!("/v0/cameras/{CAMERA_A}");
    let put = |edit: &dyn Fn(&mut serde_json::Map<String, Value>)| {
        let current = s.request("GET", &path, &[("Authorization", &owner)], None);
        assert_eq!(current.status, 200, "{}", current.json);
        let tag = current.header("ETag").unwrap().to_owned();
        let mut value = current.json["value"].as_object().unwrap().clone();
        value.remove("state");
        value.remove("enabled");
        edit(&mut value);
        s.request(
            "PUT",
            &path,
            &[("Authorization", &owner), ("If-Match", &tag)],
            Some(&Value::Object(value)),
        )
    };
    for (state, enabled) in [("disabled", false), ("hidden", true), ("active", true)] {
        let r = put(&|v| {
            v.insert("state".into(), json!(state));
        });
        assert_eq!(r.status, 200, "state {state} alone: {}", r.json);
        assert_eq!(
            (&r.json["value"]["state"], &r.json["value"]["enabled"]),
            (&json!(state), &json!(enabled)),
            "{}",
            r.json
        );
    }
    let r = put(&|v| {
        v.insert("enabled".into(), json!(false));
    });
    assert_eq!(r.status, 200, "enabled alone: {}", r.json);
    assert_eq!(r.json["value"]["state"], "disabled", "{}", r.json);
    let r = put(&|_| {});
    assert_eq!(
        (r.status, &r.json["code"]),
        (400, &json!("malformed")),
        "neither: {}",
        r.json
    );
}

/// A GET refused because its camera was disabled, or removed, since the HEAD that reserved its slot
/// lets that reservation go, so the same principal's next export (Save clip of another camera) is not refused for the
/// ten seconds the reservation would otherwise stand.
#[test]
fn a_get_refused_for_a_disabled_or_removed_camera_releases_its_heads_reservation() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    bare(&s, &owner, CAMERA_A, "Camera A");
    bare(&s, &owner, CAMERA_B, "Camera B");
    let base_a = seed_frames(&mut s, CAMERA_A, 1, 200, 2, 10);
    let base_b = seed_frames(&mut s, CAMERA_B, 1, 200, 2, 10);
    let export = |camera: &str, base: i64| {
        format!(
            "/v0/cameras/{camera}/export?stream=main&start_us={base}&end_us={}",
            base + 5_000_000
        )
    };
    let (a, b) = (export(CAMERA_A, base_a), export(CAMERA_B, base_b));
    let head = |s: &Service, path: &str| {
        s.request("HEAD", path, &[("Authorization", &owner)], None)
            .status
    };
    // Disabled between the HEAD and the GET.
    assert_eq!(head(&s, &a), 200);
    assert_eq!(head(&s, &b), 429, "the reservation stands until its GET");
    assert_eq!(set_state(&s, &owner, CAMERA_A, "disabled").status, 200);
    let r = s.request("GET", &a, &[("Authorization", &owner)], None);
    assert_eq!(
        (r.status, r.json["code"].clone()),
        (409, json!("camera_disabled"))
    );
    assert_eq!(head(&s, &b), 200, "the refused GET let the reservation go");
    // Removed between the HEAD and the GET: B's HEAD above holds the reservation now.
    assert_eq!(set_state(&s, &owner, CAMERA_A, "active").status, 200);
    assert_eq!(head(&s, &a), 429);
    let current = s.request(
        "GET",
        &format!("/v0/cameras/{CAMERA_B}"),
        &[("Authorization", &owner)],
        None,
    );
    let tag = current.header("ETag").unwrap().to_owned();
    let key = s.key();
    let removed = s.request(
        "POST",
        &format!("/v0/cameras/{CAMERA_B}/remove"),
        &[
            ("Authorization", owner.as_str()),
            ("If-Match", &tag),
            ("Idempotency-Key", &key),
        ],
        None,
    );
    assert_eq!(removed.status, 200, "{}", removed.json);
    let r = s.request("GET", &b, &[("Authorization", &owner)], None);
    assert_eq!(r.status, 404, "{}", r.json);
    assert_eq!(head(&s, &a), 200, "the refused GET let the reservation go");
}

/// An export of a disabled camera answers 409 camera_disabled before any header, including a GET taking a HEAD's
/// reservation; its coverage and footage entry still answer, and its health says both streams are disabled.
#[test]
fn a_disabled_cameras_export_is_409_and_its_coverage_footage_and_health_still_answer() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    bare(&s, &owner, CAMERA_A, "Camera A");
    let base = seed_frames(&mut s, CAMERA_A, 1, 200, 2, 10);
    let export = format!(
        "/v0/cameras/{CAMERA_A}/export?stream=main&start_us={base}&end_us={}",
        base + 5_000_000
    );
    let head = s.request("HEAD", &export, &[("Authorization", &owner)], None);
    assert_eq!(head.status, 200);
    assert_eq!(set_state(&s, &owner, CAMERA_A, "disabled").status, 200);
    // The GET that would take the HEAD's reservation is refused all the same.
    let r = s.request("GET", &export, &[("Authorization", &owner)], None);
    assert_eq!(
        (r.status, r.json["code"].clone()),
        (409, json!("camera_disabled"))
    );
    assert!(
        r.header("Content-Length")
            .is_none_or(|n| n != head.header("Content-Length").unwrap())
    );
    let r = s.request("HEAD", &export, &[("Authorization", &owner)], None);
    assert_eq!(
        (r.status, r.header("X-Error-Code")),
        (409, Some("camera_disabled"))
    );
    // Coverage and the footage entry are served.
    let coverage = s.request(
        "GET",
        &format!(
            "/v0/cameras/{CAMERA_A}/coverage?stream=main&start_us={base}&end_us={}",
            base + 20_000_000
        ),
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(coverage.status, 200, "{}", coverage.json);
    assert!(!coverage.json["items"].as_array().unwrap().is_empty());
    let snapshot = s.request(
        "GET",
        "/v0/snapshot?limit=200",
        &[("Authorization", &owner)],
        None,
    );
    let kinds: Vec<&str> = snapshot.json["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["id"] == CAMERA_A)
        .map(|e| e["resource"]["kind"].as_str().unwrap())
        .collect();
    assert!(kinds.contains(&"footage"), "{kinds:?}");
    // Health: both streams disabled, analysis null.
    let health = wait(15, "the camera's health", || {
        let r = s.request(
            "GET",
            &format!("/v0/cameras/{CAMERA_A}/health"),
            &[("Authorization", &owner)],
            None,
        );
        (r.status == 200).then_some(r.json)
    });
    assert_eq!(
        health["value"]["streams"]["main"]["state"], "disabled",
        "{health}"
    );
    assert_eq!(
        health["value"]["streams"]["sub"]["state"], "disabled",
        "{health}"
    );
    assert!(health["value"]["analysis"].is_null(), "{health}");
}

/// A fragment prepared before the camera was disabled, held before its handoff by the test seam, is never sent: the
/// response's headers arrived, the hold was reached, and after the change the download ends, by close or reset, with
/// no fragment's bytes; one that has not ended 5 s after the release fails. The same when the
/// camera is disabled and made Active again while the fragment is held.
#[test]
fn a_prepared_export_fragment_held_when_the_camera_is_disabled_is_never_sent() {
    use std::io::{Read, Write};
    for enabled_again in [false, true] {
        let mut s = Service::new();
        let (_, owner) = s.owner();
        bare(&s, &owner, CAMERA_A, "Camera A");
        let base = seed_frames(&mut s, CAMERA_A, 1, 400, 64 * 1024, 10);
        let path = format!(
            "/v0/cameras/{CAMERA_A}/export?stream=main&start_us={base}&end_us={}",
            base + 400 * 50_000
        );
        let hold = s.dir.path().join("fixture-export-hold");
        let held = s.dir.path().join("fixture-export-held");
        std::fs::write(&hold, b"").unwrap();
        let mut tls = s.tls();
        tls.write_all(
            format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {owner}\r\n\r\n")
                .as_bytes(),
        )
        .unwrap();
        tls.sock
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        // The headers arrive first, then the first fragment is prepared and held.
        let mut received = Vec::new();
        let mut buf = vec![0u8; 64 * 1024];
        let head = loop {
            if let Some(at) = received.windows(4).position(|w| w == b"\r\n\r\n") {
                break at + 4;
            }
            match tls.read(&mut buf) {
                Ok(0) | Err(_) => panic!("the export's headers never arrived"),
                Ok(n) => received.extend_from_slice(&buf[..n]),
            }
        };
        let headers = String::from_utf8_lossy(&received[..head]).to_string();
        assert!(headers.starts_with("HTTP/1.1 200"), "{headers}");
        wait(10, "the fragment's hold", || held.exists().then_some(()));
        assert_eq!(set_state(&s, &owner, CAMERA_A, "disabled").status, 200);
        if enabled_again {
            assert_eq!(set_state(&s, &owner, CAMERA_A, "active").status, 200);
        }
        std::fs::remove_file(&hold).unwrap();
        // The download must end, by close or reset: a read that times out fails the test.
        let ended = loop {
            match tls.read(&mut buf) {
                Ok(0) => break "closed".to_owned(),
                Ok(n) => received.extend_from_slice(&buf[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    panic!(
                        "the download had not ended 5 s after the hold was released (enabled again: {enabled_again}); {} bytes of body",
                        received.len() - head
                    )
                }
                Err(e) => break format!("reset ({e})"),
            }
        };
        eprintln!("the download ended: {ended}");
        let body = received.len() - head;
        // Chunked framing aside, no fragment's bytes arrived.
        assert!(
            body < 64,
            "{body} bytes of the export arrived after the camera was disabled (enabled again: {enabled_again})"
        );
    }
}

#[test]
fn live_only_viewers_see_recording_health_without_footage() {
    let sim = Simulator::new(1);
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let session = s.request("GET", "/v0/session", &[("Authorization", &owner)], None);
    recording(&mut s, &sim);
    let cameras = s.request("GET", "/v0/cameras", &[("Authorization", &owner)], None);
    let id = cameras.json["items"][0]["id"].as_str().unwrap();
    let idempotency = s.key();
    let issue = s.request(
        "POST",
        "/v0/keys",
        &[("Authorization", &owner), ("Idempotency-Key", &idempotency)],
        Some(
            &json!({"user_id":session.json["user_id"],"name":"Live viewer","expires_us":null,
            "grants":[{"camera_id":id,"live":true,"playback":false}]}),
        ),
    );
    assert_eq!(issue.status, 201, "{}", issue.json);
    let key = format!("Bearer {}", issue.json["token"].as_str().unwrap());
    wait(15, "recording health for the live-only viewer", || {
        let snap = s.request(
            "GET",
            "/v0/snapshot?limit=200",
            &[("Authorization", &key)],
            None,
        );
        assert_eq!(snap.status, 200, "{}", snap.json);
        let entries = snap.json["items"].as_array().unwrap();
        assert!(!entries.iter().any(|e| e["resource"]["kind"] == "footage"));
        let health = &entries
            .iter()
            .find(|e| e["id"] == id && e["resource"]["kind"] == "health")?["resource"]["data"];
        (health["streams"]["main"]["recording"] == true).then_some(())
    });
}

/// A disabled camera has no ingest: its footage stops growing and its streams read disabled. Made Active again it
/// records once more.
#[test]
fn a_disabled_camera_records_nothing_and_records_again_when_active() {
    let sim = Simulator::new(1);
    let mut s = Service::new();
    let (_, owner) = s.owner();
    recording(&mut s, &sim);
    let cameras = s.request("GET", "/v0/cameras", &[("Authorization", &owner)], None);
    let id = cameras.json["items"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(set_state(&s, &owner, &id, "disabled").status, 200);
    wait(20, "both streams disabled", || {
        let r = s.request(
            "GET",
            &format!("/v0/cameras/{id}/health"),
            &[("Authorization", &owner)],
            None,
        );
        (r.json["value"]["streams"]["main"]["state"] == "disabled"
            && r.json["value"]["streams"]["sub"]["state"] == "disabled")
            .then_some(())
    });
    // The open segment is sealed; nothing more is written.
    std::thread::sleep(Duration::from_secs(2));
    let stopped = footage_bytes(&s);
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(
        footage_bytes(&s),
        stopped,
        "footage grew while the camera was disabled"
    );
    assert_eq!(set_state(&s, &owner, &id, "active").status, 200);
    still_writing(&s);
}
