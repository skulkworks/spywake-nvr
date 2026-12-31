//! Contract exchanges against the recorder binary over pinned TLS.
mod api;
use api::Service;
use serde_json::json;
use sw_api::{Info, Session};

/// The harness refuses a binary whose `--version` does not report the test hooks, before any server starts, and
/// accepts cargo's own build.
#[test]
fn the_harness_refuses_a_binary_without_the_test_hooks() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let fake = dir.path().join("spywake");
    std::fs::write(&fake, "#!/bin/sh\necho 'spywake 0.1.0'\n").unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    for binary in [fake.clone(), dir.path().join("missing")] {
        let refused = std::panic::catch_unwind(|| api::require_hooks(&binary)).unwrap_err();
        let message = refused
            .downcast_ref::<String>()
            .cloned()
            .unwrap_or_default();
        assert!(
            message.contains("only run against a build with the test hooks"),
            "{message}"
        );
    }
    api::require_hooks(std::path::Path::new(env!("CARGO_BIN_EXE_spywake")));
}

#[test]
fn native_and_cookie_devices_have_distinct_origin_and_revocation_rules() {
    let mut s = Service::new();
    assert_eq!(s.request("GET", "/v0/info", &[], None).status, 401);
    assert_eq!(s.request("POST", "/local/bootstrap", &[], None).status, 404);
    let (issuer, auth) = s.owner();
    let h = [("Authorization", auth.as_str())];
    let r = s.request("GET", "/v0/info", &h, None);
    assert_eq!(r.status, 200);
    assert_eq!(r.header("Cache-Control"), Some("no-store"));
    let info: Info = serde_json::from_value(r.json).unwrap();
    assert_eq!(info.id, s.invite.payload.installation_id);
    assert!(info.capabilities.iter().any(|c| c == "video.configure"));
    let session: Session =
        serde_json::from_value(s.request("GET", "/v0/session", &h, None).json).unwrap();
    assert_eq!(session.principal_id, issuer.item.id);
    let key = s.key();
    let headers = [h[0], ("Idempotency-Key", &key)];
    let data = json!({"user_id":session.user_id});
    let r = s.request("POST", "/v0/pairings", &headers, Some(&data));
    assert_eq!(r.status, 201);
    assert_eq!(
        s.request("POST", "/v0/pairings", &headers, Some(&data))
            .json["code"],
        "already_issued"
    );
    let key = s.key();
    let redeem =
        json!({"code":r.json["payload"]["code"],"name":"Test browser","delivery":"cookie"});
    let headers = [("Idempotency-Key", key.as_str())];
    assert_eq!(
        s.request("POST", "/v0/pairings/redeem", &headers, Some(&redeem))
            .status,
        403
    );
    let r = s.request(
        "POST",
        "/v0/pairings/redeem",
        &[headers[0], ("Origin", &s.origin)],
        Some(&redeem),
    );
    assert_eq!(r.status, 201);
    assert!(r.json["token"].is_null());
    let raw = r.header("Set-Cookie").unwrap();
    for required in [
        "Path=/",
        "Secure",
        "HttpOnly",
        "SameSite=Strict",
        "Max-Age=2592000",
    ] {
        assert!(raw.split("; ").any(|v| v == required));
    }
    assert!(!raw.contains("Domain="));
    let cookie = ("Cookie", raw.split(';').next().unwrap());
    assert_eq!(s.request("GET", "/v0/session", &[cookie], None).status, 200);
    assert_eq!(s.request("POST", "/v0/logout", &[cookie], None).status, 403);
    assert_eq!(
        s.request(
            "POST",
            "/v0/logout",
            &[cookie, ("Origin", "https://unrelated.invalid")],
            None
        )
        .status,
        403
    );
    let headers = [cookie, ("Origin", &s.origin)];
    assert_eq!(s.request("POST", "/v0/logout", &headers, None).status, 204);
    let r = s.request("POST", "/v0/logout", &headers, None);
    assert_eq!(r.status, 401);
    assert!(r.header("Set-Cookie").unwrap().contains("Max-Age=0"));
    assert_eq!(s.request("GET", "/v0/session", &h, None).status, 200);
}

