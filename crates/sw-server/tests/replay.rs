//! `spywake analysis replay` against a running server on a temporary data directory, with the test build's fake
//! decoder and detector (`SW_TEST_REPLAY_FIXTURE`, which a shipped build does not have). The footage is written
//! while the server is stopped, as fixture setup; the replay then runs while the server holds the archive open.
#[allow(dead_code)]
mod api;
use api::Service;
use serde_json::{Value, json};
use std::{path::Path, process::Command, sync::Arc};
use sw_media::{AccessUnit, Parameters, StreamKey, StreamKind, UnitSink};

const CAMERA: &str = "00000000-0000-4000-8000-0000000000c1";
const SEC: i64 = 1_000_000;
/// A 5 fps sub stream with a key every second.
const FRAME: i64 = 200_000;

fn parameters() -> Arc<Parameters> {
    let init = include_bytes!("../../sw-store/tests/synthetic-avc.init");
    let at = init.windows(4).rposition(|p| p == b"avc1").unwrap() - 4;
    let len = u32::from_be_bytes(init[at..at + 4].try_into().unwrap()) as usize;
    Arc::new(Parameters {
        codec: sw_media::Codec::H264,
        width: 640,
        height: 360,
        sample_entry: init[at..at + len].to_vec().into(),
    })
}

/// Two minutes of `camera`'s sub stream from `base`, into the default footage location.
fn write_footage(data: &Path, base: i64, camera: &str) {
    let root = data.join("footage");
    let mut archive = sw_store::Archive::open(sw_store::Config {
        volume: Some(sw_store::initialize(&root).unwrap()),
        root,
        index: data.join("index.db"),
        segment_seconds: 60,
        quota_bytes: None,
        retention: Default::default(),
        removing: Default::default(),
    })
    .unwrap();
    let key = StreamKey::new(camera, StreamKind::Sub).unwrap();
    let params = parameters();
    let w = archive.writer(&key, false).unwrap();
    for n in 0..600i64 {
        let at = n * FRAME;
        let key = n % 5 == 0;
        w.push(AccessUnit {
            parameters: params.clone(),
            key,
            wall_us: base + at,
            arrival_us: base + at,
            sequence: n as u64,
            camera_tick: at * 9 / 100,
            nominal_ticks: 18_000,
            data: vec![0, 0, 0, 2, if key { 0x65 } else { 0x41 }, 1].into(),
        })
        .unwrap();
    }
    drop(w);
    archive.close_writer(&key).unwrap();
    archive.shutdown().unwrap();
}

/// Unix microseconds as `YYYY-MM-DDTHH:MM:SSZ`.
fn utc(us: i64) -> String {
    let secs = us.div_euclid(SEC);
    let (days, rest) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3_600,
        rest / 60 % 60,
        rest % 60
    )
}

/// The replay command with the fakes, its output and its exit status.
fn replay(s: &Service, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_spywake"))
        .arg("--data-dir")
        .arg(s.dir.path())
        .args(["analysis", "replay"])
        .args(args)
        .env("SW_TEST_REPLAY_FIXTURE", "1")
        .output()
        .unwrap()
}

/// The server's published analysis (the mirror), as counts of active tracks and incidents.
fn mirror(data: &Path) -> (usize, usize) {
    let mut control = sw_control::Control::open(data).unwrap();
    let (tracks, incidents) = control
        .read(sw_control::Credential::Owner, "unix", |a| {
            a.active_analysis()
        })
        .unwrap();
    (tracks.len(), incidents.len())
}

