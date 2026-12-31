//! Camera removal against the running binary: the count, the removal transaction and its receipt, and the data
//! going afterwards through the existing pruning and the analysis sweep.
use super::Service;
use super::analysis::{
    CAMERA_A, CAMERA_B, SEC, active, add_camera, add_camera_with, get, now_us, tracking, wait,
};
use super::setup::Fakecam;
use serde_json::{Value, json};
use std::path::Path;
use sw_analysis_store::{
    AnalysisStore, Image, IncidentRow, NewRun, NewSnapshot, RunKind, TrackRow, WriteOp,
};
use uuid::Uuid;

fn open_store(data: &Path) -> AnalysisStore {
    AnalysisStore::open(&data.join("analysis.sqlite"), &data.join("analysis")).unwrap()
}

/// A closed incident of `camera` with a track, a snapshot and a preview picture, written while the server is stopped.
fn seed_incident(data: &Path, camera: &str, start_us: i64) -> Uuid {
    seeded(data, camera, start_us).incident
}

/// What [`seeded`] wrote: the incident, its track and its snapshot.
struct Seeded {
    incident: Uuid,
    track: Uuid,
    snapshot: Uuid,
}

/// [`seed_incident`], naming the track and the snapshot too.
fn seeded(data: &Path, camera: &str, start_us: i64) -> Seeded {
    let mut store = open_store(data);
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
    let (incident, track) = (Uuid::new_v4(), Uuid::new_v4());
    let end_us = now_us().max(start_us + SEC);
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
    let picture = Image {
        width: 64,
        height: 36,
        bytes: b"picture".to_vec(),
    };
    let snapshot = Uuid::new_v4();
    store
        .append_snapshot(
            NewSnapshot {
                uuid: snapshot,
                incident,
                camera: camera.to_owned(),
                at_us: start_us,
                media_type: "image/webp".to_owned(),
                boxes_json: "[]".to_owned(),
                subject: None,
            },
            vec![picture.clone()],
        )
        .unwrap();
    store
        .append_preview(camera, start_us, picture, "image/webp")
        .unwrap();
    store.end_run(run, now_us()).unwrap();
    Seeded {
        incident,
        track,
        snapshot,
    }
}

/// The analysis store's write lock, taken by the test so the sweep cannot delete a removed camera's rows while the
/// reads are probed: the sweep's delete waits out its busy timeout, fails, and is tried again once the lock goes.
struct SweepHold(rusqlite::Connection);

impl SweepHold {
    fn take(data: &Path) -> Self {
        let db = rusqlite::Connection::open(data.join("analysis.sqlite")).unwrap();
        db.execute_batch("BEGIN IMMEDIATE").unwrap();
        Self(db)
    }
    /// The camera's incident, track, snapshot and preview rows, as the hold sees them.
    fn rows(&self, camera: &str) -> [i64; 4] {
        ["incidents", "tracks", "snapshots", "previews"].map(|table| {
            self.0
                .query_row(
                    &format!("SELECT count(*) FROM {table} WHERE camera=?1"),
                    [camera],
                    |r| r.get(0),
                )
                .unwrap()
        })
    }
    fn release(self) {
        self.0.execute_batch("ROLLBACK").unwrap();
    }
}

/// The camera's earliest footage, once the server has published its footage entry.
fn footage_floor(s: &Service, owner: &str, camera: &str) -> Option<i64> {
    let snapshot = get(s, owner, "/v0/snapshot?limit=200");
    let entry = snapshot["items"]
        .as_array()?
        .iter()
        .find(|i| i["resource"]["kind"] == "footage" && i["id"] == camera)?;
    let data = &entry["resource"]["data"];
    ["main", "sub"]
        .iter()
        .filter_map(|k| data[k]["earliest_us"].as_i64())
        .min()
}

/// The mirror's `removal` entry of `camera`, if there is one.
fn removal_entry(s: &Service, owner: &str, camera: &str) -> Option<Value> {
    get(s, owner, "/v0/snapshot?limit=200")["items"]
        .as_array()?
        .iter()
        .find(|i| i["resource"]["kind"] == "removal" && i["id"] == camera)
        .map(|i| i["resource"]["data"].clone())
}

/// Indexed segments of an archive name's streams, read beside the running server.
fn segments(data: &Path, archive: &str) -> i64 {
    let index = rusqlite::Connection::open(data.join("index.db")).unwrap();
    index
        .busy_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    index
        .query_row(
            "SELECT count(*) FROM segments WHERE stream IN (?1 || '/main', ?1 || '/sub')",
            [archive],
            |r| r.get(0),
        )
        .unwrap()
}

/// `.mp4` files under the camera's footage folder (quarantine aside).
fn files(data: &Path, archive: &str) -> usize {
    files_under(&data.join("footage"), archive)
}

/// `.mp4` files of an archive name under a footage location's directory `root`.
fn files_under(root: &Path, archive: &str) -> usize {
    fn walk(dir: &Path, n: &mut usize) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, n);
            } else if p.extension().is_some_and(|x| x == "mp4") {
                *n += 1;
            }
        }
    }
    let mut n = 0;
    walk(&root.join(archive), &mut n);
    n
}

fn camera_rows(data: &Path, table: &str, camera: &str) -> i64 {
    rusqlite::Connection::open(data.join("analysis.sqlite"))
        .unwrap()
        .query_row(
            &format!("SELECT COUNT(*) FROM {table} WHERE camera = ?1"),
            [camera],
            |r| r.get(0),
        )
        .unwrap()
}

/// The removal record's completion time in the control database.
pub(super) fn completed(data: &Path, camera: &str) -> Option<Option<i64>> {
    let db = rusqlite::Connection::open(data.join("config.db")).unwrap();
    db.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
    db.query_row(
        "SELECT completed_us FROM control_removals WHERE camera=?",
        [camera],
        |r| r.get(0),
    )
    .ok()
}

fn etag(s: &Service, owner: &str, camera: &str) -> String {
    let r = s.request(
        "GET",
        &format!("/v0/cameras/{camera}"),
        &[("Authorization", owner)],
        None,
    );
    assert_eq!(r.status, 200, "{}", r.json);
    r.header("ETag").unwrap().to_owned()
}

fn code(r: &super::api::Reply) -> (u16, String) {
    (
        r.status,
        r.json["code"].as_str().unwrap_or_default().to_owned(),
    )
}

