//! The retention estimate and its apply against the running binary. Footage and
//! events are written into the archive and the analysis store directly as fixture setup, with the server stopped; the
//! server's own clean-up and analysis retention then delete what a change makes them delete, which is compared with
//! what the estimate said.
use super::Service;
use super::analysis::{SEC, add_camera_with, get, now_us, put_versioned, wait};
use super::plans::{held, let_go, receipts};
use super::playback::write_sized;
use super::review1::{device_for, set_clock};
use super::setup::Fakecam;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};
use sw_analysis_store::{AnalysisStore, IncidentRow, NewRun, RunKind, TrackRow, WriteOp};
use sw_media::StreamKind;
use uuid::Uuid;

const CAMERA: &str = "00000000-0000-4000-8000-0000000005c1";
const OTHER: &str = "00000000-0000-4000-8000-0000000005c2";
const PRESET: &str = "00000000-0000-4000-8000-0000000005e1";
const SECOND: &str = "00000000-0000-4000-8000-0000000005d1";
const VIEWER: &str = "00000000-0000-4000-8000-0000000005a1";
const HOUR: i64 = 3600 * SEC;
const MINUTE: i64 = 60 * SEC;

/// A camera enabled with no endpoints, so nothing is ingested and footage written for it is its own.
fn bare_camera(s: &Service, owner: &str, id: &str) {
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{id}"),
        &[("Authorization", owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Fixture","enabled":true,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
}

/// Two-minute runs of pictures a second apart, one starting at each of `starts` (offsets from the base time).
fn runs(starts: &[i64]) -> Vec<(u64, i64, bool)> {
    let mut pictures = vec![];
    for start in starts {
        for n in 0..120 {
            pictures.push((pictures.len() as u64, start + n * SEC, true));
        }
    }
    pictures
}

/// A closed incident of `camera` from `start_us`, a second long, written while the server is stopped.
fn seed_incident(data: &Path, camera: &str, start_us: i64) {
    let mut store =
        AnalysisStore::open(&data.join("analysis.sqlite"), &data.join("analysis")).unwrap();
    let run = store
        .live_run(NewRun {
            kind: RunKind::Live,
            model: "seeded@1".to_owned(),
            model_sha256: "2".repeat(64),
            compute: "ane".to_owned(),
            label: None,
            started_us: start_us,
        })
        .unwrap()
        .id;
    let (incident, track, end_us) = (Uuid::new_v4(), Uuid::new_v4(), start_us + SEC);
    store
        .apply(vec![
            WriteOp::Track(TrackRow {
                uuid: track,
                run,
                camera: camera.to_owned(),
                class: 1,
                start_us,
                last_us: end_us,
                end_us: Some(end_us),
                end_reason: Some("left".to_owned()),
                confirmed_us: Some(start_us),
                moved_us: None,
                counted_us: None,
                stationary_since_us: None,
                max_confidence: 50_000,
                samples: 0,
            }),
            WriteOp::Incident(IncidentRow {
                uuid: incident,
                run,
                camera: camera.to_owned(),
                kind: "object".to_owned(),
                start_us,
                end_us: Some(end_us),
                activity_start_us: start_us,
                activity_end_us: end_us,
                snapshot: None,
                motion_peak: None,
                motion_grid: None,
                end_reason: Some("quiet".to_owned()),
                tracks: vec![track],
                classes: vec![(1, 1)],
                zones: vec![],
                detector_ran: Some(true),
                camera_kind: None,
                topic: None,
                region: None,
                with_person: None,
            }),
        ])
        .unwrap();
    store.end_run(run, start_us + 2 * SEC).unwrap();
}

/// The camera's incidents, read beside the running server.
fn incidents(data: &Path, camera: &str) -> i64 {
    let db = rusqlite::Connection::open(data.join("analysis.sqlite")).unwrap();
    db.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
    db.query_row(
        "SELECT count(*) FROM incidents WHERE camera=?1",
        [camera],
        |r| r.get(0),
    )
    .unwrap()
}

/// A stream's sealed segments in the default location's index, by ID: `(wall, end, bytes)`.
fn segments(data: &Path, stream: &str) -> BTreeMap<i64, (i64, i64, i64)> {
    let db = rusqlite::Connection::open(data.join("index.db")).unwrap();
    db.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
    let mut q = db
        .prepare("SELECT id,wall,end_us,bytes FROM segments WHERE stream=?1 AND end_us IS NOT NULL")
        .unwrap();
    q.query_map([stream], |r| {
        Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?)))
    })
    .unwrap()
    .collect::<rusqlite::Result<_>>()
    .unwrap()
}

/// What went of a stream between two reads of its segments: recorded time (spans joined, gaps not counted), bytes,
/// and the first start and last end.
fn gone(
    before: &BTreeMap<i64, (i64, i64, i64)>,
    after: &BTreeMap<i64, (i64, i64, i64)>,
) -> (u64, u64, Option<i64>, Option<i64>) {
    let mut spans: Vec<(i64, i64)> = vec![];
    let mut bytes = 0u64;
    for (id, (wall, end, size)) in before {
        if after.contains_key(id) {
            continue;
        }
        bytes += *size as u64;
        if end > wall {
            spans.push((*wall, *end));
        }
    }
    spans.sort();
    let mut joined: Vec<(i64, i64)> = vec![];
    for (a, b) in spans {
        match joined.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => joined.push((a, b)),
        }
    }
    let recorded = joined.iter().map(|(a, b)| (b - a) as u64).sum();
    (
        recorded,
        bytes,
        joined.first().map(|s| s.0),
        joined.last().map(|s| s.1),
    )
}

/// A stream's entry in a camera's estimate as `(recorded_us, bytes, first_us, last_us)`.
fn estimated(camera: &Value, stream: &str) -> (u64, u64, Option<i64>, Option<i64>) {
    let s = camera["streams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["stream"] == stream)
        .unwrap_or_else(|| panic!("no {stream} stream in {camera}"));
    (
        s["recorded_us"].as_u64().unwrap(),
        s["bytes"].as_u64().unwrap(),
        s["first_us"].as_i64(),
        s["last_us"].as_i64(),
    )
}

fn camera_of<'a>(estimate: &'a Value, id: &str) -> &'a Value {
    estimate["cameras"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["camera_id"] == id)
        .unwrap_or_else(|| panic!("no camera {id} in {estimate}"))
}

/// A resource's version and value.
fn item(s: &Service, owner: &str, path: &str) -> (u64, Value) {
    let item = get(s, owner, path);
    (item["version"].as_u64().unwrap(), item["value"].clone())
}

/// Sets one leaf in a profile's list of settings, adding it when absent.
fn set(profile: &mut Value, key: &str, value: Value) {
    let list = profile.as_array_mut().unwrap();
    match list.iter_mut().find(|s| s["key"] == key) {
        Some(s) => s["value"] = value,
        None => list.push(json!({"key":key,"value":value})),
    }
}

/// The camera change setting these leaves of the camera's own `profile` settings.
fn camera_change(
    s: &Service,
    owner: &str,
    id: &str,
    profile: &str,
    leaves: &[(&str, Value)],
) -> Value {
    let (version, mut value) = item(s, owner, &format!("/v0/cameras/{id}"));
    for (key, leaf) in leaves {
        set(&mut value["settings"][profile], key, leaf.clone());
    }
    json!({"kind":"camera","id":id,"version":version,"value":value})
}