#[test]
fn conditional_accounts_and_scoped_keys() {
    let mut s = Service::new();
    let (_, auth) = s.owner();
    let h = ("Authorization", auth.as_str());
    let id = "11111111-0000-4000-8000-000000000099";
    let path = format!("/v0/users/{id}");
    let user = json!({"name":"Read only","role":"viewer","grants":[]});
    assert_eq!(s.request("PUT", &path, &[h], Some(&user)).status, 428);
    let r = s.request("PUT", &path, &[h, ("If-None-Match", "*")], Some(&user));
    assert_eq!((r.status, r.header("X-Resource-Version")), (201, Some("1")));
    let r = s.request("GET", &path, &[h], None);
    assert_eq!(r.header("ETag"), Some("\"1\""));
    assert_eq!(
        s.request("PUT", &path, &[h, ("If-Match", "W/\"1\"")], Some(&user))
            .status,
        412
    );
    let key = s.key();
    let data = json!({"user_id":id,"name":"integration","grants":[]});
    let r = s.request(
        "POST",
        "/v0/keys",
        &[h, ("Idempotency-Key", &key)],
        Some(&data),
    );
    assert_eq!(r.status, 201);
    let token = format!("Bearer {}", r.json["token"].as_str().unwrap());
    let k = ("Authorization", token.as_str());
    assert_eq!(
        s.request("GET", "/v0/session", &[k], None).json["role"],
        "viewer"
    );
    for path in ["/v0/users", "/v0/keys", "/v0/devices"] {
        assert_eq!(s.request("GET", path, &[k], None).status, 403);
    }
    assert_eq!(s.request("POST", "/v0/logout", &[k], None).status, 403);
    let result = s.request("DELETE", &path, &[h, ("If-Match", "\"1\"")], None);
    assert_eq!(result.status, 200);
    assert_eq!(s.request("GET", "/v0/info", &[k], None).status, 401);
}

#[test]
fn mirror_replays_an_atomic_camera_create_at_the_snapshot_cut() {
    use sw_api::{Event, Snapshot};
    let mut s = Service::new();
    let (_, auth) = s.owner();
    let h = ("Authorization", auth.as_str());
    let first: Snapshot =
        serde_json::from_value(s.request("GET", "/v0/snapshot?limit=1", &[h], None).json).unwrap();
    let id = "11111111-0000-4000-8000-000000000077";
    let path = format!("/v0/cameras/{id}");
    let data = json!({"name":"Test gate","enabled":false,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}});
    assert_eq!(
        s.request("PUT", &path, &[h, ("If-None-Match", "*")], Some(&data))
            .status,
        201
    );
    let mut cursor = first.next_cursor;
    while let Some(c) = cursor {
        let page: Snapshot = serde_json::from_value(
            s.request(
                "GET",
                &format!("/v0/snapshot?limit=1&cursor={c}"),
                &[h],
                None,
            )
            .json,
        )
        .unwrap();
        assert_eq!(page.revision, first.revision);
        assert!(page.items.iter().all(|i| i.id.as_str() != id));
        cursor = page.next_cursor;
    }
    let location = format!(
        "/v0/events?generation={}&after={}",
        first.generation.as_str(),
        u64::from(first.revision)
    );
    let mut socket = s.socket(&location, &auth, "sw.events.v0");
    let event: Event = serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap();
    let Event::Transaction {
        previous, changes, ..
    } = event
    else {
        panic!("expected a transaction")
    };
    assert_eq!(previous, first.revision);
    assert!(changes.len() >= 2);
    let effective = s.request("GET", &format!("{path}/effective"), &[h], None);
    assert_eq!(
        effective.json["values"]["main"].as_array().unwrap().len(),
        19
    );
    let key = s.key();
    assert_eq!(
        s.request(
            "POST",
            &format!("{path}/remove"),
            &[h, ("If-Match", "\"1\""), ("Idempotency-Key", &key)],
            None
        )
        .status,
        200
    );
    assert_eq!(
        s.request("PUT", &path, &[h, ("If-None-Match", "*")], Some(&data))
            .json["code"],
        "retired_id"
    );
}

