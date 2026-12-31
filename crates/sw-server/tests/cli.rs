//! Integration tests for spywake CLI commands against a real server on a temporary data directory.
#[allow(dead_code)]
mod api;
#[allow(dead_code)]
#[path = "../src/model_pull/test_host.rs"]
mod test_host;
use api::Service;

fn stderr_line(out: &std::process::Output) -> String {
    assert!(!out.status.success(), "expected failure, got {out:?}");
    let err = String::from_utf8(out.stderr.clone()).unwrap();
    let lines: Vec<&str> = err.lines().collect();
    assert_eq!(lines.len(), 1, "expected one line on stderr, got: {err:?}");
    lines[0].to_owned()
}

#[test]
fn failed_commands_explain_why_in_one_line_without_leaking_secrets() {
    let mut s = Service::new();
    let main = "rtsp://127.0.0.1:9/cam/main";
    let sub = "rtsp://127.0.0.1:9/cam/sub";

    // Invalid camera key mentions allowed characters and --name.
    let msg = stderr_line(&s.cli(&["camera", "add", "Back Slider", "--main", main, "--sub", sub]));
    assert!(
        msg.contains("ASCII") && msg.contains("--name"),
        "unexpected invalid key message: {msg}"
    );

    // Failed camera add with a password on stdin never prints the password.
    let secret = "super-secret-password-94821";
    let out = s.cli_with_input(
        &[
            "camera",
            "add",
            "Bad Key!",
            "--main",
            main,
            "--sub",
            sub,
            "--username",
            "viewer",
        ],
        secret,
    );
    let msg = stderr_line(&out);
    assert!(!msg.contains(secret), "password leaked to stderr: {msg}");
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains(secret),
        "password leaked to stdout"
    );

    // Embedded credentials in a stream URL are refused without printing the URL or password.
    let bad_url = format!("rtsp://camuser:{secret}@127.0.0.1:9/cam/main");
    let msg = stderr_line(&s.cli(&["camera", "add", "gate", "--main", &bad_url, "--sub", sub]));
    assert!(!msg.contains(secret), "URL password leaked: {msg}");
    assert!(!msg.contains("camuser"), "URL username leaked: {msg}");

    // Add and remove a camera, then reuse its key: message says it belonged to a removed camera.
    assert!(
        s.cli(&["camera", "add", "front", "--main", main, "--sub", sub])
            .status
            .success()
    );
    // Without --purge, `camera remove` names the command that removes it.
    let msg = stderr_line(&s.cli(&["camera", "remove", "front"]));
    assert!(
        msg.ends_with(
            "To remove front and delete its footage and events, run spywake camera remove --purge front."
        ),
        "{msg}"
    );
    assert!(
        s.at_terminal(&["camera", "remove", "--purge", "front"], "y\n")
            .status
            .success()
    );
    let msg = stderr_line(&s.cli(&["camera", "add", "front", "--main", main, "--sub", sub]));
    assert!(
        msg.contains("removed camera"),
        "unexpected retired key message: {msg}"
    );

    // Unknown camera says so and suggests camera list (both admin and running-server command).
    let msg = stderr_line(&s.cli(&["camera", "remove", "no-such-cam"]));
    assert!(
        msg.contains("unknown camera") && msg.contains("camera list"),
        "unexpected unknown camera message on remove: {msg}"
    );
    let msg = stderr_line(&s.cli(&["camera", "retry", "no-such-cam"]));
    assert!(
        msg.contains("unknown camera") && msg.contains("camera list"),
        "unexpected unknown camera message on retry: {msg}"
    );

    // Stop the server and check a command that needs it running says so.
    s.stop();
    let msg = stderr_line(&s.cli(&["status"]));
    assert!(
        msg.contains("not running"),
        "unexpected stopped-server message for status: {msg}"
    );
    let msg = stderr_line(&s.cli(&["setup"]));
    assert!(
        msg.contains("not running"),
        "unexpected stopped-server message for setup: {msg}"
    );
}

#[test]
fn camera_display_names_list_long_and_rename_online_and_offline() {
    use sw_api::{Event, Snapshot};
    let mut s = Service::new();
    let (_, auth) = s.owner();
    let h = ("Authorization", auth.as_str());
    let main = "rtsp://127.0.0.1:9/cam/main";
    let sub = "rtsp://127.0.0.1:9/cam/sub";

    // Add with display name and without display name.
    assert!(
        s.cli(&[
            "camera",
            "add",
            "back-slider",
            "--name",
            "Back slider",
            "--main",
            main,
            "--sub",
            sub,
        ])
        .status
        .success()
    );
    assert!(
        s.cli(&["camera", "add", "front", "--main", main, "--sub", sub])
            .status
            .success()
    );

    // API camera list shows the display name.
    let api_cameras = s.request("GET", "/v0/cameras", &[h], None);
    assert_eq!(api_cameras.status, 200);
    let names: Vec<&str> = api_cameras.json["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["value"]["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"Back slider"), "API cameras: {names:?}");
    assert!(names.contains(&"front"), "API cameras: {names:?}");

    // `camera list` prints only keys; `--long` prints key, tab, and display name.
    let short = String::from_utf8(s.cli(&["camera", "list"]).stdout).unwrap();
    assert_eq!(short, "back-slider\nfront\n");
    let long = String::from_utf8(s.cli(&["camera", "list", "--long"]).stdout).unwrap();
    assert_eq!(long, "back-slider\tBack slider\nfront\tfront\n");

    // Rename on a running server reaches a connected client's mirror.
    let snap: Snapshot =
        serde_json::from_value(s.request("GET", "/v0/snapshot", &[h], None).json).unwrap();
    let mut ws = s.socket(
        &format!(
            "/v0/events?generation={}&after={}",
            snap.generation.as_str(),
            u64::from(snap.revision)
        ),
        &auth,
        "sw.events.v0",
    );
    assert!(
        s.cli(&["camera", "rename", "back-slider", "Patio door"])
            .status
            .success()
    );
    let mut saw_rename = false;
    for _ in 0..8 {
        let msg = ws.read().unwrap();
        let event: Event = serde_json::from_str(msg.to_text().unwrap()).unwrap();
        if let Event::Transaction { changes, .. } = event {
            let text = serde_json::to_string(&changes).unwrap();
            if text.contains("Patio door") {
                saw_rename = true;
                break;
            }
        }
    }
    assert!(saw_rename, "connected mirror did not see the camera rename");
    drop(ws);

    // Rename on a stopped server persists after start.
    s.stop();
    assert!(
        s.cli(&["camera", "rename", "back-slider", "Garden door"])
            .status
            .success()
    );
    s.restart(true);
    let long = String::from_utf8(s.cli(&["camera", "list", "--long"]).stdout).unwrap();
    assert_eq!(long, "back-slider\tGarden door\nfront\tfront\n");
    let api_cameras = s.request("GET", "/v0/cameras", &[h], None);
    let names: Vec<&str> = api_cameras.json["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["value"]["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"Garden door"), "API cameras: {names:?}");

    // Invalid display names: 65 chars, empty, and control character are refused with a sentence.
    let too_long = "x".repeat(65);
    for bad in [too_long.as_str(), "", "   ", "Line\nbreak", "Bell\x07char"] {
        let msg = stderr_line(&s.cli(&[
            "camera", "add", "bad-cam", "--name", bad, "--main", main, "--sub", sub,
        ]));
        assert!(
            msg.contains("display name") && msg.contains("64"),
            "unexpected add refusal for {bad:?}: {msg}"
        );
        let msg = stderr_line(&s.cli(&["camera", "rename", "front", bad]));
        assert!(
            msg.contains("display name") && msg.contains("64"),
            "unexpected rename refusal for {bad:?}: {msg}"
        );
    }

    // Rename unknown camera suggests camera list.
    let msg = stderr_line(&s.cli(&["camera", "rename", "no-such", "Valid"]));
    assert!(msg.contains("unknown camera") && msg.contains("camera list"));
}