fn preview_with(s: &Service, auth: &str, key: &str, change: &Value) -> crate::api::Reply {
    s.request(
        "POST",
        "/v0/retention-previews",
        &[("Authorization", auth), ("Idempotency-Key", key)],
        Some(change),
    )
}

fn preview(s: &mut Service, owner: &str, change: &Value) -> Value {
    let key = s.key();
    let r = preview_with(s, owner, &key, change);
    assert_eq!(r.status, 201, "{}", r.json);
    r.json
}

fn apply_with(s: &Service, auth: &str, key: &str, id: &str) -> crate::api::Reply {
    s.request(
        "POST",
        &format!("/v0/retention-previews/{id}/apply"),
        &[("Authorization", auth), ("Idempotency-Key", key)],
        None,
    )
}

fn apply(s: &mut Service, owner: &str, preview: &Value) -> Value {
    let key = s.key();
    let r = apply_with(s, owner, &key, preview["id"].as_str().unwrap());
    assert_eq!(r.status, 200, "{}", r.json);
    r.json
}

fn code(r: &crate::api::Reply) -> (u16, &str) {
    (r.status, r.json["code"].as_str().unwrap_or(""))
}

/// Waits for a stream's segments to stop changing once `expected` bytes have gone from `before`.
fn cleaned(
    data: &Path,
    stream: &str,
    before: &BTreeMap<i64, (i64, i64, i64)>,
    expected: u64,
) -> BTreeMap<i64, (i64, i64, i64)> {
    wait(
        60,
        &format!("{stream}'s clean-up to delete {expected} bytes"),
        || {
            let after = segments(data, stream);
            (gone(before, &after).1 >= expected).then_some(after)
        },
    );
    // A few more passes: anything beyond the estimate would go now.
    std::thread::sleep(std::time::Duration::from_secs(3));
    segments(data, stream)
}