/// Removal and Completion: the count, the commit and its receipt and replay, every read 404 at once, the
/// ID retired, then the footage pruned (the newest hour included, quarantine kept, another camera's footage
/// untouched), the analysis data purged by the sweep, and the removal complete with its entry gone.
#[test]
fn a_removal_counts_commits_at_once_and_the_pruner_and_the_sweep_delete_its_data() {
    let cam = Fakecam::start(&[]);
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_ANALYSIS_RETENTION_MS", "500"),
        ("SW_TEST_REMOVAL_SAMPLE_MS", "300"),
    ]);
    let (_, owner) = s.owner();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    add_camera(&s, &owner, &cam, 2, CAMERA_B);
    let floor = wait(60, "camera A's footage", || {
        footage_floor(&s, &owner, CAMERA_A)
    });
    wait(60, "camera B's footage", || {
        footage_floor(&s, &owner, CAMERA_B)
    });
    let data = s.dir.path().to_owned();
    s.stop();
    let incident = seeded(&data, CAMERA_A, floor);
    let quarantined = data.join(format!(
        "footage/quarantine/{CAMERA_A}/main/2026-01-01/1_0.mp4"
    ));
    std::fs::create_dir_all(quarantined.parent().unwrap()).unwrap();
    std::fs::write(&quarantined, b"damaged").unwrap();
    s.restart(true);
    let id = incident.incident.to_string();
    wait(30, "the seeded incident listed", || {
        let r = get(&s, &owner, &format!("/v0/incidents?cameras={CAMERA_A}"));
        r["items"]
            .as_array()
            .is_some_and(|i| i.iter().any(|i| i["id"] == id.as_str()))
            .then_some(())
    });
    // A viewer whose live and playback grant of camera A outlives the removal (its tombstone keeps grants valid).
    let user = "11111111-0000-4000-8000-0000000000a7";
    let grants = json!([{"camera_id":CAMERA_A,"live":true,"playback":true}]);
    let r = s.request(
        "PUT",
        &format!("/v0/users/{user}"),
        &[("Authorization", owner.as_str()), ("If-None-Match", "*")],
        Some(&json!({"name":"Viewer","role":"viewer","grants":grants})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let idem = s.key();
    let r = s.request(
        "POST",
        "/v0/keys",
        &[
            ("Authorization", owner.as_str()),
            ("Idempotency-Key", &idem),
        ],
        Some(&json!({"user_id":user,"name":"Viewer key","expires_us":null,"grants":grants})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let viewer = format!("Bearer {}", r.json["token"].as_str().unwrap());
    // What the viewer reads of camera A: the incident, its snapshot, its track, the camera's tracks and preview
    // picture, and an export, each answered before the removal.
    // Camera A records its sub stream only (add_camera); its first recorded run is the export's range.
    let (start, end) = wait(60, "camera A's recorded sub stream", || {
        let coverage = get(
            &s,
            &owner,
            &format!(
                "/v0/cameras/{CAMERA_A}/coverage?stream=sub&start_us={floor}&end_us={}",
                now_us()
            ),
        );
        let run = &coverage["items"][0];
        Some((run["start_us"].as_i64()?, run["end_us"].as_i64()?))
    });
    let export = format!(
        "/v0/cameras/{CAMERA_A}/export?stream=sub&start_us={start}&end_us={}",
        end.min(start + SEC)
    );
    let probes = [
        format!("/v0/incidents/{id}"),
        format!("/v0/snapshots/{}", incident.snapshot),
        format!("/v0/tracks/{}", incident.track),
        format!(
            "/v0/cameras/{CAMERA_A}/tracks?start_us={floor}&end_us={}",
            now_us()
        ),
        format!("/v0/cameras/{CAMERA_A}/picture?at_us={floor}"),
    ];
    for probe in &probes {
        let r = s.request("GET", probe, &[("Authorization", viewer.as_str())], None);
        assert_eq!(r.status, 200, "{probe}: {}", r.json);
    }
    let r = s.request("HEAD", &export, &[("Authorization", viewer.as_str())], None);
    assert_eq!(
        r.status,
        200,
        "HEAD {export}: {:?}",
        r.header("X-Error-Code")
    );

    // The count: footage on the one location, the event, its pictures, the quarantined file.
    let count = get(&s, &owner, &format!("/v0/cameras/{CAMERA_A}/removal"));
    assert!(
        count["footage"]["recorded_us"].as_u64().unwrap() > 0,
        "{count}"
    );
    assert!(count["footage"]["bytes"].as_u64().unwrap() > 0, "{count}");
    assert_eq!(count["footage"]["quarantined"], 1, "{count}");
    assert_eq!(count["footage"]["at_least"], false, "{count}");
    assert_eq!(count["footage"]["locations"][0]["reason"], Value::Null);
    assert_eq!(count["events"]["count"], 1, "{count}");
    assert!(count["pictures"]["bytes"].as_u64().unwrap() > 0, "{count}");

    // The request's own refusals change nothing.
    let path = format!("/v0/cameras/{CAMERA_A}/remove");
    let tag = etag(&s, &owner, CAMERA_A);
    let key = s.key();
    let again = s.key();
    let post = |headers: &[(&str, &str)], body: Option<&Value>| {
        let mut all = vec![("Authorization", owner.as_str())];
        all.extend_from_slice(headers);
        s.request("POST", &path, &all, body)
    };
    assert_eq!(
        code(&post(&[("Idempotency-Key", &key)], None)),
        (428, "precondition_required".into())
    );
    assert_eq!(
        code(&post(&[("If-Match", &tag)], None)),
        (428, "precondition_required".into())
    );
    assert_eq!(
        code(&post(
            &[("If-Match", &tag), ("Idempotency-Key", &key)],
            Some(&json!({}))
        )),
        (400, "malformed".into())
    );
    assert_eq!(
        s.request(
            "GET",
            &format!("/v0/cameras/{CAMERA_A}"),
            &[("Authorization", owner.as_str())],
            None
        )
        .status,
        200
    );

    // The sweep is held before the removal: its rows stay until the reads below have been probed.
    let hold = SweepHold::take(&data);
    let held = hold.rows(CAMERA_A);
    assert!(held.iter().all(|&rows| rows > 0), "{held:?}");

    // The removal: one answer once it has committed, and every read of the camera 404 from then on.
    let removed = post(&[("If-Match", &tag), ("Idempotency-Key", &key)], None);
    assert_eq!(removed.status, 200, "{}", removed.json);
    assert_eq!(removed.json["camera_id"], CAMERA_A);
    assert_eq!(removed.json["removal"]["name"], "Camera 1");
    assert!(
        removed.json["removal"]["footage"]["segments_left"]
            .as_u64()
            .unwrap()
            > 0
    );
    // The sweep has tried to delete the camera's analysis and the hold kept it from it: the rows are all there. Its
    // first step, closing the camera to the writers on the database writer, meets the hold first.
    wait(30, "the sweep held by the analysis store's lock", || {
        let log = s.log();
        (log.contains(&format!(
            "analysis: removing deleted camera {CAMERA_A}'s data"
        )) || log.contains(&format!(
            "analysis: closing deleted camera {CAMERA_A} to writers:"
        )))
        .then_some(())
    });
    assert_eq!(hold.rows(CAMERA_A), held);
    // The viewer's reads, its export too (the HEAD's reservation is no way round the removal), and the owner's,
    // who also reads the camera's configuration and its count.
    let viewer_reads = [
        format!("/v0/cameras/{CAMERA_A}/health"),
        format!(
            "/v0/cameras/{CAMERA_A}/coverage?start_us=0&end_us={}",
            now_us()
        ),
        export.clone(),
    ];
    let owner_reads = [
        format!("/v0/cameras/{CAMERA_A}"),
        format!("/v0/cameras/{CAMERA_A}/removal"),
    ];
    let reads = probes.iter().chain(&viewer_reads);
    for (read, caller) in reads
        .clone()
        .map(|read| (read, viewer.as_str()))
        .chain(reads.chain(&owner_reads).map(|read| (read, owner.as_str())))
    {
        let r = s.request("GET", read, &[("Authorization", caller)], None);
        assert_eq!(r.status, 404, "{read}: {}", r.json);
        assert_eq!(r.json["code"], "not_found", "{read}");
    }
    assert_eq!(hold.rows(CAMERA_A), held);
    hold.release();
    let listed = get(&s, &owner, "/v0/catalog");
    assert!(
        listed["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["id"] != CAMERA_A),
        "{listed}"
    );
    // A retry with the same key replays the receipt, though its If-Match is now stale; a new key is 412.
    let replay = post(&[("If-Match", &tag), ("Idempotency-Key", &key)], None);
    assert_eq!(replay.status, 200, "{}", replay.json);
    assert_eq!(replay.json, removed.json);
    // The receipt is found by its key before the If-Match is read: a retry without one, or with a malformed one,
    // replays it as well.
    for if_match in [None, Some("\"x\""), Some("*"), Some("\"1\", \"2\"")] {
        let mut headers = vec![("Idempotency-Key", key.as_str())];
        headers.extend(if_match.map(|v| ("If-Match", v)));
        let replay = post(&headers, None);
        assert_eq!(replay.status, 200, "{if_match:?}: {}", replay.json);
        assert_eq!(replay.json, removed.json, "{if_match:?}");
    }
    // A new key without a usable If-Match keeps the header's refusal, and holds nothing back for the key: the next
    // request with it is judged on its own If-Match.
    assert_eq!(
        code(&post(&[("Idempotency-Key", &again)], None)),
        (428, "precondition_required".into())
    );
    assert_eq!(
        code(&post(
            &[("If-Match", "\"x\""), ("Idempotency-Key", &again)],
            None
        )),
        (400, "malformed".into())
    );
    assert_eq!(
        code(&post(
            &[("If-Match", &tag), ("Idempotency-Key", &again)],
            None
        )),
        (412, "stale_version".into())
    );
    // The ID stays retired.
    let create = s.request(
        "PUT",
        &format!("/v0/cameras/{CAMERA_A}"),
        &[("Authorization", owner.as_str()), ("If-None-Match", "*")],
        Some(&json!({"name":"Again","enabled":false,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}})),
    );
    assert_eq!(code(&create), (409, "retired_id".into()));

    // The footage goes through the pruner, the analysis data through the sweep, and then the removal completes.
    wait(90, "the removal to complete", || {
        completed(&data, CAMERA_A).flatten().map(|_| ())
    });
    assert_eq!(segments(&data, CAMERA_A), 0);
    assert_eq!(files(&data, CAMERA_A), 0, "the newest hour went too");
    assert!(quarantined.is_file(), "quarantined files are left");
    for table in ["incidents", "tracks", "packs", "previews"] {
        assert_eq!(camera_rows(&data, table, CAMERA_A), 0, "{table}");
    }
    assert!(!data.join("analysis/preview").join(CAMERA_A).exists());
    assert!(!data.join("analysis/snapshot").join(CAMERA_A).exists());
    assert_eq!(removal_entry(&s, &owner, CAMERA_A), None);
    assert!(
        segments(&data, CAMERA_B) > 0,
        "another camera's footage is untouched"
    );
}

/// Pruning and Completion: a location that is away keeps its rows and the removal waits, its `removal`
/// entry saying so across a restart; when the location is back the footage goes and the removal completes.
#[test]
fn a_location_away_keeps_a_removal_waiting_and_its_entry_follows_the_real_state_across_a_restart() {
    let cam = Fakecam::start(&[]);
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_REMOVAL_SAMPLE_MS", "300"),
    ]);
    let (_, owner) = s.owner();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    wait(60, "camera A's footage", || {
        footage_floor(&s, &owner, CAMERA_A)
    });
    let data = s.dir.path().to_owned();
    // Ingest stops first, so the camera's footage is all sealed.
    let tag = etag(&s, &owner, CAMERA_A);
    let off = s.request(
        "PUT",
        &format!("/v0/cameras/{CAMERA_A}/state"),
        &[("Authorization", owner.as_str()), ("If-Match", &tag)],
        Some(&json!({"state":"disabled"})),
    );
    assert_eq!(off.status, 200, "{}", off.json);
    std::thread::sleep(std::time::Duration::from_secs(2));
    let before = segments(&data, CAMERA_A);
    assert!(before > 0);
    // The volume goes away; the index beside the data directory still reads.
    let footage = data.join("footage");
    let away = data.join("footage-unplugged");
    std::fs::rename(&footage, &away).unwrap();
    wait(20, "the location to be away", || {
        let status = get(&s, &owner, "/v0/status");
        status["storage"]
            .as_array()
            .is_some_and(|l| l.iter().any(|v| v["mounted"] == false))
            .then_some(())
    });
    let tag = etag(&s, &owner, CAMERA_A);
    let key = s.key();
    let removed = s.request(
        "POST",
        &format!("/v0/cameras/{CAMERA_A}/remove"),
        &[
            ("Authorization", owner.as_str()),
            ("If-Match", &tag),
            ("Idempotency-Key", &key),
        ],
        None,
    );
    assert_eq!(removed.status, 200, "{}", removed.json);
    assert_eq!(
        removed.json["removal"]["footage"]["locations"][0]["state"],
        "away"
    );
    assert_eq!(removed.json["removal"]["footage"]["at_least"], true);
    std::thread::sleep(std::time::Duration::from_secs(3));
    assert_eq!(
        segments(&data, CAMERA_A),
        before,
        "nothing is pruned while away"
    );
    assert_eq!(completed(&data, CAMERA_A), Some(None));
    let entry = removal_entry(&s, &owner, CAMERA_A).expect("the removal entry stays");
    assert_eq!(entry["footage"]["locations"][0]["state"], "away", "{entry}");
    // Across a restart, still away: the entry and the record stay.
    s.restart(true);
    std::thread::sleep(std::time::Duration::from_secs(2));
    let entry = removal_entry(&s, &owner, CAMERA_A).expect("the removal entry stays");
    assert_eq!(entry["footage"]["locations"][0]["state"], "away", "{entry}");
    assert_eq!(completed(&data, CAMERA_A), Some(None));
    // Back: the archive opens with the removing set, its footage goes and the removal completes.
    std::fs::rename(&away, &footage).unwrap();
    wait(
        90,
        "the removal to complete once the location is back",
        || completed(&data, CAMERA_A).flatten().map(|_| ()),
    );
    assert_eq!(segments(&data, CAMERA_A), 0);
    assert_eq!(files(&data, CAMERA_A), 0);
    assert_eq!(removal_entry(&s, &owner, CAMERA_A), None);
}

/// Pruning: a location deleted from the configuration keeps the camera's files through its removal, which
/// counts, waits on and completes with the locations configured. A deleted location cannot be added back (decided 16
/// December: an ID is never reused, so old rows never point at a new location): under its own ID it is 409
/// retired_id, and under a new one 422 invalid_value, since its folder is neither empty nor stamped for that ID. Its
/// files stay for the owner to delete. (An archive that opens after the removal prunes the camera's streams: see the
/// location-away test.)
#[test]
fn a_location_deleted_from_the_configuration_keeps_its_files_and_cannot_be_added_again() {
    const SECOND: &str = "00000000-0000-4000-8000-0000000000e1";
    const AGAIN: &str = "00000000-0000-4000-8000-0000000000e2";
    let cam = Fakecam::start(&[]);
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_REMOVAL_SAMPLE_MS", "300"),
    ]);
    let (_, owner) = s.owner();
    let key = s.key();
    let data = s.dir.path().to_owned();
    let second = data.join("footage-second");
    std::fs::create_dir(&second).unwrap();
    let second = second.canonicalize().unwrap();
    let storage = |id: &str| {
        s.request(
            "PUT",
            &format!("/v0/storage/{id}"),
            &[("Authorization", owner.as_str()), ("If-None-Match", "*")],
            Some(&json!({"name":"Second","directory":second.to_str().unwrap(),"purpose":"footage","reserve_bytes":0})),
        )
    };
    let r = storage(SECOND);
    assert_eq!(r.status, 201, "{}", r.json);
    let on_second =
        json!([{"key":"mode","value":"continuous"},{"key":"location_id","value":SECOND}]);
    add_camera_with(&s, &owner, &cam, 1, CAMERA_A, on_second.clone(), on_second);
    wait(60, "camera A's footage on the second location", || {
        (files_under(&second, CAMERA_A) > 1).then_some(())
    });
    // Ingest off, then the camera moves back to the default location and the second one is deleted.
    let tag = etag(&s, &owner, CAMERA_A);
    let off = s.request(
        "PUT",
        &format!("/v0/cameras/{CAMERA_A}/state"),
        &[("Authorization", owner.as_str()), ("If-Match", &tag)],
        Some(&json!({"state":"disabled"})),
    );
    assert_eq!(off.status, 200, "{}", off.json);
    std::thread::sleep(std::time::Duration::from_secs(2));
    let current = s.request(
        "GET",
        &format!("/v0/cameras/{CAMERA_A}"),
        &[("Authorization", owner.as_str())],
        None,
    );
    let mut value = current.json["value"].clone();
    value["settings"] = json!({"main":[{"key":"mode","value":"continuous"}],"sub":[]});
    let moved = s.request(
        "PUT",
        &format!("/v0/cameras/{CAMERA_A}"),
        &[
            ("Authorization", owner.as_str()),
            ("If-Match", current.header("ETag").unwrap()),
        ],
        Some(&value),
    );
    assert_eq!(moved.status, 200, "{}", moved.json);
    let location = s.request(
        "GET",
        &format!("/v0/storage/{SECOND}"),
        &[("Authorization", owner.as_str())],
        None,
    );
    let deleted = s.request(
        "DELETE",
        &format!("/v0/storage/{SECOND}"),
        &[
            ("Authorization", owner.as_str()),
            ("If-Match", location.header("ETag").unwrap()),
        ],
        None,
    );
    assert_eq!(deleted.status, 200, "{}", deleted.json);
    let kept = files_under(&second, CAMERA_A);
    assert!(kept > 0);

    // The removal counts and waits only on the configured locations, and completes; the files stay.
    let tag = etag(&s, &owner, CAMERA_A);
    let removed = s.request(
        "POST",
        &format!("/v0/cameras/{CAMERA_A}/remove"),
        &[
            ("Authorization", owner.as_str()),
            ("If-Match", &tag),
            ("Idempotency-Key", &key),
        ],
        None,
    );
    assert_eq!(removed.status, 200, "{}", removed.json);
    let locations = removed.json["removal"]["footage"]["locations"]
        .as_array()
        .unwrap()
        .clone();
    assert!(
        locations.iter().all(|l| l["location_id"] != SECOND),
        "{locations:?}"
    );
    wait(60, "the removal to complete", || {
        completed(&data, CAMERA_A).flatten().map(|_| ())
    });
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert_eq!(
        files_under(&second, CAMERA_A),
        kept,
        "a deleted location keeps its files"
    );

    // The location cannot be added again, under its own ID or a new one; its files stay.
    let r = storage(SECOND);
    assert_eq!(
        (r.status, &r.json["code"]),
        (409, &json!("retired_id")),
        "{}",
        r.json
    );
    let r = storage(AGAIN);
    assert_eq!(
        (r.status, &r.json["code"]),
        (422, &json!("invalid_value")),
        "{}",
        r.json
    );
    assert_eq!(files_under(&second, CAMERA_A), kept);
}