#[test]
fn replay_prints_the_comparison_and_its_json_beside_a_running_server() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let v = json!({"name":"Fixture","enabled":false,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}});
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{CAMERA}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&v),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    s.stop();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_micros() as i64;
    // On a minute, so the fake walker crosses in the first 10 s of each minute.
    let base = (now - 3_600 * SEC).div_euclid(60 * SEC) * 60 * SEC;
    write_footage(s.dir.path(), base, CAMERA);
    s.restart(true);
    let mirrored = mirror(s.dir.path());
    let (from, to) = (utc(base), utc(base + 120 * SEC));

    let out = replay(&s, &["--from", &from, "--to", &to, "--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["outcome"], "completed");
    assert_eq!(v["run"]["kind"], "replay");
    assert_eq!(v["run"]["ended"], true);
    assert_eq!(v["run"]["compute"], "ane", "the server's saved setting");
    assert_eq!(v["workers"], 2);
    assert!(v["overlap"].as_str().unwrap().contains("intersects"));
    assert_eq!(v["known_differences"].as_array().unwrap().len(), 4);
    let cam = &v["cameras"][0];
    assert_eq!(cam["camera"], CAMERA);
    assert_eq!(cam["pictures"], 600);
    assert_eq!(cam["detector_runs"], cam["tickets"]);
    assert!((cam["hours"].as_f64().unwrap() - 120.0 / 3_600.0).abs() < 1e-6);
    assert_eq!(cam["tracks"]["replay"]["all"], 2);
    assert_eq!(cam["tracks"]["live"]["all"], 0);
    let object = cam["incidents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["kind"] == "object")
        .unwrap();
    assert_eq!(object["replay"], 2);
    assert_eq!(object["live"], 0);
    assert_eq!(v["total"]["pictures"], 600);

    // The text form, with another schedule and a label, into a second run.
    let out = replay(
        &s,
        &[
            "--from",
            &from,
            "--to",
            &to,
            "--schedule",
            "always-10",
            "--label",
            "ten",
            "--workers",
            "3",
            "--motion",
            "k=3",
            "--compute",
            "ane",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("\"ten\""), "{text}");
    assert!(text.contains(&format!("Camera {CAMERA}")), "{text}");
    assert!(text.contains("detector runs            600 "), "{text}");
    assert!(text.contains("Overlap: an incident overlaps"), "{text}");
    assert!(
        text.contains("Known differences from the prototype"),
        "{text}"
    );
    assert!(text.contains("Not yet for choosing defaults"), "{text}");
    assert!(!text.to_ascii_lowercase().contains("recorder"), "{text}");

    // Refused requests say why in one line.
    for (args, says) in [
        (
            vec!["--from", &to, "--to", &from],
            "--from must be before --to",
        ),
        (vec!["--from", "yesterday", "--to", &to], "invalid --from"),
        (
            vec!["--from", &from, "--to", &to, "--schedule", "often"],
            "unknown schedule",
        ),
        (
            vec!["--from", &from, "--to", &to, "--camera", "nobody"],
            "unknown camera",
        ),
        (
            vec!["--from", &from, "--to", &to, "--motion", "speed=1"],
            "unknown motion parameter",
        ),
    ] {
        let out = replay(&s, &args);
        assert!(!out.status.success());
        let err = String::from_utf8(out.stderr).unwrap();
        assert_eq!(err.lines().count(), 1, "{err}");
        assert!(err.contains(says), "{err}");
    }

    // The server kept running and recording state; the replay wrote nothing it publishes.
    assert!(s.running());
    assert!(s.cli(&["status"]).status.success());
    assert_eq!(mirror(s.dir.path()), mirrored);
    let db = rusqlite::Connection::open(s.dir.path().join("analysis.sqlite")).unwrap();
    let runs: Vec<(String, Option<String>, bool, String)> = db
        .prepare("SELECT kind, label, ended_us IS NOT NULL, compute FROM runs ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(
        runs,
        vec![
            ("replay".to_owned(), None, true, "ane".to_owned()),
            (
                "replay".to_owned(),
                Some("ten".to_owned()),
                true,
                "ane".to_owned()
            )
        ]
    );
    let stored: i64 = db
        .query_row("SELECT count(*) FROM camera_settings", [], |r| r.get(0))
        .unwrap();
    assert_eq!(stored, 2);
}

/// Puts a camera with no stream endpoints and the given per-stream settings.
fn put_camera(s: &Service, owner: &str, id: &str, settings: Value) {
    let v = json!({"name":"Fixture","enabled":false,"endpoints":{"main":null,"sub":null},"settings":settings});
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{id}"),
        &[("Authorization", owner), ("If-None-Match", "*")],
        Some(&v),
    );
    assert_eq!(r.status, 201, "{}", r.json);
}

/// A camera replayed alone on a server with three cameras analysed gets the live run's settings: incident pre-roll
/// and post-roll from its main stream though its sub stream is analysed, and its own place among the
/// three for the steady schedules' stagger.
#[test]
fn replay_settings_follow_the_main_stream_and_every_enabled_camera() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let ids = [
        "00000000-0000-4000-8000-0000000000a1",
        "00000000-0000-4000-8000-0000000000a2",
        "00000000-0000-4000-8000-0000000000a3",
    ];
    for id in ids {
        let settings = if id == ids[1] {
            json!({
                "main": [{"key":"pre_roll_us","value":3_000_000},{"key":"post_roll_us","value":7_000_000}],
                "sub": [{"key":"pre_roll_us","value":1_000_000},{"key":"post_roll_us","value":2_000_000}],
            })
        } else {
            json!({"main":[],"sub":[]})
        };
        put_camera(&s, &owner, id, settings);
    }
    s.stop();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_micros() as i64;
    let base = (now - 3_600 * SEC).div_euclid(60 * SEC) * 60 * SEC;
    write_footage(s.dir.path(), base, ids[1]);
    s.restart(true);

    let out = replay(
        &s,
        &[
            "--from",
            &utc(base),
            "--to",
            &utc(base + 60 * SEC),
            "--camera",
            ids[1],
            "--json",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let db = rusqlite::Connection::open(s.dir.path().join("analysis.sqlite")).unwrap();
    let stored: Vec<(String, String)> = db
        .prepare("SELECT camera, settings FROM camera_settings")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert_eq!(stored[0].0, ids[1]);
    let settings: Value = serde_json::from_str(&stored[0].1).unwrap();
    assert_eq!(settings["source"], "sub");
    assert_eq!(settings["pre_roll_us"], 3_000_000, "{settings}");
    assert_eq!(settings["post_roll_us"], 7_000_000, "{settings}");
    assert_eq!(settings["cameras"], 3, "{settings}");
    assert_eq!(settings["camera_index"], 1, "{settings}");
}

/// A deleted (retired) camera is not replayed, named or not, and the replay writes nothing for it.
/// A replay already running when the camera is deleted writes nothing for it either once the server has recorded it as
/// retired (while its footage is kept) or removed: the store skips its writes
/// (`a_retired_camera_keeps_its_data_and_gets_no_new_rows` and `nothing_is_written_for_a_removed_camera_after_its_removal`
/// in sw-analysis-store).
#[test]
fn replay_of_a_deleted_camera_is_refused_and_writes_nothing() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    put_camera(&s, &owner, CAMERA, json!({"main":[],"sub":[]}));
    s.stop();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_micros() as i64;
    let base = (now - 3_600 * SEC).div_euclid(60 * SEC) * 60 * SEC;
    write_footage(s.dir.path(), base, CAMERA);
    s.restart(true);
    let key = s.key();
    let r = s.request(
        "POST",
        &format!("/v0/cameras/{CAMERA}/remove"),
        &[
            ("Authorization", &owner),
            ("If-Match", "\"1\""),
            ("Idempotency-Key", &key),
        ],
        None,
    );
    assert_eq!(r.status, 200, "{}", r.json);
    let (from, to) = (utc(base), utc(base + 60 * SEC));
    for (args, says) in [
        (
            vec!["--from", &from, "--to", &to, "--camera", CAMERA],
            "unknown camera",
        ),
        (vec!["--from", &from, "--to", &to], "no camera to replay"),
    ] {
        let out = replay(&s, &args);
        assert!(!out.status.success());
        let err = String::from_utf8(out.stderr).unwrap();
        assert_eq!(err.lines().count(), 1, "{err}");
        assert!(err.contains(says), "{err}");
    }
    let db = rusqlite::Connection::open(s.dir.path().join("analysis.sqlite")).unwrap();
    for table in ["runs", "camera_settings", "tracks", "incidents"] {
        let n: i64 = db
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0, "{table}");
    }
}

/// A data directory with no server configuration (a mistyped `--data-dir`) is refused, and nothing is created in it.
#[test]
fn replay_refuses_a_data_directory_without_a_configuration() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_spywake"))
        .arg("--data-dir")
        .arg(dir.path())
        .args([
            "analysis",
            "replay",
            "--from",
            "2026-01-01T00:00Z",
            "--to",
            "2026-01-01T01:00Z",
        ])
        .env("SW_TEST_REPLAY_FIXTURE", "1")
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8(out.stderr).unwrap();
    assert_eq!(err.lines().count(), 1, "{err}");
    assert!(err.contains("no server configuration"), "{err}");
    let left: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// The analysis store's schema version and whether it has the subject crop table (schema 2).
fn schema(data: &Path) -> (i64, bool) {
    let db = rusqlite::Connection::open(data.join("analysis.sqlite")).unwrap();
    let version = db
        .query_row("SELECT schema_version FROM meta", [], |r| r.get(0))
        .unwrap();
    let crops = db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name = 'snapshot_subjects'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap();
    (version, crops == 1)
}

/// The two-process case: a store at an older schema version is upgraded only under the service lock. While
/// another process owns the data directory (here the test, holding `service.lock` and a read transaction as an older
/// server would), the replay refuses the store in one line and leaves it as it was; with no server, the replay
/// upgrades it as the server does at start.
#[test]
fn replay_upgrades_an_older_analysis_store_only_when_no_server_owns_the_directory() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    put_camera(&s, &owner, CAMERA, json!({"main":[],"sub":[]}));
    s.stop();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_micros() as i64;
    let base = (now - 3_600 * SEC).div_euclid(60 * SEC) * 60 * SEC;
    write_footage(s.dir.path(), base, CAMERA);
    let data = s.dir.path();
    // Back to schema 1, as a server before the analysis read API left the store.
    let db = rusqlite::Connection::open(data.join("analysis.sqlite")).unwrap();
    db.execute_batch(
        "DROP TABLE snapshot_subjects;
         DROP TABLE incident_left_objects;
         ALTER TABLE incidents DROP COLUMN detector_ran;
         ALTER TABLE runs DROP COLUMN options;
         UPDATE meta SET schema_version = 1 WHERE singleton = 1;",
    )
    .unwrap();
    assert_eq!(schema(data), (1, false));
    let (from, to) = (utc(base), utc(base + 60 * SEC));

    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(data.join("service.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    db.execute_batch("BEGIN; SELECT count(*) FROM runs;")
        .unwrap();
    let out = replay(&s, &["--from", &from, "--to", &to, "--json"]);
    assert!(!out.status.success());
    let err = String::from_utf8(out.stderr).unwrap();
    assert_eq!(err.lines().count(), 1, "{err}");
    assert!(err.contains("older schema"), "{err}");
    assert!(err.contains("restart the server"), "{err}");
    db.execute_batch("COMMIT").unwrap();
    assert_eq!(schema(data), (1, false));
    let runs: i64 = db
        .query_row("SELECT count(*) FROM runs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(runs, 0);

    drop(lock);
    let out = replay(&s, &["--from", &from, "--to", &to, "--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(schema(data), (10, true));
}

/// Writes two minutes of each `(base, camera, kind)` stream into the default footage location in one archive open.
fn write_streams(data: &Path, streams: &[(i64, &str, StreamKind)]) {
    let root = data.join("footage");
    let mut archive = sw_store::Archive::open(sw_store::Config {
        volume: Some(sw_store::initialize(&root).unwrap()),
        root,
        index: data.join("index.db"),
        segment_seconds: 60,
        quota_bytes: None,
        retention: Default::default(),
        removing: Default::default(),
    })
    .unwrap();
    let params = parameters();
    for &(base, camera, kind) in streams {
        let key = StreamKey::new(camera, kind).unwrap();
        let w = archive.writer(&key, false).unwrap();
        for n in 0..600i64 {
            let at = n * FRAME;
            let key = n % 5 == 0;
            w.push(AccessUnit {
                parameters: params.clone(),
                key,
                wall_us: base + at,
                arrival_us: base + at,
                sequence: n as u64,
                camera_tick: at * 9 / 100,
                nominal_ticks: 18_000,
                data: vec![0, 0, 0, 2, if key { 0x65 } else { 0x41 }, 1].into(),
            })
            .unwrap();
        }
        drop(w);
        archive.close_writer(&key).unwrap();
    }
    archive.shutdown().unwrap();
}

/// Writes two minutes of `camera`'s `kind` stream from `base` into the default footage location.
fn write_stream_footage(data: &Path, base: i64, camera: &str, kind: StreamKind) {
    write_streams(data, &[(base, camera, kind)]);
}

#[test]
fn replay_source_tiles_validation_options_and_compare_two_runs() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    put_camera(&s, &owner, CAMERA, json!({"main":[],"sub":[]}));
    s.stop();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_micros() as i64;
    let base = (now - 3_600 * SEC).div_euclid(60 * SEC) * 60 * SEC;
    // Start with ONLY sub stream recorded so `--source main` is refused for missing footage.
    write_stream_footage(s.dir.path(), base, CAMERA, StreamKind::Sub);
    s.restart(true);
    let (from, to) = (utc(base), utc(base + 120 * SEC));

    // Refused `--source` and `--tiles` combinations, each in one line.
    for (args, says) in [
        (
            vec!["--from", &from, "--to", &to, "--source", "aux"],
            "--source",
        ),
        (
            vec!["--from", &from, "--to", &to, "--tiles", "5"],
            "--tiles",
        ),
        (
            vec![
                "--from", &from, "--to", &to, "--source", "sub", "--tiles", "1",
            ],
            "--tiles",
        ),
        (
            // The only camera has no main address to take tiles from.
            vec!["--from", &from, "--to", &to, "--tiles", "2"],
            "--tiles",
        ),
        (
            // Main stream is not recorded for these hours yet, so the only camera is skipped.
            vec!["--from", &from, "--to", &to, "--source", "main"],
            "no camera has footage in this window",
        ),
    ] {
        let out = replay(&s, &args);
        assert!(!out.status.success(), "{args:?} unexpectedly succeeded");
        let err = String::from_utf8(out.stderr).unwrap();
        assert_eq!(err.lines().count(), 1, "{args:?}: {err}");
        assert!(err.contains(says), "{args:?}: {err}");
    }

    // Now record main stream footage for the same hours as well.
    s.stop();
    write_stream_footage(s.dir.path(), base, CAMERA, StreamKind::Main);
    s.restart(true);

    // Run 1: sub stream.
    let out_sub = replay(
        &s,
        &[
            "--from", &from, "--to", &to, "--source", "sub", "--label", "sub-run", "--json",
        ],
    );
    assert!(
        out_sub.status.success(),
        "{}",
        String::from_utf8_lossy(&out_sub.stderr)
    );
    let v_sub: Value = serde_json::from_slice(&out_sub.stdout).unwrap();
    let run_sub = v_sub["run"]["id"].as_i64().unwrap();
    assert_eq!(v_sub["source"], "sub");
    assert_eq!(v_sub["tiles"], 0);
    assert_eq!(v_sub["cameras"][0]["tile_calls"], 0);

    // Run 2: main stream with 2 tiles.
    let out_tiles = replay(
        &s,
        &[
            "--from", &from, "--to", &to, "--source", "main", "--tiles", "2", "--label", "main-t2",
            "--json",
        ],
    );
    assert!(
        out_tiles.status.success(),
        "{}",
        String::from_utf8_lossy(&out_tiles.stderr)
    );
    let v_tiles: Value = serde_json::from_slice(&out_tiles.stdout).unwrap();
    let run_tiles = v_tiles["run"]["id"].as_i64().unwrap();
    let run_tiles_uuid = v_tiles["run"]["uuid"].as_str().unwrap().to_owned();
    assert_eq!(v_tiles["source"], "main");
    assert_eq!(v_tiles["tiles"], 2);
    assert!(
        v_tiles["cameras"][0]["tile_calls"].as_u64().unwrap() > 0,
        "{v_tiles}"
    );

    // Options are recorded on both run rows in analysis.sqlite.
    let db = rusqlite::Connection::open(s.dir.path().join("analysis.sqlite")).unwrap();
    let opts_sub: String = db
        .query_row("SELECT options FROM runs WHERE id = ?1", [run_sub], |r| {
            r.get(0)
        })
        .unwrap();
    let opts_tiles: String = db
        .query_row("SELECT options FROM runs WHERE id = ?1", [run_tiles], |r| {
            r.get(0)
        })
        .unwrap();
    let opts_sub: Value = serde_json::from_str(&opts_sub).unwrap();
    let opts_tiles: Value = serde_json::from_str(&opts_tiles).unwrap();
    assert_eq!(opts_sub["source"], "sub");
    assert_eq!(opts_sub["tiles"], 0);
    assert_eq!(opts_tiles["source"], "main");
    assert_eq!(opts_tiles["tiles"], 2);

    // Compare the two runs via `analysis replay compare <run_a> <run_b>` (both JSON and text, by ID and by UUID).
    let cmp_json = replay(
        &s,
        &["compare", &run_sub.to_string(), &run_tiles_uuid, "--json"],
    );
    assert!(
        cmp_json.status.success(),
        "{}",
        String::from_utf8_lossy(&cmp_json.stderr)
    );
    let cv: Value = serde_json::from_slice(&cmp_json.stdout).unwrap();
    assert_eq!(cv["a"]["id"], run_sub);
    assert_eq!(cv["b"]["id"], run_tiles);
    assert_eq!(cv["a"]["tiles"], 0);
    assert_eq!(cv["b"]["tiles"], 2);
    assert!(
        cv["cameras"][0]["b"]["detector"]["tile_calls"]
            .as_u64()
            .unwrap()
            > 0,
        "{cv}"
    );
    let obj = cv["cameras"][0]["incidents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["kind"] == "object")
        .unwrap();
    assert!(obj["only_b"].as_u64().unwrap() >= 1, "{obj}");
    assert!(
        obj["only_b_median_height_px"].as_f64().unwrap() > 0.0,
        "{obj}"
    );

    let cmp_text = replay(
        &s,
        &["compare", &run_sub.to_string(), &run_tiles.to_string()],
    );
    assert!(
        cmp_text.status.success(),
        "{}",
        String::from_utf8_lossy(&cmp_text.stderr)
    );
    let text = String::from_utf8(cmp_text.stdout).unwrap();
    assert!(text.contains("\"sub-run\""), "{text}");
    assert!(text.contains("\"main-t2\""), "{text}");
    assert!(text.contains("tile"), "{text}");
    assert!(text.contains("median height"), "{text}");
    assert!(!text.to_ascii_lowercase().contains("recorder"), "{text}");

    // Comparing runs over different hours is refused in one line.
    let shorter_to = utc(base + 60 * SEC);
    let out_short = replay(
        &s,
        &[
            "--from",
            &from,
            "--to",
            &shorter_to,
            "--source",
            "sub",
            "--json",
        ],
    );
    assert!(out_short.status.success());
    let v_short: Value = serde_json::from_slice(&out_short.stdout).unwrap();
    let run_short = v_short["run"]["id"].as_i64().unwrap();
    let bad_cmp = replay(
        &s,
        &["compare", &run_sub.to_string(), &run_short.to_string()],
    );
    assert!(!bad_cmp.status.success());
    let err = String::from_utf8(bad_cmp.stderr).unwrap();
    assert_eq!(err.lines().count(), 1, "{err}");
    assert!(err.contains("different hours"), "{err}");
}

const CAMERA_2: &str = "00000000-0000-4000-8000-0000000000c2";
const SECOND_STORAGE: &str = "00000000-0000-4000-8000-000000000052";

/// Puts a named camera with no stream endpoints and the given per-stream settings.
fn put_named_camera(s: &Service, owner: &str, id: &str, name: &str, settings: Value) {
    let v = json!({"name":name,"enabled":false,"endpoints":{"main":null,"sub":null},"settings":settings});
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{id}"),
        &[("Authorization", owner), ("If-None-Match", "*")],
        Some(&v),
    );
    assert_eq!(r.status, 201, "{}", r.json);
}

#[test]
fn replay_skips_camera_without_footage_in_window() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    put_named_camera(&s, &owner, CAMERA, "Porch", json!({"main":[],"sub":[]}));
    put_named_camera(
        &s,
        &owner,
        CAMERA_2,
        "Backyard",
        json!({"main":[],"sub":[]}),
    );
    s.stop();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_micros() as i64;
    let base = (now - 3_600 * SEC).div_euclid(60 * SEC) * 60 * SEC;
    // Porch has sub footage in the window; Backyard only has sub footage before the window.
    write_streams(
        s.dir.path(),
        &[
            (base, CAMERA, StreamKind::Sub),
            (base - 600 * SEC, CAMERA_2, StreamKind::Sub),
        ],
    );
    s.restart(true);
    let (from, to) = (utc(base), utc(base + 120 * SEC));

    // JSON output (all enabled cameras).
    let out = replay(&s, &["--from", &from, "--to", &to, "--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["outcome"], "completed");
    assert_eq!(v["cameras"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["cameras"][0]["camera"], CAMERA);
    assert_eq!(v["cameras"][0]["pictures"], 600);
    assert_eq!(
        v["skipped"],
        json!([{
            "camera_id": CAMERA_2,
            "name": "Backyard",
            "stream": "sub",
            "reason": "no_footage",
        }])
    );
    assert_eq!(v["total"]["pictures"], 600);

    // Stored run options and camera_settings record the skip and only the replayed camera.
    let run_id = v["run"]["id"].as_i64().unwrap();
    let db = rusqlite::Connection::open(s.dir.path().join("analysis.sqlite")).unwrap();
    let opts: String = db
        .query_row("SELECT options FROM runs WHERE id = ?1", [run_id], |r| {
            r.get(0)
        })
        .unwrap();
    let opts: Value = serde_json::from_str(&opts).unwrap();
    assert_eq!(opts["cameras"].as_array().unwrap().len(), 1, "{opts}");
    assert_eq!(opts["cameras"][0]["id"], CAMERA);
    assert_eq!(
        opts["skipped"],
        json!([{
            "camera_id": CAMERA_2,
            "name": "Backyard",
            "stream": "sub",
            "reason": "no_footage",
        }])
    );
    let settings_cams: Vec<String> = db
        .prepare("SELECT camera FROM camera_settings WHERE run = ?1")
        .unwrap()
        .query_map([run_id], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(settings_cams, vec![CAMERA.to_owned()]);

    // Text output with explicit `--camera` flags lists the skipped camera near the top.
    let out_text = replay(
        &s,
        &[
            "--from", &from, "--to", &to, "--camera", CAMERA, "--camera", CAMERA_2,
        ],
    );
    assert!(
        out_text.status.success(),
        "{}",
        String::from_utf8_lossy(&out_text.stderr)
    );
    let text = String::from_utf8(out_text.stdout).unwrap();
    let skipped_line = format!("skipped Backyard ({CAMERA_2}): no sub footage in this window");
    let skip_pos = text.find(&skipped_line).expect(&text);
    let cam_pos = text.find(&format!("Camera {CAMERA}")).expect(&text);
    assert!(
        skip_pos < cam_pos,
        "skipped line must appear near the top:\n{text}"
    );
    assert!(!text.contains(&format!("Camera {CAMERA_2}")), "{text}");
    assert!(!text.to_ascii_lowercase().contains("recorder"), "{text}");

    // Footage that starts partway through the window still replays and reports its coverage.
    let (partial_from, partial_to) = (utc(base - 30 * SEC), utc(base + 90 * SEC));
    let out_partial = replay(
        &s,
        &["--from", &partial_from, "--to", &partial_to, "--json"],
    );
    assert!(
        out_partial.status.success(),
        "{}",
        String::from_utf8_lossy(&out_partial.stderr)
    );
    let vp: Value = serde_json::from_slice(&out_partial.stdout).unwrap();
    assert_eq!(vp["cameras"].as_array().unwrap().len(), 1, "{vp}");
    assert_eq!(vp["cameras"][0]["camera"], CAMERA);
    assert_eq!(vp["cameras"][0]["pictures"], 450);
    assert_eq!(vp["skipped"].as_array().unwrap().len(), 1, "{vp}");
    assert_eq!(vp["skipped"][0]["camera_id"], CAMERA_2);
}

#[test]
fn replay_with_source_main_and_tiles_skips_camera_without_main_footage() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    put_named_camera(&s, &owner, CAMERA, "Porch", json!({"main":[],"sub":[]}));
    put_named_camera(
        &s,
        &owner,
        CAMERA_2,
        "Backyard",
        json!({"main":[],"sub":[]}),
    );
    s.stop();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_micros() as i64;
    let base = (now - 3_600 * SEC).div_euclid(60 * SEC) * 60 * SEC;
    // Both have sub footage; only Porch has main footage in the window.
    write_streams(
        s.dir.path(),
        &[
            (base, CAMERA, StreamKind::Sub),
            (base, CAMERA_2, StreamKind::Sub),
            (base, CAMERA, StreamKind::Main),
        ],
    );
    s.restart(true);
    let (from, to) = (utc(base), utc(base + 120 * SEC));

    let out = replay(
        &s,
        &[
            "--from", &from, "--to", &to, "--source", "main", "--tiles", "2", "--json",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["source"], "main");
    assert_eq!(v["tiles"], 2);
    assert_eq!(v["cameras"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["cameras"][0]["camera"], CAMERA);
    assert!(v["cameras"][0]["tile_calls"].as_u64().unwrap() > 0, "{v}");
    assert_eq!(
        v["skipped"],
        json!([{
            "camera_id": CAMERA_2,
            "name": "Backyard",
            "stream": "main",
            "reason": "no_footage",
        }])
    );

    let run_id = v["run"]["id"].as_i64().unwrap();
    let db = rusqlite::Connection::open(s.dir.path().join("analysis.sqlite")).unwrap();
    let opts: String = db
        .query_row("SELECT options FROM runs WHERE id = ?1", [run_id], |r| {
            r.get(0)
        })
        .unwrap();
    let opts: Value = serde_json::from_str(&opts).unwrap();
    assert_eq!(
        opts["skipped"],
        json!([{
            "camera_id": CAMERA_2,
            "name": "Backyard",
            "stream": "main",
            "reason": "no_footage",
        }])
    );

    let out_text = replay(
        &s,
        &[
            "--from", &from, "--to", &to, "--source", "main", "--tiles", "2",
        ],
    );
    assert!(
        out_text.status.success(),
        "{}",
        String::from_utf8_lossy(&out_text.stderr)
    );
    let text = String::from_utf8(out_text.stdout).unwrap();
    assert!(
        text.contains(&format!(
            "skipped Backyard ({CAMERA_2}): no main footage in this window"
        )),
        "{text}"
    );
}

#[test]
fn replay_fails_when_all_cameras_have_no_footage_and_stores_nothing() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    put_named_camera(&s, &owner, CAMERA, "Porch", json!({"main":[],"sub":[]}));
    put_named_camera(
        &s,
        &owner,
        CAMERA_2,
        "Backyard",
        json!({"main":[],"sub":[]}),
    );
    s.stop();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_micros() as i64;
    let base = (now - 3_600 * SEC).div_euclid(60 * SEC) * 60 * SEC;
    // Footage exists only outside the requested window.
    write_stream_footage(s.dir.path(), base - 600 * SEC, CAMERA, StreamKind::Sub);
    s.restart(true);
    let (from, to) = (utc(base), utc(base + 120 * SEC));

    for args in [
        vec!["--from", &from, "--to", &to],
        vec![
            "--from", &from, "--to", &to, "--source", "main", "--tiles", "2",
        ],
        vec!["--from", &from, "--to", &to, "--camera", CAMERA],
    ] {
        let out = replay(&s, &args);
        assert!(!out.status.success(), "{args:?} unexpectedly succeeded");
        let err = String::from_utf8(out.stderr).unwrap();
        assert_eq!(err.lines().count(), 1, "{args:?}: {err}");
        assert!(
            err.contains("no camera has footage in this window"),
            "{args:?}: {err}"
        );
    }

    let db = rusqlite::Connection::open(s.dir.path().join("analysis.sqlite")).unwrap();
    for table in ["runs", "camera_settings", "tracks", "incidents"] {
        let n: i64 = db
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0, "{table}");
    }
}

#[test]
fn compare_lists_skipped_camera_as_not_compared_without_coverage_warning() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    put_named_camera(&s, &owner, CAMERA, "Porch", json!({"main":[],"sub":[]}));
    put_named_camera(
        &s,
        &owner,
        CAMERA_2,
        "Backyard",
        json!({"main":[],"sub":[]}),
    );
    s.stop();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_micros() as i64;
    let base = (now - 3_600 * SEC).div_euclid(60 * SEC) * 60 * SEC;
    // Sub recorded for both cameras; main recorded only for Porch.
    write_streams(
        s.dir.path(),
        &[
            (base, CAMERA, StreamKind::Sub),
            (base, CAMERA_2, StreamKind::Sub),
            (base, CAMERA, StreamKind::Main),
        ],
    );
    s.restart(true);
    let (from, to) = (utc(base), utc(base + 120 * SEC));

    // Run A: sub stream, replays both cameras.
    let out_a = replay(
        &s,
        &[
            "--from", &from, "--to", &to, "--source", "sub", "--label", "sub-all", "--json",
        ],
    );
    assert!(
        out_a.status.success(),
        "{}",
        String::from_utf8_lossy(&out_a.stderr)
    );
    let va: Value = serde_json::from_slice(&out_a.stdout).unwrap();
    let run_a = va["run"]["id"].as_i64().unwrap();
    assert_eq!(va["cameras"].as_array().unwrap().len(), 2, "{va}");
    assert_eq!(va["skipped"], json!([]));

    // Run B: main stream with 2 tiles, skips Backyard.
    let out_b = replay(
        &s,
        &[
            "--from", &from, "--to", &to, "--source", "main", "--tiles", "2", "--label", "main-t2",
            "--json",
        ],
    );
    assert!(
        out_b.status.success(),
        "{}",
        String::from_utf8_lossy(&out_b.stderr)
    );
    let vb: Value = serde_json::from_slice(&out_b.stdout).unwrap();
    let run_b = vb["run"]["id"].as_i64().unwrap();
    assert_eq!(vb["cameras"].as_array().unwrap().len(), 1, "{vb}");

    // Compare A and B as JSON.
    let cmp_json = replay(
        &s,
        &["compare", &run_a.to_string(), &run_b.to_string(), "--json"],
    );
    assert!(
        cmp_json.status.success(),
        "{}",
        String::from_utf8_lossy(&cmp_json.stderr)
    );
    let cv: Value = serde_json::from_slice(&cmp_json.stdout).unwrap();
    assert_eq!(cv["cameras"].as_array().unwrap().len(), 1, "{cv}");
    assert_eq!(cv["cameras"][0]["camera"], CAMERA);
    assert!(cv["cameras"][0]["coverage_warning"].is_null(), "{cv}");
    assert!(cv["total"]["coverage_warning"].is_null(), "{cv}");
    assert_eq!(
        cv["total"]["a"]["pictures"], cv["cameras"][0]["a"]["pictures"],
        "{cv}"
    );
    assert_eq!(
        cv["total"]["b"]["pictures"], cv["cameras"][0]["b"]["pictures"],
        "{cv}"
    );
    assert_eq!(
        cv["not_compared"],
        json!([{
            "camera_id": CAMERA_2,
            "name": "Backyard",
            "skipped_in_a": null,
            "skipped_in_b": { "stream": "main", "reason": "no_footage" },
        }])
    );

    // Compare A and B as text.
    let cmp_text = replay(&s, &["compare", &run_a.to_string(), &run_b.to_string()]);
    assert!(
        cmp_text.status.success(),
        "{}",
        String::from_utf8_lossy(&cmp_text.stderr)
    );
    let text = String::from_utf8(cmp_text.stdout).unwrap();
    assert!(
        text.contains(&format!(
            "not compared Backyard ({CAMERA_2}): skipped in B (no main footage in this window)"
        )),
        "{text}"
    );
    assert!(text.contains(&format!("Camera {CAMERA}")), "{text}");
    assert!(!text.contains(&format!("Camera {CAMERA_2}")), "{text}");
    assert!(
        !text.contains("WARNING: unequal footage coverage"),
        "{text}"
    );
    assert!(!text.to_ascii_lowercase().contains("recorder"), "{text}");
}

#[test]
fn replay_fails_when_a_footage_location_is_away() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let second_dir = s.dir.path().join("second");
    std::fs::create_dir(&second_dir).unwrap();
    let second_dir = second_dir.canonicalize().unwrap();
    let r = s.request(
        "PUT",
        &format!("/v0/storage/{SECOND_STORAGE}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(
            &json!({"name":"Second","directory":second_dir,"purpose":"footage","reserve_bytes":0}),
        ),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    put_named_camera(&s, &owner, CAMERA, "Porch", json!({"main":[],"sub":[]}));
    put_named_camera(
        &s,
        &owner,
        CAMERA_2,
        "Backyard",
        json!({
            "main": [{"key":"location_id","value":SECOND_STORAGE}],
            "sub": [{"key":"location_id","value":SECOND_STORAGE}],
        }),
    );
    s.stop();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_micros() as i64;
    let base = (now - 3_600 * SEC).div_euclid(60 * SEC) * 60 * SEC;
    write_stream_footage(s.dir.path(), base, CAMERA, StreamKind::Sub);
    // Restart once so the server opens the second location and creates its archive index on disk.
    s.restart(true);
    // Wait briefly or stop so the second location's index exists, then unmount the second volume
    // (leaving an empty mount point directory while its index DB on the data dir still exists).
    let second_index = s.dir.path().join(format!("archive-{SECOND_STORAGE}.db"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !second_index.is_file() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(
        second_index.is_file(),
        "expected {}",
        second_index.display()
    );
    s.stop();
    let away = second_dir.with_file_name("second-away");
    std::fs::rename(&second_dir, &away).unwrap();
    std::fs::create_dir(&second_dir).unwrap();
    s.restart(true);
    let (from, to) = (utc(base), utc(base + 120 * SEC));

    let out = replay(&s, &["--from", &from, "--to", &to]);
    assert!(
        !out.status.success(),
        "expected failure when a footage location is away, stdout:\n{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let err = String::from_utf8(out.stderr).unwrap();
    assert_eq!(err.lines().count(), 1, "{err}");
    assert!(err.contains(CAMERA_2), "{err}");
    assert!(err.contains("not mounted"), "{err}");

    let db = rusqlite::Connection::open(s.dir.path().join("analysis.sqlite")).unwrap();
    let runs: i64 = db
        .query_row("SELECT count(*) FROM runs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(runs, 0);
}