/// The estimate is what the clean-up then deletes, for footage and for events, and clean-up
/// that happens anyway isn't counted. Three changes in turn: the main stream's age lowered by a camera change while
/// the sub stream holds older footage (no event goes); the sub stream's age lowered by a change to the defaults
/// (the events before the new floor go); and a main byte cap lowered by an import, which takes all but the newest
/// hour.
#[test]
fn the_estimate_is_what_the_clean_up_then_deletes() {
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_ANALYSIS_RETENTION_MS", "500"),
    ]);
    let (_, owner) = s.owner();
    bare_camera(&s, &owner, CAMERA);
    s.stop();
    let data = s.dir.path().canonicalize().unwrap();
    let base = now_us() - 8 * HOUR;
    // Runs 8 to 1 hours ago, and one 5 minutes ago.
    let starts: Vec<i64> = (0..8)
        .map(|h| h * HOUR)
        .chain([8 * HOUR - 5 * MINUTE])
        .collect();
    let pictures = runs(&starts);
    for (kind, size) in [(StreamKind::Main, 1000), (StreamKind::Sub, 100)] {
        write_sized(
            &data.join("footage"),
            &data.join("index.db"),
            base,
            &pictures,
            kind,
            &[CAMERA],
            size,
        );
    }
    // Two events before the footage left by the second change, two after it.
    for at in [10 * MINUTE, 90 * MINUTE, 2 * HOUR + 30 * SEC, 3 * HOUR] {
        seed_incident(&data, CAMERA, base + at);
    }
    s.restart(true);
    let (main, sub) = (format!("{CAMERA}/main"), format!("{CAMERA}/sub"));

    // 1. The main stream keeps 4.5 hours; the sub stream still holds everything, so the floor stays.
    let change = camera_change(
        &s,
        &owner,
        CAMERA,
        "main",
        &[("max_age_us", json!(9 * HOUR / 2))],
    );
    let first = wait(30, "a complete estimate", || {
        let p = preview(&mut s, &owner, &change);
        p["estimate"]["incomplete"]
            .as_array()
            .unwrap()
            .is_empty()
            .then_some(p)
    });
    let camera = camera_of(&first["estimate"], CAMERA);
    assert_eq!(camera["streams"].as_array().unwrap().len(), 1, "{first}");
    assert_eq!(camera["events"], json!(0), "{first}");
    let going = estimated(camera, "main");
    assert!(going.0 > 0, "{first}");
    let (main_before, sub_before) = (segments(&data, &main), segments(&data, &sub));
    apply(&mut s, &owner, &first);
    let main_after = cleaned(&data, &main, &main_before, going.1);
    assert_eq!(gone(&main_before, &main_after), going, "{first}");
    assert!(gone(&sub_before, &segments(&data, &sub)).1 == 0);
    // Several retention turns later the events are all still there.
    std::thread::sleep(std::time::Duration::from_secs(3));
    assert_eq!(incidents(&data, CAMERA), 4);

    // 2. The defaults keep sub streams 6.5 hours: the floor rises past two of the events.
    let defaults = s.request("GET", "/v0/defaults", &[("Authorization", &owner)], None);
    let (version, mut value) = if defaults.status == 200 {
        (
            json!(defaults.json["version"]),
            defaults.json["value"].clone(),
        )
    } else {
        panic!("no defaults: {}", defaults.json);
    };
    set(&mut value["sub"], "max_age_us", json!(13 * HOUR / 2));
    let change = json!({"kind":"defaults","version":version,"value":value});
    let second = preview(&mut s, &owner, &change);
    let camera = camera_of(&second["estimate"], CAMERA);
    assert_eq!(camera["events"], json!(2), "{second}");
    let going = estimated(camera, "sub");
    let sub_before = segments(&data, &sub);
    apply(&mut s, &owner, &second);
    let sub_after = cleaned(&data, &sub, &sub_before, going.1);
    assert_eq!(gone(&sub_before, &sub_after), going, "{second}");
    wait(30, "the analysis retention to remove two events", || {
        (incidents(&data, CAMERA) == 2).then_some(())
    });
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert_eq!(incidents(&data, CAMERA), 2);

    // 3. An import that caps the camera's main stream at one byte: all but its newest hour goes, which the import
    // preview's estimate says.
    let exported = s.request(
        "GET",
        "/v0/configuration",
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(exported.status, 200);
    let etag = exported.header("ETag").unwrap().to_owned();
    let mut doc: toml::Table =
        toml::from_str(std::str::from_utf8(&exported.bytes).unwrap()).unwrap();
    let settings = doc["cameras"][CAMERA]["settings"].as_table_mut().unwrap();
    let mut list: Value = serde_json::to_value(
        settings
            .get("main")
            .cloned()
            .unwrap_or(toml::Value::Array(vec![])),
    )
    .unwrap();
    set(&mut list, "max_bytes", json!(1));
    settings.insert("main".into(), toml::Value::try_from(&list).unwrap());
    let text = toml::to_string(&doc).unwrap();
    let key = s.key();
    let r = s.request_text(
        "POST",
        "/v0/config/import-preview",
        &[
            ("Authorization", &owner),
            ("Idempotency-Key", &key),
            ("If-Match", &etag),
        ],
        Some(("application/toml", &text)),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    let camera = camera_of(&r.json["retention"], CAMERA);
    let going = estimated(camera, "main");
    let main_before = segments(&data, &main);
    let newest = main_before.values().map(|s| s.1).max().unwrap();
    assert!(going.3.unwrap() <= newest - HOUR, "{}", r.json);
    let r = s.request_text(
        "PUT",
        "/v0/configuration",
        &[("Authorization", &owner), ("If-Match", &etag)],
        Some(("application/toml", &text)),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    let main_after = cleaned(&data, &main, &main_before, going.1);
    assert_eq!(gone(&main_before, &main_after), going);
    // The newest hour is still there.
    assert!(main_after.values().any(|s| s.1 == newest));
}

/// What makes a preview stale and what doesn't, a replay, and who may preview.
#[test]
fn a_preview_goes_stale_only_when_what_it_writes_or_resolves_moves() {
    let cam = Fakecam::start(&[]);
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let r = s.request(
        "PUT",
        &format!("/v0/templates/{PRESET}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Preset","settings":{"main":[{"key":"mode","value":"continuous"}],"sub":[]}})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    add_camera_with(
        &s,
        &owner,
        &cam,
        1,
        CAMERA,
        json!([{"key":"mode","value":"continuous"}]),
        json!([]),
    );
    bare_camera(&s, &owner, OTHER);
    // The camera follows the preset.
    let (_, mut value) = item(&s, &owner, &format!("/v0/cameras/{CAMERA}"));
    value["template_id"] = json!(PRESET);
    value["settings"]["main"] = json!([]);
    super::analysis::put_versioned(&s, &owner, &format!("/v0/cameras/{CAMERA}"), &value);
    let recorded = || {
        let c = get(
            &s,
            &owner,
            &format!(
                "/v0/cameras/{CAMERA}/coverage?stream=main&start_us=0&end_us={}",
                now_us()
            ),
        );
        c["items"].as_array().map_or(0, |i| i.len())
    };
    wait(60, "the camera recording", || {
        (recorded() > 0).then_some(())
    });

    // A camera change previewed, then footage recorded: the apply goes ahead.
    let change = camera_change(
        &s,
        &owner,
        CAMERA,
        "main",
        &[("max_bytes", json!(5_000_000_000u64))],
    );
    let key = s.key();
    let p = preview_with(&s, &owner, &key, &change);
    assert_eq!(p.status, 201, "{}", p.json);
    // The same key answers the same.
    let again = preview_with(&s, &owner, &key, &change);
    assert_eq!((again.status, &again.json), (201, &p.json));
    let started = now_us();
    // Footage recorded at least two seconds past the preview.
    wait(30, "more footage", || {
        let c = get(
            &s,
            &owner,
            &format!(
                "/v0/cameras/{CAMERA}/coverage?stream=main&start_us={started}&end_us={}",
                now_us() + SEC
            ),
        );
        c["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| {
                r["end_us"]
                    .as_i64()
                    .is_some_and(|end| end >= started + 2 * SEC)
            })
            .then_some(())
    });
    // A viewer and a key of theirs may neither preview nor apply.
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
    let api_key = format!("Bearer {}", r.json["token"].as_str().unwrap());
    let id = p.json["id"].as_str().unwrap().to_owned();
    for auth in [&viewer, &api_key] {
        let key = s.key();
        assert_eq!(
            code(&preview_with(&s, auth, &key, &change)),
            (403, "forbidden")
        );
        let key = s.key();
        assert_eq!(code(&apply_with(&s, auth, &key, &id)), (403, "forbidden"));
    }
    let key = s.key();
    let applied = apply_with(&s, &owner, &key, &id);
    assert_eq!(applied.status, 200, "{}", applied.json);
    assert_eq!(
        applied.json[0]["value"]["settings"]["main"][0]["key"],
        "max_bytes"
    );
    // Its replay answers the same; another apply of it finds the camera written since.
    let again = apply_with(&s, &owner, &key, &id);
    assert_eq!((again.status, &again.json), (200, &applied.json));
    let key = s.key();
    assert_eq!(
        code(&apply_with(&s, &owner, &key, &id)),
        (409, "stale_preview")
    );

    // A change to the preset the camera follows, made after the preview, makes it stale.
    let change = camera_change(
        &s,
        &owner,
        CAMERA,
        "main",
        &[("max_bytes", json!(4_000_000_000u64))],
    );
    let p = preview(&mut s, &owner, &change);
    let (_, mut preset) = item(&s, &owner, &format!("/v0/templates/{PRESET}"));
    set(
        &mut preset["settings"]["main"],
        "max_age_us",
        json!(2 * HOUR),
    );
    super::analysis::put_versioned(&s, &owner, &format!("/v0/templates/{PRESET}"), &preset);
    let key = s.key();
    assert_eq!(
        code(&apply_with(&s, &owner, &key, p["id"].as_str().unwrap())),
        (409, "stale_preview")
    );
    // A preset change itself, previewed and applied.
    let (version, mut preset) = item(&s, &owner, &format!("/v0/templates/{PRESET}"));
    set(&mut preset["settings"]["main"], "max_age_us", json!(HOUR));
    let p = preview(
        &mut s,
        &owner,
        &json!({"kind":"preset","id":PRESET,"version":version,"value":preset}),
    );
    assert_eq!(
        camera_of(&p["estimate"], CAMERA)["streams"][0]["stream"],
        "main",
        "{p}"
    );
    apply(&mut s, &owner, &p);

    // A copy whose source changes after the preview is stale.
    let version = |s: &Service, id: &str| item(s, &owner, &format!("/v0/cameras/{id}")).0;
    let copy = json!({"kind":"copy","value":{
        "source":{"camera_id":CAMERA,"version":version(&s, CAMERA)},
        "targets":[{"camera_id":OTHER,"version":version(&s, OTHER)}],
        "sections":["retention"]}});
    let p = preview(&mut s, &owner, &copy);
    assert!(
        camera_of(&p["estimate"], OTHER)["streams"]
            .as_array()
            .unwrap()
            .len()
            == 1,
        "{p}"
    );
    let (_, mut value) = item(&s, &owner, &format!("/v0/cameras/{CAMERA}"));
    value["name"] = json!("Renamed");
    super::analysis::put_versioned(&s, &owner, &format!("/v0/cameras/{CAMERA}"), &value);
    let key = s.key();
    assert_eq!(
        code(&apply_with(&s, &owner, &key, p["id"].as_str().unwrap())),
        (409, "stale_preview")
    );
    // And a fresh one of it applies.
    let copy = json!({"kind":"copy","value":{
        "source":{"camera_id":CAMERA,"version":version(&s, CAMERA)},
        "targets":[{"camera_id":OTHER,"version":version(&s, OTHER)}],
        "sections":["retention"]}});
    let p = preview(&mut s, &owner, &copy);
    let items = apply(&mut s, &owner, &p);
    assert_eq!(items[0]["id"], OTHER);
}

/// A footage location away makes the estimate incomplete, naming it, and with the analysis
/// floor unknown, no camera's events are counted.
#[test]
fn a_location_away_makes_the_estimate_incomplete_and_the_events_unknown() {
    let mut s = Service::with_env(&[("SW_TEST_ANALYSIS", "1")]);
    let (_, owner) = s.owner();
    bare_camera(&s, &owner, CAMERA);
    let dir = s.dir.path().join("second");
    std::fs::create_dir(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let r = s.request(
        "PUT",
        &format!("/v0/storage/{SECOND}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Second","directory":dir,"purpose":"footage","reserve_bytes":0})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let change = camera_change(&s, &owner, CAMERA, "main", &[("max_age_us", json!(HOUR))]);
    let complete = wait(30, "a complete estimate", || {
        let p = preview(&mut s, &owner, &change);
        p["estimate"]["incomplete"]
            .as_array()
            .unwrap()
            .is_empty()
            .then_some(p)
    });
    assert_eq!(
        camera_of(&complete["estimate"], CAMERA)["events"],
        json!(0),
        "{complete}"
    );

    let away = dir.with_file_name("second-away");
    std::fs::rename(&dir, &away).unwrap();
    let p = wait(30, "the second location away", || {
        let p = preview(&mut s, &owner, &change);
        (!p["estimate"]["incomplete"].as_array().unwrap().is_empty()).then_some(p)
    });
    assert_eq!(
        p["estimate"]["incomplete"],
        json!([{"location_id":SECOND,"name":"Second","reason":"away"}]),
        "{p}"
    );
    assert_eq!(
        camera_of(&p["estimate"], CAMERA)["events"],
        Value::Null,
        "{p}"
    );
    // The footage on the default location is still counted.
    assert_eq!(
        camera_of(&p["estimate"], CAMERA)["streams"][0]["stream"],
        "main",
        "{p}"
    );
    std::fs::rename(&away, &dir).unwrap();
}

/// A preview is kept only so long, and not across a restart; its apply then answers 404.
#[test]
fn an_apply_after_the_preview_expired_or_the_server_restarted_is_not_found() {
    let mut s = Service::with_env(&[("SW_TEST_RETENTION_PREVIEW_MS", "1500")]);
    let (_, owner) = s.owner();
    let info = get(&s, &owner, "/v0/info");
    assert!(
        info["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("retention.preview")),
        "{info}"
    );
    bare_camera(&s, &owner, CAMERA);
    let change = camera_change(&s, &owner, CAMERA, "main", &[("max_age_us", json!(HOUR))]);
    let p = preview(&mut s, &owner, &change);
    let lasts = p["expires_us"].as_i64().unwrap() - p["estimate"]["at_us"].as_i64().unwrap();
    assert!((1_000_000..3_000_000).contains(&lasts), "{p}");
    std::thread::sleep(std::time::Duration::from_millis(1600));
    let key = s.key();
    assert_eq!(
        code(&apply_with(&s, &owner, &key, p["id"].as_str().unwrap())),
        (404, "not_found")
    );
    // The key was released with the refusal: a preview and apply with fresh keys work.
    let p = preview(&mut s, &owner, &change);
    s.restart(true);
    let key = s.key();
    assert_eq!(
        code(&apply_with(&s, &owner, &key, p["id"].as_str().unwrap())),
        (404, "not_found")
    );
    let p = preview(&mut s, &owner, &change);
    apply(&mut s, &owner, &p);
}

/// The configuration file with the camera's main stream kept for `age_us`, and the export's ETag.
fn import_text(s: &Service, owner: &str, camera: &str, age_us: i64) -> (String, String) {
    let exported = s.request(
        "GET",
        "/v0/configuration",
        &[("Authorization", owner)],
        None,
    );
    assert_eq!(exported.status, 200);
    let etag = exported.header("ETag").unwrap().to_owned();
    let mut doc: toml::Table =
        toml::from_str(std::str::from_utf8(&exported.bytes).unwrap()).unwrap();
    let settings = doc["cameras"][camera]["settings"].as_table_mut().unwrap();
    let mut list: Value = serde_json::to_value(
        settings
            .get("main")
            .cloned()
            .unwrap_or(toml::Value::Array(vec![])),
    )
    .unwrap();
    set(&mut list, "max_age_us", json!(age_us));
    settings.insert("main".into(), toml::Value::try_from(&list).unwrap());
    (toml::to_string(&doc).unwrap(), etag)
}

/// An import preview, given time for an estimate held by the tests' pause.
fn import_preview(
    s: &Service,
    owner: &str,
    key: &str,
    etag: &str,
    text: &str,
) -> crate::api::Reply {
    s.request_text_within(
        "POST",
        "/v0/config/import-preview",
        &[
            ("Authorization", owner),
            ("Idempotency-Key", key),
            ("If-Match", etag),
        ],
        Some(("application/toml", text)),
        30,
    )
}

/// A preview, given time for an estimate held by the tests' pause.
fn held_preview(s: &Service, owner: &str, key: &str, change: &Value) -> crate::api::Reply {
    s.request_within(
        30,
        "POST",
        "/v0/retention-previews",
        &[("Authorization", owner), ("Idempotency-Key", key)],
        Some(change),
    )
}

/// An import preview repeated with its key starts no second estimate. One sent while the first is
/// still estimating waits for it, and one sent afterwards replays its answer; each answers sooner than an estimate,
/// held here for `PAUSE`, could take.
#[test]
fn a_repeated_import_preview_starts_no_second_estimate() {
    const PAUSE: u64 = 6;
    let mut s = Service::with_env(&[("SW_TEST_RETENTION_ESTIMATE_MS", "6000")]);
    let (_, owner) = s.owner();
    bare_camera(&s, &owner, CAMERA);
    let (text, etag) = import_text(&s, &owner, CAMERA, HOUR);
    let key = s.key();
    let timed = |s: &Service| {
        let started = std::time::Instant::now();
        let r = import_preview(s, &owner, &key, &etag, &text);
        (r, started.elapsed())
    };
    let (first, joined) = std::thread::scope(|scope| {
        let first = scope.spawn(|| timed(&s));
        std::thread::sleep(std::time::Duration::from_secs(2));
        let joined = timed(&s);
        (first.join().unwrap(), joined)
    });
    assert_eq!(first.0.status, 200, "{}", first.0.json);
    assert!(first.0.json["retention"].is_object(), "{}", first.0.json);
    assert!(first.1.as_secs() >= PAUSE, "{:?}", first.1);
    assert_eq!(joined.0.status, 200, "{}", joined.0.json);
    assert_eq!(joined.0.json, first.0.json);
    assert!(
        joined.1.as_secs() < PAUSE,
        "the request with the same key estimated again: {:?}",
        joined.1
    );
    let replayed = timed(&s);
    assert_eq!(replayed.0.json, first.0.json);
    assert!(
        replayed.1.as_secs() < PAUSE,
        "the replay estimated again: {:?}",
        replayed.1
    );
}

/// Estimates from both routes share one bound. With two estimates held and two waiting, a preview
/// is rate limited and an import preview answers without its estimate; once they end, a preview estimates again.
#[test]
fn estimates_past_the_bound_are_refused_or_left_out() {
    let mut s = Service::with_env(&[("SW_TEST_RETENTION_ESTIMATE_MS", "5000")]);
    let (_, owner) = s.owner();
    bare_camera(&s, &owner, CAMERA);
    let change = camera_change(&s, &owner, CAMERA, "main", &[("max_age_us", json!(HOUR))]);
    let keys: Vec<String> = (0..4).map(|_| s.key()).collect();
    let (past, import_key, after) = (s.key(), s.key(), s.key());
    let (text, etag) = import_text(&s, &owner, CAMERA, 2 * HOUR);
    std::thread::scope(|scope| {
        let held: Vec<_> = keys
            .iter()
            .map(|key| scope.spawn(|| held_preview(&s, &owner, key, &change)))
            .collect();
        std::thread::sleep(std::time::Duration::from_millis(2000));
        assert_eq!(
            code(&held_preview(&s, &owner, &past, &change)),
            (429, "rate_limited")
        );
        let r = import_preview(&s, &owner, &import_key, &etag, &text);
        assert_eq!(r.status, 200, "{}", r.json);
        assert!(r.json.get("retention").is_none(), "{}", r.json);
        for answer in held {
            let r = answer.join().unwrap();
            assert_eq!(r.status, 201, "{}", r.json);
        }
    });
    let r = held_preview(&s, &owner, &after, &change);
    assert_eq!(r.status, 201, "{}", r.json);
}

/// Sets a leaf of both of the camera's profiles with a PUT, or with null takes it away.
fn put_camera(s: &Service, owner: &str, id: &str, key: &str, leaf: Value) {
    let path = format!("/v0/cameras/{id}");
    let (_, mut value) = item(s, owner, &path);
    for profile in ["main", "sub"] {
        if leaf.is_null() {
            value["settings"][profile]
                .as_array_mut()
                .unwrap()
                .retain(|s| s["key"] != key);
        } else {
            set(&mut value["settings"][profile], key, leaf.clone());
        }
    }
    put_versioned(s, owner, &path, &value);
}

/// Each configuration's floor is over its own footage locations. The camera's oldest footage is on
/// a second location it recorded to before; it now records to the default one, and two events lie between the two
/// locations' oldest footage. An import that only drops the second location puts the camera in scope, with those two
/// events and no stream changing; one that drops it and lowers the main stream's age on the default location says the
/// same events go, as they then do.
#[test]
fn a_location_the_import_drops_leaves_the_floor_after() {
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_ANALYSIS_RETENTION_MS", "500"),
    ]);
    let (_, owner) = s.owner();
    bare_camera(&s, &owner, CAMERA);
    let second = s.dir.path().join("second");
    std::fs::create_dir(&second).unwrap();
    let second = second.canonicalize().unwrap();
    let r = s.request(
        "PUT",
        &format!("/v0/storage/{SECOND}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Second","directory":second,"purpose":"footage","reserve_bytes":0})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    // Recorded to the second location before, so its limits there are saved; to the default one now.
    put_camera(&s, &owner, CAMERA, "location_id", json!(SECOND));
    put_camera(&s, &owner, CAMERA, "location_id", Value::Null);
    s.stop();
    let data = s.dir.path().canonicalize().unwrap();
    let base = now_us() - 8 * HOUR;
    // On the second location, runs from 8 to 6 hours ago; on the default one, runs from 5 hours ago to now.
    let old = runs(&[0, HOUR, 2 * HOUR]);
    let recent = runs(
        &(3..8)
            .map(|h| h * HOUR)
            .chain([8 * HOUR - 5 * MINUTE])
            .collect::<Vec<_>>(),
    );
    for (kind, size) in [(StreamKind::Main, 1000), (StreamKind::Sub, 100)] {
        write_sized(
            &second,
            &data.join(format!("archive-{SECOND}.db")),
            base,
            &old,
            kind,
            &[CAMERA],
            size,
        );
        write_sized(
            &data.join("footage"),
            &data.join("index.db"),
            base,
            &recent,
            kind,
            &[CAMERA],
            size,
        );
    }
    // Two events between the two locations' oldest footage, one after both.
    for at in [HOUR, 90 * MINUTE, 4 * HOUR] {
        seed_incident(&data, CAMERA, base + at);
    }
    s.restart(true);

    let exported = s.request(
        "GET",
        "/v0/configuration",
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(exported.status, 200);
    let etag = exported.header("ETag").unwrap().to_owned();
    let mut doc: toml::Table =
        toml::from_str(std::str::from_utf8(&exported.bytes).unwrap()).unwrap();
    assert!(
        doc["storage"]
            .as_table_mut()
            .unwrap()
            .remove(SECOND)
            .is_some(),
        "{doc}"
    );
    let dropped = toml::to_string(&doc).unwrap();
    // A new key each time: the same key would replay the first answer.
    let previewed = |s: &mut Service, text: &str| {
        wait(30, "a complete import estimate", || {
            let key = Uuid::new_v4().to_string();
            let r = import_preview(s, &owner, &key, &etag, text);
            assert_eq!(r.status, 200, "{}", r.json);
            assert_eq!(r.json["blockers"], json!([]), "{}", r.json);
            r.json["retention"]["incomplete"]
                .as_array()
                .unwrap()
                .is_empty()
                .then_some(r.json)
        })
    };

    // 1. Only the location goes.
    let only = previewed(&mut s, &dropped);
    let camera = camera_of(&only["retention"], CAMERA);
    assert_eq!(camera["streams"], json!([]), "{only}");
    assert_eq!(camera["events"], json!(2), "{only}");

    // 2. The location goes and the main stream keeps 4.5 hours on the default location.
    let settings = doc["cameras"][CAMERA]["settings"].as_table_mut().unwrap();
    let mut list: Value = serde_json::to_value(
        settings
            .get("main")
            .cloned()
            .unwrap_or(toml::Value::Array(vec![])),
    )
    .unwrap();
    set(&mut list, "max_age_us", json!(9 * HOUR / 2));
    settings.insert("main".into(), toml::Value::try_from(&list).unwrap());
    let text = toml::to_string(&doc).unwrap();
    let both = previewed(&mut s, &text);
    let camera = camera_of(&both["retention"], CAMERA);
    assert_eq!(camera["streams"].as_array().unwrap().len(), 1, "{both}");
    assert_eq!(camera["events"], json!(2), "{both}");
    let r = s.request_text(
        "PUT",
        "/v0/configuration",
        &[("Authorization", &owner), ("If-Match", &etag)],
        Some(("application/toml", &text)),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    wait(60, "the analysis retention to remove two events", || {
        (incidents(&data, CAMERA) == 1).then_some(())
    });
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert_eq!(incidents(&data, CAMERA), 1);
}

/// A preview takes nothing the server records with. While the archive's lock is held (by its
/// maintenance pass, through the test hook), a preview still answers at once; the hold ends later on its own.
#[test]
fn a_preview_answers_while_the_archive_is_held() {
    let hold = tempfile::NamedTempFile::new().unwrap().into_temp_path();
    let held = hold.to_path_buf();
    let mut s = Service::with_env(&[("SW_TEST_ARCHIVE_HOLD", held.to_str().unwrap())]);
    std::fs::remove_file(&held).unwrap();
    let (_, owner) = s.owner();
    bare_camera(&s, &owner, CAMERA);
    let change = camera_change(&s, &owner, CAMERA, "main", &[("max_age_us", json!(HOUR))]);
    let key = s.key();
    std::fs::write(&held, b"").unwrap();
    // Long enough for the maintenance pass to take the lock and hold it.
    std::thread::sleep(std::time::Duration::from_secs(3));
    let (r, took) = std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(20));
            let _ = std::fs::remove_file(&held);
        });
        let started = std::time::Instant::now();
        let r = held_preview(&s, &owner, &key, &change);
        let took = started.elapsed();
        let _ = std::fs::remove_file(&held);
        (r, took)
    });
    assert_eq!(r.status, 201, "{}", r.json);
    assert!(
        took.as_secs() < 10,
        "the preview waited for the archive: {took:?}"
    );
    drop(hold);
}