#[test]
fn journal_resumes_after_clean_exit_and_kill() {
    use sw_api::{Event, Snapshot};
    let mut s = Service::new();
    let (_, auth) = s.owner();
    let h = ("Authorization", auth.as_str());
    for (n, clean) in [true, false].into_iter().enumerate() {
        let snap: Snapshot =
            serde_json::from_value(s.request("GET", "/v0/snapshot", &[h], None).json).unwrap();
        let path = format!("/v0/users/11111111-0000-4000-8000-00000000000{n}");
        let user = json!({"name":"Restart fixture","role":"viewer","grants":[]});
        assert_eq!(
            s.request("PUT", &path, &[h, ("If-None-Match", "*")], Some(&user))
                .status,
            201
        );
        s.restart(clean);
        let location = format!(
            "/v0/events?generation={}&after={}",
            snap.generation.as_str(),
            u64::from(snap.revision)
        );
        let mut socket = s.socket(&location, &auth, "sw.events.v0");
        let item: Event = serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap();
        assert!(matches!(item,Event::Transaction{previous,..} if previous==snap.revision));
    }
}

#[test]
#[ignore = "starts the synthetic RTSP camera simulator"]
fn cli_camera_records_without_restart_and_policy_changes_reach_the_mirror() {
    use std::time::{Duration, Instant};
    let sim = api::Simulator::new(1);
    let mut s = Service::new();
    let (_, auth) = s.owner();
    let h = ("Authorization", auth.as_str());
    let main = format!("rtsp://127.0.0.1:{}/cam01/main", sim.port);
    let sub = format!("rtsp://127.0.0.1:{}/cam01/sub", sim.port);
    assert!(
        s.cli(&["camera", "add", "gate", "--main", &main, "--sub", &sub])
            .status
            .success()
    );
    assert_eq!(
        String::from_utf8(s.cli(&["camera", "list"]).stdout)
            .unwrap()
            .trim(),
        "gate"
    );
    let catalog = s.request("GET", "/v0/catalog", &[h], None);
    let id = catalog.json["items"][0]["id"].as_str().unwrap();
    let camera = format!("/v0/cameras/{id}");
    let deadline = Instant::now() + Duration::from_secs(40);
    let start = loop {
        let health = s.request("GET", &format!("{camera}/health"), &[h], None);
        if health.json["value"]["streams"]["main"]["state"] == "live" {
            break health.json["value"]["streams"]["main"]["last_picture_us"]
                .as_i64()
                .unwrap()
                - 10_000_000;
        }
        assert!(
            Instant::now() < deadline,
            "simulated stream did not become live"
        );
        std::thread::sleep(Duration::from_millis(200));
    };
    let url = format!(
        "{camera}/coverage?stream=main&start_us={start}&end_us={}",
        start + 180_000_000
    );
    loop {
        let r = s.request("GET", &url, &[h], None);
        if r.status == 200 && !r.json["items"].as_array().unwrap().is_empty() {
            break;
        }
        assert!(Instant::now() < deadline, "archive coverage did not appear");
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut live = media_socket(
        &s,
        &auth,
        "live",
        &json!({"request":1,"lanes":[{
            "lane":1,"camera_id":id,"stream":"main","source":{"kind":"live"},"tracks":false,"codecs":["avc","hevc"]
        }]}),
        "00000000-0000-4000-8000-000000000001",
    );
    assert_eq!(ws_json(&mut live), json!({"type":"accepted","request":1}));
    let timing = sw_wire::Record::decode(live.read().unwrap().into_data()).unwrap();
    assert!(matches!(timing.payload, sw_wire::Payload::Timing { .. }));
    let key = sw_wire::Record::decode(live.read().unwrap().into_data()).unwrap();
    assert_eq!((key.lane, key.epoch), (1, timing.epoch));
    assert!(
        matches!(key.payload,sw_wire::Payload::Picture(p) if p.key && p.reset && !p.config.is_empty() && !p.data.is_empty())
    );
    drop(live);
    let info = s.request("GET", &camera, &[h], None);
    let mut value = info.json["value"].clone();
    // The camera's state is read, not written (PUT /cameras/{id} is closed for v0).
    value.as_object_mut().unwrap().remove("state");
    value["enabled"] = false.into();
    assert_eq!(
        s.request("PUT", &camera, &[h, ("If-Match", "\"1\"")], Some(&value))
            .status,
        200
    );
    loop {
        let r = s.request("GET", &format!("{camera}/health"), &[h], None);
        if r.json["value"]["streams"]["main"]["state"] == "disabled" {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(100));
    }
    s.purge_camera("gate");
    assert_eq!(s.request("GET", &camera, &[h], None).status, 404);
    assert!(
        !s.request("GET", &url, &[h], None).json["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn config_resources_validate_the_result_and_actions_replay_the_original_receipt() {
    let mut s = Service::new();
    let (_, auth) = s.owner();
    let h = ("Authorization", auth.as_str());
    let create = ("If-None-Match", "*");
    let storage = s.dir.path().join("new-footage");
    std::fs::create_dir(&storage).unwrap();
    let storage = storage.canonicalize().unwrap();
    let sid = "11111111-0000-4000-8000-000000000011";
    let tid = "11111111-0000-4000-8000-000000000012";
    let location =
        json!({"name":"Test disk","directory":storage,"purpose":"footage","reserve_bytes":1024});
    let sp = format!("/v0/storage/{sid}");
    assert_eq!(
        s.request("PUT", &sp, &[h, create], Some(&location)).status,
        201
    );
    let tp = format!("/v0/templates/{tid}");
    let template = json!({"name":"Test template","settings":{"main":[{"key":"location_id","value":sid}],"sub":[]}});
    assert_eq!(
        s.request("PUT", &tp, &[h, create], Some(&template)).status,
        201
    );
    assert_eq!(
        s.request("DELETE", &sp, &[h, ("If-Match", "\"1\"")], None)
            .json["code"],
        "in_use"
    );
    let wrong = json!({"name":"Time","settings":{"main":[{"key":"time_server","value":"clock.invalid"}],"sub":[]}});
    assert_eq!(
        s.request("PUT", &tp, &[h, ("If-Match", "\"1\"")], Some(&wrong))
            .status,
        422
    );
    let defaults = s.request("GET", "/v0/defaults", &[h], None);
    assert_eq!(defaults.json["value"]["main"].as_array().unwrap().len(), 19);
    assert_eq!(
        s.request(
            "PUT",
            "/v0/defaults",
            &[h, ("If-Match", defaults.header("etag").unwrap())],
            Some(&defaults.json["value"])
        )
        .status,
        200
    );
    let config = s.request("GET", "/v0/configuration", &[h], None);
    let text = config.json.as_str().unwrap();
    let backup: sw_api::PutBackup = toml::from_str(text).unwrap();
    assert_eq!(backup.templates.len(), 1);
    let path = s.dir.path().join("backup.toml");
    std::fs::write(&path, text).unwrap();
    assert!(
        s.cli(&["config", "import", path.to_str().unwrap()])
            .status
            .success()
    );
    let k = s.key();
    let headers = [h, ("Idempotency-Key", k.as_str())];
    let stop = json!({"action":"stop"});
    let receipt = s.request("POST", "/v0/recorder/actions", &headers, Some(&stop));
    assert_eq!(receipt.status, 202);
    assert_eq!(
        s.request("POST", "/v0/recorder/actions", &headers, Some(&stop))
            .json,
        receipt.json
    );
    assert_eq!(
        s.request(
            "POST",
            "/v0/recorder/actions",
            &headers,
            Some(&json!({"action":"start"}))
        )
        .json["code"],
        "idempotency_mismatch"
    );
    // Generous: the stop usually lands within a second, but a loaded machine has taken over 3 s.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let status = s.request("GET", "/v0/status", &[h], None);
        if status.json["components"]["recorder"] == "stopped" {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the recorder did not stop within 15 s"
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert_eq!(
        s.request("DELETE", &tp, &[h, ("If-Match", "\"1\"")], None)
            .status,
        200
    );
    assert_eq!(
        s.request("DELETE", &sp, &[h, ("If-Match", "\"1\"")], None)
            .status,
        200
    );
}

fn media_socket(
    s: &Service,
    auth: &str,
    purpose: &str,
    set: &serde_json::Value,
    instance: &str,
) -> api::Ws {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("instance", instance)
        .append_pair("purpose", purpose)
        .append_pair("initial", &set.to_string())
        .finish();
    s.socket(&format!("/v0/media?{query}"), auth, "sw.media.v0")
}
fn ws_json(w: &mut api::Ws) -> serde_json::Value {
    serde_json::from_str(w.read().unwrap().to_text().unwrap()).unwrap()
}
#[test]
fn media_instance_replacement_clock_and_ordering() {
    let mut s = Service::new();
    let (_, auth) = s.owner();
    let first = s.key();
    let set = json!({"request":1,"lanes":[]});
    let mut old = media_socket(&s, &auth, "live", &set, &first);
    assert_eq!(ws_json(&mut old)["type"], "accepted");
    let mut archive = media_socket(&s, &auth, "archive", &set, &first);
    assert_eq!(ws_json(&mut archive)["type"], "accepted");
    let mut live = media_socket(&s, &auth, "live", &set, &first);
    assert_eq!(ws_json(&mut live)["type"], "accepted");
    assert!(matches!(
        old.read(),
        Ok(tungstenite::Message::Close(_)) | Err(_)
    ));
    live.send(tungstenite::Message::text(
        json!({"type":"clock","id":8,"client_us":100}).to_string(),
    ))
    .unwrap();
    let r = ws_json(&mut live);
    assert_eq!(r["id"], 8);
    assert!(r["server_tx_us"].as_i64() >= r["server_rx_us"].as_i64());
    live.send(tungstenite::Message::text(
        json!({"type":"subscribe","request":2,"lanes":[]}).to_string(),
    ))
    .unwrap();
    assert_eq!(ws_json(&mut live), json!({"type":"accepted","request":2}));
    live.send(tungstenite::Message::text(
        json!({"type":"subscribe","request":2,"lanes":[]}).to_string(),
    ))
    .unwrap();
    assert!(
        matches!(live.read().unwrap(),tungstenite::Message::Close(Some(c)) if u16::from(c.code)==1002)
    );
}

#[path = "api/transcripts.rs"]
mod transcripts;

#[cfg(feature = "benchmark-fixture")]
#[path = "api/benchmark.rs"]
mod benchmark;

#[path = "api/trials.rs"]
mod trials;

#[path = "api/talk.rs"]
mod talk;

#[path = "api/boundaries.rs"]
mod boundaries;

#[path = "api/review1.rs"]
mod review1;

#[path = "api/review2.rs"]
mod review2;

#[path = "api/playback.rs"]
mod playback;

#[path = "api/setup.rs"]
mod setup;

#[path = "api/plans.rs"]
mod plans;

#[path = "api/web.rs"]
mod web;

#[path = "api/tracks.rs"]
mod tracks;

#[path = "api/sound.rs"]
mod sound;
#[path = "api/sound_levels.rs"]
mod sound_levels;

#[path = "api/analysis.rs"]
mod analysis;

#[path = "api/upkeep.rs"]
mod upkeep;

#[path = "api/images.rs"]
mod images;

#[path = "api/load.rs"]
mod load;
#[path = "api/stall.rs"]
mod stall;

#[path = "api/overlays.rs"]
mod overlays;

#[path = "api/notify.rs"]
mod notify;

#[path = "api/states.rs"]
mod states;

#[path = "api/offline.rs"]
mod offline;

#[path = "api/removal.rs"]
mod removal;

#[path = "api/viewing.rs"]
mod viewing;

#[path = "api/backup.rs"]
mod backup;

#[path = "api/stills.rs"]
mod stills;

#[path = "api/record_classes.rs"]
mod record_classes;

#[path = "api/storage_figures.rs"]
mod storage_figures;

#[path = "api/recording_edits.rs"]
mod recording_edits;

#[path = "api/retention.rs"]
mod retention;

#[path = "api/camera_events.rs"]
mod camera_events;
#[path = "api/frames.rs"]
mod frames;
#[path = "api/model_pull.rs"]
mod model_pull;
#[path = "api/model_update.rs"]
mod model_update;
#[path = "api/renditions.rs"]
mod renditions;
#[path = "api/timed_stills.rs"]
mod timed_stills;

#[test]
fn local_sign_in_link_issues_one_browser_session_without_persisting_the_ticket() {
    let mut s = Service::new();
    let mint = "/local/sign-in-link";
    let redeem = "/v0/sign-in/local-ticket";
    assert_eq!(s.request("POST", mint, &[], None).status, 404);
    let db = rusqlite::Connection::open(s.dir.path().join("config.db")).unwrap();
    let journal = || {
        db.query_row(
            "SELECT coalesce(max(revision),0) FROM control_journal",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
    };
    let before = journal();
    let owner: String = db
        .query_row("SELECT owner FROM control_identity", [], |r| r.get(0))
        .unwrap();
    let prefix = format!("{}/sign-in#ticket=", s.origin);
    let mint_ticket = || {
        let output = api::command(s.dir.path())
            .arg("sign-in-link")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        stdout
            .strip_prefix(&prefix)
            .unwrap()
            .strip_suffix('\n')
            .unwrap()
            .to_owned()
    };
    let ticket = mint_ticket();
    assert_eq!(ticket.len(), 43);
    assert!(
        ticket
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    );
    assert_eq!(journal(), before);

    let body = json!({"ticket": ticket, "name": "Local browser"});
    for headers in [&[][..], &[("Origin", "https://wrong.example.test")][..]] {
        assert_eq!(s.request("POST", redeem, headers, Some(&body)).status, 403);
    }
    let headers = [("Origin", s.origin.as_str())];
    let signed = s.request("POST", redeem, &headers, Some(&body));
    assert_eq!(signed.status, 201);
    assert_eq!(signed.json["item"]["value"]["user_id"], owner);
    assert!(signed.json["token"].is_null());
    let set_cookie = signed.header("Set-Cookie").unwrap();
    for attr in [
        "Path=/",
        "Secure",
        "HttpOnly",
        "SameSite=Strict",
        "Max-Age=2592000",
    ] {
        assert!(set_cookie.split("; ").any(|part| part == attr));
    }
    let cookie = ("Cookie", set_cookie.split(';').next().unwrap());
    assert_eq!(s.request("GET", "/v0/session", &[cookie], None).status, 200);
    assert_eq!(
        s.request("POST", mint, &[cookie, headers[0]], None).status,
        404
    );

    let used = s.request("POST", redeem, &headers, Some(&body));
    let unknown = s.request(
        "POST",
        redeem,
        &headers,
        Some(&json!({"ticket": "A".repeat(43), "name": "Local browser"})),
    );
    assert_eq!((used.status, unknown.status), (401, 401));
    assert_eq!(used.json, unknown.json);
    assert!(used.header("Set-Cookie").is_none());

    let expiring = mint_ticket();
    review1::set_clock(&s, "60000000 silent".into());
    let expired = s.request(
        "POST",
        redeem,
        &headers,
        Some(&json!({"ticket": expiring, "name": "Local browser"})),
    );
    assert_eq!(expired.status, 401);
    assert_eq!(expired.json, unknown.json);
    assert_eq!(journal(), before + 1);

    let changes: String = db
        .query_row(
            "SELECT changes FROM control_journal WHERE revision=?",
            [before + 1],
            |r| r.get(0),
        )
        .unwrap();
    assert!(changes.contains("Local browser"));
    let snapshot = s.request("GET", "/v0/snapshot", &[cookie], None);
    assert_eq!(snapshot.status, 200);
    let log = std::fs::read_to_string(s.dir.path().join("server.log")).unwrap();
    let backup = s.request("GET", "/v0/configuration", &[cookie], None);
    assert_eq!(backup.status, 200);
    for content in [
        changes,
        snapshot.json.to_string(),
        String::from_utf8(backup.bytes).unwrap(),
        log,
    ] {
        assert!(!content.contains(&ticket));
        assert!(!content.contains(&expiring));
        assert!(!content.contains("\"ticket\""));
    }

    s.stop();
    let stopped = api::command(s.dir.path())
        .arg("sign-in-link")
        .output()
        .unwrap();
    assert!(!stopped.status.success());
    assert!(stopped.stdout.is_empty());
    assert!(String::from_utf8_lossy(&stopped.stderr).contains("server is not running"));
}

/// Two browser sessions opened from an app with sockets open: each socket closes with 1008 when its session's cause
/// comes, without waiting for anything else to happen, and the ticket is written nowhere.
#[test]
fn a_session_opened_from_an_app_ends_with_its_cause_and_leaves_no_ticket_behind() {
    let mut s = Service::new();
    let (phone, owner) = s.owner();
    let auth = ("Authorization", owner.as_str());
    let origin = s.origin.clone();
    let mint = "/v0/sign-in/browser-ticket";
    let mut tickets = vec![];
    let mut open = |s: &mut Service, auth: &str| {
        let minted = s.request("POST", mint, &[("Authorization", auth)], None);
        assert_eq!(minted.status, 201, "{}", minted.json);
        let ticket = minted.json["ticket"].as_str().unwrap().to_owned();
        let signed = s.request(
            "POST",
            "/v0/sign-in/local-ticket",
            &[("Origin", &origin)],
            Some(&json!({"ticket": ticket, "name": "Opened browser"})),
        );
        assert_eq!(signed.status, 201, "{}", signed.json);
        tickets.push(ticket);
        let cookie = signed.header("Set-Cookie").unwrap();
        cookie.split(';').next().unwrap().to_owned()
    };
    let socket = |s: &mut Service, cookie: &str| {
        let snapshot = s.request("GET", "/v0/snapshot", &[("Cookie", cookie)], None);
        let path = format!(
            "/v0/events?generation={}&after={}",
            snapshot.json["generation"].as_str().unwrap(),
            snapshot.json["revision"]
        );
        let headers = [("cookie", cookie), ("origin", origin.as_str())];
        s.try_socket_with(&path, &headers, "sw.events.v0").unwrap()
    };
    let closes = |mut socket: api::Ws, cause: &str| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            assert!(std::time::Instant::now() < deadline, "{cause}: still open");
            if let tungstenite::Message::Close(frame) = socket.read().unwrap() {
                assert_eq!(u16::from(frame.unwrap().code), 1008, "{cause}");
                break;
            }
        }
    };

    let user = phone.item.value.user_id.as_str().to_owned();
    let password = json!({"password": "a fixture password"});
    let opened = open(&mut s, &owner);
    let events = socket(&mut s, &opened);
    let path = format!("/v0/users/{user}/password");
    assert_eq!(
        s.request("PUT", &path, &[auth], Some(&password)).status,
        204
    );
    closes(events, "password set");

    // A second admin with a phone of their own: demoted, then removed, each with a session open.
    let person = "11111111-0000-4000-8000-000000000055";
    let person_path = format!("/v0/users/{person}");
    let admin = json!({"name":"Second admin","role":"admin","grants":[]});
    let viewer = json!({"name":"Second admin","role":"viewer","grants":[]});
    let create = ("If-None-Match", "*");
    assert_eq!(
        s.request("PUT", &person_path, &[auth, create], Some(&admin))
            .status,
        201
    );
    let key = s.key();
    let invite = s.request(
        "POST",
        "/v0/pairings",
        &[auth, ("Idempotency-Key", &key)],
        Some(&json!({"user_id": person})),
    );
    let redeem = json!({"code": invite.json["payload"]["code"], "name": "Second phone", "delivery": "bearer"});
    let key = s.key();
    let second = s.request(
        "POST",
        "/v0/pairings/redeem",
        &[("Idempotency-Key", &key)],
        Some(&redeem),
    );
    let second = format!("Bearer {}", second.json["token"].as_str().unwrap());
    let opened = open(&mut s, &second);
    let events = socket(&mut s, &opened);
    let put = |s: &mut Service, version: &str, body: &serde_json::Value| {
        let headers = [auth, ("If-Match", version)];
        assert_eq!(
            s.request("PUT", &person_path, &headers, Some(body)).status,
            200
        );
    };
    put(&mut s, "\"1\"", &viewer);
    closes(events, "demoted");
    put(&mut s, "\"2\"", &admin);
    let opened = open(&mut s, &second);
    let events = socket(&mut s, &opened);
    let headers = [auth, ("If-Match", "\"3\"")];
    assert_eq!(
        s.request("DELETE", &person_path, &headers, None).status,
        200
    );
    closes(events, "account removed");

    // A restart ends a session, and its device goes on.
    let opened = open(&mut s, &owner);
    let session = |s: &mut Service, cookie: &str| {
        s.request("GET", "/v0/session", &[("Cookie", cookie)], None)
            .status
    };
    assert_eq!(session(&mut s, &opened), 200);
    s.restart(true);
    assert_eq!(session(&mut s, &opened), 401);

    let opened = open(&mut s, &owner);
    let events = socket(&mut s, &opened);
    let backup = s.request("GET", "/v0/configuration", &[auth], None);
    let snapshot = s.request("GET", "/v0/snapshot", &[auth], None);
    assert_eq!(s.request("POST", "/v0/logout", &[auth], None).status, 204);
    closes(events, "device signed out");

    s.stop();
    let read = |name: &str| std::fs::read(s.dir.path().join(name)).unwrap_or_default();
    let database = read("config.db");
    assert!(!database.is_empty());
    for content in [
        database,
        read("config.db-wal"),
        read("server.log"),
        backup.bytes,
        snapshot.json.to_string().into_bytes(),
    ] {
        for ticket in &tickets {
            let secret = ticket.strip_prefix("app.").unwrap().as_bytes();
            assert!(!content.windows(secret.len()).any(|bytes| bytes == secret));
        }
    }
}