/// A storage location that still holds footage of a camera being removed can't be deleted while
/// the pruner works on it: 409 `removal_in_progress`, naming the camera, the location kept and its files untouched.
/// Here the pruner's passes cannot unlink (the camera's footage folders cannot be changed); once they can, the footage
/// goes, the location can be deleted, and the removal completes.
#[test]
fn a_location_holding_a_removing_cameras_footage_cannot_be_deleted_until_the_pruner_has_finished_there()
 {
    use std::os::unix::fs::PermissionsExt;
    const SECOND: &str = "00000000-0000-4000-8000-0000000000e1";
    let cam = Fakecam::start(&[]);
    let mut s = Service::with_env(&[("SW_TEST_REMOVAL_SAMPLE_MS", "300")]);
    let (_, owner) = s.owner();
    let key = s.key();
    let data = s.dir.path().to_owned();
    let second = data.join("footage-second");
    std::fs::create_dir(&second).unwrap();
    let second = second.canonicalize().unwrap();
    let r = s.request(
        "PUT",
        &format!("/v0/storage/{SECOND}"),
        &[("Authorization", owner.as_str()), ("If-None-Match", "*")],
        Some(&json!({"name":"Second","directory":second.to_str().unwrap(),"purpose":"footage","reserve_bytes":0})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let on_second =
        json!([{"key":"mode","value":"continuous"},{"key":"location_id","value":SECOND}]);
    add_camera_with(&s, &owner, &cam, 1, CAMERA_A, on_second.clone(), on_second);
    wait(60, "camera A's footage on the second location", || {
        (files_under(&second, CAMERA_A) > 1).then_some(())
    });
    let tag = etag(&s, &owner, CAMERA_A);
    let off = s.request(
        "PUT",
        &format!("/v0/cameras/{CAMERA_A}/state"),
        &[("Authorization", owner.as_str()), ("If-Match", &tag)],
        Some(&json!({"state":"disabled"})),
    );
    assert_eq!(off.status, 200, "{}", off.json);
    std::thread::sleep(std::time::Duration::from_secs(2));
    // The camera's footage folders, each a directory under the location's archive folder.
    let mut folders = vec![second.join(CAMERA_A)];
    let mut i = 0;
    while i < folders.len() {
        for e in std::fs::read_dir(&folders[i]).unwrap().flatten() {
            if e.path().is_dir() {
                folders.push(e.path());
            }
        }
        i += 1;
    }
    let mode = |m: u32| {
        for folder in folders.iter().rev() {
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(m)).unwrap();
        }
    };
    mode(0o500);
    let kept = files_under(&second, CAMERA_A);
    let tag = etag(&s, &owner, CAMERA_A);
    let removed = s.request(
        "POST",
        &format!("/v0/cameras/{CAMERA_A}/remove"),
        &[
            ("Authorization", owner.as_str()),
            ("If-Match", &tag),
            ("Idempotency-Key", &key),
        ],
        None,
    );
    assert_eq!(removed.status, 200, "{}", removed.json);
    // Passes run and find the files they cannot unlink.
    std::thread::sleep(std::time::Duration::from_secs(3));
    let delete = || {
        let location = s.request(
            "GET",
            &format!("/v0/storage/{SECOND}"),
            &[("Authorization", owner.as_str())],
            None,
        );
        assert_eq!(location.status, 200, "{}", location.json);
        s.request(
            "DELETE",
            &format!("/v0/storage/{SECOND}"),
            &[
                ("Authorization", owner.as_str()),
                ("If-Match", location.header("ETag").unwrap()),
            ],
            None,
        )
    };
    let refused = delete();
    assert_eq!(
        code(&refused),
        (409, "removal_in_progress".to_owned()),
        "{}",
        refused.json
    );
    assert!(
        refused.json["message"]
            .as_str()
            .unwrap()
            .contains("Camera 1"),
        "{}",
        refused.json
    );
    assert_eq!(files_under(&second, CAMERA_A), kept);
    assert_eq!(completed(&data, CAMERA_A), Some(None));

    // The pruner can unlink again: it finishes on the location, which can then be deleted.
    mode(0o700);
    wait(60, "the footage pruned from the second location", || {
        (files_under(&second, CAMERA_A) == 0).then_some(())
    });
    wait(30, "the location's deletion", || {
        let r = delete();
        (r.status == 200).then_some(())
    });
    wait(60, "the removal to complete", || {
        completed(&data, CAMERA_A).flatten().map(|_| ())
    });
}

/// The count's total recorded time is the union of the camera's footage across locations, so main
/// on one location and sub on another for the same time count it once; bytes stay summed per location.
#[test]
fn the_counts_recorded_time_joins_main_and_sub_on_two_locations_for_the_same_time() {
    const SECOND: &str = "00000000-0000-4000-8000-0000000000e1";
    let cam = Fakecam::start(&[]);
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let second = s.dir.path().join("footage-second");
    std::fs::create_dir(&second).unwrap();
    let second = second.canonicalize().unwrap();
    let r = s.request(
        "PUT",
        &format!("/v0/storage/{SECOND}"),
        &[("Authorization", owner.as_str()), ("If-None-Match", "*")],
        Some(&json!({"name":"Second","directory":second.to_str().unwrap(),"purpose":"footage","reserve_bytes":0})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    add_camera_with(
        &s,
        &owner,
        &cam,
        1,
        CAMERA_A,
        json!([{"key":"mode","value":"continuous"}]),
        json!([{"key":"mode","value":"continuous"},{"key":"location_id","value":SECOND}]),
    );
    let count = || {
        let r = s.request(
            "GET",
            &format!("/v0/cameras/{CAMERA_A}/removal"),
            &[("Authorization", owner.as_str())],
            None,
        );
        assert_eq!(r.status, 200, "{}", r.json);
        r.json["footage"].clone()
    };
    let us = |v: &Value| v.as_u64().unwrap();
    // Both locations hold several seconds of the camera.
    let footage = wait(90, "footage on both locations", || {
        let f = count();
        let locations = f["locations"].as_array().unwrap().clone();
        (locations.len() == 2
            && locations
                .iter()
                .all(|l| us(&l["recorded_us"]) >= 4 * SEC as u64))
        .then_some(f)
    });
    let locations = footage["locations"].as_array().unwrap();
    let (a, b) = (
        us(&locations[0]["recorded_us"]),
        us(&locations[1]["recorded_us"]),
    );
    let total = us(&footage["recorded_us"]);
    let span = us(&footage["last_us"]) - us(&footage["first_us"]);
    assert!(
        total >= a.max(b) && total <= span && total < a + b,
        "total {total} for {a} and {b} over {span}: {footage}"
    );
    assert_eq!(
        us(&footage["bytes"]),
        us(&locations[0]["bytes"]) + us(&locations[1]["bytes"]),
        "{footage}"
    );
}

/// With its footage gone, a removal waits while the analysis sweep cannot delete its picture
/// files (the image folders cannot be changed), its entry saying `waiting`; once they can be, the sweep's retry
/// deletes them and the removal completes.
#[test]
fn a_removal_waits_while_its_pictures_are_pending_and_completes_once_they_go() {
    use std::os::unix::fs::PermissionsExt;
    let cam = Fakecam::start(&[]);
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_ANALYSIS_RETENTION_MS", "500"),
        ("SW_TEST_REMOVAL_SAMPLE_MS", "300"),
    ]);
    let (_, owner) = s.owner();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    let floor = wait(60, "camera A's footage", || {
        footage_floor(&s, &owner, CAMERA_A)
    });
    let data = s.dir.path().to_owned();
    s.stop();
    seed_incident(&data, CAMERA_A, floor);
    s.restart(true);
    let folders = [
        data.join("analysis/preview"),
        data.join("analysis/snapshot"),
    ];
    for folder in &folders {
        assert!(folder.join(CAMERA_A).is_dir(), "{}", folder.display());
    }
    let mode = |m: u32| {
        for folder in &folders {
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(m)).unwrap();
        }
    };
    // The camera's picture folders cannot be unlinked from here on.
    mode(0o500);
    let tag = etag(&s, &owner, CAMERA_A);
    let key = s.key();
    let removed = s.request(
        "POST",
        &format!("/v0/cameras/{CAMERA_A}/remove"),
        &[
            ("Authorization", owner.as_str()),
            ("If-Match", &tag),
            ("Idempotency-Key", &key),
        ],
        None,
    );
    assert_eq!(removed.status, 200, "{}", removed.json);
    wait(90, "the footage gone and the pictures waiting", || {
        let entry = removal_entry(&s, &owner, CAMERA_A)?;
        (segments(&data, CAMERA_A) == 0
            && files(&data, CAMERA_A) == 0
            && entry["footage"]["segments_left"] == 0
            && entry["pictures"] == "waiting")
            .then_some(())
    });
    std::thread::sleep(std::time::Duration::from_secs(3));
    assert_eq!(
        completed(&data, CAMERA_A),
        Some(None),
        "incomplete while its pictures are pending"
    );
    assert_eq!(
        removal_entry(&s, &owner, CAMERA_A).unwrap()["pictures"],
        "waiting"
    );
    for table in ["incidents", "tracks", "previews"] {
        assert_eq!(camera_rows(&data, table, CAMERA_A), 0, "{table}");
    }
    assert!(folders[0].join(CAMERA_A).is_dir());
    // The folders can be changed again: the sweep's retry deletes them and the removal completes.
    mode(0o700);
    wait(90, "the removal to complete", || {
        completed(&data, CAMERA_A).flatten().map(|_| ())
    });
    for folder in &folders {
        assert!(!folder.join(CAMERA_A).exists(), "{}", folder.display());
    }
    assert_eq!(removal_entry(&s, &owner, CAMERA_A), None);
}