/// A location counts in full or not at all. Both cameras follow the defaults and have footage on
/// the default location; the estimate's read of the second camera's stream there fails, so the location is listed as
/// being checked and the first camera's footage there, read before, isn't counted either.
#[test]
fn a_location_with_a_read_that_fails_contributes_nothing() {
    let mut s = Service::with_env(&[("SW_TEST_ESTIMATE_FAIL", &format!("{OTHER}/main"))]);
    let (_, owner) = s.owner();
    bare_camera(&s, &owner, CAMERA);
    bare_camera(&s, &owner, OTHER);
    s.stop();
    let data = s.dir.path().canonicalize().unwrap();
    let base = now_us() - 4 * HOUR;
    let pictures = runs(&[0, HOUR, 2 * HOUR, 4 * HOUR - 5 * MINUTE]);
    for kind in [StreamKind::Main, StreamKind::Sub] {
        write_sized(
            &data.join("footage"),
            &data.join("index.db"),
            base,
            &pictures,
            kind,
            &[CAMERA, OTHER],
            100,
        );
    }
    s.restart(true);
    let defaults = get(&s, &owner, "/v0/defaults");
    let mut value = defaults["value"].clone();
    set(&mut value["main"], "max_age_us", json!(2 * HOUR));
    let change = json!({"kind":"defaults","version":defaults["version"],"value":value});
    // The server's sample says the location is mounted and its footage complete: only the failing read leaves it out.
    wait(30, "the location's footage checked", || {
        let status = get(&s, &owner, "/v0/status");
        status["storage"]
            .as_array()
            .unwrap()
            .iter()
            .all(|l| l["mounted"] == true && l["footage_partial"] == false)
            .then_some(())
    });
    let p = preview(&mut s, &owner, &change);
    assert_eq!(
        p["estimate"]["incomplete"].as_array().unwrap().len(),
        1,
        "{p}"
    );
    assert_eq!(p["estimate"]["incomplete"][0]["reason"], "checking", "{p}");
    for camera in [CAMERA, OTHER] {
        let c = camera_of(&p["estimate"], camera);
        assert_eq!(estimated(c, "main"), (0, 0, None, None), "{p}");
        assert_eq!(c["events"], Value::Null, "{p}");
    }
}

