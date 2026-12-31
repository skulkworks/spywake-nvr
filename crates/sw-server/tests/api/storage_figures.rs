//! The storage figures in `GET /status` and `GET /server-settings`, against the running
//! binary. Footage is written into the archives directly as fixture setup, with the server stopped.
use super::Service;
use super::analysis::{
    CAMERA_A, SEC, add_camera, analysed, analysis_state, get, now_us, script, wait, walk,
};
use super::playback::{timeline, write_sized};
use super::review1::device_for;
use super::setup::Fakecam;
use serde_json::{Value, json};
use std::path::PathBuf;
use sw_media::StreamKind;

const CAMERA: &str = "00000000-0000-4000-8000-0000000000c1";
const SECOND: &str = "11111111-0000-4000-8000-000000000031";
const VIEWER: &str = "11111111-0000-4000-8000-0000000000d1";

/// A camera enabled with no endpoints: nothing is ingested, and footage written for it is its own.
fn bare_camera(s: &Service, owner: &str, id: &str) {
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{id}"),
        &[("Authorization", owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Fixture","enabled":true,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
}

/// Adds a footage location in a new directory `name` inside the data directory, on the same drive as the default one.
fn second_location(s: &Service, owner: &str, name: &str) -> PathBuf {
    let dir = s.dir.path().join(name);
    std::fs::create_dir(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let r = s.request(
        "PUT",
        &format!("/v0/storage/{SECOND}"),
        &[("Authorization", owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Second","directory":dir,"purpose":"footage","reserve_bytes":0})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    dir
}

/// The ID of the footage location in the default footage directory.
fn default_location(s: &Service, owner: &str) -> String {
    let footage = s.dir.path().canonicalize().unwrap().join("footage");
    get(s, owner, "/v0/storage")["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["value"]["directory"] == json!(footage))
        .expect("no default footage location")["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// A location's row in `status`.
fn row<'a>(status: &'a Value, id: &str) -> &'a Value {
    status["storage"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["id"] == id)
        .unwrap_or_else(|| panic!("no row for {id}: {status}"))
}

/// A camera's entry in `status.retained`.
fn retained<'a>(status: &'a Value, camera: &str) -> &'a Value {
    status["retained"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["camera_id"] == camera)
        .unwrap_or_else(|| panic!("no retained entry for {camera}: {status}"))
}

/// Waits for a status with both footage locations and the camera, in which every location is connected, checked and
/// has a volume ID, and every camera's figures are complete: they come from the archives' counter readers,
/// which answer a moment after a location opens, so they are partial until then.
fn settled(s: &Service, owner: &str) -> Value {
    wait(
        30,
        "every location connected and checked, and the cameras' figures complete",
        || {
            let status = get(s, owner, "/v0/status");
            let rows = status["storage"].as_array().unwrap();
            let cameras = status["retained"].as_array().unwrap();
            (rows.len() == 2
                && rows.iter().any(|l| l["id"] == SECOND)
                && rows.iter().all(|l| {
                    l["mounted"] == true
                        && l["footage_partial"] == false
                        && l["volume_id"].is_string()
                })
                && cameras.iter().any(|c| c["camera_id"] == CAMERA)
                && cameras.iter().all(|c| c["partial"] == false))
            .then_some(status)
        },
    )
}

fn n(v: &Value) -> u64 {
    v.as_u64().unwrap_or_else(|| panic!("not a number: {v}"))
}

/// Two locations on one volume carry one volume ID, the same after a restart and not a path; each
/// camera's footage is counted by stream over both locations, each location's on its own; and the 24-hour figure is
/// null while its window is incomplete.
#[test]
fn two_locations_on_one_volume_share_a_volume_id_and_footage_is_counted_by_camera_stream_and_location()
 {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    bare_camera(&s, &owner, CAMERA);
    let default = default_location(&s, &owner);
    let second = second_location(&s, &owner, "second");
    s.stop();
    let base = now_us() - 120 * SEC;
    let all = timeline();
    let data = s.dir.path().canonicalize().unwrap();
    let second_index = data.join(format!("archive-{SECOND}.db"));
    write_sized(
        &data.join("footage"),
        &data.join("index.db"),
        base,
        &all[..300],
        StreamKind::Main,
        &[CAMERA],
        1000,
    );
    write_sized(
        &second,
        &second_index,
        base,
        &all[300..],
        StreamKind::Main,
        &[CAMERA],
        1000,
    );
    write_sized(
        &second,
        &second_index,
        base,
        &all,
        StreamKind::Sub,
        &[CAMERA],
        100,
    );
    s.restart(true);

    let status = settled(&s, &owner);
    let (a, b) = (row(&status, &default), row(&status, SECOND));
    let volume = a["volume_id"].as_str().unwrap().to_owned();
    assert_eq!(b["volume_id"], json!(volume), "{status}");
    assert!(
        volume.len() == 32 && volume.bytes().all(|c| c.is_ascii_hexdigit()),
        "{volume}"
    );
    // Both footage figures are known and complete; the camera's streams sum to them.
    let (in_a, in_b) = (n(&a["footage_bytes"]), n(&b["footage_bytes"]));
    let camera = retained(&status, CAMERA);
    let (main, sub) = (n(&camera["main_bytes"]), n(&camera["sub_bytes"]));
    assert_eq!(camera["partial"], false, "{status}");
    assert!(main > in_a && sub > 0, "{status}");
    assert_eq!(main + sub, in_a + in_b, "{status}");
    // The window of the 24-hour figure began at this start: not complete yet.
    for l in [a, b] {
        assert_eq!(l["written_24h_bytes"], Value::Null, "{status}");
    }

    s.restart(true);
    let status = settled(&s, &owner);
    for id in [default.as_str(), SECOND] {
        assert_eq!(row(&status, id)["volume_id"], json!(volume), "{status}");
    }
    assert_eq!(n(&retained(&status, CAMERA)["main_bytes"]), main);
}

/// A footage location that isn't connected marks its own figure and every camera's as partial,
/// and the location still connected stays complete; once it is back and checked, nothing is partial.
#[test]
fn a_location_that_is_not_connected_marks_the_figures_partial() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    bare_camera(&s, &owner, CAMERA);
    let default = default_location(&s, &owner);
    let second = second_location(&s, &owner, "second");
    let status = settled(&s, &owner);
    assert_eq!(retained(&status, CAMERA)["partial"], false, "{status}");

    let away = second.with_file_name("second-away");
    std::fs::rename(&second, &away).unwrap();
    let status = wait(30, "the second location not connected", || {
        let status = get(&s, &owner, "/v0/status");
        (row(&status, SECOND)["mounted"] == false).then_some(status)
    });
    let b = row(&status, SECOND);
    assert_eq!(
        (&b["footage_partial"], &b["footage_bytes"], &b["volume_id"]),
        (&json!(true), &Value::Null, &Value::Null),
        "{status}"
    );
    assert_eq!(row(&status, &default)["footage_partial"], false, "{status}");
    assert_eq!(retained(&status, CAMERA)["partial"], true, "{status}");

    std::fs::rename(&away, &second).unwrap();
    let status = settled(&s, &owner);
    assert_eq!(retained(&status, CAMERA)["partial"], false, "{status}");
}

/// Without an images location the stills are in the data directory, which has a row of its own
/// with their bytes, on the same drive as the default footage location, and they are not counted under that location.
#[test]
fn images_in_the_data_directory_have_a_row_of_their_own() {
    let cam = Fakecam::start(&[]);
    let (s, owner) = analysed();
    let default = default_location(&s, &owner);
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    wait(40, "analysis running", || {
        (analysis_state(&s, &owner, CAMERA_A).as_deref() == Some("running")).then_some(())
    });
    let t0 = now_us() + SEC;
    script(&s, &[walk(t0, t0 + 5 * SEC)]);
    let status = wait(40, "the data directory's pictures counted", || {
        let status = get(&s, &owner, "/v0/status");
        let images = &status["data_images"];
        (images["mounted"] == true && images["images_bytes"].as_u64().is_some_and(|n| n > 0))
            .then_some(status)
    });
    let images = &status["data_images"];
    let footage = row(&status, &default);
    assert!(images["volume_id"].is_string(), "{status}");
    assert_eq!(images["volume_id"], footage["volume_id"], "{status}");
    assert!(
        n(&images["free_bytes"]) > 0 && n(&images["used_bytes"]) > 0,
        "{status}"
    );
    // The footage location counts footage only: exactly what the camera's streams hold, in the same sample. The
    // cameras' figures are what the index has committed, so the camera stops recording first and
    // the comparison waits for the writer's next commit.
    let current = s.request(
        "GET",
        &format!("/v0/cameras/{CAMERA_A}"),
        &[("Authorization", &owner)],
        None,
    );
    let tag = current.header("ETag").unwrap().to_owned();
    let off = s.request(
        "PUT",
        &format!("/v0/cameras/{CAMERA_A}/state"),
        &[("Authorization", &owner), ("If-Match", &tag)],
        Some(&json!({"state":"disabled"})),
    );
    assert_eq!(off.status, 200, "{}", off.json);
    wait(
        40,
        "the footage figure and the camera's streams to agree",
        || {
            let status = get(&s, &owner, "/v0/status");
            let footage = n(&row(&status, &default)["footage_bytes"]);
            let camera = retained(&status, CAMERA_A);
            (footage > 0
                && camera["partial"] == false
                && footage == n(&camera["main_bytes"]) + n(&camera["sub_bytes"]))
            .then_some(())
        },
    );
    // No images location, so no row in storage holds pictures.
    assert!(
        status["storage"]
            .as_array()
            .unwrap()
            .iter()
            .all(|l| l["images_bytes"].is_null()),
        "{status}"
    );
}

/// `GET /server-settings` reports the running server and, read at each request, the cap the CLI
/// changes while it runs and the location it applies to (null when the default directory has no location); a viewer
/// and a key get 403.
#[test]
fn server_settings_report_the_running_server_and_the_current_cap() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let info = get(&s, &owner, "/v0/info");
    assert!(
        info["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("server.settings")),
        "{info}"
    );
    let default = default_location(&s, &owner);
    let port = url::Url::parse(&s.origin).unwrap().port().unwrap();
    let data = s.dir.path().canonicalize().unwrap();
    let mut settings = get(&s, &owner, "/v0/server-settings");
    // The direct certificate's SHA-256 fingerprint (APPFIX4): 32 uppercase hex bytes joined by colons.
    let fingerprint = settings["certificate_sha256"].as_str().unwrap().to_owned();
    let bytes: Vec<&str> = fingerprint.split(':').collect();
    assert!(
        bytes.len() == 32
            && bytes.iter().all(|b| b.len() == 2
                && b.chars()
                    .all(|c| c.is_ascii_digit() || ('A'..='F').contains(&c))),
        "{fingerprint}"
    );
    settings
        .as_object_mut()
        .unwrap()
        .remove("certificate_sha256");
    assert_eq!(
        settings,
        json!({
            "listen": format!("127.0.0.1:{port}"),
            "origin": s.origin,
            "data_directory": data,
            "segment_us": 60_000_000,
            "quota_bytes": null,
            "quota_location_id": default,
            "time_format": "24h",
        })
    );

    // The time format is Viewing's: changed there, the next read has it.
    let r = s.request(
        "PUT",
        "/v0/viewing",
        &[("Authorization", &owner), ("If-Match", "\"1\"")],
        Some(&json!({"not_moving":"faint","labels":"class","tile_boxes":"from_320","plain_motion":"faint","time_format":"12h"})),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(
        get(&s, &owner, "/v0/server-settings")["time_format"],
        json!("12h")
    );

    // The CLI changes the cap while the server runs: the next read has it.
    let out = s.cli(&["storage", "quota", "2TB"]);
    assert!(out.status.success(), "{out:?}");
    let settings = get(&s, &owner, "/v0/server-settings");
    assert_eq!(
        (&settings["quota_bytes"], &settings["quota_location_id"]),
        (&json!(2_000_000_000_000u64), &json!(default))
    );

    // The default location moved elsewhere: the default directory has no location, so the cap applies to none.
    let moved = data.join("moved");
    std::fs::create_dir(&moved).unwrap();
    let path = format!("/v0/storage/{default}");
    let current = s.request("GET", &path, &[("Authorization", &owner)], None);
    let tag = current.header("ETag").unwrap().to_owned();
    let r = s.request(
        "PUT",
        &path,
        &[("Authorization", &owner), ("If-Match", &tag)],
        Some(&json!({"name":"Moved","directory":moved,"purpose":"footage","reserve_bytes":0})),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    let settings = get(&s, &owner, "/v0/server-settings");
    assert_eq!(
        (&settings["quota_bytes"], &settings["quota_location_id"]),
        (&json!(2_000_000_000_000u64), &Value::Null)
    );

    // A viewer, and a key of theirs, may not read it.
    let r = s.request(
        "PUT",
        &format!("/v0/users/{VIEWER}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Viewer","role":"viewer","grants":[]})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let viewer = device_for(&mut s, &owner, VIEWER);
    let idem = s.key();
    let r = s.request(
        "POST",
        "/v0/keys",
        &[("Authorization", &owner), ("Idempotency-Key", &idem)],
        Some(&json!({"user_id":VIEWER,"name":"Viewer key","expires_us":null,"grants":[]})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let key = format!("Bearer {}", r.json["token"].as_str().unwrap());
    for auth in [&viewer, &key] {
        let r = s.request(
            "GET",
            "/v0/server-settings",
            &[("Authorization", auth)],
            None,
        );
        assert_eq!(
            (r.status, r.json["code"].as_str()),
            (403, Some("forbidden")),
            "{}",
            r.json
        );
    }
}

/// A cap stored outside the API's exact integer range (written before the CLI refused one)
/// never turns `GET /server-settings` into a 503: the route answers 200 with `quota_bytes` null.
#[test]
fn a_stored_cap_outside_the_api_integer_range_reads_as_null() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let out = s.cli(&["storage", "quota", "2TB"]);
    assert!(out.status.success(), "{out:?}");
    let config = rusqlite::Connection::open(s.dir.path().join("config.db")).unwrap();
    let changed = config
        .execute(
            "UPDATE settings SET value=replace(value,'quota_bytes = 2000000000000','quota_bytes = 9008000000000000') WHERE id=1",
            [],
        )
        .unwrap();
    assert_eq!(changed, 1);
    let stored: String = config
        .query_row("SELECT value FROM settings WHERE id=1", [], |r| r.get(0))
        .unwrap();
    assert!(
        stored.contains("quota_bytes = 9008000000000000"),
        "{stored}"
    );
    drop(config);
    for _ in 0..2 {
        let r = s.request(
            "GET",
            "/v0/server-settings",
            &[("Authorization", &owner)],
            None,
        );
        assert_eq!(r.status, 200, "{}", r.json);
        assert_eq!(r.json["quota_bytes"], Value::Null, "{}", r.json);
        assert_eq!(
            r.json["quota_location_id"],
            json!(default_location(&s, &owner))
        );
    }
}

/// The stream counters are read on their own, after the status: a read of them that fails
/// (injected through the test-fixtures sibling file `index.db.fail-stream-bytes`) still publishes each sample, marks the
/// retained figures partial, and leaves removals to settle as before there were storage figures.
#[test]
fn a_failed_read_of_the_stream_counters_marks_retained_figures_partial_and_keeps_status_and_removals_going()
 {
    let mut s = Service::with_env(&[("SW_TEST_REMOVAL_SAMPLE_MS", "300")]);
    let (_, owner) = s.owner();
    bare_camera(&s, &owner, CAMERA_A);
    s.stop();
    let data = s.dir.path().canonicalize().unwrap();
    write_sized(
        &data.join("footage"),
        &data.join("index.db"),
        now_us() - 120 * SEC,
        &timeline()[..120],
        StreamKind::Main,
        &[CAMERA_A],
        1000,
    );
    s.restart(true);
    let counted = wait(30, "camera A's footage counted", || {
        let status = get(&s, &owner, "/v0/status");
        let camera = status["retained"]
            .as_array()?
            .iter()
            .find(|c| c["camera_id"] == CAMERA_A)?
            .clone();
        (camera["partial"] == false && camera["main_bytes"].as_u64()? > 0)
            .then_some(n(&status["at_us"]))
    });

    std::fs::write(data.join("index.db.fail-stream-bytes"), b"").unwrap();
    let status = wait(30, "a later status with the figures partial", || {
        let status = get(&s, &owner, "/v0/status");
        (n(&status["at_us"]) > counted && retained(&status, CAMERA_A)["partial"] == true)
            .then_some(status)
    });
    // The location's own figures are still read: only the per-camera ones are short.
    let default = default_location(&s, &owner);
    assert_eq!(row(&status, &default)["mounted"], true, "{status}");
    assert!(n(&row(&status, &default)["footage_bytes"]) > 0, "{status}");
    let later = wait(10, "the status still moving on", || {
        let next = get(&s, &owner, "/v0/status");
        (n(&next["at_us"]) > n(&status["at_us"])).then_some(next)
    });
    assert_eq!(retained(&later, CAMERA_A)["partial"], true, "{later}");

    super::removal::remove_camera_a(&mut s, &owner);
    wait(60, "the removal to complete", || {
        super::removal::completed(&data, CAMERA_A)
            .flatten()
            .map(|_| ())
    });
}

/// A separate index location has a row in `status.storage` with its volume ID, the same as the
/// footage location's on the same filesystem; with its directory missing the row is still there and says it isn't
/// mounted.
#[test]
fn an_index_location_has_a_row_with_its_volume_id_and_one_that_is_missing_says_so() {
    const INDEX: &str = "11111111-0000-4000-8000-000000000041";
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let default = default_location(&s, &owner);
    let dir = s.dir.path().canonicalize().unwrap().join("index-location");
    std::fs::create_dir(&dir).unwrap();
    let r = s.request(
        "PUT",
        &format!("/v0/storage/{INDEX}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Index","directory":dir,"purpose":"index","reserve_bytes":0})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let status = wait(30, "the index location's row with its volume ID", || {
        let status = get(&s, &owner, "/v0/status");
        let rows = status["storage"].as_array()?;
        let index = rows.iter().find(|l| l["id"] == INDEX)?;
        let footage = rows.iter().find(|l| l["id"] == default.as_str())?;
        (index["mounted"] == true
            && index["volume_id"].is_string()
            && footage["volume_id"].is_string())
        .then_some(status)
    });
    let (index, footage) = (row(&status, INDEX), row(&status, &default));
    assert_eq!(index["volume_id"], footage["volume_id"], "{status}");
    assert!(
        n(&index["free_bytes"]) > 0 && n(&index["used_bytes"]) > 0,
        "{status}"
    );
    for figure in [
        "footage_bytes",
        "images_bytes",
        "written_24h_bytes",
        "write_bytes_per_second",
    ] {
        assert_eq!(index[figure], Value::Null, "{figure}: {status}");
    }
    assert_eq!(index["footage_partial"], false, "{status}");

    let away = dir.with_file_name("index-location-away");
    std::fs::rename(&dir, &away).unwrap();
    let status = wait(
        30,
        "the index location's row saying it isn't mounted",
        || {
            let status = get(&s, &owner, "/v0/status");
            let index = status["storage"]
                .as_array()?
                .iter()
                .find(|l| l["id"] == INDEX)?
                .clone();
            (index["mounted"] == false).then_some(status)
        },
    );
    let index = row(&status, INDEX);
    for figure in ["volume_id", "free_bytes", "used_bytes"] {
        assert_eq!(index[figure], Value::Null, "{figure}: {status}");
    }
    std::fs::rename(&away, &dir).unwrap();
    wait(30, "the index location mounted again", || {
        let status = get(&s, &owner, "/v0/status");
        (row(&status, INDEX)["mounted"] == true).then_some(())
    });
}

/// The per-stream counters are read away from the sample. With every location's counter read held
/// after it has what it reads from (an injected hold, `<index>.hold-stream-bytes`, released by the test), `/status`
/// keeps advancing with the cameras' figures partial, and deleting an empty footage location still settles (200, and
/// its row leaves the status). Released, the figures come back, complete and the same as before.
#[test]
fn a_held_counter_read_holds_neither_the_status_nor_a_location_deletion() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    bare_camera(&s, &owner, CAMERA_A);
    second_location(&s, &owner, "second");
    s.stop();
    let data = s.dir.path().canonicalize().unwrap();
    write_sized(
        &data.join("footage"),
        &data.join("index.db"),
        now_us() - 120 * SEC,
        &timeline()[..120],
        StreamKind::Main,
        &[CAMERA_A],
        1000,
    );
    s.restart(true);
    let (counted, main) = wait(30, "camera A's footage counted", || {
        let status = get(&s, &owner, "/v0/status");
        let camera = status["retained"]
            .as_array()?
            .iter()
            .find(|c| c["camera_id"] == CAMERA_A)?
            .clone();
        let main = camera["main_bytes"].as_u64()?;
        (camera["partial"] == false && main > 0).then_some((n(&status["at_us"]), main))
    });

    let holds = [
        data.join("index.db.hold-stream-bytes"),
        data.join(format!("archive-{SECOND}.db.hold-stream-bytes")),
    ];
    for hold in &holds {
        std::fs::write(hold, b"").unwrap();
    }
    let held = wait(30, "a later status with the figures partial", || {
        let status = get(&s, &owner, "/v0/status");
        (n(&status["at_us"]) > counted && retained(&status, CAMERA_A)["partial"] == true)
            .then_some(n(&status["at_us"]))
    });
    wait(10, "the status still advancing", || {
        let status = get(&s, &owner, "/v0/status");
        (n(&status["at_us"]) > held && retained(&status, CAMERA_A)["partial"] == true).then_some(())
    });

    // The second location holds nothing: its deletion is eligible, and settles while both counter reads are held.
    let path = format!("/v0/storage/{SECOND}");
    let current = s.request("GET", &path, &[("Authorization", &owner)], None);
    assert_eq!(current.status, 200, "{}", current.json);
    let tag = current.header("ETag").unwrap().to_owned();
    let r = s.request(
        "DELETE",
        &path,
        &[("Authorization", &owner), ("If-Match", &tag)],
        None,
    );
    assert_eq!(r.status, 200, "{}", r.json);
    wait(
        30,
        "the deleted location's row gone from the status",
        || {
            let status = get(&s, &owner, "/v0/status");
            status["storage"]
                .as_array()?
                .iter()
                .all(|l| l["id"] != SECOND)
                .then_some(())
        },
    );

    for hold in &holds {
        let _ = std::fs::remove_file(hold);
    }
    wait(30, "the figures back once the reads are released", || {
        let status = get(&s, &owner, "/v0/status");
        let camera = retained(&status, CAMERA_A);
        (camera["partial"] == false && n(&camera["main_bytes"]) == main).then_some(())
    });
}

/// While the index location's probe cannot be started (an injected refusal, `SW_TEST_REFUSE_THREADS`
/// listing `index-probe`), the configured index location still has its row, not mounted and with null figures, and
/// the failure is logged once however often the start is tried again. The engine tries again at every sample: once the
/// refusal is lifted, the next try starts the probe and the row is mounted with its volume ID.
#[test]
fn an_index_probe_that_cannot_start_keeps_its_row_and_is_started_again() {
    const INDEX: &str = "11111111-0000-4000-8000-000000000042";
    let refuse_dir = tempfile::tempdir().unwrap();
    let refuse = refuse_dir.path().join("threads");
    std::fs::write(&refuse, "index-probe\n").unwrap();
    let mut s = Service::with_env(&[("SW_TEST_REFUSE_THREADS", refuse.to_str().unwrap())]);
    let (_, owner) = s.owner();
    let dir = s.dir.path().canonicalize().unwrap().join("index-location");
    std::fs::create_dir(&dir).unwrap();
    let r = s.request(
        "PUT",
        &format!("/v0/storage/{INDEX}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Index","directory":dir,"purpose":"index","reserve_bytes":0})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let first = wait(30, "the index location's row", || {
        let status = get(&s, &owner, "/v0/status");
        status["storage"]
            .as_array()?
            .iter()
            .any(|l| l["id"] == INDEX)
            .then_some(n(&status["at_us"]))
    });
    // Several samples later, still refused: the row stays, not mounted, every figure null.
    let status = wait(10, "three more samples", || {
        let status = get(&s, &owner, "/v0/status");
        (n(&status["at_us"]) > first + 3 * SEC as u64).then_some(status)
    });
    let index = row(&status, INDEX);
    assert_eq!(index["mounted"], false, "{status}");
    for figure in ["volume_id", "free_bytes", "used_bytes", "footage_bytes"] {
        assert_eq!(index[figure], Value::Null, "{figure}: {status}");
    }
    // Its fault says it can't be read, and the storage component is degraded for it.
    assert_eq!(index["fault"]["code"], "io_error", "{status}");
    assert_eq!(status["components"]["storage"], "degraded", "{status}");
    let log = s.log();
    assert_eq!(
        log.matches("the index location's prober did not start")
            .count(),
        1,
        "{log}"
    );

    std::fs::remove_file(&refuse).unwrap();
    let status = wait(30, "the index row mounted once the probe starts", || {
        let status = get(&s, &owner, "/v0/status");
        let index = status["storage"]
            .as_array()?
            .iter()
            .find(|l| l["id"] == INDEX)?
            .clone();
        (index["mounted"] == true && index["volume_id"].is_string()).then_some(status)
    });
    assert_eq!(row(&status, INDEX)["fault"], Value::Null, "{status}");
    let status = wait(30, "the storage component ready again", || {
        let status = get(&s, &owner, "/v0/status");
        (status["components"]["storage"] == "ready").then_some(status)
    });
    assert_eq!(row(&status, INDEX)["mounted"], true, "{status}");
    assert_eq!(row(&status, INDEX)["fault"], Value::Null, "{status}");
    assert_eq!(
        row(&status, INDEX)["volume_id"],
        row(&status, &default_location(&s, &owner))["volume_id"],
        "{status}"
    );
    s.stop();
}

/// When a real storage worker exits, the public status says so during the grace period before
/// the server stops: the recorder and storage components failed, and the failing location's row, which is not the
/// first, not mounted with an `io_error` fault, while the other location's row is untouched.
#[test]
fn a_storage_worker_that_exits_marks_its_own_row_in_the_public_status() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let default = default_location(&s, &owner);
    // Rows are listed by ID, so this one comes after the default location's.
    const LAST: &str = "ffffffff-ffff-4fff-bfff-fffffffff181";
    let second = s.dir.path().join("second");
    std::fs::create_dir(&second).unwrap();
    let second = second.canonicalize().unwrap();
    let r = s.request(
        "PUT",
        &format!("/v0/storage/{LAST}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Second","directory":second,"purpose":"footage","reserve_bytes":0})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let status = wait(30, "both locations connected", || {
        let status = get(&s, &owner, "/v0/status");
        let rows = status["storage"].as_array().unwrap();
        (rows.len() == 2 && rows.iter().all(|l| l["mounted"] == true)).then_some(status)
    });
    let rows = status["storage"].as_array().unwrap();
    let position = rows.iter().position(|l| l["id"] == LAST).unwrap();
    assert!(
        position > 0,
        "the failing row should not be the first: {status}"
    );

    std::fs::write(second.join("fixture-stop-maintenance"), []).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let failed = loop {
        let r = s.request("GET", "/v0/status", &[("Authorization", &owner)], None);
        if r.status == 200 && r.json["components"]["storage"] == "failed" {
            break r.json;
        }
        assert!(
            s.running(),
            "the server exited before its status said the worker failed"
        );
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for the failed status"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    assert_eq!(failed["components"]["recorder"], "failed", "{failed}");
    let rows = failed["storage"].as_array().unwrap();
    assert_eq!(rows[position]["id"], LAST, "{failed}");
    let b = row(&failed, LAST);
    assert_eq!(b["mounted"], false, "{failed}");
    assert_eq!(b["fault"]["code"], "io_error", "{failed}");
    assert!(n(&b["fault"]["since_us"]) > 0, "{failed}");
    let a = row(&failed, &default);
    assert_eq!(
        (&a["mounted"], &a["fault"]),
        (&json!(true), &Value::Null),
        "{failed}"
    );
    // The server then stops by itself.
    assert!(
        s.stop_within(std::time::Duration::from_secs(30)),
        "the server did not stop"
    );
}