#[test]
fn storage_show_and_quota_work_stopped_and_running_with_confirmation() {
    use std::time::{Duration, Instant};

    let mut s = Service::new();
    let footage = s.dir.path().canonicalize().unwrap().join("footage");

    // Initial storage show on running server.
    let show = String::from_utf8(s.cli(&["storage", "show"]).stdout).unwrap();
    assert!(show.contains(footage.to_str().unwrap()), "{show}");
    assert!(show.contains("cap: none"), "{show}");
    assert!(show.contains("used: 0 bytes"), "{show}");

    // Bad sizes and caps below 1 GB are refused with one line.
    for bad in ["80", "80 GB", "0GB", "999MB", "500MB", "-1GB", "1.5TB"] {
        let msg = stderr_line(&s.cli(&["storage", "quota", bad]));
        assert!(!msg.is_empty(), "empty error for {bad}");
    }

    // Stopped server: raise, lower, and clear quota.
    s.stop();
    assert!(s.cli(&["storage", "quota", "80gb"]).status.success());
    let show = String::from_utf8(s.cli(&["storage", "show"]).stdout).unwrap();
    assert!(show.contains("80 GB (80000000000 bytes)"), "{show}");

    assert!(s.cli(&["storage", "quota", "2TB"]).status.success());
    let show = String::from_utf8(s.cli(&["storage", "show"]).stdout).unwrap();
    assert!(show.contains("2 TB (2000000000000 bytes)"), "{show}");

    assert!(s.cli(&["storage", "quota", "5GB"]).status.success());
    let show = String::from_utf8(s.cli(&["storage", "show"]).stdout).unwrap();
    assert!(show.contains("5 GB (5000000000 bytes)"), "{show}");

    assert!(s.cli(&["storage", "quota", "none"]).status.success());
    let show = String::from_utf8(s.cli(&["storage", "show"]).stdout).unwrap();
    assert!(show.contains("cap: none"), "{show}");

    // Seed two indexed segments (1.5 GB old + 100 MB recent, 1.6 GB total) using tiny files.
    let day = footage.join("gate/main/2026-12-13");
    std::fs::create_dir_all(&day).unwrap();
    std::fs::write(day.join("old.mp4"), b"old").unwrap();
    std::fs::write(day.join("new.mp4"), b"new").unwrap();
    let index = rusqlite::Connection::open(s.dir.path().join("index.db")).unwrap();
    index
        .execute(
            "INSERT INTO segments(stream,path,wall,rtp,bytes,clean,end_us) VALUES('gate/main','gate/main/2026-12-13/old.mp4',1000000,0,1500000000,1,2000000)",
            [],
        )
        .unwrap();
    index
        .execute(
            "INSERT INTO segments(stream,path,wall,rtp,bytes,clean,end_us) VALUES('gate/main','gate/main/2026-12-13/new.mp4',10000000000,0,100000000,1,10000000000)",
            [],
        )
        .unwrap();
    drop(index);

    // Lowering below use without --yes on a stopped server prints used and removal amount and changes nothing.
    let msg = stderr_line(&s.cli(&["storage", "quota", "1GB"]));
    assert!(
        msg.contains("1600000000") && msg.contains("600000000") && msg.contains("--yes"),
        "unexpected confirmation message: {msg}"
    );
    let show = String::from_utf8(s.cli(&["storage", "show"]).stdout).unwrap();
    assert!(show.contains("cap: none"), "{show}");
    assert!(show.contains("1600000000 bytes"), "{show}");

    // Raising above use works without --yes.
    assert!(s.cli(&["storage", "quota", "2GB"]).status.success());

    // Start the server and check running-server quota changes without disturbing open lanes.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let cam_port = listener.local_addr().unwrap().port();
    let accepts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let accepts_thread = accepts.clone();
    let stop_accept = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_thread = stop_accept.clone();
    listener.set_nonblocking(true).unwrap();
    let holder = std::thread::spawn(move || {
        let mut held = Vec::new();
        while !stop_thread.load(std::sync::atomic::Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    accepts_thread.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    held.push(stream);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
        drop(held);
    });

    s.restart(true);
    let pid = s.pid();
    let (_, auth) = s.owner();
    let h = ("Authorization", auth.as_str());
    let main_url = format!("rtsp://127.0.0.1:{cam_port}/gate/main");
    let sub_url = format!("rtsp://127.0.0.1:{cam_port}/gate/sub");
    assert!(
        s.cli(&[
            "camera", "add", "gate", "--main", &main_url, "--sub", &sub_url
        ])
        .status
        .success()
    );
    // Put gate/main in incidents mode so an active incident proves the recording lane is never recreated.
    let cams = s.request("GET", "/v0/cameras", &[h], None);
    let cam_id = cams.json["items"][0]["id"].as_str().unwrap().to_owned();
    let mut cam_val = cams.json["items"][0]["value"].clone();
    // The camera's state is read, not written (PUT /cameras/{id} is closed for v0).
    cam_val.as_object_mut().unwrap().remove("state");
    cam_val["settings"]["main"] = serde_json::json!([{"key":"mode","value":"incidents"}]);
    assert_eq!(
        s.request(
            "PUT",
            &format!("/v0/cameras/{cam_id}"),
            &[h, ("If-Match", "\"1\"")],
            Some(&cam_val),
        )
        .status,
        200
    );

    // Wait for both streams to connect to the dummy loopback socket and appear in status.
    let wait_ready = Instant::now() + Duration::from_secs(8);
    let status_before: serde_json::Value = loop {
        let st: serde_json::Value = serde_json::from_slice(&s.cli(&["status"]).stdout).unwrap();
        let n_acc = accepts.load(std::sync::atomic::Ordering::SeqCst);
        let n_cams = st["cameras"].as_array().unwrap().len();
        let trig = s.cli(&["trigger", "gate/main", "start"]);
        if n_acc >= 1 && n_cams > 0 && trig.status.success() {
            break st;
        }
        assert!(
            Instant::now() < wait_ready,
            "camera lanes did not connect (accepts={n_acc}, cams={n_cams}, trig={trig:?})"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    let accepts_before = accepts.load(std::sync::atomic::Ordering::SeqCst);
    let main_before = &status_before["cameras"][0]["value"]["streams"]["main"];
    let sub_before = &status_before["cameras"][0]["value"]["streams"]["sub"];
    let show = String::from_utf8(s.cli(&["storage", "show"]).stdout).unwrap();
    assert!(show.contains("2 GB (2000000000 bytes)"), "{show}");
    assert!(show.contains("1600000000 bytes"), "{show}");

    // Lowering below use on a running server without --yes changes nothing and exits non-zero.
    let msg = stderr_line(&s.cli(&["storage", "quota", "1GB"]));
    assert!(
        msg.contains("1600000000") && msg.contains("600000000") && msg.contains("--yes"),
        "unexpected running confirmation message: {msg}"
    );
    let show = String::from_utf8(s.cli(&["storage", "show"]).stdout).unwrap();
    assert!(show.contains("2 GB (2000000000 bytes)"), "{show}");

    // Lowering below use with --yes takes effect on the running server by the next retention pass without restart or reconnect.
    assert!(
        s.cli(&["storage", "quota", "1GB", "--yes"])
            .status
            .success()
    );
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let show = String::from_utf8(s.cli(&["storage", "show"]).stdout).unwrap();
        if show.contains("100000000 bytes") {
            assert!(show.contains("1 GB (1000000000 bytes)"), "{show}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "running server did not enforce lowered cap; storage show: {show}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(s.pid(), pid, "server restarted unexpectedly");
    assert!(!day.join("old.mp4").exists(), "old segment was not pruned");
    assert!(day.join("new.mp4").exists(), "recent segment was removed");

    // No camera session was dropped, reconnects/since_us are unchanged, and the active incident survived.
    let status_after: serde_json::Value =
        serde_json::from_slice(&s.cli(&["status"]).stdout).unwrap();
    let main_after = &status_after["cameras"][0]["value"]["streams"]["main"];
    let sub_after = &status_after["cameras"][0]["value"]["streams"]["sub"];
    assert_eq!(main_after["reconnects"], main_before["reconnects"]);
    assert_eq!(sub_after["reconnects"], sub_before["reconnects"]);
    assert_eq!(main_after["since_us"], main_before["since_us"]);
    assert_eq!(sub_after["since_us"], sub_before["since_us"]);
    assert_eq!(
        accepts.load(std::sync::atomic::Ordering::SeqCst),
        accepts_before,
        "camera reconnected during cap change"
    );
    assert!(
        s.cli(&["trigger", "gate/main", "extend"]).status.success(),
        "active incident was lost during cap change"
    );
    stop_accept.store(true, std::sync::atomic::Ordering::Relaxed);
    holder.join().unwrap();
}

fn secret_snapshot(data: &std::path::Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    let dir = data.join("secrets");
    let mut out = std::collections::BTreeMap::new();
    for entry in std::fs::read_dir(&dir).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().to_str().unwrap().to_owned();
        out.insert(name, std::fs::read(entry.path()).unwrap());
    }
    out
}

#[test]
fn config_export_import_round_trip_never_removes_a_camera_and_keeps_secrets_intact() {
    let s = Service::new();
    let main = "rtsp://127.0.0.1:9/cam/main";
    let sub = "rtsp://127.0.0.1:9/cam/sub";

    // Two cameras (one with a display name, one with a credential in data/secrets/) and a cap.
    assert!(
        s.cli_with_input(
            &[
                "camera",
                "add",
                "front",
                "--main",
                main,
                "--sub",
                sub,
                "--username",
                "viewer",
            ],
            "test-cam-secret-7712",
        )
        .status
        .success()
    );
    assert!(
        s.cli(&[
            "camera",
            "add",
            "back-slider",
            "--name",
            "Back slider",
            "--main",
            main,
            "--sub",
            sub,
        ])
        .status
        .success()
    );
    assert!(s.cli(&["storage", "quota", "80GB"]).status.success());

    let secrets_before = secret_snapshot(s.dir.path());
    assert_eq!(secrets_before.len(), 1);

    // Export to file and verify cap and display name are present and secret is absent.
    let export_path = s.dir.path().join("exported.toml");
    assert!(
        s.cli(&["config", "export", export_path.to_str().unwrap()])
            .status
            .success()
    );
    let exported = std::fs::read_to_string(&export_path).unwrap();
    assert!(exported.contains("80000000000"), "{exported}");
    assert!(exported.contains("Back slider"), "{exported}");
    assert!(!exported.contains("test-cam-secret-7712"), "{exported}");

    // Round-trip import changes nothing (same cameras, keys, display names, cap, settings, secrets).
    assert!(
        s.cli(&["config", "import", export_path.to_str().unwrap()])
            .status
            .success()
    );
    assert_eq!(secret_snapshot(s.dir.path()), secrets_before);
    let long = String::from_utf8(s.cli(&["camera", "list", "--long"]).stdout).unwrap();
    assert_eq!(long, "back-slider\tBack slider\nfront\tfront\n");
    let show = String::from_utf8(s.cli(&["storage", "show"]).stdout).unwrap();
    assert!(show.contains("80 GB (80000000000 bytes)"), "{show}");
    let reexported = String::from_utf8(s.cli(&["config", "export"]).stdout).unwrap();
    assert_eq!(reexported, exported);

    // Import without cameras refuses, names both keys and count and the command that removes a camera, changes
    // nothing, and keeps secrets intact; with --replace too, since an import never removes a camera.
    let mut table: toml::Table = toml::from_str(&exported).unwrap();
    table.insert("cameras".into(), toml::Value::Table(Default::default()));
    table.insert("camera_keys".into(), toml::Value::Table(Default::default()));
    let no_cams_path = s.dir.path().join("no-cams.toml");
    std::fs::write(&no_cams_path, toml::to_string_pretty(&table).unwrap()).unwrap();

    for args in [
        vec!["config", "import", no_cams_path.to_str().unwrap()],
        vec![
            "config",
            "import",
            "--replace",
            no_cams_path.to_str().unwrap(),
        ],
    ] {
        let msg = stderr_line(&s.cli(&args));
        assert!(
            msg.contains("2 cameras")
                && msg.contains("back-slider")
                && msg.contains("front")
                && msg.contains("spywake camera remove --purge"),
            "unexpected refusal message: {msg}"
        );
        assert_eq!(
            String::from_utf8(s.cli(&["camera", "list"]).stdout).unwrap(),
            "back-slider\nfront\n"
        );
        assert_eq!(secret_snapshot(s.dir.path()), secrets_before);
    }
}

#[test]
fn invite_creates_single_use_owner_codes_with_expiry_and_bounds() {
    use serde_json::{Value, json};
    use std::time::{Duration, Instant};

    let mut s = Service::new();

    // /local/invite is never exposed on the HTTPS listener.
    assert_eq!(s.request("POST", "/local/invite", &[], None).status, 404);

    // Redeem the first device from `setup`, after which `setup` refuses.
    let (first_device, first_auth) = s.owner();
    let setup_again = stderr_line(&s.cli(&["setup"]));
    assert!(
        setup_again.contains("invite"),
        "expected setup refusal to point to invite: {setup_again}"
    );

    // Out-of-range --minutes values are refused with a single line.
    let msg = stderr_line(&s.cli(&["invite", "--minutes", "0"]));
    assert!(msg.contains("1") && msg.contains("60"), "{msg}");
    let msg = stderr_line(&s.cli(&["invite", "--minutes", "61"]));
    assert!(msg.contains("1") && msg.contains("60"), "{msg}");

    // Default invite prints the same JSON format as setup, with expires_us ~10 minutes ahead.
    let out = s.cli(&["invite"]);
    assert!(out.status.success(), "{out:?}");
    let payload: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(payload["certificate_sha256"].as_str().unwrap().len(), 95);
    let invite: sw_api::Invitation = serde_json::from_value(payload["invitation"].clone()).unwrap();
    assert_eq!(invite.payload.origin, s.origin);
    assert_eq!(
        invite.payload.installation_id,
        s.invite.payload.installation_id
    );
    assert_eq!(invite.payload.spki_sha256, s.invite.payload.spki_sha256);

    // The code signs a second device in as the owner.
    let code = invite.payload.code.expose().to_owned();
    let k1 = s.key();
    let redeem = json!({"code": code, "name": "Second laptop", "delivery": "bearer"});
    let r = s.request(
        "POST",
        "/v0/pairings/redeem",
        &[("Idempotency-Key", &k1)],
        Some(&redeem),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let second_token = format!("Bearer {}", r.json["token"].as_str().unwrap());
    let session = s.request(
        "GET",
        "/v0/session",
        &[("Authorization", &second_token)],
        None,
    );
    assert_eq!(session.status, 200);
    assert_eq!(
        session.json["user_id"].as_str().unwrap(),
        first_device.item.value.user_id.as_str()
    );
    // Original device is still signed in.
    assert_eq!(
        s.request(
            "GET",
            "/v0/session",
            &[("Authorization", &first_auth)],
            None
        )
        .status,
        200
    );

    // Reusing the same invite code with a new idempotency key is refused.
    let k2 = s.key();
    let reuse = s.request(
        "POST",
        "/v0/pairings/redeem",
        &[("Idempotency-Key", &k2)],
        Some(&redeem),
    );
    assert_eq!(reuse.status, 409, "{}", reuse.json);
    assert_eq!(reuse.json["code"], "already_issued");

    // A 1-minute invite expires when the server clock advances past 1 minute.
    let out = s.cli(&["invite", "--minutes", "1"]);
    assert!(out.status.success(), "{out:?}");
    let short_payload: Value = serde_json::from_slice(&out.stdout).unwrap();
    let short_code = short_payload["invitation"]["payload"]["code"]
        .as_str()
        .unwrap()
        .to_owned();
    let clock_file = s.dir.path().join("fixture-clock");
    std::fs::write(&clock_file, "65000000").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while clock_file.exists() {
        assert!(Instant::now() < deadline, "server did not apply clock step");
        std::thread::sleep(Duration::from_millis(25));
    }
    let k3 = s.key();
    let expired = s.request(
        "POST",
        "/v0/pairings/redeem",
        &[("Idempotency-Key", &k3)],
        Some(&json!({"code": short_code, "name": "Late device", "delivery": "bearer"})),
    );
    assert_eq!(expired.status, 401, "{}", expired.json);

    // With the server stopped, `invite` says the server is not running.
    s.stop();
    let msg = stderr_line(&s.cli(&["invite"]));
    assert!(
        msg.contains("not running"),
        "unexpected stopped-server message for invite: {msg}"
    );
}

#[test]
fn help_text_of_every_command_never_says_recorder() {
    use std::process::Command;

    let binary = env!("CARGO_BIN_EXE_spywake");
    let commands: &[&[&str]] = &[
        &["--help"],
        &["run", "--help"],
        &["setup", "--help"],
        &["invite", "--help"],
        &["stage-pins", "--help"],
        &["camera", "--help"],
        &["camera", "add", "--help"],
        &["camera", "rename", "--help"],
        &["camera", "retry", "--help"],
        &["camera", "list", "--help"],
        &["camera", "remove", "--help"],
        &["config", "--help"],
        &["config", "export", "--help"],
        &["config", "import", "--help"],
        &["storage", "--help"],
        &["storage", "show", "--help"],
        &["storage", "quota", "--help"],
        &["status", "--help"],
        &["init-volume", "--help"],
        &["trigger", "--help"],
    ];

    for args in commands {
        let out = Command::new(binary).args(*args).output().unwrap();
        assert!(out.status.success(), "help failed for {args:?}: {out:?}");
        let stdout = String::from_utf8(out.stdout).unwrap();
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(
            !stdout.to_ascii_lowercase().contains("recorder"),
            "`spywake {}` stdout mentions recorder:\n{stdout}",
            args.join(" ")
        );
        assert!(
            !stderr.to_ascii_lowercase().contains("recorder"),
            "`spywake {}` stderr mentions recorder:\n{stderr}",
            args.join(" ")
        );
    }
}

#[test]
fn import_cannot_rekey_an_existing_camera() {
    let s = Service::new();
    let main = "rtsp://127.0.0.1:9/cam/main";
    let sub = "rtsp://127.0.0.1:9/cam/sub";
    assert!(
        s.cli(&["camera", "add", "front", "--main", main, "--sub", sub])
            .status
            .success()
    );

    let exported = String::from_utf8(s.cli(&["config", "export"]).stdout).unwrap();
    let mut table: toml::Table = toml::from_str(&exported).unwrap();
    let (cid, _) = table["camera_keys"]
        .as_table()
        .unwrap()
        .iter()
        .next()
        .map(|(k, v)| (k.clone(), v.clone()))
        .unwrap();
    table["camera_keys"]
        .as_table_mut()
        .unwrap()
        .insert(cid.clone(), toml::Value::String("porch".into()));
    let edited_path = s.dir.path().join("rekey.toml");
    std::fs::write(&edited_path, toml::to_string_pretty(&table).unwrap()).unwrap();

    for args in [
        vec!["config", "import", edited_path.to_str().unwrap()],
        vec![
            "config",
            "import",
            "--replace",
            edited_path.to_str().unwrap(),
        ],
    ] {
        let msg = stderr_line(&s.cli(&args));
        assert!(
            msg.contains(&cid) && msg.contains("front") && msg.contains("porch"),
            "unexpected rekey refusal: {msg}"
        );
    }

    assert_eq!(
        String::from_utf8(s.cli(&["camera", "list"]).stdout).unwrap(),
        "front\n"
    );
    let msg = stderr_line(&s.cli(&["camera", "add", "front", "--main", main, "--sub", sub]));
    assert!(msg.contains("already exists"), "{msg}");
}

#[test]
fn import_refuses_server_path_changes_and_unconfirmed_cap_drop_below_use() {
    let mut s = Service::new();
    let footage = s.dir.path().canonicalize().unwrap().join("footage");
    assert!(s.cli(&["storage", "quota", "80GB"]).status.success());

    let exported = String::from_utf8(s.cli(&["config", "export"]).stdout).unwrap();

    // Changing only [server].footage is refused with or without --replace.
    let mut t_footage: toml::Table = toml::from_str(&exported).unwrap();
    t_footage["server"].as_table_mut().unwrap().insert(
        "footage".into(),
        toml::Value::String("/tmp/other-footage".into()),
    );
    let path_footage = s.dir.path().join("bad-footage.toml");
    std::fs::write(&path_footage, toml::to_string_pretty(&t_footage).unwrap()).unwrap();
    for args in [
        vec!["config", "import", path_footage.to_str().unwrap()],
        vec![
            "config",
            "import",
            "--replace",
            path_footage.to_str().unwrap(),
        ],
    ] {
        let msg = stderr_line(&s.cli(&args));
        assert!(
            msg.contains("moving footage") && msg.contains("footage"),
            "unexpected footage-path refusal: {msg}"
        );
    }

    // Changing only [server].index is refused with or without --replace.
    let mut t_index: toml::Table = toml::from_str(&exported).unwrap();
    t_index["server"].as_table_mut().unwrap().insert(
        "index".into(),
        toml::Value::String("/tmp/elsewhere.db".into()),
    );
    let path_index = s.dir.path().join("bad-index.toml");
    std::fs::write(&path_index, toml::to_string_pretty(&t_index).unwrap()).unwrap();
    for args in [
        vec!["config", "import", path_index.to_str().unwrap()],
        vec![
            "config",
            "import",
            "--replace",
            path_index.to_str().unwrap(),
        ],
    ] {
        let msg = stderr_line(&s.cli(&args));
        assert!(
            msg.contains("moving footage") && msg.contains("index"),
            "unexpected index-path refusal: {msg}"
        );
    }

    // Seed 1.6 GB in use on stopped server, then try importing a 1 GB cap without --replace.
    s.stop();
    let day = footage.join("gate/main/2026-12-13");
    std::fs::create_dir_all(&day).unwrap();
    std::fs::write(day.join("old.mp4"), b"old").unwrap();
    let index = rusqlite::Connection::open(s.dir.path().join("index.db")).unwrap();
    index
        .execute(
            "INSERT INTO segments(stream,path,wall,rtp,bytes,clean,end_us) VALUES('gate/main','gate/main/2026-12-13/old.mp4',1000000,0,1600000000,1,2000000)",
            [],
        )
        .unwrap();
    drop(index);

    let mut t_cap: toml::Table = toml::from_str(&exported).unwrap();
    t_cap["server"]
        .as_table_mut()
        .unwrap()
        .insert("quota_bytes".into(), toml::Value::Integer(1_000_000_000));
    let path_cap = s.dir.path().join("lower-cap.toml");
    std::fs::write(&path_cap, toml::to_string_pretty(&t_cap).unwrap()).unwrap();

    let msg = stderr_line(&s.cli(&["config", "import", path_cap.to_str().unwrap()]));
    assert!(
        msg.contains("600000000") && msg.contains("--replace"),
        "unexpected lower-cap refusal: {msg}"
    );
    let show = String::from_utf8(s.cli(&["storage", "show"]).stdout).unwrap();
    assert!(show.contains("80 GB (80000000000 bytes)"), "{show}");

    assert!(
        s.cli(&["config", "import", "--replace", path_cap.to_str().unwrap()])
            .status
            .success()
    );
    let show = String::from_utf8(s.cli(&["storage", "show"]).stdout).unwrap();
    assert!(show.contains("1 GB (1000000000 bytes)"), "{show}");
}

#[test]
fn import_refuses_dropping_a_credential_without_replace() {
    let s = Service::new();
    let main = "rtsp://127.0.0.1:9/cam/main";
    let sub = "rtsp://127.0.0.1:9/cam/sub";
    let secret = "secret-value-88219";
    let username = "private-cam-user";
    assert!(
        s.cli_with_input(
            &[
                "camera",
                "add",
                "front",
                "--main",
                main,
                "--sub",
                sub,
                "--username",
                username,
            ],
            secret,
        )
        .status
        .success()
    );

    let secrets_before = secret_snapshot(s.dir.path());
    assert_eq!(secrets_before.len(), 1);

    let exported = String::from_utf8(s.cli(&["config", "export"]).stdout).unwrap();
    let mut table: toml::Table = toml::from_str(&exported).unwrap();
    let cid = table["cameras"]
        .as_table()
        .unwrap()
        .keys()
        .next()
        .unwrap()
        .clone();
    table["cameras"][&cid]
        .as_table_mut()
        .unwrap()
        .remove("credential_id");
    table["credentials"].as_table_mut().unwrap().clear();
    let drop_path = s.dir.path().join("drop-cred.toml");
    std::fs::write(&drop_path, toml::to_string_pretty(&table).unwrap()).unwrap();

    // Without --replace: refused, names credential and camera, never username or secret, secrets unchanged.
    let msg = stderr_line(&s.cli(&["config", "import", drop_path.to_str().unwrap()]));
    assert!(
        msg.contains("credential") && msg.contains("front") && msg.contains("--replace"),
        "unexpected credential-drop refusal: {msg}"
    );
    assert!(!msg.contains(username), "username leaked: {msg}");
    assert!(!msg.contains(secret), "secret leaked: {msg}");
    assert_eq!(secret_snapshot(s.dir.path()), secrets_before);

    // With --replace: applied and the dropped credential's secret file is removed.
    assert!(
        s.cli(&["config", "import", "--replace", drop_path.to_str().unwrap()])
            .status
            .success()
    );
    assert!(secret_snapshot(s.dir.path()).is_empty());
}

#[test]
fn camera_list_long_sanitizes_control_and_invisible_characters() {
    let s = Service::new();
    let main = "rtsp://127.0.0.1:9/cam/main";
    let sub = "rtsp://127.0.0.1:9/cam/sub";
    assert!(
        s.cli(&["camera", "add", "front", "--main", main, "--sub", sub])
            .status
            .success()
    );

    // Set a hostile name through config import (which uses the API name rule).
    let exported = String::from_utf8(s.cli(&["config", "export"]).stdout).unwrap();
    let mut table: toml::Table = toml::from_str(&exported).unwrap();
    let cid = table["cameras"]
        .as_table()
        .unwrap()
        .keys()
        .next()
        .unwrap()
        .clone();
    table["cameras"][&cid].as_table_mut().unwrap().insert(
        "name".into(),
        toml::Value::String("evil\tname\nsecond\x1b[31mred".into()),
    );
    let path = s.dir.path().join("hostile-name.toml");
    std::fs::write(&path, toml::to_string_pretty(&table).unwrap()).unwrap();
    assert!(
        s.cli(&["config", "import", path.to_str().unwrap()])
            .status
            .success()
    );

    let out = String::from_utf8(s.cli(&["camera", "list", "--long"]).stdout).unwrap();
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 1, "expected one line, got: {out:?}");
    assert_eq!(
        lines[0].matches('\t').count(),
        1,
        "expected one tab, got: {out:?}"
    );
    assert_eq!(lines[0], "front\tevil?name?second?[31mred");
    assert!(!out.contains('\x1b'));
}

#[test]
fn display_names_reject_invisible_and_direction_changing_characters() {
    let s = Service::new();
    let main = "rtsp://127.0.0.1:9/cam/main";
    let sub = "rtsp://127.0.0.1:9/cam/sub";
    assert!(
        s.cli(&["camera", "add", "front", "--main", main, "--sub", sub])
            .status
            .success()
    );

    // The reviewer's five invisible / direction-changing / separator names.
    for bad in [
        "\u{200B}",
        "\u{202E}gnirts",
        "a\u{2028}b",
        "\u{FEFF}",
        "\u{2066}x",
    ] {
        let add_msg = stderr_line(&s.cli(&[
            "camera", "add", "other", "--name", bad, "--main", main, "--sub", sub,
        ]));
        assert!(
            add_msg.contains("cannot be shown"),
            "unexpected add refusal for {bad:?}: {add_msg}"
        );
        let ren_msg = stderr_line(&s.cli(&["camera", "rename", "front", bad]));
        assert!(
            ren_msg.contains("cannot be shown"),
            "unexpected rename refusal for {bad:?}: {ren_msg}"
        );
    }
}

#[test]
fn storage_show_and_quota_use_the_capped_locations_real_index_and_detect_unmatched_location() {
    use serde_json::json;
    use std::time::{Duration, Instant};

    let mut s = Service::new();
    let (_, auth) = s.owner();
    let h = ("Authorization", auth.as_str());
    let root = s.dir.path().canonicalize().unwrap();

    // Register an explicit index-purpose storage location and a second (uncapped) footage location.
    let idx_dir = root.join("idx-vol");
    let extra_dir = root.join("extra-footage");
    std::fs::create_dir(&idx_dir).unwrap();
    std::fs::create_dir(&extra_dir).unwrap();
    let idx_id = "22222222-0000-4000-8000-000000000001";
    let extra_id = "22222222-0000-4000-8000-000000000002";
    assert_eq!(
        s.request(
            "PUT",
            &format!("/v0/storage/{idx_id}"),
            &[h, ("If-None-Match", "*")],
            Some(&json!({
                "name": "Index disk",
                "directory": idx_dir,
                "purpose": "index",
                "reserve_bytes": 0
            })),
        )
        .status,
        201
    );
    assert_eq!(
        s.request(
            "PUT",
            &format!("/v0/storage/{extra_id}"),
            &[h, ("If-None-Match", "*")],
            Some(&json!({
                "name": "Extra footage",
                "directory": extra_dir,
                "purpose": "footage",
                "reserve_bytes": 0
            })),
        )
        .status,
        201
    );

    // Find the primary (capped) footage location ID.
    let storage_list = s.request("GET", "/v0/storage", &[h], None);
    let primary_id = storage_list.json["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["value"]["directory"].as_str() == root.join("footage").to_str())
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Wait until the running engine has opened both locations' index DBs inside idx_dir.
    let primary_index = idx_dir.join(format!("{primary_id}.db"));
    let extra_index = idx_dir.join(format!("{extra_id}.db"));
    let deadline = Instant::now() + Duration::from_secs(8);
    while !primary_index.exists() || !extra_index.exists() {
        assert!(Instant::now() < deadline, "index files were not created");
        std::thread::sleep(Duration::from_millis(50));
    }

    // Stop server, put 1.6 GB in the primary location's real index and 2.5 GB in the extra location's index.
    // The default data/index.db has 0 bytes.
    s.stop();
    let p_day = root.join("footage/gate/main/2026-12-13");
    std::fs::create_dir_all(&p_day).unwrap();
    std::fs::write(p_day.join("a.mp4"), b"a").unwrap();
    let e_day = extra_dir.join("other/main/2026-12-13");
    std::fs::create_dir_all(&e_day).unwrap();
    std::fs::write(e_day.join("b.mp4"), b"b").unwrap();
    let conn = rusqlite::Connection::open(&primary_index).unwrap();
    conn.execute(
        "INSERT INTO segments(stream,path,wall,rtp,bytes,clean,end_us) VALUES('gate/main','gate/main/2026-12-13/a.mp4',1000000,0,1600000000,1,2000000)",
        [],
    )
    .unwrap();
    drop(conn);
    let extra_conn = rusqlite::Connection::open(&extra_index).unwrap();
    extra_conn
        .execute(
            "INSERT INTO segments(stream,path,wall,rtp,bytes,clean,end_us) VALUES('other/main','other/main/2026-12-13/b.mp4',1000000,0,2500000000,1,2000000)",
            [],
        )
        .unwrap();
    drop(extra_conn);

    // Stopped server: reports 1.6 GB from the index-purpose location (ignoring the 2.5 GB extra location).
    let show = String::from_utf8(s.cli(&["storage", "show"]).stdout).unwrap();
    assert!(
        show.contains(root.join("footage").to_str().unwrap()),
        "{show}"
    );
    assert!(show.contains("1600000000 bytes"), "{show}");
    assert!(!show.contains("4100000000"), "{show}");

    // Lowering below 1.6 GB without --yes asks for confirmation with the true figure (600 MB removed).
    let msg = stderr_line(&s.cli(&["storage", "quota", "1GB"]));
    assert!(
        msg.contains("1600000000") && msg.contains("600000000") && msg.contains("--yes"),
        "unexpected stopped confirmation: {msg}"
    );
    // Setting 2 GB (above primary's 1.6 GB, even though combined is 4.1 GB) succeeds without --yes!
    assert!(s.cli(&["storage", "quota", "2GB"]).status.success());

    // Start the server again: running server ALSO counts only the capped location (1.6 GB, not 4.1 GB).
    s.restart(true);
    let show = String::from_utf8(s.cli(&["storage", "show"]).stdout).unwrap();
    assert!(show.contains("1600000000 bytes"), "{show}");
    assert!(!show.contains("4100000000"), "{show}");
    assert!(s.cli(&["storage", "quota", "2GB"]).status.success());

    // When no footage location matches settings.footage, both commands say so and storage quota refuses.
    let moved_dir = root.join("moved-footage");
    std::fs::create_dir(&moved_dir).unwrap();
    assert_eq!(
        s.request(
            "PUT",
            &format!("/v0/storage/{primary_id}"),
            &[h, ("If-Match", "\"1\"")],
            Some(&json!({
                "name": "Recordings",
                "directory": moved_dir,
                "purpose": "footage",
                "reserve_bytes": 0
            })),
        )
        .status,
        200
    );
    let show = String::from_utf8(s.cli(&["storage", "show"]).stdout).unwrap();
    assert!(
        show.contains("no configured footage location matches"),
        "expected unmatched-location notice in storage show: {show}"
    );
    let msg = stderr_line(&s.cli(&["storage", "quota", "5GB"]));
    assert!(
        msg.contains("no configured footage location matches"),
        "expected unmatched-location refusal in storage quota: {msg}"
    );
}

/// The CLI refuses a cap above the API's exact integer limit (9007199254740991 bytes) with a
/// sentence naming the largest allowed value, and accepts the limit itself. `storage quota` takes MB, GB or TB, so
/// its largest value is 9007199254MB; `config import` takes bytes, so it checks the limit exactly.
#[test]
fn a_quota_above_the_api_integer_limit_is_refused_naming_the_largest_allowed_value() {
    let s = Service::new();
    let msg = stderr_line(&s.cli(&["storage", "quota", "9007199255MB"]));
    assert!(
        msg.contains("9007199255MB") && msg.contains("maximum") && msg.contains("9007199254740991"),
        "unexpected refusal: {msg}"
    );
    let out = s.cli(&["storage", "quota", "9007199254MB"]);
    assert!(out.status.success(), "{out:?}");
    let show = String::from_utf8(s.cli(&["storage", "show"]).stdout).unwrap();
    assert!(show.contains("9007199254000000 bytes"), "{show}");

    let exported = String::from_utf8(s.cli(&["config", "export"]).stdout).unwrap();
    let import = |bytes: i64| {
        let mut t: toml::Table = toml::from_str(&exported).unwrap();
        t["server"]
            .as_table_mut()
            .unwrap()
            .insert("quota_bytes".into(), toml::Value::Integer(bytes));
        let path = s.dir.path().join(format!("cap-{bytes}.toml"));
        std::fs::write(&path, toml::to_string_pretty(&t).unwrap()).unwrap();
        s.cli(&["config", "import", path.to_str().unwrap()])
    };
    let msg = stderr_line(&import(9_007_199_254_740_992));
    assert!(
        msg.contains("maximum") && msg.contains("9007199254740991"),
        "unexpected import refusal: {msg}"
    );
    let out = import(9_007_199_254_740_991);
    assert!(out.status.success(), "{out:?}");
    let show = String::from_utf8(s.cli(&["storage", "show"]).stdout).unwrap();
    assert!(show.contains("9007199254740991 bytes"), "{show}");

    // The legacy `[server]` format (no schema_version) gets the same ceiling, with the same sentence.
    // The file keeps the server's own paths, address and segment length, so only the cap differs.
    let server = exported.parse::<toml::Table>().unwrap()["server"].clone();
    let legacy = |bytes: i64| {
        let mut server = server.as_table().unwrap().clone();
        server.insert("quota_bytes".into(), toml::Value::Integer(bytes));
        let mut t = toml::Table::new();
        t.insert("server".into(), toml::Value::Table(server));
        let path = s.dir.path().join(format!("legacy-cap-{bytes}.toml"));
        std::fs::write(&path, toml::to_string_pretty(&t).unwrap()).unwrap();
        s.cli(&["config", "import", path.to_str().unwrap()])
    };
    assert!(legacy(2_000_000_000_000).status.success());
    let msg = stderr_line(&legacy(9_007_199_254_740_992));
    assert!(
        msg.contains("maximum") && msg.contains("9007199254740991"),
        "unexpected legacy import refusal: {msg}"
    );
    let show = String::from_utf8(s.cli(&["storage", "show"]).stdout).unwrap();
    assert!(
        show.contains("2000000000000 bytes"),
        "the refused cap was written: {show}"
    );
    let out = legacy(9_007_199_254_740_991);
    assert!(out.status.success(), "{out:?}");
    let show = String::from_utf8(s.cli(&["storage", "show"]).stdout).unwrap();
    assert!(show.contains("9007199254740991 bytes"), "{show}");
}

#[test]
fn error_sentences_name_the_specific_cause_for_camera_keys_and_oversized_quota() {
    let s = Service::new();
    let main = "rtsp://127.0.0.1:9/cam/main";
    let sub = "rtsp://127.0.0.1:9/cam/sub";
    assert!(
        s.cli(&["camera", "add", "front", "--main", main, "--sub", sub])
            .status
            .success()
    );

    // Oversized quota names the value and says it exceeds the maximum.
    for huge in ["10000000TB", "18446744073709551615TB"] {
        let msg = stderr_line(&s.cli(&["storage", "quota", huge]));
        assert!(
            msg.contains(huge) && msg.contains("maximum"),
            "unexpected oversized quota sentence for {huge}: {msg}"
        );
    }

    let exported = String::from_utf8(s.cli(&["config", "export"]).stdout).unwrap();
    let base: toml::Table = toml::from_str(&exported).unwrap();
    let cid = base["cameras"]
        .as_table()
        .unwrap()
        .keys()
        .next()
        .unwrap()
        .clone();
    let cam_val = base["cameras"][&cid].clone();
    let other_id = "33333333-0000-4000-8000-000000000002";

    // Duplicate key in [camera_keys].
    let mut t_dup = base.clone();
    t_dup["cameras"]
        .as_table_mut()
        .unwrap()
        .insert(other_id.into(), cam_val.clone());
    t_dup["camera_keys"]
        .as_table_mut()
        .unwrap()
        .insert(other_id.into(), toml::Value::String("FRONT".into()));
    let p_dup = s.dir.path().join("dup-key.toml");
    std::fs::write(&p_dup, toml::to_string_pretty(&t_dup).unwrap()).unwrap();
    let msg = stderr_line(&s.cli(&["config", "import", p_dup.to_str().unwrap()]));
    assert!(
        msg.contains("duplicate") && msg.to_ascii_lowercase().contains("front"),
        "unexpected duplicate key message: {msg}"
    );

    // Entry in [camera_keys] for a camera missing from [cameras].
    let mut t_orphan = base.clone();
    t_orphan["camera_keys"]
        .as_table_mut()
        .unwrap()
        .insert(other_id.into(), toml::Value::String("ghost".into()));
    let p_orphan = s.dir.path().join("orphan-key.toml");
    std::fs::write(&p_orphan, toml::to_string_pretty(&t_orphan).unwrap()).unwrap();
    let msg = stderr_line(&s.cli(&["config", "import", p_orphan.to_str().unwrap()]));
    assert!(
        msg.contains("ghost") && msg.contains(other_id) && msg.contains("[cameras]"),
        "unexpected missing-camera key message: {msg}"
    );

    // Key in [camera_keys] belonging to another live camera names the key and live camera.
    let mut t_live = base;
    t_live["cameras"].as_table_mut().unwrap().clear();
    t_live["cameras"]
        .as_table_mut()
        .unwrap()
        .insert(other_id.into(), cam_val);
    t_live["camera_keys"].as_table_mut().unwrap().clear();
    t_live["camera_keys"]
        .as_table_mut()
        .unwrap()
        .insert(other_id.into(), toml::Value::String("front".into()));
    let p_live = s.dir.path().join("live-key.toml");
    std::fs::write(&p_live, toml::to_string_pretty(&t_live).unwrap()).unwrap();
    let msg = stderr_line(&s.cli(&["config", "import", "--replace", p_live.to_str().unwrap()]));
    assert!(
        msg.contains("front") && msg.contains("live camera") && !msg.contains("removed"),
        "unexpected live-key conflict message: {msg}"
    );
}

#[test]
fn invite_caps_unredeemed_codes_at_eight_and_evicts_the_oldest() {
    use serde_json::{Value, json};
    use std::time::{Duration, Instant};

    let mut s = Service::new();
    let _ = s.owner();

    // Create nine 10-minute owner invitations in a row.
    let mut codes = Vec::new();
    for _ in 0..9 {
        let out = s.cli(&["invite", "--minutes", "10"]);
        assert!(out.status.success(), "{out:?}");
        let payload: Value = serde_json::from_slice(&out.stdout).unwrap();
        codes.push(
            payload["invitation"]["payload"]["code"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }

    let step_clock = |dir: &std::path::Path, offset_us: i64| {
        let clock_file = dir.join("fixture-clock");
        std::fs::write(&clock_file, offset_us.to_string()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while clock_file.exists() {
            assert!(Instant::now() < deadline, "server did not apply clock step");
            std::thread::sleep(Duration::from_millis(25));
        }
    };

    // First (oldest) invitation no longer signs in.
    let k0 = s.key();
    let r0 = s.request(
        "POST",
        "/v0/pairings/redeem",
        &[("Idempotency-Key", &k0)],
        Some(&json!({"code": codes[0], "name": "Evicted", "delivery": "bearer"})),
    );
    assert_eq!(r0.status, 401, "oldest invite should be gone: {}", r0.json);

    // Step the clock past the 1-minute per-source redemption throttle window as needed (well inside 10 min expiry).
    let mut clock_offset = 0i64;
    for (idx, code) in codes.iter().skip(1).enumerate() {
        if idx % 3 == 0 {
            clock_offset += 65_000_000;
            step_clock(s.dir.path(), clock_offset);
        }
        let k = s.key();
        let r = s.request(
            "POST",
            "/v0/pairings/redeem",
            &[("Idempotency-Key", &k)],
            Some(
                &json!({"code": code, "name": format!("Device {}", idx + 2), "delivery": "bearer"}),
            ),
        );
        assert_eq!(
            r.status,
            201,
            "invite #{} should have signed in: {}",
            idx + 2,
            r.json
        );
    }
}

/// A fake model package in a new temporary directory, never a real model: a few bytes standing for the compiled
/// model, a class map, and a manifest with the package's real hash (`hash` replaces it when given).
fn fake_package(
    name: &str,
    version: &str,
    weights: &[u8],
    hash: Option<&str>,
) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    std::fs::create_dir_all(p.join("model.mlmodelc/weights")).unwrap();
    std::fs::write(p.join("model.mlmodelc/model.mil"), b"not a model").unwrap();
    std::fs::write(p.join("model.mlmodelc/weights/weight.bin"), weights).unwrap();
    let classes = "[labels]\n1 = 1\n";
    std::fs::write(p.join("classes.toml"), classes).unwrap();
    let real = sw_vision::package_sha256(&[
        ("classes.toml".to_owned(), classes.as_bytes().to_vec()),
        (
            "model.mlmodelc/model.mil".to_owned(),
            b"not a model".to_vec(),
        ),
        (
            "model.mlmodelc/weights/weight.bin".to_owned(),
            weights.to_vec(),
        ),
    ]);
    let manifest = serde_json::json!({
        "name": name, "version": version, "family": "rf-detr", "input": 512, "letterbox": "black",
        "compute": ["ane"], "licence": "MIT", "source": "https://example.invalid/source",
        "checkpoint_url": "https://example.invalid/checkpoint", "checkpoint_sha256": "a".repeat(64),
        "classes": "coco", "converter": {}, "built": "2026-12-15",
        "package_sha256": hash.unwrap_or(&real),
    });
    std::fs::write(p.join("manifest.json"), manifest.to_string()).unwrap();
    dir
}

/// The installed models as the configuration database keeps them, read without a server.
fn stored_models(data: &std::path::Path) -> Vec<String> {
    let db = rusqlite::Connection::open(data.join("config.db")).unwrap();
    let value: String = db
        .query_row(
            "SELECT value FROM control_items WHERE kind='analysis'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let value: serde_json::Value = serde_json::from_str(&value).unwrap();
    value["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            format!(
                "{}@{}",
                m["name"].as_str().unwrap(),
                m["version"].as_str().unwrap()
            )
        })
        .collect()
}

/// On a data directory no server has used, `models install` installs the package and records the
/// list, and creates nothing else: no footage volume, no footage index, and no recorder settings migrated.
#[test]
fn models_install_on_a_fresh_data_directory_touches_only_the_models_and_their_list() {
    use std::os::unix::fs::PermissionsExt;
    let data = tempfile::tempdir().unwrap();
    std::fs::set_permissions(data.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let package = fake_package("fresh-model", "1", b"weights", None);
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_spywake"))
        .arg("--data-dir")
        .arg(data.path())
        .args(["models", "install", package.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "installed fresh-model@1\n"
    );
    assert_eq!(stored_models(data.path()), ["fresh-model@1"]);
    let mut made: Vec<String> = std::fs::read_dir(data.path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    made.sort();
    // `secrets` is the empty owner-only directory every offline command's credential follow-up opens (sw-serve's
    // `offline_request`); it finds no credentials and changes nothing.
    assert_eq!(
        made,
        ["config.db", "models", "secrets", "service.lock"],
        "{made:?}"
    );
    assert_eq!(
        std::fs::read_dir(data.path().join("secrets"))
            .unwrap()
            .count(),
        0
    );
}

/// An offline command that finds `service.lock` held by another offline command (which never
/// opens the control socket) waits for the lock instead of for a socket, and runs once it is released. So it does when a stopped server left its socket behind, which refuses the connection.
#[test]
fn an_offline_command_waits_for_another_offline_command_holding_the_lock() {
    for stale_socket in [false, true] {
        an_offline_command_waits_for_the_lock(stale_socket);
    }
}

fn an_offline_command_waits_for_the_lock(stale_socket: bool) {
    use std::os::unix::fs::PermissionsExt;
    let data = tempfile::tempdir().unwrap();
    std::fs::set_permissions(data.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = data.path().join("control.sock");
    if stale_socket {
        // Bound and closed: the file stays, owner-only like a server's, and nothing listens on it.
        drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let held = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(data.path().join("service.lock"))
        .unwrap();
    held.lock().unwrap();
    let package = fake_package("waiting-model", "1", b"weights", None);
    let child = std::process::Command::new(env!("CARGO_BIN_EXE_spywake"))
        .arg("--data-dir")
        .arg(data.path())
        .args(["models", "install", package.path().to_str().unwrap()])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Longer than the old one-second wait for a socket.
    std::thread::sleep(std::time::Duration::from_millis(1_500));
    held.unlock().unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "installed waiting-model@1\n"
    );
    assert_eq!(stored_models(data.path()), ["waiting-model@1"]);
    assert_eq!(socket.exists(), stale_socket);
}

#[test]
fn models_install_records_a_package_with_and_without_a_running_server() {
    let mut s = Service::new();
    let (_, auth) = s.owner();
    let listed = |s: &Service| -> Vec<String> {
        let r = s.request(
            "GET",
            "/v0/analysis",
            &[("Authorization", auth.as_str())],
            None,
        );
        assert_eq!(r.status, 200, "{}", r.json);
        r.json["value"]["models"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| {
                format!(
                    "{}@{}",
                    m["name"].as_str().unwrap(),
                    m["version"].as_str().unwrap()
                )
            })
            .collect()
    };
    let models = s.dir.path().join("models");
    let staging_left = || {
        std::fs::read_dir(&models)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with('.'))
    };
    let install = |s: &Service, dir: &tempfile::TempDir| {
        s.cli(&["models", "install", dir.path().to_str().unwrap()])
    };
    assert!(listed(&s).is_empty());

    // With no server running, the command records the package itself; the server lists it when it starts.
    s.stop();
    let first = fake_package("test-model", "1", b"weights one", None);
    let out = install(&s, &first);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "installed test-model@1\n"
    );
    assert!(models.join("test-model/1/manifest.json").is_file());
    assert!(
        models
            .join("test-model/1/model.mlmodelc/weights/weight.bin")
            .is_file()
    );
    assert!(!staging_left());
    // Recorded by the command itself, before any server start could scan.
    assert_eq!(stored_models(s.dir.path()), ["test-model@1"]);
    s.restart(true);
    assert_eq!(listed(&s), ["test-model@1"]);

    // With the server running, it scans again at once, without a restart.
    let second = fake_package("test-model", "2", b"weights two", None);
    let out = install(&s, &second);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(listed(&s), ["test-model@1", "test-model@2"]);

    // The same package again changes nothing.
    let out = install(&s, &first);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "test-model@1 is already installed\n"
    );

    // A different package under an installed name and version, a package whose hash does not match, and a name that
    // is not one directory name are refused, each in one line, and nothing is copied.
    let clash = fake_package("test-model", "1", b"other weights", None);
    let msg = stderr_line(&install(&s, &clash));
    assert!(msg.contains("already installed as test-model@1"), "{msg}");
    let broken = fake_package("broken", "1", b"weights", Some(&"0".repeat(64)));
    let msg = stderr_line(&install(&s, &broken));
    assert!(
        msg.contains("not a usable model package") && msg.contains("hash"),
        "{msg}"
    );
    let escaping = fake_package("../escape", "1", b"weights", None);
    let msg = stderr_line(&install(&s, &escaping));
    assert!(msg.contains("cannot name a directory"), "{msg}");
    assert!(!models.join("broken").exists() && !s.dir.path().join("escape").exists());
    assert!(!staging_left());
    assert_eq!(listed(&s), ["test-model@1", "test-model@2"]);
    let installed =
        std::fs::read(models.join("test-model/1/model.mlmodelc/weights/weight.bin")).unwrap();
    assert_eq!(installed, b"weights one");
}

/// A store from before the marker whose packs are all gone from its mounted image directory
/// cannot verify the directory itself. The server says which wait it is (mounted, but none of the store's pictures
/// found) in its log and its diagnostics, and `spywake analysis images trust` shows what the directory holds of the
/// store, asks (refusing without a terminal unless `--yes`), and marks it, with or without a running server.
#[test]
fn analysis_images_trust_marks_a_stuck_image_directory_after_showing_what_it_holds() {
    use sw_analysis_store::{AnalysisStore, Image, ImageDirectory};
    let mut s = Service::new();
    s.stop();
    let data = s.dir.path().to_owned();
    let (db, root) = (data.join("analysis.sqlite"), data.join("analysis"));
    {
        let mut store = AnalysisStore::open(&db, &root).unwrap();
        store
            .append_preview(
                "front",
                10_000_000,
                Image {
                    width: 64,
                    height: 36,
                    bytes: b"picture".to_vec(),
                },
                "image/webp",
            )
            .unwrap();
    }
    // A store from before the marker, its only pack gone from the mounted directory.
    std::fs::remove_file(root.join(".sw-images")).unwrap();
    std::fs::remove_file(root.join("preview/front/1970-01-01/00.pack")).unwrap();
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute("UPDATE store_identity SET verified_once = 0", [])
        .unwrap();
    {
        let mut store = AnalysisStore::open(&db, &root).unwrap();
        assert!(!store.check_image_volume().unwrap());
        assert_eq!(
            store.image_directory_state().unwrap(),
            ImageDirectory::NotVerified {
                verified_once: false
            }
        );
    }

    // The server tells this wait apart from a volume that is not mounted.
    s.restart(true);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let state = loop {
        let out = s.cli(&["status", "--diagnostic"]);
        assert!(out.status.success(), "{out:?}");
        let status: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let state = status["analysis"]["image_directory"]["state"].clone();
        if !state.is_null() || std::time::Instant::now() > deadline {
            break state;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    assert_eq!(state, "not_verified");
    assert!(
        s.log()
            .contains("is mounted, but none of this store's pictures were found in it; run `spywake analysis images trust`"),
        "{}",
        s.log()
    );

    // With no terminal to ask on, nothing changes without --yes.
    let msg = stderr_line(&s.cli(&["analysis", "images", "trust"]));
    assert!(msg.contains("--yes"), "{msg}");
    assert!(!root.join(".sw-images").exists());

    // With the server running.
    let out = s.cli(&["analysis", "images", "trust", "--yes"]);
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("marker: none"), "{text}");
    assert!(
        text.contains("this store's image packs: 0 present, 1 missing, 0 shorter than recorded"),
        "{text}"
    );
    assert!(root.join(".sw-images").is_file());

    // Without a server, the marker is now the store's own.
    s.stop();
    let out = s.cli(&["analysis", "images", "trust", "--yes"]);
    assert!(out.status.success(), "{out:?}");
    assert!(
        String::from_utf8(out.stdout)
            .unwrap()
            .contains("marker: this store's")
    );
    let mut store = AnalysisStore::open(&db, &root).unwrap();
    assert!(store.check_image_volume().unwrap());
    assert_eq!(store.repair_packs().unwrap().missing_files, 1);
}

/// `camera remove --purge` counts, prints the dialog's lines and asks; only "y" or "yes"
/// typed at a terminal removes, through the running server and with the server stopped; anything else, or input that
/// is not a terminal, removes nothing. A CLI import naming a removed camera's key is refused with `retired_id`.
#[test]
fn camera_remove_purge_asks_first_and_removes_only_on_yes_at_a_terminal() {
    let mut s = Service::new();
    let main = "rtsp://127.0.0.1:9/cam/main";
    let sub = "rtsp://127.0.0.1:9/cam/sub";
    for key in ["porch", "yard"] {
        assert!(
            s.cli(&["camera", "add", key, "--main", main, "--sub", sub])
                .status
                .success()
        );
    }
    let export = s.dir.path().join("before.toml");
    std::fs::write(&export, s.cli(&["config", "export"]).stdout).unwrap();
    // Not a terminal: the lines are printed, nothing is removed.
    let out = s.cli_with_input(&["camera", "remove", "--purge", "porch"], "y\n");
    assert!(!out.status.success());
    let printed = String::from_utf8_lossy(&out.stdout);
    assert!(printed.contains("No footage"), "{printed}");
    assert!(printed.contains("No events"), "{printed}");
    assert!(
        printed.contains("Its zones, masks and settings"),
        "{printed}"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("nothing was removed"),
        "{out:?}"
    );
    let listed = |s: &Service| String::from_utf8(s.cli(&["camera", "list"]).stdout).unwrap();
    assert_eq!(listed(&s), "porch\nyard\n");
    // At a terminal, "n" removes nothing.
    let out = s.at_terminal(&["camera", "remove", "--purge", "porch"], "n\n");
    let printed = String::from_utf8_lossy(&out.stdout);
    assert!(
        printed.contains("Remove porch and delete all of this? [y/N]"),
        "{printed}"
    );
    assert!(printed.contains("Nothing was removed."), "{printed}");
    assert_eq!(listed(&s), "porch\nyard\n");
    // "yes" removes, through the running server.
    let out = s.at_terminal(&["camera", "remove", "--purge", "porch"], "yes\n");
    assert!(out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stdout)
            .contains("porch was removed. Its footage and events are being deleted."),
        "{out:?}"
    );
    assert_eq!(listed(&s), "yard\n");
    // With the server stopped, "y" removes through the same transaction.
    s.stop();
    let out = s.at_terminal(&["camera", "remove", "--purge", "yard"], "y\n");
    assert!(out.status.success(), "{out:?}");
    assert_eq!(listed(&s), "");
    let db = rusqlite::Connection::open(s.dir.path().join("config.db")).unwrap();
    let removals: i64 = db
        .query_row("SELECT count(*) FROM control_removals", [], |r| r.get(0))
        .unwrap();
    assert_eq!(removals, 2);
    // An import naming a removed camera's key is refused, and changes nothing.
    let out = s.cli(&["config", "import", export.to_str().unwrap()]);
    let msg = stderr_line(&out);
    assert!(msg.contains("retired"), "{msg}");
    assert_eq!(listed(&s), "");
}

/// On a data directory that was never started, the legacy `[server]` import (the pre-migration
/// branch, which writes the recorder settings directly) refuses a cap one byte above the API's integer limit with the
/// sentence naming the limit, writes nothing, and accepts the limit itself.
#[test]
fn a_legacy_import_before_the_first_start_refuses_a_cap_above_the_limit() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let footage = dir.path().join("footage");
    std::fs::create_dir_all(&footage).unwrap();
    let legacy = |bytes: u64| {
        let text = format!(
            "[server]\nfootage={:?}\nindex={:?}\nquota_bytes={bytes}\n",
            footage.to_str().unwrap(),
            dir.path().join("index.db").to_str().unwrap()
        );
        let file = dir.path().join(format!("legacy-cap-{bytes}.toml"));
        std::fs::write(&file, text).unwrap();
        api::command(dir.path())
            .args(["config", "import", file.to_str().unwrap()])
            .output()
            .unwrap()
    };
    let stored = || {
        sw_control::recorder::Database::open(dir.path())
            .unwrap()
            .load()
            .unwrap()
            .server
            .quota_bytes
    };
    let before = stored();
    let msg = stderr_line(&legacy(9_007_199_254_740_992));
    assert!(
        msg.contains("maximum") && msg.contains("9007199254740991"),
        "unexpected refusal: {msg}"
    );
    assert_eq!(stored(), before, "the refused cap was written");
    let out = legacy(9_007_199_254_740_991);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(stored(), Some(9_007_199_254_740_991));
}

/// Older paths: on a data directory that was never started, the import's pre-migration branch
/// (a legacy `[server]` file, written straight to the recorder settings) refuses a file that leaves a camera out, with
/// or without --replace, and keeps both cameras.
#[test]
fn an_import_before_the_first_start_never_removes_a_camera() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let footage = dir.path().join("footage");
    std::fs::create_dir_all(&footage).unwrap();
    let legacy = |cameras: &[&str]| {
        let mut lines = vec![
            "[server]".to_owned(),
            format!("footage={:?}", footage.to_str().unwrap()),
            format!("index={:?}", dir.path().join("index.db").to_str().unwrap()),
        ];
        for name in cameras {
            lines.push("[[cameras]]".to_owned());
            lines.push(format!("id={name:?}"));
            for kind in ["main", "sub"] {
                lines.push(format!("[cameras.{kind}]"));
                lines.push(format!("url=\"rtsp://127.0.0.1:9/{name}/{kind}\""));
            }
        }
        let file = dir.path().join(format!("legacy-{}.toml", cameras.len()));
        std::fs::write(&file, lines.join("\n") + "\n").unwrap();
        file
    };
    let cli = |args: &[&str]| api::command(dir.path()).args(args).output().unwrap();
    let both = legacy(&["cam01", "cam02"]);
    let out = cli(&["config", "import", both.to_str().unwrap()]);
    assert!(out.status.success(), "{out:?}");
    let one = legacy(&["cam01"]);
    for replace in [false, true] {
        let mut args = vec!["config", "import"];
        if replace {
            args.push("--replace");
        }
        args.push(one.to_str().unwrap());
        let msg = stderr_line(&cli(&args));
        assert!(
            msg.contains("import leaves out 1 camera (cam02)")
                && msg.contains("spywake camera remove --purge"),
            "{msg}"
        );
    }
    // Still both, in the recorder settings the branch writes.
    let kept: Vec<String> = sw_control::recorder::Database::open(dir.path())
        .unwrap()
        .load()
        .unwrap()
        .cameras
        .into_iter()
        .map(|c| c.id)
        .collect();
    assert_eq!(kept, ["cam01", "cam02"]);
}

/// A test build's `SW_TEST_MODELS_HOST` file in `dir`: the test host's address and root, and `catalogue`.
fn model_host_hook(dir: &std::path::Path, host: &test_host::Host, catalogue: &str) -> String {
    let path = dir.join("model-host.toml");
    let mut table = toml::Table::new();
    table.insert("base".into(), host.base.clone().into());
    table.insert("root_pem".into(), host.root_pem.clone().into());
    table.insert("catalogue".into(), catalogue.into());
    std::fs::write(&path, toml::to_string(&table).unwrap()).unwrap();
    path.to_str().unwrap().to_owned()
}

/// A test host serving the fake package `pulled-model@1`, and the catalogue entry for it.
fn pulled_model_host() -> (test_host::Host, String) {
    let host = test_host::Host::start();
    let files = test_host::package_files("pulled-model", "1", "MIT");
    let archive = test_host::archive(&files, &[]);
    host.put("macos-arm64-coreml/pulled-model/1.tar", archive.clone());
    let entry = test_host::entry_toml(
        "pulled-model",
        "1",
        &archive,
        &test_host::package_hash(&files),
        "",
    );
    (host, entry)
}

/// `models pull` with no server running downloads the package from the catalogue's host, checks it, installs it
/// and records the list as `models install` does; pulled again, it is already installed and nothing is requested. A
/// package outside the catalogue is refused in one line, with no request.
#[test]
fn models_pull_installs_and_records_the_list_without_a_server() {
    use std::os::unix::fs::PermissionsExt;
    let (host, catalogue) = pulled_model_host();
    let hooks = tempfile::tempdir().unwrap();
    let hook = model_host_hook(hooks.path(), &host, &catalogue);
    let data = tempfile::tempdir().unwrap();
    std::fs::set_permissions(data.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let pull = |model: &str| {
        std::process::Command::new(env!("CARGO_BIN_EXE_spywake"))
            .arg("--data-dir")
            .arg(data.path())
            .env("SW_TEST_MODELS_HOST", &hook)
            .args(["models", "pull", model])
            .output()
            .unwrap()
    };
    let out = pull("pulled-model");
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "installed pulled-model@1\n"
    );
    assert_eq!(stored_models(data.path()), ["pulled-model@1"]);
    assert!(
        data.path()
            .join("models/pulled-model/1/model.mlmodelc/model.mil")
            .is_file()
    );
    assert_eq!(
        std::fs::read_dir(data.path().join("models/.staging"))
            .unwrap()
            .count(),
        0
    );
    let out = pull("pulled-model@1");
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "pulled-model@1 is already installed\n"
    );
    assert_eq!(host.requests().len(), 1);
    let line = stderr_line(&pull("other-model"));
    assert!(
        line.contains("other-model is not in this server's model catalogue"),
        "{line}"
    );
    assert_eq!(host.requests().len(), 1);
}

/// With the server running, `models pull` ends as `models install` does: the server scans again at once and
/// lists the package.
#[test]
fn models_pull_with_a_running_server_is_listed_at_once() {
    let (host, catalogue) = pulled_model_host();
    let hooks = tempfile::tempdir().unwrap();
    let hook = model_host_hook(hooks.path(), &host, &catalogue);
    let mut s = Service::new();
    let (_, auth) = s.owner();
    let out = s.cli_env(
        &[("SW_TEST_MODELS_HOST", &hook)],
        &["models", "pull", "pulled-model@1"],
    );
    assert!(out.status.success(), "{out:?}");
    let r = s.request(
        "GET",
        "/v0/analysis",
        &[("Authorization", auth.as_str())],
        None,
    );
    assert_eq!(r.status, 200, "{}", r.json);
    let listed: Vec<&str> = r.json["value"]["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["name"].as_str().unwrap())
        .collect();
    assert_eq!(listed, ["pulled-model"]);
}