/// Fill the room for kept outcomes of the principal that kept the first outcome in the stopped server's `config`
/// database, so the next outcome it keeps is refused by the storage limits. Deleting the receipt keyed `fill` makes
/// room again.
pub fn fill_outcomes(config: &Path) {
    let db = rusqlite::Connection::open(config).unwrap();
    // A running server may be writing too.
    db.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
    let principal: String = db
        .query_row("SELECT principal FROM control_outcomes LIMIT 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    let created = now_us();
    db.execute(
        "INSERT INTO control_receipts(principal,key,digest,created) VALUES(?1,'fill',x'00',?2)",
        rusqlite::params![principal, created],
    )
    .unwrap();
    db.execute(
        "INSERT INTO control_outcomes VALUES(?1,'fill',?2)",
        rusqlite::params![principal, "x".repeat(8 * 1024 * 1024)],
    )
    .unwrap();
}

/// A preview answers 201 only with an answer its key replays. With the owner's room for kept
/// outcomes full, the preview's answer can't be kept: it answers 429 and keeps nothing, and its key is free again, so
/// once there is room the same key previews.
#[test]
fn a_preview_whose_answer_cant_be_kept_answers_the_error() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    bare_camera(&s, &owner, CAMERA);
    let change = camera_change(&s, &owner, CAMERA, "main", &[("max_age_us", json!(HOUR))]);
    preview(&mut s, &owner, &change);
    s.stop();
    let config = s.dir.path().join("config.db");
    fill_outcomes(&config);
    s.restart(true);
    let key = s.key();
    let r = preview_with(&s, &owner, &key, &change);
    assert_eq!(code(&r), (429, "rate_limited"), "{}", r.json);
    // The same key is refused the same way, not answered conflict.
    let r = preview_with(&s, &owner, &key, &change);
    assert_eq!(code(&r), (429, "rate_limited"), "{}", r.json);
    s.stop();
    let db = rusqlite::Connection::open(&config).unwrap();
    db.execute("DELETE FROM control_receipts WHERE key='fill'", [])
        .unwrap();
    drop(db);
    s.restart(true);
    let r = preview_with(&s, &owner, &key, &change);
    assert_eq!(r.status, 201, "{}", r.json);
    let again = preview_with(&s, &owner, &key, &change);
    assert_eq!(again.json, r.json);
}