/// A camera without an archive mapping cannot be counted or removed (409 archive_unmapped), and the
/// server says so at start.
#[test]
fn a_camera_without_an_archive_mapping_is_refused_with_archive_unmapped() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{CAMERA_A}"),
        &[("Authorization", owner.as_str()), ("If-None-Match", "*")],
        Some(&json!({"name":"Old","enabled":false,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let data = s.dir.path().to_owned();
    // The mapping goes from under the running server: the refusals come before anything changes, so no plan is applied.
    rusqlite::Connection::open(data.join("config.db"))
        .unwrap()
        .execute("DELETE FROM control_archives WHERE camera=?", [CAMERA_A])
        .unwrap();
    let count = s.request(
        "GET",
        &format!("/v0/cameras/{CAMERA_A}/removal"),
        &[("Authorization", owner.as_str())],
        None,
    );
    assert_eq!(code(&count), (409, "archive_unmapped".into()));
    let tag = etag(&s, &owner, CAMERA_A);
    let key = s.key();
    let removed = s.request(
        "POST",
        &format!("/v0/cameras/{CAMERA_A}/remove"),
        &[
            ("Authorization", owner.as_str()),
            ("If-Match", &tag),
            ("Idempotency-Key", &key),
        ],
        None,
    );
    assert_eq!(code(&removed), (409, "archive_unmapped".into()));
    assert_eq!(etag(&s, &owner, CAMERA_A), tag, "nothing changed");
    // At start the camera is named in the log. The recording plan cannot place its footage either, so the start then
    // fails, as it already did before cameras were removed by their own action.
    s.stop();
    let mut run = crate::api::command(&data)
        .args(["run", "--listen", "127.0.0.1:0"])
        .stdout(std::process::Stdio::null())
        .stderr(crate::api::server_log(&data))
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let status = loop {
        if let Some(status) = run.try_wait().unwrap() {
            break status;
        }
        if std::time::Instant::now() > deadline {
            let _ = run.kill();
            let _ = run.wait();
            panic!("a server with an unmapped camera started: {}", s.log());
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    assert!(!status.success());
    assert!(
        s.log()
            .contains(&format!("camera {CAMERA_A} has no archive mapping")),
        "{}",
        s.log()
    );
}

/// A closed track of `camera` and nothing else (no incident), written while the server is stopped.
fn seed_track(data: &Path, camera: &str, start_us: i64) {
    let mut store = open_store(data);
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
    store
        .apply(vec![WriteOp::Track(TrackRow {
            uuid: Uuid::new_v4(),
            run,
            camera: camera.to_owned(),
            class: 1,
            start_us,
            last_us: start_us + SEC,
            end_us: Some(start_us + SEC),
            end_reason: Some("left".to_owned()),
            confirmed_us: Some(start_us),
            moved_us: None,
            counted_us: None,
            stationary_since_us: None,
            max_confidence: 50_000,
            samples: 0,
        })])
        .unwrap();
    store.end_run(run, now_us()).unwrap();
}

const QUARANTINE_ONLY: &str = "00000000-0000-4000-8000-0000000000c3";
const TRACKS_ONLY: &str = "00000000-0000-4000-8000-0000000000c4";
const NOTHING: &str = "00000000-0000-4000-8000-0000000000c5";

/// Older paths, as an older client sends them, against a camera with footage and events, a
/// camera whose only footage is in quarantine, a camera with only tracks in analysis, and a camera with nothing at
/// all: DELETE with a valid If-Match, an import of the API's backup leaving the camera out, the CLI's TOML import
/// leaving it out (through the running server and offline, with and without --replace) and `camera remove` without
/// --purge (through the server and offline). Each is refused with `use_remove_action` or the CLI's text, and nothing
/// changes. (The pre-migration branch is `cli::an_import_before_the_first_start_never_removes_a_camera`.)
#[test]
fn older_paths_refuse_for_every_kind_of_camera_and_change_nothing() {
    let cam = Fakecam::start(&[]);
    let mut s = Service::new();
    let (_, owner) = s.owner();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    for (id, name) in [
        (QUARANTINE_ONLY, "Quarantine only"),
        (TRACKS_ONLY, "Tracks only"),
        (NOTHING, "Nothing"),
    ] {
        let r = s.request(
            "PUT",
            &format!("/v0/cameras/{id}"),
            &[("Authorization", owner.as_str()), ("If-None-Match", "*")],
            Some(&json!({"name":name,"enabled":true,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}})),
        );
        assert_eq!(r.status, 201, "{}", r.json);
    }
    let floor = wait(60, "camera A's footage", || {
        footage_floor(&s, &owner, CAMERA_A)
    });
    let data = s.dir.path().to_owned();
    s.stop();
    let incident = seed_incident(&data, CAMERA_A, floor);
    seed_track(&data, TRACKS_ONLY, floor);
    let quarantined = data.join(format!(
        "footage/quarantine/{QUARANTINE_ONLY}/main/2026-01-01/1_0.mp4"
    ));
    std::fs::create_dir_all(quarantined.parent().unwrap()).unwrap();
    std::fs::write(&quarantined, b"damaged").unwrap();
    s.restart(true);
    let cameras = [CAMERA_A, QUARANTINE_ONLY, TRACKS_ONLY, NOTHING];
    let tags: Vec<String> = cameras.iter().map(|c| etag(&s, &owner, c)).collect();
    let configuration = |s: &Service| {
        let r = s.request(
            "GET",
            "/v0/configuration",
            &[("Authorization", owner.as_str())],
            None,
        );
        (
            r.header("ETag").unwrap().to_owned(),
            String::from_utf8(r.bytes).unwrap(),
        )
    };
    let (generation, backup) = configuration(&s);
    let local: toml::Table = String::from_utf8(s.cli(&["config", "export"]).stdout)
        .unwrap()
        .parse()
        .unwrap();
    let without = |table: &toml::Table, camera: &str, keys: bool| {
        let mut t = table.clone();
        t["cameras"].as_table_mut().unwrap().remove(camera);
        if keys {
            t["camera_keys"].as_table_mut().unwrap().remove(camera);
        }
        t
    };
    let cli_refuses = |s: &Service, camera: &str| {
        let file = data.join(format!("without-{camera}.toml"));
        std::fs::write(&file, without(&local, camera, true).to_string()).unwrap();
        for replace in [false, true] {
            let mut args = vec!["config", "import"];
            if replace {
                args.push("--replace");
            }
            args.push(file.to_str().unwrap());
            let out = s.cli(&args);
            assert!(!out.status.success(), "{out:?}");
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(
                err.contains(&format!("import leaves out 1 camera ({camera})"))
                    && err.contains("spywake camera remove --purge"),
                "{err}"
            );
        }
        let out = s.cli(&["camera", "remove", camera]);
        assert!(!out.status.success(), "{out:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("delete its footage and events, run spywake camera remove --purge")
                && err.contains(camera),
            "{err}"
        );
    };
    for (camera, tag) in cameras.iter().zip(&tags) {
        let r = s.request(
            "DELETE",
            &format!("/v0/cameras/{camera}"),
            &[("Authorization", owner.as_str()), ("If-Match", tag)],
            None,
        );
        assert_eq!(code(&r), (409, "use_remove_action".into()), "{camera}");
        let imported = s.request_text(
            "PUT",
            "/v0/configuration",
            &[("Authorization", owner.as_str()), ("If-Match", &generation)],
            Some((
                "application/toml",
                &without(&backup.parse().unwrap(), camera, false).to_string(),
            )),
        );
        assert_eq!(
            code(&imported),
            (409, "use_remove_action".into()),
            "{camera}"
        );
        assert_eq!(imported.json["field"], "cameras");
        assert!(
            imported.json["message"].as_str().unwrap().contains(camera),
            "{}",
            imported.json
        );
        cli_refuses(&s, camera);
    }
    assert_eq!(configuration(&s).0, generation, "nothing changed");
    // Offline, the same CLI paths refuse alike.
    s.stop();
    for camera in cameras {
        cli_refuses(&s, camera);
    }
    s.restart(true);
    let after: Vec<String> = cameras.iter().map(|c| etag(&s, &owner, c)).collect();
    assert_eq!(after, tags);
    assert_eq!(configuration(&s).0, generation, "nothing changed");
    assert!(segments(&data, CAMERA_A) > 0);
    assert_eq!(camera_rows(&data, "incidents", CAMERA_A), 1);
    assert_eq!(
        get(&s, &owner, &format!("/v0/incidents/{incident}"))["id"],
        incident.to_string()
    );
    assert!(quarantined.is_file());
    assert_eq!(camera_rows(&data, "tracks", TRACKS_ONLY), 1);
    let catalog = get(&s, &owner, "/v0/catalog");
    for camera in cameras {
        assert!(
            catalog["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["id"] == camera),
            "{catalog}"
        );
    }
    assert!(
        cameras.iter().all(|c| completed(&data, c).is_none()),
        "no removal was recorded"
    );
}

/// The journal's changes after `revision`, as stored.
fn journal_after(data: &Path, revision: i64) -> Vec<String> {
    let db = rusqlite::Connection::open(data.join("config.db")).unwrap();
    db.prepare("SELECT changes FROM control_journal WHERE revision > ?1 ORDER BY revision")
        .unwrap()
        .query_map([revision], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// The journal's last revision.
fn journal_head(data: &Path) -> i64 {
    let db = rusqlite::Connection::open(data.join("config.db")).unwrap();
    db.query_row(
        "SELECT coalesce(max(revision), 0) FROM control_journal",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

/// Publications after the commit: the analysis runtime's own publication of the camera's track end and
/// incident end, held by a seam before it reaches the control database until the removal has committed, is dropped
/// when it is let go: once both named ends have been processed by publications that went through, nothing of the
/// track or the incident is in the journal after the removal.
#[test]
fn a_track_and_incident_end_the_runtime_publishes_after_the_removal_commits_are_dropped() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner, track, _) = tracking(&cam);
    let (incident, _) = wait(20, "an active incident", || {
        active(&s, &owner, "incident")
            .into_iter()
            .find(|(_, i)| i["camera_id"] == CAMERA_A)
    });
    let data = s.dir.path().to_owned();
    let listed = |s: &Service, kind: &str, id: &str| {
        active(s, &owner, kind).iter().any(|(other, _)| other == id)
    };
    assert!(journal_after(&data, 0).iter().any(|j| j.contains(&track)));

    // Disabling ends the camera's track and incident in a later publication of the runtime: it is held before it
    // reaches the control database, and the mirror still lists both.
    let hold = data.join("fixture-publish-hold");
    let held = data.join("fixture-publish-held");
    std::fs::write(&hold, b"").unwrap();
    assert_eq!(
        super::states::set_state(&s, &owner, CAMERA_A, "disabled").status,
        200
    );
    wait(30, "the runtime's end publication held", || {
        held.exists().then_some(())
    });
    assert!(listed(&s, "track", &track) && listed(&s, "incident", &incident));

    // The removal commits while it is held, and its own transaction removes both entries.
    let before = journal_head(&data);
    let tag = etag(&s, &owner, CAMERA_A);
    let key = s.key();
    let r = s.request(
        "POST",
        &format!("/v0/cameras/{CAMERA_A}/remove"),
        &[
            ("Authorization", owner.as_str()),
            ("If-Match", &tag),
            ("Idempotency-Key", &key),
        ],
        None,
    );
    assert_eq!(r.status, 200, "{}", r.json);
    assert!(!listed(&s, "track", &track) && !listed(&s, "incident", &incident));
    let removal = journal_after(&data, before);
    let committed = journal_head(&data);
    assert!(
        removal
            .iter()
            .any(|j| j.contains(&track) && j.contains(&incident)),
        "{removal:?}"
    );

    // Let go, the held publication is applied and drops both ends: nothing of the track or the incident is
    // published after the removal.
    std::fs::remove_file(&hold).unwrap();
    wait(30, "the held publication applied", || {
        (!held.exists()).then_some(())
    });
    // Both named ends processed by a publication that went through (the seam records them), whichever publication
    // carried each; only then is the journal read.
    let ends = data.join("fixture-publish-ends");
    wait(
        30,
        "that track's and that incident's ends processed",
        || {
            let processed = std::fs::read_to_string(&ends).unwrap_or_default();
            let lines: Vec<&str> = processed.lines().collect();
            (lines.contains(&track.as_str()) && lines.contains(&incident.as_str())).then_some(())
        },
    );
    let after = journal_after(&data, committed);
    assert!(
        after
            .iter()
            .all(|j| !j.contains(&track) && !j.contains(&incident)),
        "{after:?}"
    );
    assert!(!listed(&s, "track", &track) && !listed(&s, "incident", &incident));
}

pub(super) const SECOND: &str = "00000000-0000-4000-8000-0000000000e1";

/// A second footage location, `footage-second` in the data directory, holding camera A's sealed footage (the camera
/// disabled after it recorded): the location's directory.
pub(super) fn camera_a_on_a_second_location(
    s: &Service,
    owner: &str,
    cam: &Fakecam,
) -> std::path::PathBuf {
    let second = s.dir.path().join("footage-second");
    std::fs::create_dir(&second).unwrap();
    let second = second.canonicalize().unwrap();
    let r = s.request(
        "PUT",
        &format!("/v0/storage/{SECOND}"),
        &[("Authorization", owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Second","directory":second.to_str().unwrap(),"purpose":"footage","reserve_bytes":0})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let on_second =
        json!([{"key":"mode","value":"continuous"},{"key":"location_id","value":SECOND}]);
    add_camera_with(s, owner, cam, 1, CAMERA_A, on_second.clone(), on_second);
    wait(60, "camera A's footage on the second location", || {
        (files_under(&second, CAMERA_A) > 1).then_some(())
    });
    assert_eq!(
        super::states::set_state(s, owner, CAMERA_A, "disabled").status,
        200
    );
    std::thread::sleep(std::time::Duration::from_secs(2));
    second
}

/// The second location's entry in `/v0/status`.
fn second_status(s: &Service, owner: &str) -> Value {
    get(s, owner, "/v0/status")["storage"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["id"] == SECOND)
        .cloned()
        .unwrap_or(Value::Null)
}

/// POST /cameras/{id}/remove of camera A, which must answer 200.
pub(super) fn remove_camera_a(s: &mut Service, owner: &str) {
    let tag = etag(s, owner, CAMERA_A);
    let key = s.key();
    let r = s.request(
        "POST",
        &format!("/v0/cameras/{CAMERA_A}/remove"),
        &[
            ("Authorization", owner),
            ("If-Match", &tag),
            ("Idempotency-Key", &key),
        ],
        None,
    );
    assert_eq!(r.status, 200, "{}", r.json);
}

/// DELETE /storage/{id} of the second location, against its current ETag.
pub(super) fn delete_second(s: &Service, owner: &str) -> super::api::Reply {
    let location = s.request(
        "GET",
        &format!("/v0/storage/{SECOND}"),
        &[("Authorization", owner)],
        None,
    );
    assert_eq!(location.status, 200, "{}", location.json);
    s.request(
        "DELETE",
        &format!("/v0/storage/{SECOND}"),
        &[
            ("Authorization", owner),
            ("If-Match", location.header("ETag").unwrap()),
        ],
        None,
    )
}

/// A location whose index is being rebuilt, and so may hold footage of a removal it has not
/// indexed yet, cannot be deleted while the removal is pending: 409 `removal_in_progress`, saying it is being checked.
/// Its index is deleted while the server is stopped and the camera's folder is made unreadable, so the rebuild's
/// listing cannot finish and the location stays in its check, with nothing of the camera indexed; that is confirmed
/// first. Readable again, the check finishes, the footage goes and the location can be deleted.
#[test]
fn a_location_being_checked_cannot_be_deleted_while_a_removal_is_pending() {
    use std::os::unix::fs::PermissionsExt;
    let cam = Fakecam::start(&[]);
    let mut s = Service::with_env(&[("SW_TEST_REMOVAL_SAMPLE_MS", "300")]);
    let (_, owner) = s.owner();
    let second = camera_a_on_a_second_location(&s, &owner, &cam);
    let data = s.dir.path().to_owned();
    s.stop();
    for file in ["db", "db-wal", "db-shm"] {
        let _ = std::fs::remove_file(data.join(format!("archive-{SECOND}.{file}")));
    }
    let folder = second.join(CAMERA_A);
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o000)).unwrap();
    s.restart(true);
    let count = wait(30, "the second location in its check", || {
        let count = get(&s, &owner, &format!("/v0/cameras/{CAMERA_A}/removal"));
        count["footage"]["locations"]
            .as_array()?
            .iter()
            .any(|l| l["location_id"] == SECOND && l["reason"] == "checking")
            .then_some(count)
    });
    let here = count["footage"]["locations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["location_id"] == SECOND)
        .unwrap()
        .clone();
    assert_eq!(
        (&here["bytes"], &here["recorded_us"]),
        (&json!(0), &json!(0)),
        "nothing of the camera indexed: {here}"
    );
    remove_camera_a(&mut s, &owner);
    let refused = delete_second(&s, &owner);
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        code(&refused),
        (409, "removal_in_progress".to_owned()),
        "{}",
        refused.json
    );
    assert!(
        refused.json["message"]
            .as_str()
            .unwrap()
            .contains("being checked"),
        "{}",
        refused.json
    );
    // The archive lists the location again within a minute of the folder's return, then prunes.
    wait(150, "the footage pruned from the second location", || {
        (files_under(&second, CAMERA_A) == 0).then_some(())
    });
    wait(30, "the location's deletion", || {
        (delete_second(&s, &owner).status == 200).then_some(())
    });
}

/// Once a storage deletion succeeds, nothing on the location is unlinked. The location is away
/// (its directory moved) while camera A's removal is pending, so it can be deleted; the recorder's configuration
/// polls are held (a test seam, confirmed by its marker) so its archive stays open, and the drive comes back before
/// they resume. Whenever the deletion answers 200, the camera's files on the location are counted at once, and none
/// goes after that. A deletion answered while the polls are held keeps them held 75 s more, long enough for the open
/// archive's own check to find the drive back and prune.
#[test]
fn nothing_is_unlinked_on_a_location_after_its_deletion_succeeded_though_its_drive_came_back() {
    let cam = Fakecam::start(&[]);
    let mut s = Service::with_env(&[("SW_TEST_REMOVAL_SAMPLE_MS", "300")]);
    let (_, owner) = s.owner();
    let second = camera_a_on_a_second_location(&s, &owner, &cam);
    let data = s.dir.path().to_owned();
    let kept = files_under(&second, CAMERA_A);
    let unplugged = data.join("footage-second-unplugged");
    // The camera's files on the location, wherever its directory is at the moment.
    let files = || files_under(&second, CAMERA_A) + files_under(&unplugged, CAMERA_A);
    std::fs::rename(&second, &unplugged).unwrap();
    wait(30, "the second location away", || {
        (second_status(&s, &owner)["mounted"] == false).then_some(())
    });
    remove_camera_a(&mut s, &owner);
    // The recorder applies the removal (its streams removing on every open location) at its next poll, every 250 ms.
    std::thread::sleep(std::time::Duration::from_secs(2));
    let hold = data.join("fixture-engine-hold");
    let held = data.join("fixture-engine-held");
    std::fs::write(&hold, b"").unwrap();
    wait(10, "the recorder's polls held", || {
        held.exists().then_some(())
    });
    let (status, at_answer) = std::thread::scope(|scope| {
        let deletion = scope.spawn(|| {
            let r = delete_second(&s, &owner);
            (r.status, files())
        });
        std::thread::sleep(std::time::Duration::from_secs(1));
        // The drive comes back while the recorder has not applied the deletion.
        std::fs::rename(&unplugged, &second).unwrap();
        let back = std::time::Instant::now();
        while !deletion.is_finished() && back.elapsed() < std::time::Duration::from_millis(2500) {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        // Answered while the recorder's polls are held: they stay held long enough for the archive's own check
        // (within a minute) to find the drive back and prune, if it may.
        if deletion.is_finished() {
            std::thread::sleep(std::time::Duration::from_secs(75));
        }
        std::fs::remove_file(&hold).unwrap();
        deletion.join().unwrap()
    });
    assert_eq!(status, 200);
    assert!(at_answer <= kept, "{at_answer} of {kept}");
    std::thread::sleep(std::time::Duration::from_secs(4));
    assert_eq!(
        files(),
        at_answer,
        "a file was unlinked after the deletion succeeded"
    );
}