/// The writer fails a preview's settle twice, then takes it. The answer is stored all the same, and the same key
/// replays it.
#[test]
fn a_preview_whose_settle_fails_twice_still_keeps_its_answer() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    bare_camera(&s, &owner, CAMERA);
    let change = camera_change(&s, &owner, CAMERA, "main", &[("max_age_us", json!(HOUR))]);
    let failing = s.dir.path().join("fixture-settle-fail");
    std::fs::write(&failing, "2").unwrap();
    let key = s.key();
    let r = preview_with(&s, &owner, &key, &change);
    assert_eq!(r.status, 201, "{}", r.json);
    assert!(!failing.exists(), "the settle was not tried twice");
    let again = preview_with(&s, &owner, &key, &change);
    assert_eq!((again.status, &again.json), (201, &r.json));
}

/// The preview expires while its settle's transaction waits for SQLite's write lock. The settle is
/// held right before its transaction opens (`fixture-transaction-hold-a-retention-preview`), with the preview still in
/// time. The test takes config.db's write lock on a connection of its own, lets the settle go (its transaction now
/// waits on that lock), moves the server clock twenty minutes on (past the preview's ten) and releases the lock.
/// Inside the transaction the preview has expired: the request answers 503, no receipt is left for the key, and the
/// same key previews again.
#[test]
fn a_preview_that_expires_while_its_settle_waits_for_the_write_lock_answers_unavailable() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    bare_camera(&s, &owner, CAMERA);
    let change = camera_change(&s, &owner, CAMERA, "main", &[("max_age_us", json!(HOUR))]);
    let hold = s
        .dir
        .path()
        .join("fixture-transaction-hold-a-retention-preview");
    std::fs::write(&hold, []).unwrap();
    let key = s.key();
    let s = std::sync::Arc::new(s);
    let first = {
        let (s, owner, key, change) = (s.clone(), owner.clone(), key.clone(), change.clone());
        std::thread::spawn(move || preview_with(&s, &owner, &key, &change))
    };
    held(&hold);
    let lock = rusqlite::Connection::open(s.dir.path().join("config.db")).unwrap();
    lock.busy_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    let_go(&hold);
    set_clock(&s, "1200000000".into());
    lock.execute_batch("COMMIT").unwrap();
    drop(lock);
    let r = first.join().unwrap();
    assert_eq!(code(&r), (503, "unavailable"), "{}", r.json);
    assert_eq!(receipts(&s, &key), 0, "the key is still reserved");
    set_clock(&s, "0".into());
    let retry = preview_with(&s, &owner, &key, &change);
    assert_eq!(retry.status, 201, "{}", retry.json);
}

/// The preview expires after its answer was kept, before the response is sent. The preview is held
/// just after its settle stored the answer (`fixture-answer-hold-a-retention-preview`; the key's receipt is there), and
/// the server clock moves twenty minutes on. Checked again before the response, the preview has expired: the stored
/// answer goes with the key, the request answers 503, and the same key previews again.
#[test]
fn a_preview_that_expires_after_its_answer_was_kept_answers_unavailable() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    bare_camera(&s, &owner, CAMERA);
    let change = camera_change(&s, &owner, CAMERA, "main", &[("max_age_us", json!(HOUR))]);
    let hold = s.dir.path().join("fixture-answer-hold-a-retention-preview");
    std::fs::write(&hold, []).unwrap();
    let key = s.key();
    let s = std::sync::Arc::new(s);
    let first = {
        let (s, owner, key, change) = (s.clone(), owner.clone(), key.clone(), change.clone());
        std::thread::spawn(move || preview_with(&s, &owner, &key, &change))
    };
    held(&hold);
    assert_eq!(receipts(&s, &key), 1, "the answer was not kept");
    set_clock(&s, "1200000000".into());
    let_go(&hold);
    let r = first.join().unwrap();
    assert_eq!(code(&r), (503, "unavailable"), "{}", r.json);
    assert_eq!(receipts(&s, &key), 0, "the key is still reserved");
    set_clock(&s, "0".into());
    let retry = preview_with(&s, &owner, &key, &change);
    assert_eq!(retry.status, 201, "{}", retry.json);
}

/// Whether `value` conforms to `schema` in the OpenAPI document `doc`: the part of JSON Schema the generated document
/// uses (`$ref`, `type`, `enum`, `properties`, `required`, `additionalProperties`, `items`, `prefixItems`, `anyOf`,
/// `oneOf`, `not`, the numeric bounds and the length and size bounds; `pattern` and `format` are not checked). The
/// first mismatch, with where it is, as the error.
fn conforms(doc: &Value, schema: &Value, value: &Value, at: &str) -> Result<(), String> {
    let fail = |why: String| Err(format!("{at}: {why}"));
    match schema {
        Value::Bool(true) => return Ok(()),
        Value::Bool(false) => return fail("no value is allowed".into()),
        _ => {}
    }
    if let Some(reference) = schema["$ref"].as_str() {
        let pointer = reference.trim_start_matches('#');
        let target = doc
            .pointer(pointer)
            .ok_or(format!("{at}: no {reference}"))?;
        conforms(doc, target, value, at)?;
    }
    if let Some(types) = schema.get("type") {
        let types: Vec<&str> = match types {
            Value::String(t) => vec![t.as_str()],
            Value::Array(list) => list.iter().filter_map(Value::as_str).collect(),
            _ => vec![],
        };
        let is = |t: &str| match t {
            "null" => value.is_null(),
            "boolean" => value.is_boolean(),
            "integer" => value.is_i64() || value.is_u64(),
            "number" => value.is_number(),
            "string" => value.is_string(),
            "array" => value.is_array(),
            "object" => value.is_object(),
            _ => false,
        };
        if !types.iter().any(|t| is(t)) {
            return fail(format!("{value} is not of type {types:?}"));
        }
    }
    if let Some(allowed) = schema["enum"].as_array()
        && !allowed.contains(value)
    {
        return fail(format!("{value} is not one of {allowed:?}"));
    }
    if let Some(n) = value.as_f64() {
        let bound = |key: &str| schema[key].as_f64();
        if bound("minimum").is_some_and(|m| n < m)
            || bound("maximum").is_some_and(|m| n > m)
            || bound("exclusiveMinimum").is_some_and(|m| n <= m)
        {
            return fail(format!("{value} is out of bounds"));
        }
    }
    if let Some(text) = value.as_str() {
        let length = text.chars().count() as u64;
        if schema["minLength"].as_u64().is_some_and(|m| length < m)
            || schema["maxLength"].as_u64().is_some_and(|m| length > m)
        {
            return fail(format!("{value} has the wrong length"));
        }
    }
    if let Some(list) = value.as_array() {
        let n = list.len() as u64;
        if schema["minItems"].as_u64().is_some_and(|m| n < m)
            || schema["maxItems"].as_u64().is_some_and(|m| n > m)
        {
            return fail(format!("{n} items is out of bounds"));
        }
        let prefix = schema["prefixItems"]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        for (i, v) in list.iter().enumerate() {
            let item = prefix.get(i).or(schema.get("items"));
            if let Some(item) = item {
                conforms(doc, item, v, &format!("{at}[{i}]"))?;
            }
        }
    }
    if let Some(object) = value.as_object() {
        let properties = schema["properties"].as_object();
        for name in schema["required"].as_array().into_iter().flatten() {
            let name = name.as_str().unwrap_or_default();
            if !object.contains_key(name) {
                return fail(format!("{name} is required"));
            }
        }
        for (name, v) in object {
            let path = format!("{at}.{name}");
            match properties.and_then(|p| p.get(name)) {
                Some(property) => conforms(doc, property, v, &path)?,
                None => {
                    if let Some(extra) = schema.get("additionalProperties") {
                        conforms(doc, extra, v, &path)?;
                    }
                }
            }
        }
    }
    if let Some(branches) = schema["anyOf"].as_array()
        && !branches.iter().any(|b| conforms(doc, b, value, at).is_ok())
    {
        return fail(format!("{value} matches none of anyOf"));
    }
    if let Some(branches) = schema["oneOf"].as_array() {
        let matched = branches
            .iter()
            .filter(|b| conforms(doc, b, value, at).is_ok())
            .count();
        if matched != 1 {
            return fail(format!("{value} matches {matched} of oneOf"));
        }
    }
    if let Some(not) = schema.get("not")
        && conforms(doc, not, value, at).is_ok()
    {
        return fail(format!("{value} matches what is not allowed"));
    }
    Ok(())
}

/// The generated OpenAPI describes what the apply answers for each kind of change. Real apply
/// answers for the defaults, a preset, a camera and a copy each conform to the apply's declared 200 response.
#[test]
fn every_kind_of_apply_answers_what_the_api_declares() {
    let doc: Value =
        serde_json::from_str(include_str!("../../../sw-api/generated/openapi.json")).unwrap();
    let declared = &doc["paths"]["/retention-previews/{id}/apply"]["post"]["responses"]["200"]["content"]
        ["application/json"]["schema"];
    let mut s = Service::new();
    let (_, owner) = s.owner();
    bare_camera(&s, &owner, CAMERA);
    bare_camera(&s, &owner, OTHER);
    let check = |answer: &Value, kind: &str| {
        assert_eq!(answer.as_array().map(Vec::len), Some(1), "{kind}: {answer}");
        if let Err(why) = conforms(&doc, declared, answer, kind) {
            panic!("the {kind} apply's answer doesn't conform to the API: {why}\n{answer}");
        }
    };

    let defaults = get(&s, &owner, "/v0/defaults");
    let mut value = defaults["value"].clone();
    set(&mut value["main"], "max_age_us", json!(48 * HOUR));
    let change = json!({"kind":"defaults","version":defaults["version"],"value":value});
    let p = preview(&mut s, &owner, &change);
    check(&apply(&mut s, &owner, &p), "defaults");

    let r = s.request(
        "PUT",
        &format!("/v0/templates/{PRESET}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Preset","settings":{"main":[],"sub":[]}})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let (version, mut value) = item(&s, &owner, &format!("/v0/templates/{PRESET}"));
    set(&mut value["settings"]["main"], "max_age_us", json!(HOUR));
    let change = json!({"kind":"preset","id":PRESET,"version":version,"value":value});
    let p = preview(&mut s, &owner, &change);
    check(&apply(&mut s, &owner, &p), "preset");

    let change = camera_change(&s, &owner, CAMERA, "main", &[("max_age_us", json!(HOUR))]);
    let p = preview(&mut s, &owner, &change);
    check(&apply(&mut s, &owner, &p), "camera");

    let (source, _) = item(&s, &owner, &format!("/v0/cameras/{CAMERA}"));
    let (target, _) = item(&s, &owner, &format!("/v0/cameras/{OTHER}"));
    let change = json!({"kind":"copy","value":{
        "source":{"camera_id":CAMERA,"version":source},
        "targets":[{"camera_id":OTHER,"version":target}],
        "sections":["retention"]}});
    let p = preview(&mut s, &owner, &change);
    check(&apply(&mut s, &owner, &p), "copy");

    // The check tells the kinds apart: a preset's item is not a camera's.
    let (_, preset) = item(&s, &owner, &format!("/v0/templates/{PRESET}"));
    let camera_item = json!({"$ref":"#/components/schemas/Item_for_Camera"});
    let as_item = json!({"id":PRESET,"version":1,"value":preset});
    assert!(conforms(&doc, &camera_item, &as_item, "preset").is_err());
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

/// An import that changes only a footage location's directory leaves every limit as it was, yet
/// the camera recording there is listed, with no stream changing and its events unknown: what footage the location
/// holds at its new directory isn't known until the server opens it.
#[test]
fn an_import_that_moves_a_location_lists_its_cameras_with_events_unknown() {
    let mut s = Service::with_env(&[("SW_TEST_ANALYSIS", "1")]);
    let (_, owner) = s.owner();
    bare_camera(&s, &owner, CAMERA);
    let location = default_location(&s, &owner);
    let elsewhere = s.dir.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    let elsewhere = elsewhere.canonicalize().unwrap();
    let exported = s.request(
        "GET",
        "/v0/configuration",
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(exported.status, 200);
    let etag = exported.header("ETag").unwrap().to_owned();
    let mut doc: toml::Table =
        toml::from_str(std::str::from_utf8(&exported.bytes).unwrap()).unwrap();
    doc["storage"][location.as_str()]
        .as_table_mut()
        .unwrap()
        .insert("directory".into(), elsewhere.to_str().unwrap().into());
    let text = toml::to_string(&doc).unwrap();
    let preview = wait(30, "a complete import estimate", || {
        let key = Uuid::new_v4().to_string();
        let r = import_preview(&s, &owner, &key, &etag, &text);
        assert_eq!(r.status, 200, "{}", r.json);
        r.json["retention"]["incomplete"]
            .as_array()
            .unwrap()
            .is_empty()
            .then_some(r.json)
    });
    let camera = camera_of(&preview["retention"], CAMERA);
    assert_eq!(camera["streams"], json!([]), "{preview}");
    assert_eq!(camera["events"], Value::Null, "{preview}");
}

/// An import preview whose client goes away mid-estimate keeps its key's claim until its estimate
/// has run and its answer is kept. A retry with the same key meanwhile waits for that answer and replays it, sooner
/// than a second estimate, held here for `PAUSE`, could take.
#[test]
fn an_import_preview_cancelled_mid_estimate_keeps_its_key() {
    const PAUSE: u64 = 6;
    let mut s = Service::with_env(&[("SW_TEST_RETENTION_ESTIMATE_MS", "6000")]);
    let (_, owner) = s.owner();
    bare_camera(&s, &owner, CAMERA);
    let (text, etag) = import_text(&s, &owner, CAMERA, HOUR);
    let key = s.key();
    let (retried, took) = std::thread::scope(|scope| {
        // Gives up after 2 seconds, well inside the estimate.
        let cancelled = scope.spawn(|| {
            s.request_text_within(
                "POST",
                "/v0/config/import-preview",
                &[
                    ("Authorization", &owner),
                    ("Idempotency-Key", &key),
                    ("If-Match", &etag),
                ],
                Some(("application/toml", &text)),
                2,
            )
        });
        assert!(
            cancelled.join().is_err(),
            "the first request was not cut off"
        );
        std::thread::sleep(std::time::Duration::from_secs(1));
        let started = std::time::Instant::now();
        let r = import_preview(&s, &owner, &key, &etag, &text);
        (r, started.elapsed())
    });
    assert_eq!(retried.status, 200, "{}", retried.json);
    assert!(retried.json["retention"].is_object(), "{}", retried.json);
    assert!(
        took.as_secs() < PAUSE,
        "the retry estimated again: {took:?}"
    );
}

/// A preview whose answer can't be stored while the writer is held past its wait keeps trying,
/// and never leaves its key reserved without an answer. Once the writer is free, the same request with the same key
/// works.
#[test]
fn a_preview_finishing_while_the_writer_is_held_leaves_its_key_usable() {
    // The hold file does not exist until the test makes it, so the server starts and sets up as usual.
    let scratch = tempfile::tempdir().unwrap();
    let held = scratch.path().join("hold");
    let mut s = Service::with_env(&[
        ("SW_TEST_RETENTION_ESTIMATE_MS", "3000"),
        ("SW_TEST_WRITER_HOLD", held.to_str().unwrap()),
    ]);
    let (_, owner) = s.owner();
    bare_camera(&s, &owner, CAMERA);
    bare_camera(&s, &owner, OTHER);
    let change = camera_change(&s, &owner, CAMERA, "main", &[("max_age_us", json!(HOUR))]);
    let key = s.key();
    let path = format!("/v0/cameras/{OTHER}");
    let current = s.request("GET", &path, &[("Authorization", &owner)], None);
    let tag = current.header("ETag").unwrap().to_owned();
    let mut renamed = current.json["value"].clone();
    renamed["name"] = json!("Held");
    std::thread::scope(|scope| {
        // Reserves its key, then estimates for 3 seconds.
        let first = scope.spawn(|| {
            s.request_within(
                60,
                "POST",
                "/v0/retention-previews",
                &[("Authorization", &owner), ("Idempotency-Key", &key)],
                Some(&change),
            )
        });
        std::thread::sleep(std::time::Duration::from_secs(1));
        // A write that takes the writer and keeps it past both of the preview's waits for it.
        std::fs::write(&held, b"").unwrap();
        let holder = scope.spawn(|| {
            s.request_within(
                60,
                "PUT",
                &path,
                &[("Authorization", &owner), ("If-Match", &tag)],
                Some(&renamed),
            )
        });
        std::thread::sleep(std::time::Duration::from_secs(16));
        std::fs::remove_file(&held).unwrap();
        let _ = holder.join();
        let _ = first.join();
    });
    let r = held_preview(&s, &owner, &key, &change);
    assert_eq!(r.status, 201, "{}", r.json);
}
